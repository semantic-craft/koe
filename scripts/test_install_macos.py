#!/usr/bin/env python3
from __future__ import annotations

import json
import os
from pathlib import Path
import plistlib
import shutil
import socket
import subprocess
import tempfile
import threading
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
REAL_LSREGISTER = Path(
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
)
CACHE_ROOT = Path(
    subprocess.check_output(["/usr/bin/getconf", "DARWIN_USER_CACHE_DIR"], text=True).strip()
).resolve()

REQUIRED_USAGE_KEYS = (
    "NSBluetoothAlwaysUsageDescription",
    "NSBluetoothPeripheralUsageDescription",
    "NSMicrophoneUsageDescription",
    "NSAudioCaptureUsageDescription",
    "NSSpeechRecognitionUsageDescription",
    "NSRemovableVolumesUsageDescription",
)

REMOVED_USAGE_KEYS = (
    "NSLocalNetworkUsageDescription",
    "NSCalendarsUsageDescription",
    "NSCalendarsFullAccessUsageDescription",
    "NSRemindersUsageDescription",
    "NSRemindersFullAccessUsageDescription",
)

STUB_SIGN_SCRIPT = """#!/usr/bin/env python3
from pathlib import Path
import os
import subprocess
import sys

args = sys.argv[1:]
verify_only = False
app = None
i = 0
while i < len(args):
    if args[i] == "--verify-only":
        verify_only = True
    elif args[i] == "--identity":
        i += 1
    else:
        app = Path(args[i])
    i += 1

if app is None or not app.is_dir():
    sys.stderr.write(f"invalid app bundle: {app}\\n")
    raise SystemExit(1)

if verify_only:
    if os.environ.get("KOE_STUB_FAIL_VERIFY") == "1":
        sys.stderr.write("simulated staged verification failure\\n")
        raise SystemExit(1)
    res = subprocess.run(
        ["codesign", "--verify", "--deep", "--strict", str(app)],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        sys.stderr.write(res.stderr or "bundle seal verification failed\\n")
        raise SystemExit(res.returncode)
    raise SystemExit(0)

main_exe = "Koe"
plist_path = app / "Contents" / "Info.plist"
if plist_path.is_file():
    import plistlib
    with plist_path.open("rb") as fh:
        main_exe = plistlib.load(fh).get("CFBundleExecutable") or "Koe"

macos_dir = app / "Contents" / "MacOS"
if macos_dir.is_dir():
    for helper in sorted(macos_dir.iterdir()):
        if helper.is_file() and not helper.is_symlink() and helper.name != main_exe:
            hres = subprocess.run(
                ["codesign", "--force", "--sign", "-", str(helper)],
                capture_output=True,
                text=True,
                check=False,
            )
            if hres.returncode != 0:
                sys.stderr.write(hres.stderr or f"ad-hoc stub helper sign failed: {helper}\\n")
                raise SystemExit(hres.returncode)

res = subprocess.run(
    ["codesign", "--force", "--sign", "-", str(app)],
    capture_output=True,
    text=True,
    check=False,
)
if res.returncode != 0:
    sys.stderr.write(res.stderr or "ad-hoc stub sign failed\\n")
    raise SystemExit(res.returncode)
"""

STUB_LSREGISTER_SCRIPT = """#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["lsregister", *sys.argv[1:]]) + "\\n")
"""

STUB_KOE_BINARY = """#!/usr/bin/env python3
import json
from pathlib import Path
import os
import sys

exe = Path(sys.argv[0]).resolve()
contents = exe.parent.parent
if not (contents / "Info.plist").is_file():
    sys.stderr.write(f"missing Info.plist next to {exe}\\n")
    raise SystemExit(1)
if not (contents / "Resources" / "AppIcon.icns").is_file():
    sys.stderr.write(f"missing AppIcon.icns next to {exe}\\n")
    raise SystemExit(1)
if not (contents / "Resources" / "Assets.car").is_file():
    sys.stderr.write(f"missing Assets.car next to {exe}\\n")
    raise SystemExit(1)
if (contents / "Resources" / "AppIcon.png").exists():
    sys.stderr.write("unexpected unpadded AppIcon.png in Contents/Resources\\n")
    raise SystemExit(1)

flag = sys.argv[1] if len(sys.argv) > 1 else ""
if flag not in ("--verify-self", "--smoke-test"):
    sys.stderr.write(f"unexpected flag: {flag}\\n")
    raise SystemExit(2)

log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["koe", str(exe), flag]) + "\\n")

fail_at = os.environ.get("KOE_FAIL_AT_PATH")
fail_flag = os.environ.get("KOE_FAIL_ON_FLAG", "--verify-self")
if fail_at and Path(fail_at).resolve() == exe and flag == fail_flag:
    sys.stderr.write(f"simulated failure at {exe} {flag}\\n")
    raise SystemExit(1)
"""


class InstallMacosScriptTest(unittest.TestCase):
    def setUp(self) -> None:
        if str(CACHE_ROOT).startswith(("/tmp", "/private/tmp", "/Applications")):
            self.fail(f"Unsafe DARWIN_USER_CACHE_DIR: {CACHE_ROOT}")
        self.sandbox = Path(tempfile.mkdtemp(prefix="koe-install-test-", dir=CACHE_ROOT)).resolve()
        (self.sandbox / ".metadata_never_index").write_bytes(b"")
        self.spy_log = self.sandbox / "spy.jsonl"
        self.sign_script = self.sandbox / "bin" / "sign-macos.sh"
        self.lsregister_spy = self.sandbox / "bin" / "lsregister"
        self._write_executable(self.sign_script, STUB_SIGN_SCRIPT)
        self._write_executable(self.lsregister_spy, STUB_LSREGISTER_SCRIPT)
        self.repo = self._make_repo_mirror(self.sandbox / "repo")
        self.build_app = self._make_build_app(self.sandbox / "Build" / "Koe.app")

    def tearDown(self) -> None:
        if REAL_LSREGISTER.is_file() and self.sandbox.exists():
            for app in sorted(self.sandbox.rglob("*.app"), key=lambda p: len(p.parts), reverse=True):
                if not app.is_symlink():
                    subprocess.run(
                        [str(REAL_LSREGISTER), "-u", str(app)],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
        shutil.rmtree(self.sandbox, ignore_errors=True)

    def _write_executable(self, path: Path, content: str) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        path.chmod(0o755)

    def _make_repo_mirror(self, root: Path) -> Path:
        scripts_dir = root / "scripts"
        scripts_dir.mkdir(parents=True, exist_ok=True)
        for name in ("install-macos.sh", "cleanup_app_registrations.py"):
            src = REPO_ROOT / "scripts" / name
            dst = scripts_dir / name
            shutil.copy2(src, dst)
            dst.chmod(0o755)
        lib_dir = scripts_dir / "lib"
        lib_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / "scripts" / "lib" / "macos-signing.sh", lib_dir / "macos-signing.sh")
        self._write_executable(scripts_dir / "sign-macos.sh", STUB_SIGN_SCRIPT)
        shutil.copy2(REPO_ROOT / "THIRD_PARTY_NOTICES.md", root)
        shutil.copytree(REPO_ROOT / "assets" / "licenses", root / "assets" / "licenses")
        return root

    def _make_build_app(self, app_path: Path) -> Path:
        (app_path / "Contents" / "MacOS").mkdir(parents=True, exist_ok=True)
        (app_path / "Contents" / "Resources").mkdir(parents=True, exist_ok=True)
        (app_path / "Contents" / "PkgInfo").write_text("APPL????", encoding="utf-8")
        plist = {
            "CFBundleExecutable": "Koe",
            "CFBundleIconFile": "AppIcon",
            "CFBundleIconName": "AppIcon",
            "CFBundleIdentifier": "com.anker.ankerRecorder",
            "CFBundleName": "Koe",
            "CFBundlePackageType": "APPL",
        }
        with open(app_path / "Contents" / "Info.plist", "wb") as fh:
            plistlib.dump(plist, fh)
        (app_path / "Contents" / "Resources" / "AppIcon.icns").write_bytes(b"icns-payload")
        (app_path / "Contents" / "Resources" / "Assets.car").write_bytes(b"car-payload")
        self._write_executable(app_path / "Contents" / "MacOS" / "Koe", STUB_KOE_BINARY)
        return app_path

    def _read_spy_events(self) -> list[list[str]]:
        if not self.spy_log.exists():
            return []
        return [json.loads(line) for line in self.spy_log.read_text(encoding="utf-8").splitlines()]

    def _run_installer(
        self,
        *args: str,
        script_root: Path | None = None,
        cwd: Path | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        root = script_root or self.repo
        env = dict(
            os.environ,
            KOE_BUILD_APP=str(self.build_app),
            KOE_SIGN_SCRIPT=str(self.sign_script),
            KOE_LSREGISTER=str(self.lsregister_spy),
            KOE_CLEANUP_SETTLE_SECONDS="0",
            KOE_SPY_LOG=str(self.spy_log),
        )
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [str(root / "scripts" / "install-macos.sh"), *args],
            cwd=cwd or root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_dump_info_plist_writes_stdout_and_rejects_write_info_plist_flag(self) -> None:
        proc = subprocess.run(
            [str(REPO_ROOT / "scripts" / "install-macos.sh"), "--dump-info-plist"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        plist = plistlib.loads(proc.stdout.encode("utf-8"))
        self.assertEqual(plist.get("CFBundleIconFile"), "AppIcon")
        self.assertEqual(plist.get("CFBundleIconName"), "AppIcon")
        self.assertNotIn("CFBundleIcons", plist)
        for key in REQUIRED_USAGE_KEYS:
            self.assertTrue(isinstance(plist.get(key), str) and plist[key], f"missing {key}")
        for key in REMOVED_USAGE_KEYS:
            self.assertNotIn(key, plist, f"unused privacy key must not be present: {key}")

        import re
        import tomllib
        cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
        engine_toml = (REPO_ROOT / "crates" / "koe-engine" / "Cargo.toml").read_text(encoding="utf-8")
        engine_ver_rs = (REPO_ROOT / "crates" / "koe-engine" / "src" / "version.rs").read_text(encoding="utf-8")
        swift_snap = (
            REPO_ROOT / "platforms" / "apple-shared" / "Sources" / "KoeAppleCore" / "AppUpdateSnapshot.swift"
        ).read_text(encoding="utf-8")

        ws_ver = tomllib.loads(cargo_toml)["workspace"]["package"]["version"]
        engine_pkg_ver = tomllib.loads(engine_toml)["package"]["version"]
        eng_ver = ws_ver if engine_pkg_ver == {"workspace": True} else engine_pkg_ver
        eng_build = re.search(r'KOE_APP_BUILD:\s*&str\s*=\s*"([^"]+)"', engine_ver_rs)
        swift_ver = re.search(r'defaultVersion\s*=\s*"([^"]+)"', swift_snap)
        swift_build = re.search(r'defaultBuild\s*=\s*"([^"]+)"', swift_snap)
        self.assertIsNotNone(eng_build)
        self.assertIsNotNone(swift_ver)
        self.assertIsNotNone(swift_build)
        assert eng_build and swift_ver and swift_build
        self.assertEqual(plist.get("CFBundleShortVersionString"), ws_ver)
        self.assertEqual(plist.get("CFBundleShortVersionString"), eng_ver)
        self.assertEqual(plist.get("CFBundleShortVersionString"), swift_ver.group(1))
        self.assertEqual(plist.get("CFBundleVersion"), eng_build.group(1))
        self.assertEqual(plist.get("CFBundleVersion"), swift_build.group(1))

        bypass_file = self.sandbox / "should-not-exist.plist"
        legacy = subprocess.run(
            [str(REPO_ROOT / "scripts" / "install-macos.sh"), "--write-info-plist", str(bypass_file)],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(legacy.returncode, 0)
        self.assertFalse(bypass_file.exists())

    def test_cross_platform_release_metadata_lockstep_and_ios_app_icon(self) -> None:
        import re

        def extract(rel_path: str, pattern: str, flags: int = 0) -> str:
            text = (REPO_ROOT / rel_path).read_text(encoding="utf-8")
            match = re.search(pattern, text, flags)
            self.assertIsNotNone(match, f"missing pattern {pattern!r} in {rel_path}")
            assert match is not None
            return match.group(1)

        expected_version = extract("Cargo.toml", r'^version\s*=\s*"([^"]+)"', re.M)
        expected_build = extract("crates/koe-engine/src/version.rs", r'KOE_APP_BUILD:\s*&str\s*=\s*"([^"]+)"')

        self.assertEqual(extract("platforms/ios/project.yml", r'MARKETING_VERSION:\s*"([^"]+)"'), expected_version)
        self.assertEqual(extract("platforms/ios/project.yml", r'CURRENT_PROJECT_VERSION:\s*"([^"]+)"'), expected_build)
        self.assertEqual(
            extract("platforms/android/gradle-app/app/build.gradle.kts", r'versionName\s*=\s*"([^"]+)"'),
            expected_version,
        )
        self.assertEqual(
            extract("platforms/android/gradle-app/app/build.gradle.kts", r'versionCode\s*=\s*(\d+)'),
            expected_build,
        )
        android_models = (
            "platforms/android/gradle-app/app/src/main/java/com/semanticcraft/koe/core/HostDeviceAndCaptureModels.kt"
        )
        self.assertEqual(extract(android_models, r'DEFAULT_VERSION\s*=\s*"([^"]+)"'), expected_version)
        self.assertEqual(extract(android_models, r'DEFAULT_BUILD\s*=\s*"([^"]+)"'), expected_build)
        extract("platforms/ios/project.yml", r'(ASSETCATALOG_COMPILER_APPICON_NAME:\s*AppIcon\b)')
        ios_info_plist = plistlib.loads((REPO_ROOT / "platforms" / "ios" / "App" / "Info.plist").read_bytes())
        self.assertIs(
            ios_info_plist.get("ITSAppUsesNonExemptEncryption"),
            False,
            "platforms/ios/App/Info.plist must declare ITSAppUsesNonExemptEncryption=false so TestFlight builds clear export compliance automatically",
        )

        icon_composer_dir = REPO_ROOT / "assets" / "artwork" / "AppIcon.icon"
        icon_composer_json = icon_composer_dir / "icon.json"
        self.assertTrue(icon_composer_json.is_file(), f"missing Icon Composer package: {icon_composer_json}")
        icon_composer_data = json.loads(icon_composer_json.read_text(encoding="utf-8"))
        layer_images = [
            layer["image-name"]
            for group in icon_composer_data.get("groups", [])
            for layer in group.get("layers", [])
            if "image-name" in layer
        ]
        self.assertTrue(layer_images, "AppIcon.icon/icon.json must declare layer assets")
        for image_name in layer_images:
            self.assertTrue(
                (icon_composer_dir / "Assets" / image_name).is_file(),
                f"missing Icon Composer layer asset: {image_name}",
            )

        ios_assets = REPO_ROOT / "platforms" / "ios" / "App" / "Assets.xcassets"
        ios_iconset = ios_assets / "AppIcon.appiconset"
        self.assertTrue((ios_assets / "Contents.json").is_file(), "missing Assets.xcassets/Contents.json")
        ios_contents_path = ios_iconset / "Contents.json"
        self.assertTrue(ios_contents_path.is_file(), "missing AppIcon.appiconset/Contents.json")
        ios_contents = json.loads(ios_contents_path.read_text(encoding="utf-8"))
        entries_by_filename = {entry.get("filename"): entry for entry in ios_contents.get("images", [])}
        for filename, expected_luminosity in (
            ("AppIcon.png", None),
            ("AppIcon-Dark.png", "dark"),
            ("AppIcon-Tinted.png", "tinted"),
        ):
            png_path = ios_iconset / filename
            self.assertTrue(png_path.is_file(), f"missing iOS AppIcon asset: {png_path}")
            self.assertGreater(png_path.stat().st_size, 0, f"iOS {filename} must be non-empty")
            entry = entries_by_filename.get(filename)
            self.assertIsNotNone(entry, f"missing Contents.json entry for {filename}")
            assert entry is not None
            self.assertEqual(entry.get("idiom"), "universal")
            self.assertEqual(entry.get("platform"), "ios")
            self.assertEqual(entry.get("size"), "1024x1024")
            if expected_luminosity is None:
                self.assertNotIn("appearances", entry)
            else:
                self.assertEqual(
                    entry.get("appearances"),
                    [{"appearance": "luminosity", "value": expected_luminosity}],
                )

    def test_android_official_adaptive_launcher_icon_contract(self) -> None:
        import struct
        import xml.etree.ElementTree as ET
        import zlib

        def decode_rgba8_png_alphas(data: bytes) -> tuple[int, int, bytearray]:
            pos = 8
            width = height = 0
            idat_chunks: list[bytes] = []
            while pos + 8 <= len(data):
                chunk_len, chunk_type = struct.unpack(">I4s", data[pos : pos + 8])
                chunk_data = data[pos + 8 : pos + 8 + chunk_len]
                pos += 12 + chunk_len
                if chunk_type == b"IHDR":
                    width, height, bit_depth, color_type = struct.unpack(">IIBB", chunk_data[:10])
                    self.assertEqual(bit_depth, 8)
                    self.assertEqual(color_type, 6)
                elif chunk_type == b"IDAT":
                    idat_chunks.append(chunk_data)
                elif chunk_type == b"IEND":
                    break
            raw = zlib.decompress(b"".join(idat_chunks))
            stride = width * 4
            prev = bytearray(stride)
            alphas = bytearray(width * height)
            offset = 0
            for y in range(height):
                filt = raw[offset]
                offset += 1
                row = bytearray(raw[offset : offset + stride])
                offset += stride
                if filt == 1:
                    for i in range(4, stride):
                        row[i] = (row[i] + row[i - 4]) & 0xFF
                elif filt == 2:
                    for i in range(stride):
                        row[i] = (row[i] + prev[i]) & 0xFF
                elif filt == 3:
                    for i in range(stride):
                        left = row[i - 4] if i >= 4 else 0
                        row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
                elif filt == 4:
                    for i in range(stride):
                        a = row[i - 4] if i >= 4 else 0
                        b = prev[i]
                        c = prev[i - 4] if i >= 4 else 0
                        p = a + b - c
                        pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                        pr = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                        row[i] = (row[i] + pr) & 0xFF
                elif filt != 0:
                    self.fail(f"unsupported PNG filter type {filt}")
                row_base = y * width
                for x in range(width):
                    alphas[row_base + x] = row[x * 4 + 3]
                prev = row
            return width, height, alphas

        android_res = REPO_ROOT / "platforms" / "android" / "gradle-app" / "app" / "src" / "main" / "res"
        android_ns = "{http://schemas.android.com/apk/res/android}"

        for obsolete in ("ic_launcher_foreground.xml", "ic_launcher_background.xml"):
            self.assertFalse(
                (android_res / "drawable" / obsolete).exists(),
                f"obsolete placeholder vector must be removed: drawable/{obsolete}",
            )

        colors_xml = android_res / "values" / "colors.xml"
        self.assertTrue(colors_xml.is_file(), f"missing Android color resources: {colors_xml}")
        colors_root = ET.parse(colors_xml).getroot()
        colors = {el.attrib.get("name"): (el.text or "").strip().upper() for el in colors_root.findall("color")}
        self.assertEqual(colors.get("ic_launcher_background"), "#1A1B1F")

        for launcher_name in ("ic_launcher.xml", "ic_launcher_round.xml"):
            xml_path = android_res / "mipmap-anydpi" / launcher_name
            self.assertTrue(xml_path.is_file(), f"missing adaptive icon XML: {xml_path}")
            root = ET.parse(xml_path).getroot()
            self.assertEqual(root.tag, "adaptive-icon")
            bg = root.find("background")
            fg = root.find("foreground")
            mono = root.find("monochrome")
            self.assertIsNotNone(bg, f"missing <background> in {launcher_name}")
            self.assertIsNotNone(fg, f"missing <foreground> in {launcher_name}")
            self.assertIsNotNone(mono, f"missing <monochrome> in {launcher_name}")
            assert bg is not None and fg is not None and mono is not None
            self.assertEqual(bg.attrib.get(f"{android_ns}drawable"), "@color/ic_launcher_background")
            self.assertEqual(fg.attrib.get(f"{android_ns}drawable"), "@mipmap/ic_launcher_foreground")
            self.assertEqual(mono.attrib.get(f"{android_ns}drawable"), "@mipmap/ic_launcher_monochrome")

        expected_densities = (
            ("mdpi", 108),
            ("hdpi", 162),
            ("xhdpi", 216),
            ("xxhdpi", 324),
            ("xxxhdpi", 432),
        )
        for density, expected_px in expected_densities:
            for layer in ("ic_launcher_foreground.png", "ic_launcher_monochrome.png"):
                png_path = android_res / f"mipmap-{density}" / layer
                with self.subTest(density=density, layer=layer):
                    self.assertTrue(png_path.is_file(), f"missing Android icon asset: {png_path}")
                    raw_bytes = png_path.read_bytes()
                    header = raw_bytes[:26]
                    self.assertEqual(header[:8], b"\x89PNG\r\n\x1a\n", f"invalid PNG signature: {png_path}")
                    width, height, bit_depth, color_type = struct.unpack(">IIBB", header[16:26])
                    self.assertEqual((width, height), (expected_px, expected_px))
                    self.assertEqual(bit_depth, 8)
                    self.assertEqual(color_type, 6, f"adaptive icon layer must be RGBA: {png_path}")
                    _, _, alphas = decode_rgba8_png_alphas(raw_bytes)
                    border_transparent = sum(
                        1
                        for y in range(height)
                        for x in range(width)
                        if (x == 0 or y == 0 or x == width - 1 or y == height - 1) and alphas[y * width + x] == 0
                    )
                    opaque_glyph = sum(1 for a in alphas if a == 255)
                    self.assertGreater(
                        border_transparent,
                        0,
                        f"adaptive icon layer must preserve transparent border pixels: {png_path}",
                    )
                    self.assertGreater(
                        opaque_glyph,
                        0,
                        f"adaptive icon layer must contain opaque glyph pixels: {png_path}",
                    )

    def test_skip_build_replaces_bundle_atomically_and_registers_launchservices(self) -> None:
        install_app = self.sandbox / "Install" / "Koe.app"
        obsolete = install_app / "Contents" / "Resources" / "obsolete.txt"
        obsolete.parent.mkdir(parents=True, exist_ok=True)
        obsolete.write_text("stale-resource\n", encoding="utf-8")

        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(install_app)},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(obsolete.exists(), "whole-bundle replacement must remove obsolete files")
        self.assertTrue((install_app / "Contents" / "Info.plist").is_file())
        self.assertTrue((install_app / "Contents" / "Resources" / "AppIcon.icns").is_file())
        self.assertTrue((install_app / "Contents" / "Resources" / "Assets.car").is_file())
        leftover_stages = [
            p.name for p in install_app.parent.iterdir() if p.name.startswith(".Koe.stage.")
        ]
        self.assertEqual(leftover_stages, [])

        events = self._read_spy_events()
        self.assertIn(["lsregister", "-u", str(self.build_app)], events)
        self.assertIn(["lsregister", "-f", str(install_app)], events)
        reg_idx = events.index(["lsregister", "-f", str(install_app)])
        verify_idx = events.index(["koe", str(install_app / "Contents" / "MacOS" / "Koe"), "--verify-self"])
        smoke_idx = events.index(["koe", str(install_app / "Contents" / "MacOS" / "Koe"), "--smoke-test"])
        self.assertLess(reg_idx, verify_idx)
        self.assertLess(verify_idx, smoke_idx)

    def test_skip_self_check_skips_bundle_probes_and_rejects_removed_keep_legacy_flag(self) -> None:
        install_app = self.sandbox / "StageInstall" / "Koe.app"
        proc = self._run_installer(
            "--skip-build",
            "--skip-self-check",
            extra_env={"MACOS_INSTALL_PATH": str(install_app)},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertTrue((install_app / "Contents" / "Info.plist").is_file())
        events = self._read_spy_events()
        self.assertIn(["lsregister", "-f", str(install_app)], events)
        self.assertFalse(any(e[0] == "koe" for e in events), f"expected no self-check probes: {events}")

        removed_flag = self._run_installer(
            "--skip-build",
            "--keep-legacy",
            extra_env={"MACOS_INSTALL_PATH": str(install_app)},
        )
        self.assertNotEqual(removed_flag.returncode, 0)

    def test_skip_build_installs_current_third_party_notices(self) -> None:
        bundle_path = Path("Contents/Resources/Licenses")
        notice = Path("THIRD_PARTY_NOTICES.md")
        license_path = Path("assets/licenses")
        old_licenses = self.build_app / bundle_path
        (old_licenses / license_path).mkdir(parents=True)
        (old_licenses / notice).write_bytes(b"stale notice\n")
        (old_licenses / license_path / "retired.txt").write_bytes(b"stale license\n")
        install_app = self.sandbox / "Install" / "Koe.app"

        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(install_app)},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)

        installed = install_app / bundle_path
        self.assertEqual((installed / notice).read_bytes(), (self.repo / notice).read_bytes())
        expected_paths = {
            source.relative_to(self.repo)
            for source in (self.repo / license_path).rglob("*")
            if source.is_file()
        }
        installed_paths = {
            path.relative_to(installed)
            for path in (installed / license_path).rglob("*")
            if path.is_file()
        }
        self.assertEqual(installed_paths, expected_paths)
        for path in sorted(expected_paths):
            with self.subTest(license=path):
                self.assertEqual((installed / path).read_bytes(), (self.repo / path).read_bytes())

    def test_skip_build_rejects_symlinked_license_parents_without_modifying_external_files(self) -> None:
        licenses = Path("Contents/Resources/Licenses")
        for linked_parent in (Path("Contents"), licenses.parent):
            with self.subTest(linked_parent=linked_parent):
                case = self.sandbox / linked_parent.name
                source = self._make_build_app(case / "Build" / "Koe.app")
                install_app = case / "Install" / "Koe.app"
                external = case / "External"
                (source / linked_parent).rename(external)
                (source / linked_parent).symlink_to(external)
                external_licenses = external / licenses.relative_to(linked_parent)
                external_licenses.mkdir()
                sentinel = external_licenses / "keep.txt"
                sentinel.write_bytes(b"external license\n")

                proc = self._run_installer(
                    "--skip-build",
                    extra_env={"KOE_BUILD_APP": str(source), "MACOS_INSTALL_PATH": str(install_app)},
                )

                self.assertEqual(list(external_licenses.iterdir()), [sentinel])
                self.assertEqual(sentinel.read_bytes(), b"external license\n")
                self.assertNotEqual(proc.returncode, 0, proc.stdout)
                self.assertFalse(install_app.exists())

    def test_staged_verification_failure_preserves_existing_target_and_cleans_stage(self) -> None:
        self._make_build_app(self.repo / "build" / "macos" / "Build" / "Products" / "Release" / "Koe.app")
        install_app = self.sandbox / "Install" / "Koe.app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "obsolete.txt"
        obsolete.write_text("keep-existing-bundle\n", encoding="utf-8")
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)

        proc = self._run_installer(
            "--skip-build",
            extra_env={
                "MACOS_INSTALL_PATH": str(install_app),
                "KOE_STUB_FAIL_VERIFY": "1",
            },
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(obsolete.is_file(), "pre-existing bundle must survive failed staged verification")
        self.assertEqual(obsolete.read_text(encoding="utf-8"), "keep-existing-bundle\n")
        leftover_stages = [
            p.name for p in install_app.parent.iterdir() if p.name.startswith(".Koe.stage.")
        ]
        self.assertEqual(leftover_stages, [])
        self.assertNotIn(["lsregister", "-f", str(install_app)], self._read_spy_events())

    def test_path_guard_enforces_five_relations_and_accepts_standard_install_locations(self) -> None:
        self._make_build_app(self.repo / "build" / "macos" / "Build" / "Products" / "Release" / "Koe.app")
        fake_home = self.sandbox / "FakeHome"
        fake_home_apps = fake_home / "Applications"
        fake_home_apps.mkdir(parents=True, exist_ok=True)
        (fake_home_apps / "keep.txt").write_text("apps-root\n", encoding="utf-8")

        proc = self._run_installer(
            "--skip-build",
            extra_env={"HOME": str(fake_home), "MACOS_INSTALL_PATH": str(fake_home_apps)},
        )
        self.assertNotEqual(proc.returncode, 0, "non-.app directory must be rejected")
        self.assertTrue((fake_home_apps / "keep.txt").is_file(), "non-.app directory must stay intact")

        repo_as_app = self._make_repo_mirror(self.sandbox / "Checkout.app")
        self._make_build_app(repo_as_app / "build" / "macos" / "Build" / "Products" / "Release" / "Koe.app")
        (repo_as_app / "sentinel.txt").write_text("root-equal\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            script_root=repo_as_app,
            extra_env={"MACOS_INSTALL_PATH": str(repo_as_app)},
        )
        self.assertNotEqual(proc.returncode, 0, "target equal to $ROOT must be rejected")
        self.assertTrue((repo_as_app / "sentinel.txt").is_file())

        nested_in_root = self.repo / "InsideRepo.app"
        nested_in_root.mkdir(parents=True, exist_ok=True)
        (nested_in_root / "sentinel.txt").write_text("inside-root\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(nested_in_root)},
        )
        self.assertNotEqual(proc.returncode, 0, "target inside $ROOT must be rejected")
        self.assertTrue((nested_in_root / "sentinel.txt").is_file())

        outer_app = self.sandbox / "OuterCheckout.app"
        inner_repo = self._make_repo_mirror(outer_app / "repo")
        self._make_build_app(inner_repo / "build" / "macos" / "Build" / "Products" / "Release" / "Koe.app")
        (outer_app / "sentinel.txt").write_text("contains-root\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            script_root=inner_repo,
            extra_env={"MACOS_INSTALL_PATH": str(outer_app)},
        )
        self.assertNotEqual(proc.returncode, 0, "target containing $ROOT must be rejected")
        self.assertTrue((outer_app / "sentinel.txt").is_file())

        (self.build_app / "Contents" / "Resources" / "build_sentinel.txt").write_text("build\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(self.build_app)},
        )
        self.assertNotEqual(proc.returncode, 0, "target equal to KOE_BUILD_APP must be rejected")
        self.assertTrue((self.build_app / "Contents" / "Resources" / "build_sentinel.txt").is_file())

        nested_in_build = self.build_app / "Contents" / "Helpers" / "Nested.app"
        nested_in_build.mkdir(parents=True, exist_ok=True)
        (nested_in_build / "sentinel.txt").write_text("inside-build\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(nested_in_build)},
        )
        self.assertNotEqual(proc.returncode, 0, "target inside KOE_BUILD_APP must be rejected")
        self.assertTrue((nested_in_build / "sentinel.txt").is_file())

        umbrella_build = self.sandbox / "UmbrellaBuild.app"
        contained_source = self._make_build_app(umbrella_build / "Sub" / "Koe.app")
        (umbrella_build / "sentinel.txt").write_text("contains-build\n", encoding="utf-8")
        proc = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(contained_source),
                "MACOS_INSTALL_PATH": str(umbrella_build),
            },
        )
        self.assertNotEqual(proc.returncode, 0, "target containing KOE_BUILD_APP must be rejected")
        self.assertTrue((umbrella_build / "sentinel.txt").is_file())

        real_bundle = self.sandbox / "RealTarget.app"
        real_bundle.mkdir(parents=True, exist_ok=True)
        (real_bundle / "sentinel.txt").write_text("real-target\n", encoding="utf-8")
        symlink_target = self.sandbox / "LinkTarget.app"
        symlink_target.symlink_to(real_bundle)
        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": str(symlink_target)},
        )
        self.assertNotEqual(proc.returncode, 0, "symlink at MACOS_INSTALL_PATH must be rejected")
        self.assertTrue(symlink_target.is_symlink(), "symlink at MACOS_INSTALL_PATH must remain untouched")
        self.assertTrue((real_bundle / "sentinel.txt").is_file())

        mixed_source = self._make_build_app(self.sandbox / "MixedBuild" / "Koe.app")
        (mixed_source / "Contents" / "Resources" / "case_sentinel.txt").write_text("case\n", encoding="utf-8")
        folded_alias = self.sandbox / "mixedbuild" / "koe.app"
        if folded_alias.exists() and mixed_source.samefile(folded_alias):
            proc = self._run_installer(
                "--skip-build",
                extra_env={
                    "KOE_BUILD_APP": str(mixed_source),
                    "MACOS_INSTALL_PATH": str(folded_alias),
                },
            )
            self.assertNotEqual(proc.returncode, 0, "case-folded alias on APFS must be rejected")
            self.assertTrue((mixed_source / "Contents" / "Resources" / "case_sentinel.txt").is_file())

        for rejected in ("/", "/Applications", str(Path.home()), str(Path.home() / "Applications")):
            proc = subprocess.run(
                [str(REPO_ROOT / "scripts" / "install-macos.sh"), "--validate-paths-only"],
                cwd=REPO_ROOT,
                env=dict(
                    os.environ,
                    KOE_BUILD_APP=str(self.build_app),
                    MACOS_INSTALL_PATH=rejected,
                ),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0, f"expected {rejected} to be rejected")

        for accepted in (
            "/Applications/Koe.app",
            "~/Applications/Koe.app",
            str(Path.home() / "Applications" / "Koe.app"),
        ):
            proc = subprocess.run(
                [str(REPO_ROOT / "scripts" / "install-macos.sh"), "--validate-paths-only"],
                cwd=REPO_ROOT,
                env=dict(
                    os.environ,
                    KOE_BUILD_APP=str(self.build_app),
                    MACOS_INSTALL_PATH=accepted,
                ),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, f"expected {accepted} to pass guard: {proc.stderr}")

    def test_path_guard_blocks_symlink_dotdot_system_tree_and_unicode_normalization_overlap(self) -> None:
        inside_bypass = self.repo / "InsideRepoBypass.app"
        inside_bypass.mkdir(parents=True, exist_ok=True)
        (inside_bypass / "sentinel.txt").write_text("inside-repo-bypass\n", encoding="utf-8")
        sym_repo = self.sandbox / "sym_repo"
        sym_repo.symlink_to(self.repo / "scripts")
        proc = self._run_installer(
            "--skip-build",
            extra_env={"MACOS_INSTALL_PATH": f"{sym_repo}/../InsideRepoBypass.app"},
        )
        self.assertNotEqual(proc.returncode, 0, "symlink/.. into repo must be rejected")
        self.assertTrue((inside_bypass / "sentinel.txt").is_file())

        sym_apps = self.sandbox / "sym_apps"
        sym_apps.symlink_to("/Applications/Utilities")
        proc_safari = self._run_installer(
            "--validate-paths-only",
            extra_env={"MACOS_INSTALL_PATH": f"{sym_apps}/../Safari.app"},
        )
        self.assertNotEqual(proc_safari.returncode, 0, "symlink/.. into /Applications must be rejected")

        proc_sys = self._run_installer(
            "--validate-paths-only",
            extra_env={"MACOS_INSTALL_PATH": "/System/Applications/Mail.app"},
        )
        self.assertNotEqual(proc_sys.returncode, 0, "/System/Applications/Mail.app must be rejected")

        proc_nfd = self._run_installer(
            "--validate-paths-only",
            extra_env={
                "KOE_BUILD_APP": str(self.sandbox / "Caf\u00e9" / "Koe.app"),
                "MACOS_INSTALL_PATH": str(self.sandbox / "Cafe\u0301" / "Koe.app"),
            },
        )
        self.assertNotEqual(proc_nfd.returncode, 0, "NFC vs NFD normalization overlap must be rejected")

        caller_cwd = self.sandbox / "CallerWorkingDir"
        caller_cwd.mkdir(parents=True, exist_ok=True)
        real_app = self.sandbox / "CallerReal.app"
        real_app.mkdir(parents=True, exist_ok=True)
        (caller_cwd / "RelativeLink.app").symlink_to(real_app)
        proc_rel = self._run_installer(
            "--validate-paths-only",
            cwd=caller_cwd,
            extra_env={"MACOS_INSTALL_PATH": "RelativeLink.app"},
        )
        self.assertNotEqual(proc_rel.returncode, 0, "relative symlink from caller cwd must be rejected")

    def test_post_swap_failure_rolls_back_atomically_sweeps_orphan_stage_and_checks_lsregister(self) -> None:
        install_app = self.sandbox / "RollbackInstall" / "Koe.app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "obsolete.txt"
        obsolete.write_text("keep-existing-bundle\n", encoding="utf-8")
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)

        missing_lsreg = self._run_installer(
            "--skip-build",
            extra_env={
                "MACOS_INSTALL_PATH": str(install_app),
                "KOE_LSREGISTER": str(self.sandbox / "nonexistent-lsregister"),
            },
        )
        self.assertNotEqual(missing_lsreg.returncode, 0, "missing KOE_LSREGISTER must fail fast")
        self.assertTrue(obsolete.is_file())

        orphan_stage = install_app.parent / ".Koe.stage.CRASHED"
        orphan_app = orphan_stage / "Koe.app"
        orphan_app.mkdir(parents=True, exist_ok=True)

        proc = self._run_installer(
            "--skip-build",
            extra_env={
                "MACOS_INSTALL_PATH": str(install_app),
                "KOE_FAIL_AT_PATH": str(install_app / "Contents" / "MacOS" / "Koe"),
                "KOE_FAIL_ON_FLAG": "--verify-self",
            },
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(obsolete.is_file(), "post-swap failure must roll back previous bundle")
        self.assertEqual(obsolete.read_text(encoding="utf-8"), "keep-existing-bundle\n")
        leftover_stages = [
            p.name for p in install_app.parent.iterdir() if p.name.startswith(".Koe.stage.")
        ]
        self.assertEqual(leftover_stages, [])

        events = self._read_spy_events()
        self.assertIn(["lsregister", "-u", str(orphan_app)], events)
        fail_event = ["koe", str(install_app / "Contents" / "MacOS" / "Koe"), "--verify-self"]
        self.assertIn(fail_event, events)
        fail_idx = events.index(fail_event)
        self.assertIn(["lsregister", "-f", str(install_app)], events[fail_idx + 1 :])

    def test_live_process_inside_target_blocks_overwrite_across_metacharacters_and_case_folding(self) -> None:
        sleeper_src = self.sandbox / "sleeper.c"
        sleeper_src.write_text(
            '#include <unistd.h>\nint main(void) { write(1, "R", 1); pause(); return 0; }\n',
            encoding="utf-8",
        )
        install_dir = self.sandbox / "LiveInstall"
        install_app = install_dir / "Koe [Beta].app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "obsolete.txt"
        obsolete.write_text("live-bundle\n", encoding="utf-8")
        exe = install_app / "Contents" / "MacOS" / "Koe"
        subprocess.run(["cc", str(sleeper_src), "-o", str(exe)], check=True)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)

        live_proc = subprocess.Popen([str(exe)], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")

            proc = self._run_installer(
                "--skip-build",
                extra_env={"MACOS_INSTALL_PATH": str(install_app), "KOE_QUIT_WAIT_SECONDS": "0.2"},
            )
            self.assertNotEqual(proc.returncode, 0, "live process with regex metacharacters must block install")
            self.assertIn("Quit Koe before installing.", proc.stderr)
            self.assertTrue(obsolete.is_file())

            folded_path = self.sandbox / "liveinstall" / "koe [beta].app"
            if folded_path.exists() and folded_path.samefile(install_app):
                proc_folded = self._run_installer(
                    "--skip-build",
                    extra_env={"MACOS_INSTALL_PATH": str(folded_path), "KOE_QUIT_WAIT_SECONDS": "0.2"},
                )
                self.assertNotEqual(proc_folded.returncode, 0, "case-folded live bundle path must block install")
                self.assertIn("Quit Koe before installing.", proc_folded.stderr)
                self.assertTrue(obsolete.is_file())
                entries = [p.name for p in install_dir.iterdir()]
                self.assertIn("Koe [Beta].app", entries)
        finally:
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            live_proc.terminate()
            live_proc.wait()

    def _compile_waiter_binary(self, exe: Path, quit_flag_file: Path | None) -> None:
        src = self.sandbox / f"waiter_{exe.parent.parent.parent.name}.c"
        if quit_flag_file is None:
            code = '#include <unistd.h>\nint main(void) { write(1, "R", 1); pause(); return 0; }\n'
        else:
            code = (
                '#include <unistd.h>\n'
                f'int main(void) {{ write(1, "R", 1); while (access("{quit_flag_file}", F_OK) != 0) {{ usleep(20000); }} return 0; }}\n'
            )
        src.write_text(code, encoding="utf-8")
        subprocess.run(["cc", str(src), "-o", str(exe)], check=True)

    def _make_osascript_and_open_spies(self, quit_flag_file: Path | None) -> tuple[Path, Path]:
        osa = self.sandbox / "bin" / "osascript"
        flag_line = f'Path("{quit_flag_file}").write_text("quit\\n", encoding="utf-8")\n' if quit_flag_file else ""
        self._write_executable(
            osa,
            f"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["osascript", *sys.argv[1:]]) + "\\n")
{flag_line}""",
        )
        opener = self.sandbox / "bin" / "open"
        self._write_executable(
            opener,
            """#!/usr/bin/env python3
import json, os, sys
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["open", *sys.argv[1:]]) + "\\n")
""",
        )
        return osa, opener

    def test_idle_running_app_quits_via_appleevent_and_relaunches_target(self) -> None:
        install_app = self.sandbox / "IdleInstall" / "Koe.app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "obsolete.txt"
        obsolete.write_text("stale\n", encoding="utf-8")
        quit_flag = self.sandbox / "idle-quit.flag"
        self._compile_waiter_binary(install_app / "Contents" / "MacOS" / "Koe", quit_flag)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)
        osa, opener = self._make_osascript_and_open_spies(quit_flag)

        live_proc = subprocess.Popen([str(install_app / "Contents" / "MacOS" / "Koe")], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")
            proc = self._run_installer(
                "--skip-build",
                extra_env={
                    "MACOS_INSTALL_PATH": str(install_app),
                    "KOE_OSASCRIPT_BIN": str(osa),
                    "KOE_OPEN_BIN": str(opener),
                    "KOE_QUIT_WAIT_SECONDS": "3",
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertFalse(obsolete.exists())
            events = self._read_spy_events()
            osa_events = [e for e in events if e[0] == "osascript"]
            self.assertEqual(len(osa_events), 1, f"expected single AppleEvent quit request: {events}")
            self.assertTrue(any("quit" in arg for arg in osa_events[0]))
            self.assertEqual(osa_events[0][-1], str(install_app))
            self.assertIn(["koe", str(install_app / "Contents" / "MacOS" / "Koe"), "--verify-self"], events)
            self.assertIn(["koe", str(install_app / "Contents" / "MacOS" / "Koe"), "--smoke-test"], events)
            self.assertIn(["open", "-n", str(install_app)], events)
        finally:
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            if live_proc.poll() is None:
                live_proc.terminate()
            live_proc.wait()

    def test_recording_active_defers_quit_and_aborts_without_force_kill(self) -> None:
        install_app = self.sandbox / "RecordingInstall" / "Koe.app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "keep.txt"
        obsolete.write_text("recording-in-progress\n", encoding="utf-8")
        self._compile_waiter_binary(install_app / "Contents" / "MacOS" / "Koe", None)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)
        osa, opener = self._make_osascript_and_open_spies(None)

        live_proc = subprocess.Popen([str(install_app / "Contents" / "MacOS" / "Koe")], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")
            proc = self._run_installer(
                "--skip-build",
                extra_env={
                    "MACOS_INSTALL_PATH": str(install_app),
                    "KOE_OSASCRIPT_BIN": str(osa),
                    "KOE_OPEN_BIN": str(opener),
                    "KOE_QUIT_WAIT_SECONDS": "0.2",
                },
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("Quit Koe before installing.", proc.stderr)
            self.assertIsNone(live_proc.poll(), "installer must never SIGTERM/SIGKILL a recording host")
            self.assertTrue(obsolete.is_file())
            events = self._read_spy_events()
            self.assertTrue(any(e[0] == "osascript" for e in events), events)
            self.assertFalse(any(e[0] == "open" for e in events), events)
        finally:
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            if live_proc.poll() is None:
                live_proc.terminate()
            live_proc.wait()

    def test_active_koe_socket_recording_aborts_without_sending_appleevent_quit(self) -> None:
        install_app = self.sandbox / "SocketBusyInstall" / "Koe.app"
        self._make_build_app(install_app)
        obsolete = install_app / "Contents" / "Resources" / "keep.txt"
        obsolete.write_text("active-socket-recording\n", encoding="utf-8")
        self._compile_waiter_binary(install_app / "Contents" / "MacOS" / "Koe", None)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)
        osa, opener = self._make_osascript_and_open_spies(None)

        sock_path = self.sandbox / "koe.sock"
        stop_srv = threading.Event()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(sock_path))
        srv.listen(4)
        srv.settimeout(0.1)

        def serve() -> None:
            while not stop_srv.is_set():
                try:
                    conn, _ = srv.accept()
                except TimeoutError:
                    continue
                with conn:
                    _ = conn.recv(4096)
                    conn.sendall(
                        json.dumps({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "activeCapture": {"recordId": "rec-live", "mode": "quick_note"},
                                "device": {"recording": True, "busy": True, "transferPhase": "streaming"},
                            },
                        }).encode("utf-8")
                        + b"\n"
                    )

        t = threading.Thread(target=serve, daemon=True)
        t.start()
        live_proc = subprocess.Popen([str(install_app / "Contents" / "MacOS" / "Koe")], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")
            proc = self._run_installer(
                "--skip-build",
                extra_env={
                    "MACOS_INSTALL_PATH": str(install_app),
                    "KOE_BRIDGE_SOCKET": str(sock_path),
                    "KOE_OSASCRIPT_BIN": str(osa),
                    "KOE_OPEN_BIN": str(opener),
                },
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("Quit Koe before installing.", proc.stderr)
            self.assertIsNone(live_proc.poll())
            self.assertTrue(obsolete.is_file())
            events = self._read_spy_events()
            self.assertFalse(any(e[0] == "osascript" for e in events), f"must not send quit when koe.sock is active: {events}")
            self.assertFalse(any(e[0] == "open" for e in events), events)
        finally:
            stop_srv.set()
            t.join(timeout=1)
            srv.close()
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            if live_proc.poll() is None:
                live_proc.terminate()
            live_proc.wait()

    def test_dry_run_verifies_staged_bundle_without_overwriting_target(self) -> None:
        install_app = self.sandbox / "DryRunInstall" / "Koe.app"
        self._make_build_app(install_app)
        sentinel = install_app / "Contents" / "Resources" / "existing.txt"
        sentinel.write_text("do-not-overwrite\n", encoding="utf-8")
        self._compile_waiter_binary(install_app / "Contents" / "MacOS" / "Koe", None)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)
        osa, opener = self._make_osascript_and_open_spies(None)

        live_proc = subprocess.Popen([str(install_app / "Contents" / "MacOS" / "Koe")], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")
            proc = self._run_installer(
                "--skip-build",
                "--dry-run",
                extra_env={
                    "MACOS_INSTALL_PATH": str(install_app),
                    "KOE_OSASCRIPT_BIN": str(osa),
                    "KOE_OPEN_BIN": str(opener),
                    "KOE_QUIT_WAIT_SECONDS": "3",
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIsNone(live_proc.poll(), "--dry-run must never quit a running host")
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "do-not-overwrite\n")
            events = self._read_spy_events()
            self.assertFalse(any(e[0] == "osascript" for e in events), events)
            koe_calls = [e for e in events if e[0] == "koe"]
            self.assertEqual(len(koe_calls), 2, f"expected staged verify-self and smoke-test only: {koe_calls}")
            self.assertNotIn(str(install_app), koe_calls[0][1])
            self.assertFalse(any(e[0] == "open" for e in events), events)
        finally:
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            if live_proc.poll() is None:
                live_proc.terminate()
            live_proc.wait()

    def test_static_host_api_link_guard_rejects_dylib_and_accepts_static_macho(self) -> None:
        lib_dir = self.sandbox / "host-lib"
        lib_dir.mkdir(parents=True, exist_ok=True)
        lib_src = lib_dir / "host_api.c"
        lib_src.write_text("int koe_host_api_version(void) { return 2; }\n", encoding="utf-8")
        main_src = lib_dir / "main.c"
        main_src.write_text(
            "#include <string.h>\n"
            "int koe_host_api_version(void);\n"
            "int main(int argc, char **argv) {\n"
            '  if (koe_host_api_version() != 2) return 3;\n'
            '  if (argc >= 2 && (strcmp(argv[1], "--verify-self") == 0 || strcmp(argv[1], "--smoke-test") == 0)) return 0;\n'
            "  return 2;\n"
            "}\n",
            encoding="utf-8",
        )

        dylib_path = lib_dir / "libkoe_host_api.dylib"
        subprocess.run(
            ["cc", "-dynamiclib", "-install_name", str(dylib_path), str(lib_src), "-o", str(dylib_path)],
            check=True,
        )
        obj_path = lib_dir / "host_api.o"
        static_path = lib_dir / "libkoe_host_api.a"
        subprocess.run(["cc", "-c", str(lib_src), "-o", str(obj_path)], check=True)
        subprocess.run(["ar", "rcs", str(static_path), str(obj_path)], check=True)

        dyn_build_app = self._make_build_app(self.sandbox / "DynBuild" / "Koe.app")
        dyn_exe = dyn_build_app / "Contents" / "MacOS" / "Koe"
        subprocess.run(
            ["cc", str(main_src), f"-L{lib_dir}", "-lkoe_host_api", "-o", str(dyn_exe)],
            check=True,
        )
        otool_dyn = subprocess.check_output(["otool", "-L", str(dyn_exe)], text=True)
        self.assertIn("libkoe_host_api.dylib", otool_dyn)

        dyn_install = self.sandbox / "DynInstall" / "Koe.app"
        proc_dyn = self._run_installer(
            "--skip-build",
            extra_env={"KOE_BUILD_APP": str(dyn_build_app), "MACOS_INSTALL_PATH": str(dyn_install)},
        )
        self.assertNotEqual(proc_dyn.returncode, 0, "dynamically linked libkoe_host_api.dylib must be rejected")
        self.assertIn("libkoe_host_api", proc_dyn.stderr)
        self.assertFalse(dyn_install.exists())

        repo_target_dir = self.repo / "target" / "release"
        repo_target_dir.mkdir(parents=True, exist_ok=True)
        repo_dylib = repo_target_dir / "libkoe_other.dylib"
        subprocess.run(
            ["cc", "-dynamiclib", "-install_name", str(repo_dylib), str(lib_src), "-o", str(repo_dylib)],
            check=True,
        )
        target_build_app = self._make_build_app(self.sandbox / "TargetDylibBuild" / "Koe.app")
        target_exe = target_build_app / "Contents" / "MacOS" / "Koe"
        subprocess.run(
            ["cc", str(main_src), f"-L{repo_target_dir}", "-lkoe_other", "-o", str(target_exe)],
            check=True,
        )
        target_install = self.sandbox / "TargetDylibInstall" / "Koe.app"
        proc_target = self._run_installer(
            "--skip-build",
            extra_env={"KOE_BUILD_APP": str(target_build_app), "MACOS_INSTALL_PATH": str(target_install)},
        )
        self.assertNotEqual(proc_target.returncode, 0, "dylib referencing repo target/ must be rejected")
        self.assertIn("target/release/libkoe_other.dylib", proc_target.stderr)
        self.assertFalse(target_install.exists())

        static_build_app = self._make_build_app(self.sandbox / "StaticBuild" / "Koe.app")
        static_exe = static_build_app / "Contents" / "MacOS" / "Koe"
        subprocess.run(["cc", str(main_src), str(static_path), "-o", str(static_exe)], check=True)
        otool_static = subprocess.check_output(["otool", "-L", str(static_exe)], text=True)
        self.assertNotIn("libkoe_host_api", otool_static)

        static_install = self.sandbox / "StaticInstall" / "Koe.app"
        proc_static = self._run_installer(
            "--skip-build",
            extra_env={"KOE_BUILD_APP": str(static_build_app), "MACOS_INSTALL_PATH": str(static_install)},
        )
        self.assertEqual(proc_static.returncode, 0, proc_static.stderr)
        self.assertTrue(static_install.is_dir())

    def test_apple_swiftpm_manifests_link_static_host_api_archive(self) -> None:
        expected_debug = str(REPO_ROOT / "target" / "debug" / "libkoe_host_api.a")
        expected_release = str(REPO_ROOT / "target" / "release" / "libkoe_host_api.a")
        packages = (
            (REPO_ROOT / "platforms" / "macos", ("Koe", "KoeMacHostTests")),
            (REPO_ROOT / "platforms" / "apple-shared", ("KoeAppleCoreTests", "KoeMacUITests")),
        )
        for pkg_dir, target_names in packages:
            manifest = json.loads(
                subprocess.check_output(
                    ["swift", "package", "--package-path", str(pkg_dir), "dump-package"],
                    text=True,
                )
            )
            targets_by_name = {target["name"]: target for target in manifest["targets"]}
            for target_name in target_names:
                with self.subTest(package=pkg_dir.name, target=target_name):
                    settings = targets_by_name[target_name]["settings"]
                    linked_libs = [
                        entry["kind"]["linkedLibrary"]["_0"]
                        for entry in settings
                        if entry.get("tool") == "linker" and "linkedLibrary" in entry.get("kind", {})
                    ]
                    self.assertNotIn(
                        "koe_host_api",
                        linked_libs,
                        f"{pkg_dir.name}/{target_name} must not use linkedLibrary(koe_host_api) while cdylib is enabled",
                    )
                    unsafe_by_config: dict[str | None, list[str]] = {}
                    for entry in settings:
                        if entry.get("tool") != "linker":
                            continue
                        flags = entry.get("kind", {}).get("unsafeFlags", {}).get("_0")
                        if not flags:
                            continue
                        config = (entry.get("condition") or {}).get("config")
                        unsafe_by_config.setdefault(config, []).extend(flags)
                    self.assertIn(expected_debug, unsafe_by_config.get("debug", []))
                    self.assertIn(expected_release, unsafe_by_config.get("release", []))
                    for flags in unsafe_by_config.values():
                        for flag in flags:
                            self.assertFalse(
                                flag.startswith("-L") and "/target/" in flag,
                                f"{pkg_dir.name}/{target_name} must not add -L search path into cargo target/: {flag}",
                            )

    def _run_installer_with_mock_status(
        self,
        raw_reply: bytes,
        sock_path: Path,
        *,
        extra_env: dict[str, str] | None = None,
        clear_bridge_env: bool = False,
    ) -> tuple[subprocess.CompletedProcess[str], Path, list[list[object]]]:
        case_dir = self.sandbox / f"Status-{abs(hash(sock_path)) % 100000}"
        install_app = case_dir / "Koe.app"
        self._make_build_app(install_app)
        quit_flag = case_dir / "quit.flag"
        self._compile_waiter_binary(install_app / "Contents" / "MacOS" / "Koe", quit_flag)
        subprocess.run(["codesign", "--force", "--sign", "-", str(install_app)], check=True)
        osa, opener = self._make_osascript_and_open_spies(quit_flag)
        sock_path.parent.mkdir(parents=True, exist_ok=True)
        stop_srv = threading.Event()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(sock_path))
        srv.listen(4)
        srv.settimeout(0.1)

        def serve() -> None:
            while not stop_srv.is_set():
                try:
                    conn, _ = srv.accept()
                except TimeoutError:
                    continue
                with conn:
                    _ = conn.recv(4096)
                    if raw_reply:
                        conn.sendall(raw_reply)

        t = threading.Thread(target=serve, daemon=True)
        t.start()
        live_proc = subprocess.Popen([str(install_app / "Contents" / "MacOS" / "Koe")], stdout=subprocess.PIPE)
        try:
            assert live_proc.stdout is not None
            self.assertEqual(live_proc.stdout.read(1), b"R")
            env = {
                "MACOS_INSTALL_PATH": str(install_app),
                "KOE_OSASCRIPT_BIN": str(osa),
                "KOE_OPEN_BIN": str(opener),
            }
            if extra_env:
                env.update(extra_env)
            before = len(self._read_spy_events()) if self.spy_log.is_file() else 0
            root = self.repo
            child_env = dict(
                os.environ,
                KOE_BUILD_APP=str(self.build_app),
                KOE_SIGN_SCRIPT=str(self.sign_script),
                KOE_LSREGISTER=str(self.lsregister_spy),
                KOE_CLEANUP_SETTLE_SECONDS="0",
                KOE_SPY_LOG=str(self.spy_log),
            )
            child_env.update(env)
            if clear_bridge_env:
                child_env.pop("KOE_BRIDGE_SOCKET", None)
            proc = subprocess.run(
                [str(root / "scripts" / "install-macos.sh"), "--skip-build"],
                cwd=root,
                env=child_env,
                capture_output=True,
                text=True,
                check=False,
            )
            return proc, install_app, self._read_spy_events()[before:]
        finally:
            stop_srv.set()
            t.join(timeout=1)
            srv.close()
            if live_proc.stdout is not None:
                live_proc.stdout.close()
            if live_proc.poll() is None:
                live_proc.terminate()
            live_proc.wait()

    def test_live_bridge_socket_handles_large_payloads_fails_closed_and_protects_dji_import(self) -> None:
        large_idle = json.dumps({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "activeCapture": None,
                "device": {"recording": False, "busy": False, "transferPhase": "idle"},
                "microphone": {"phase": "idle"},
                "dji": {"volumes": [{"volumeId": "v1", "importing": False}]},
                "lifecycle": {"keepAwake": False, "quitPhase": "running"},
                "padding": "x" * (1400 * 1024),
            },
        }).encode("utf-8") + b"\n"
        large_sock = self.sandbox / "large.sock"
        proc_idle, _, events_idle = self._run_installer_with_mock_status(
            large_idle,
            large_sock,
            extra_env={"KOE_BRIDGE_SOCKET": str(large_sock)},
        )
        self.assertEqual(proc_idle.returncode, 0, proc_idle.stderr)
        self.assertTrue(any(e[0] == "osascript" for e in events_idle), events_idle)

        malformed_sock = self.sandbox / "bad.sock"
        proc_bad, _, events_bad = self._run_installer_with_mock_status(
            b"{not-valid-json\n",
            malformed_sock,
            extra_env={"KOE_BRIDGE_SOCKET": str(malformed_sock)},
        )
        self.assertNotEqual(proc_bad.returncode, 0)
        self.assertFalse(any(e[0] == "osascript" for e in events_bad), events_bad)

        empty_sock = self.sandbox / "empty.sock"
        proc_empty, _, events_empty = self._run_installer_with_mock_status(
            b"",
            empty_sock,
            extra_env={"KOE_BRIDGE_SOCKET": str(empty_sock)},
        )
        self.assertNotEqual(proc_empty.returncode, 0)
        self.assertFalse(any(e[0] == "osascript" for e in events_empty), events_empty)

        fake_home = Path(tempfile.mkdtemp(prefix="khm-", dir="/tmp")).resolve()
        try:
            koe_dev_sock = fake_home / "Library" / "Containers" / "com.anker.ankerRecorder" / "Data" / ".koe" / "koe-dev.sock"
            dji_busy = json.dumps({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "activeCapture": None,
                    "device": {"recording": False, "busy": False, "transferPhase": "idle"},
                    "microphone": {"phase": "starting"},
                    "dji": {"volumes": [{"volumeId": "v1", "importing": True}]},
                    "lifecycle": {"keepAwake": True, "quitPhase": "running"},
                },
            }).encode("utf-8") + b"\n"
            self.assertLess(len(str(koe_dev_sock).encode("utf-8")), 103)
            proc_dji, _, events_dji = self._run_installer_with_mock_status(
                dji_busy,
                koe_dev_sock,
                extra_env={"HOME": str(fake_home)},
                clear_bridge_env=True,
            )
            self.assertNotEqual(proc_dji.returncode, 0)
            self.assertFalse(any(e[0] == "osascript" for e in events_dji), events_dji)
        finally:
            shutil.rmtree(fake_home, ignore_errors=True)

    def _compile_tiny_cli_binary(self, output_path: Path) -> None:
        src = self.sandbox / "tiny_cli.c"
        src.write_text('int main(void) { return 0; }\n', encoding="utf-8")
        subprocess.run(["cc", str(src), "-o", str(output_path)], check=True)

    def test_sign_macos_signs_nested_koe_cli_inside_out_before_bundle(self) -> None:
        app = self._make_build_app(self.sandbox / "SignOrder" / "Koe.app")
        self._compile_tiny_cli_binary(app / "Contents" / "MacOS" / "koe-cli")
        fw_dir = app / "Contents" / "Frameworks"
        fw_dir.mkdir(parents=True, exist_ok=True)
        (fw_dir / "libhelper.dylib").write_bytes(b"stub-dylib")
        entitlements = self.sandbox / "Release.entitlements"
        entitlements.write_text(
            '<?xml version="1.0" encoding="UTF-8"?>\n'
            '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
            '<plist version="1.0"><dict/></plist>\n',
            encoding="utf-8",
        )
        codesign_log = self.sandbox / "codesign-spy.jsonl"
        spy_bin = self.sandbox / "sign-spy-bin"
        self._write_executable(
            spy_bin / "codesign",
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['KOE_CODESIGN_LOG'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if '-dvvv' in sys.argv:\n"
            "    print('CDHash=deadbeef')\n"
            "elif '-dr' in sys.argv:\n"
            "    print('designated => identifier \"com.anker.ankerRecorder\"')\n",
        )
        env = dict(
            os.environ,
            PATH=f"{spy_bin}:{os.environ.get('PATH', '')}",
            KOE_CODESIGN_LOG=str(codesign_log),
            MACOS_SIGN_ENTITLEMENTS=str(entitlements),
        )
        proc = subprocess.run(
            [
                str(REPO_ROOT / "scripts" / "sign-macos.sh"),
                "--identity",
                "Developer ID Application: Test (LQAVR62TK2)",
                str(app),
            ],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        calls = [json.loads(line) for line in codesign_log.read_text(encoding="utf-8").splitlines()]
        sign_calls = [c for c in calls if "--force" in c]
        signed_targets = [c[-1] for c in sign_calls]
        self.assertEqual(
            signed_targets,
            [
                str(app / "Contents" / "Frameworks" / "libhelper.dylib"),
                str(app / "Contents" / "MacOS" / "koe-cli"),
                str(app),
            ],
            calls,
        )
        self.assertNotIn("--entitlements", sign_calls[1])
        self.assertIn("--entitlements", sign_calls[2])
        self.assertTrue(
            any("--verify" in c and "--deep" in c and "--strict" in c for c in calls),
            calls,
        )

    def test_bundled_koe_cli_symlink_creation_update_guards_and_dry_run(self) -> None:
        cli_build_app = self._make_build_app(self.sandbox / "CliBuild" / "Koe.app")
        self._compile_tiny_cli_binary(cli_build_app / "Contents" / "MacOS" / "koe-cli")

        dry_target = self.sandbox / "DryCliInstall" / "Koe.app"
        dry_link = self.sandbox / "dry-bin" / "koe"
        proc_dry = self._run_installer(
            "--skip-build",
            "--dry-run",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(dry_target),
                "KOE_CLI_LINK_PATH": str(dry_link),
            },
        )
        self.assertEqual(proc_dry.returncode, 0, proc_dry.stderr)
        self.assertFalse(os.path.lexists(dry_link), "--dry-run must never touch KOE_CLI_LINK_PATH")

        install_target = self.sandbox / "CliInstall" / "Koe.app"
        cli_link = self.sandbox / "local-bin" / "koe"
        proc_create = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(install_target),
                "KOE_CLI_LINK_PATH": str(cli_link),
            },
        )
        self.assertEqual(proc_create.returncode, 0, proc_create.stderr)
        expected_cli = install_target / "Contents" / "MacOS" / "koe-cli"
        self.assertTrue(expected_cli.is_file())
        self.assertTrue(cli_link.is_symlink())
        self.assertEqual(os.readlink(cli_link), str(expected_cli))

        cli_link.unlink()
        cli_link.symlink_to("/nonexistent/stale-koe-cli")
        proc_update = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(install_target),
                "KOE_CLI_LINK_PATH": str(cli_link),
            },
        )
        self.assertEqual(proc_update.returncode, 0, proc_update.stderr)
        self.assertEqual(os.readlink(cli_link), str(expected_cli))

        proc_dry_keep = self._run_installer(
            "--skip-build",
            "--dry-run",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(self.sandbox / "OtherTarget" / "Koe.app"),
                "KOE_CLI_LINK_PATH": str(cli_link),
            },
        )
        self.assertEqual(proc_dry_keep.returncode, 0, proc_dry_keep.stderr)
        self.assertEqual(os.readlink(cli_link), str(expected_cli))

        regular_collision = self.sandbox / "collision-bin" / "koe"
        regular_collision.parent.mkdir(parents=True, exist_ok=True)
        regular_collision.write_text("user-owned-binary\n", encoding="utf-8")
        proc_collision = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(self.sandbox / "CollisionInstall" / "Koe.app"),
                "KOE_CLI_LINK_PATH": str(regular_collision),
            },
        )
        self.assertNotEqual(proc_collision.returncode, 0)
        self.assertIn("non-symlink", proc_collision.stderr)
        self.assertFalse(regular_collision.is_symlink())
        self.assertEqual(regular_collision.read_text(encoding="utf-8"), "user-owned-binary\n")

        real_parent = self.sandbox / "real-parent"
        real_parent.mkdir(parents=True, exist_ok=True)
        sym_parent = self.sandbox / "sym-parent"
        sym_parent.symlink_to(real_parent)
        proc_sym_parent = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(self.sandbox / "SymParentInstall" / "Koe.app"),
                "KOE_CLI_LINK_PATH": str(sym_parent / "koe"),
            },
        )
        self.assertNotEqual(proc_sym_parent.returncode, 0)
        self.assertIn("symlinked parent", proc_sym_parent.stderr)
        self.assertFalse(os.path.lexists(real_parent / "koe"))

        fake_home = self.sandbox / "FakeHome"
        fake_home.mkdir(parents=True, exist_ok=True)
        home_apps_target = fake_home / "Applications" / "Koe.app"
        proc_home_default = self._run_installer(
            "--skip-build",
            extra_env={
                "HOME": str(fake_home),
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(home_apps_target),
            },
        )
        self.assertEqual(proc_home_default.returncode, 0, proc_home_default.stderr)
        default_link = fake_home / ".local" / "bin" / "koe"
        self.assertTrue(default_link.is_symlink())
        self.assertEqual(
            os.readlink(default_link),
            str(home_apps_target / "Contents" / "MacOS" / "koe-cli"),
        )

    def test_cli_link_collision_preserves_previous_bundle_and_canonical_home_tmp_links(self) -> None:
        cli_build_app = self._make_build_app(self.sandbox / "RollbackCliBuild" / "Koe.app")
        self._compile_tiny_cli_binary(cli_build_app / "Contents" / "MacOS" / "koe-cli")
        (cli_build_app / "Contents" / "Resources" / "v2_marker.txt").write_text("v2\n", encoding="utf-8")

        existing_target = self.sandbox / "ExistingRollback" / "Koe.app"
        self._make_build_app(existing_target)
        v1_marker = existing_target / "Contents" / "Resources" / "v1_marker.txt"
        v1_marker.write_text("v1-preserved\n", encoding="utf-8")

        regular_collision = self.sandbox / "existing-collision-bin" / "koe"
        regular_collision.parent.mkdir(parents=True, exist_ok=True)
        regular_collision.write_text("keep-regular-file\n", encoding="utf-8")

        proc_collision = self._run_installer(
            "--skip-build",
            extra_env={
                "KOE_BUILD_APP": str(cli_build_app),
                "MACOS_INSTALL_PATH": str(existing_target),
                "KOE_CLI_LINK_PATH": str(regular_collision),
            },
        )
        self.assertNotEqual(proc_collision.returncode, 0)
        self.assertIn("non-symlink", proc_collision.stderr)
        self.assertTrue(v1_marker.is_file(), "previous bundle must be preserved on CLI symlink collision")
        self.assertEqual(v1_marker.read_text(encoding="utf-8"), "v1-preserved\n")
        self.assertFalse((existing_target / "Contents" / "Resources" / "v2_marker.txt").exists())
        self.assertEqual(regular_collision.read_text(encoding="utf-8"), "keep-regular-file\n")

        tmp_home = Path(tempfile.mkdtemp(prefix="koe-home-", dir="/tmp"))
        try:
            unnormalized_home = f"/tmp/{tmp_home.name}"
            home_target = Path(unnormalized_home) / "Applications" / "Koe.app"
            proc_tmp_home = self._run_installer(
                "--skip-build",
                extra_env={
                    "HOME": unnormalized_home,
                    "KOE_BUILD_APP": str(cli_build_app),
                    "MACOS_INSTALL_PATH": str(home_target),
                },
            )
            self.assertEqual(proc_tmp_home.returncode, 0, proc_tmp_home.stderr)
            expected_link = tmp_home.resolve() / ".local" / "bin" / "koe"
            self.assertTrue(expected_link.is_symlink(), "HOME=/tmp/... must still auto-link ~/.local/bin/koe")
            self.assertEqual(
                os.readlink(expected_link),
                str(tmp_home.resolve() / "Applications" / "Koe.app" / "Contents" / "MacOS" / "koe-cli"),
            )
        finally:
            shutil.rmtree(tmp_home, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
