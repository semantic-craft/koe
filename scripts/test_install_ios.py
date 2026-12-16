#!/usr/bin/env python3
"""Behavioral regression tests for iOS device install and TestFlight release scripts."""
from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile

REPO_ROOT = Path(__file__).resolve().parent.parent
IOS_DELIVERY_PATH = REPO_ROOT / "scripts" / "lib" / "ios_delivery.py"
INSTALL_IOS_SCRIPT = REPO_ROOT / "scripts" / "install-ios.sh"
RELEASE_IOS_SCRIPT = REPO_ROOT / "scripts" / "release-ios-testflight.sh"

_SPEC = importlib.util.spec_from_file_location("ios_delivery", IOS_DELIVERY_PATH)
assert _SPEC is not None and _SPEC.loader is not None
ios_delivery = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = ios_delivery
_SPEC.loader.exec_module(ios_delivery)

CACHE_ROOT = Path(
    subprocess.check_output(["/usr/bin/getconf", "DARWIN_USER_CACHE_DIR"], text=True).strip()
).resolve()

SECRET_ISSUER_ID = "57246542-96fe-1a63-e053-0824d011072a"
SECRET_KEY_ID = "AB12CD34EF"
SECRET_PEM = (
    "-----BEGIN PRIVATE KEY-----\n"
    "MIGTAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBHkwdwIBAQQgTestFakePrivateKeyMaterial0001\n"
    "-----END PRIVATE KEY-----\n"
)
SECRET_KEY_B64 = base64.b64encode(SECRET_PEM.encode("utf-8")).decode("ascii")
SECRET_CANARIES = (
    SECRET_ISSUER_ID,
    SECRET_KEY_ID,
    SECRET_KEY_B64,
    "TestFakePrivateKeyMaterial0001",
    "BEGIN PRIVATE KEY",
)

MACHO_ARM64_MAGIC = b"\xcf\xfa\xed\xfe\x00\x00\x00\x00FAKE_MACHO_ARM64"

STUB_BUILD_NATIVE = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["build-native.sh", *sys.argv[1:]]) + "\n")
if os.environ.get("KOE_TEST_FAIL_RUST") == "1":
    sys.stderr.write("simulated build-native failure\n")
    raise SystemExit(1)
"""

STUB_XCODEGEN = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["xcodegen", *args]) + "\n")

proj_dir = Path.cwd()
for idx, arg in enumerate(args):
    if arg == "--project" and idx + 1 < len(args):
        proj_dir = Path(args[idx + 1])
        break
proj = proj_dir / "KoeiOS.xcodeproj"
proj.mkdir(parents=True, exist_ok=True)
(proj / "project.pbxproj").write_text("// fake pbxproj\n", encoding="utf-8")
"""

STUB_XCODEBUILD = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import plistlib
import sys
import zipfile

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["xcodebuild", *args]) + "\n")

def opt(flag):
    for idx, arg in enumerate(args):
        if arg == flag and idx + 1 < len(args):
            return args[idx + 1]
    return None

def write_bundle(app_dir: Path, include_profile: bool):
    app_dir.mkdir(parents=True, exist_ok=True)
    plist_data = {
        "CFBundleIdentifier": os.environ.get("KOE_TEST_BUNDLE_ID", "com.semanticcraft.koe.ios"),
        "CFBundleExecutable": "Koe",
        "CFBundleShortVersionString": os.environ.get("KOE_TEST_SHORT_VERSION", "2.8.3"),
        "CFBundleVersion": os.environ.get("KOE_TEST_BUILD_NUMBER", "21"),
    }
    if os.environ.get("KOE_TEST_OMIT_NON_EXEMPT") != "1":
        plist_data["ITSAppUsesNonExemptEncryption"] = (
            os.environ.get("KOE_TEST_NON_EXEMPT_TRUE") == "1"
        )
    with open(app_dir / "Info.plist", "wb") as fh:
        plistlib.dump(plist_data, fh)
    exe = app_dir / "Koe"
    if os.environ.get("KOE_TEST_NOT_MACHO") == "1":
        exe.write_bytes(b"#!/bin/sh\necho not macho\n")
    else:
        exe.write_bytes(b"\xcf\xfa\xed\xfe\x00\x00\x00\x00FAKE_MACHO_ARM64")
    exe.chmod(0o755)
    if include_profile and os.environ.get("KOE_TEST_OMIT_PROFILE") != "1":
        (app_dir / "embedded.mobileprovision").write_bytes(b"stub-mobileprovision")

if os.environ.get("KOE_TEST_FAIL_XCODEBUILD") == "1":
    sys.stderr.write("simulated xcodebuild failure\n")
    raise SystemExit(1)

if "-exportArchive" in args:
    resolved_rsync = ""
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        cand = Path(entry) / "rsync"
        if cand.exists():
            resolved_rsync = str(cand.resolve())
            break
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(["export-rsync", resolved_rsync]) + "\n")
    export_opts = opt("-exportOptionsPlist")
    copy_dir = os.environ.get("KOE_TEST_COPY_EXPORT_OPTIONS")
    if export_opts and copy_dir:
        Path(copy_dir).mkdir(parents=True, exist_ok=True)
        Path(copy_dir, "exportOptions.plist").write_bytes(Path(export_opts).read_bytes())
    export_path = Path(opt("-exportPath"))
    export_path.mkdir(parents=True, exist_ok=True)
    stage_app = export_path / "_stage_payload" / "Payload" / "Koe.app"
    write_bundle(stage_app, include_profile=True)
    ipa_path = export_path / "Koe.ipa"
    with zipfile.ZipFile(ipa_path, "w") as zf:
        for item in sorted(stage_app.rglob("*")):
            if item.is_file():
                rel = item.relative_to(export_path / "_stage_payload")
                zf.write(item, rel.as_posix())
    raise SystemExit(0)

if "archive" in args:
    archive_path = Path(opt("-archivePath"))
    app_dir = archive_path / "Products" / "Applications" / "Koe.app"
    write_bundle(app_dir, include_profile=False)
    raise SystemExit(0)

if "build" in args:
    derived_data = Path(opt("-derivedDataPath"))
    cfg = opt("-configuration") or "Release"
    app_dir = derived_data / "Build" / "Products" / f"{cfg}-iphoneos" / "Koe.app"
    write_bundle(app_dir, include_profile=True)
    raise SystemExit(0)

sys.stderr.write(f"unexpected xcodebuild args: {args}\n")
raise SystemExit(2)
"""

STUB_XCRUN = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["xcrun", *args]) + "\n")

def opt(flag):
    for idx, arg in enumerate(args):
        if arg == flag and idx + 1 < len(args):
            return args[idx + 1]
    return None

if args and args[0] == "devicectl":
    sub = args[1:]
    if sub[:2] == ["list", "devices"]:
        out = opt("--json-output")
        fixture = os.environ["KOE_TEST_DEVICES_JSON"]
        data = Path(fixture).read_text(encoding="utf-8")
        if out and out != "-":
            Path(out).write_text(data, encoding="utf-8")
        else:
            sys.stdout.write(data)
        raise SystemExit(0)

    if sub[:3] == ["device", "install", "app"]:
        if os.environ.get("KOE_TEST_INSTALL_FAIL_MSG"):
            sys.stderr.write(os.environ["KOE_TEST_INSTALL_FAIL_MSG"] + "\n")
            raise SystemExit(1)
        sys.stdout.write("App installed\n")
        raise SystemExit(0)

    if sub[:3] == ["device", "info", "apps"]:
        out = opt("--json-output")
        fixture = os.environ["KOE_TEST_APPS_JSON"]
        data = Path(fixture).read_text(encoding="utf-8")
        if out and out != "-":
            Path(out).write_text(data, encoding="utf-8")
        else:
            sys.stdout.write(data)
        raise SystemExit(0)

    if sub[:3] == ["device", "process", "launch"]:
        if os.environ.get("KOE_TEST_LAUNCH_FAIL_MSG"):
            sys.stderr.write(os.environ["KOE_TEST_LAUNCH_FAIL_MSG"] + "\n")
            raise SystemExit(1)
        sys.stdout.write("Launched process pid=4242\n")
        raise SystemExit(0)

if args and args[0] == "altool":
    p8_arg = opt("--p8-file-path")
    if not p8_arg or not Path(p8_arg).is_file():
        sys.stderr.write("missing .p8 file\n")
        raise SystemExit(1)
    mode = os.stat(p8_arg).st_mode & 0o777
    if mode != 0o600:
        sys.stderr.write(f"expected .p8 mode 0600, got {oct(mode)}\n")
        raise SystemExit(1)
    if os.environ.get("KOE_TEST_FAIL_ALTOOL") == "1":
        sys.stderr.write("simulated altool error\n")
        raise SystemExit(1)
    sys.stdout.write(json.dumps({"delivery-uuid": "stub-delivery-123"}) + "\n")
    raise SystemExit(0)

sys.stderr.write(f"unexpected xcrun args: {args}\n")
raise SystemExit(2)
"""

STUB_CODESIGN = r"""#!/usr/bin/env python3
import json
import os
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["codesign", *args]) + "\n")

if "--verify" in args:
    if os.environ.get("KOE_TEST_FAIL_CODESIGN_VERIFY") == "1":
        sys.stderr.write("code object is not signed at all\n")
        raise SystemExit(1)
    raise SystemExit(0)

if "-dvvv" in args:
    if os.environ.get("KOE_TEST_ADHOC") == "1":
        sys.stderr.write("Signature=adhoc\nCodeDirectory v=20500 flags=0x0(none)\n")
        raise SystemExit(0)
    team = os.environ.get("KOE_TEST_TEAM_ID", "LQAVR62TK2")
    sys.stderr.write(
        "Identifier=com.semanticcraft.koe.ios\n"
        "Authority=Apple Development: Test User\n"
        f"TeamIdentifier={team}\n"
    )
    raise SystemExit(0)
"""

STUB_OTOOL = r"""#!/usr/bin/env python3
import os
import sys

libs = os.environ.get("KOE_TEST_OTOOL_LIBS", "/usr/lib/libc++.1.dylib\n/System/Library/Frameworks/UIKit.framework/UIKit")
sys.stdout.write(f"{sys.argv[-1]}:\n")
for lib in libs.splitlines():
    if lib.strip():
        sys.stdout.write(f"\t{lib.strip()} (compatibility version 1.0.0, current version 1.0.0)\n")
"""

STUB_LIPO = r"""#!/usr/bin/env python3
import os
import sys

arch = os.environ.get("KOE_TEST_LIPO_ARCH", "arm64")
sys.stdout.write(f"Non-fat file: {sys.argv[-1]} is architecture: {arch}\n")
"""

STUB_WITH_SECRETS = r"""#!/usr/bin/env python3
import json
import os
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["with-secrets", *args]) + "\n")

if "--" not in args:
    sys.stderr.write("missing -- separator\n")
    raise SystemExit(2)
cmd = args[args.index("--") + 1:]
env = dict(os.environ)
env["ASC_ISSUER_ID"] = os.environ["KOE_FAKE_ASC_ISSUER_ID"]
env["ASC_KEY_ID"] = os.environ["KOE_FAKE_ASC_KEY_ID"]
env["ASC_PRIVATE_KEY_B64"] = os.environ["KOE_FAKE_ASC_PRIVATE_KEY_B64"]
os.execvpe(cmd[0], cmd, env)
"""

TRAP_SECURITY = r"""#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["security", *sys.argv[1:]]) + "\n")
sys.stderr.write("security CLI must never be invoked by iOS delivery scripts\n")
raise SystemExit(99)
"""


def make_device_entry(
    *,
    identifier: str,
    udid: str,
    name: str,
    platform: str = "iOS",
    reality: str = "physical",
    pairing_state: str = "paired",
    tunnel_state: str = "disconnected",
    transport_type: str | None = "localNetwork",
    os_version: str = "27.3",
    marketing_name: str = "iPhone 18 Pro Max",
    developer_mode: str | None = "enabled",
) -> dict[str, object]:
    conn: dict[str, object] = {
        "pairingState": pairing_state,
        "tunnelState": tunnel_state,
    }
    if transport_type is not None:
        conn["transportType"] = transport_type
    dev: dict[str, object] = {
        "name": name,
        "osVersionNumber": os_version,
    }
    if developer_mode is not None:
        dev["developerModeStatus"] = developer_mode
    return {
        "identifier": identifier,
        "hardwareProperties": {
            "udid": udid,
            "platform": platform,
            "reality": reality,
            "marketingName": marketing_name,
        },
        "deviceProperties": dev,
        "connectionProperties": conn,
    }


def make_ipa_bytes(
    *,
    bundle_id: str = "com.semanticcraft.koe.ios",
    short_version: str = "2.8.3",
    build_number: str = "21",
    non_exempt: bool | None = False,
    include_profile: bool = True,
    macho: bool = True,
    extra_entries: list[tuple[str, bytes, int]] | None = None,
) -> bytes:
    buf_path = tempfile.NamedTemporaryFile(suffix=".ipa", delete=False)
    buf_path.close()
    tmp_ipa = Path(buf_path.name)
    try:
        plist_data: dict[str, object] = {
            "CFBundleIdentifier": bundle_id,
            "CFBundleExecutable": "Koe",
            "CFBundleShortVersionString": short_version,
            "CFBundleVersion": build_number,
        }
        if non_exempt is not None:
            plist_data["ITSAppUsesNonExemptEncryption"] = non_exempt
        plist_bytes = plistlib.dumps(plist_data)
        exe_bytes = MACHO_ARM64_MAGIC if macho else b"#!/bin/sh\necho plain\n"

        with zipfile.ZipFile(tmp_ipa, "w") as zf:
            zf.writestr("Payload/Koe.app/Info.plist", plist_bytes)
            exe_info = zipfile.ZipInfo("Payload/Koe.app/Koe")
            exe_info.external_attr = (stat.S_IFREG | 0o755) << 16
            zf.writestr(exe_info, exe_bytes)
            if include_profile:
                zf.writestr("Payload/Koe.app/embedded.mobileprovision", b"stub-profile")
            for name, content, mode in extra_entries or []:
                info = zipfile.ZipInfo(name)
                info.external_attr = mode << 16
                zf.writestr(info, content)
        return tmp_ipa.read_bytes()
    finally:
        tmp_ipa.unlink(missing_ok=True)


class IosDeliveryDomainTest(unittest.TestCase):
    def setUp(self) -> None:
        self.sandbox = Path(tempfile.mkdtemp(prefix="koe-ios-unit-", dir=CACHE_ROOT)).resolve()
        self.addCleanup(shutil.rmtree, self.sandbox, True)

    def _devices(self) -> list[ios_delivery.IosDevice]:
        payload = {
            "result": {
                "devices": [
                    make_device_entry(
                        identifier="UUID-HERMES-PRO",
                        udid="00008160-00045CAC3A90000A",
                        name="Hermes Pro",
                        transport_type="localNetwork",
                        tunnel_state="disconnected",
                    ),
                    make_device_entry(
                        identifier="UUID-IPAD",
                        udid="00008160-000925491A50000A",
                        name="Xianwei's iPad",
                        marketing_name="iPad mini (A20 Pro)",
                        transport_type="localNetwork",
                        tunnel_state="disconnected",
                    ),
                    make_device_entry(
                        identifier="UUID-SIM",
                        udid="SIM-UDID-1",
                        name="iPhone 17",
                        reality="simulated",
                        transport_type="sameMachine",
                    ),
                    make_device_entry(
                        identifier="UUID-MAC",
                        udid="MAC-UDID-1",
                        name="My Mac",
                        platform="macOS",
                    ),
                    make_device_entry(
                        identifier="UUID-OFFLINE",
                        udid="00008140-OFFLINE",
                        name="Offline iPhone ",
                        tunnel_state="unavailable",
                        transport_type=None,
                    ),
                    make_device_entry(
                        identifier="UUID-UNPAIRED",
                        udid="00008140-UNPAIRED",
                        name="Unpaired iPhone",
                        pairing_state="unpaired",
                        tunnel_state="connected",
                        transport_type="wired",
                    ),
                ]
            }
        }
        return ios_delivery.parse_devices_payload(payload)

    def test_explicit_device_selection_modes_and_failures(self) -> None:
        devices = self._devices()
        by_udid = ios_delivery.select_ios_device(devices, requested="00008160-00045cac3a90000a")
        self.assertEqual(by_udid.name, "Hermes Pro")

        by_uuid = ios_delivery.select_ios_device(devices, requested="uuid-ipad")
        self.assertEqual(by_uuid.name, "Xianwei's iPad")

        by_folded = ios_delivery.select_ios_device(devices, requested="  hermes pro ")
        self.assertEqual(by_folded.udid, "00008160-00045CAC3A90000A")

        with self.assertRaisesRegex(ios_delivery.DeliveryError, "not found"):
            ios_delivery.select_ios_device(devices, requested="iPhone 17")

        with self.assertRaisesRegex(ios_delivery.DeliveryError, "unavailable"):
            ios_delivery.select_ios_device(devices, requested="Offline iPhone")

        with self.assertRaisesRegex(ios_delivery.DeliveryError, "not paired"):
            ios_delivery.select_ios_device(devices, requested="Unpaired iPhone")

        ambiguous = [
            *devices,
            *ios_delivery.parse_devices_payload(
                {
                    "result": {
                        "devices": [
                            make_device_entry(
                                identifier="UUID-DUP",
                                udid="00008160-DUP",
                                name="Hermes Pro",
                                transport_type="wired",
                            )
                        ]
                    }
                }
            ),
        ]
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "ambiguous"):
            ios_delivery.select_ios_device(ambiguous, requested="Hermes Pro")

    def test_auto_device_selection_precedence_and_allow_missing(self) -> None:
        devices = self._devices()
        preferred = ios_delivery.select_ios_device(devices)
        self.assertEqual(preferred.name, "Hermes Pro")

        with_wired = ios_delivery.parse_devices_payload(
            {
                "result": {
                    "devices": [
                        make_device_entry(
                            identifier="UUID-HERMES-PRO",
                            udid="00008160-1",
                            name="Hermes Pro",
                            transport_type="localNetwork",
                        ),
                        make_device_entry(
                            identifier="UUID-IPAD",
                            udid="00008160-2",
                            name="Xianwei's iPad",
                            transport_type="wired",
                        ),
                    ]
                }
            }
        )
        self.assertEqual(ios_delivery.select_ios_device(with_wired).name, "Xianwei's iPad")

        no_pref_two_wifi = ios_delivery.parse_devices_payload(
            {
                "result": {
                    "devices": [
                        make_device_entry(identifier="U1", udid="UD1", name="Phone A", transport_type="localNetwork"),
                        make_device_entry(identifier="U2", udid="UD2", name="Phone B", transport_type="localNetwork"),
                    ]
                }
            }
        )
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "--device"):
            ios_delivery.select_ios_device(no_pref_two_wifi)

        none_reachable = ios_delivery.parse_devices_payload(
            {
                "result": {
                    "devices": [
                        make_device_entry(
                            identifier="U3",
                            udid="UD3",
                            name="Hermes Pro",
                            tunnel_state="unavailable",
                        )
                    ]
                }
            }
        )
        self.assertIsNone(ios_delivery.select_ios_device(none_reachable, allow_missing=True))
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "no paired, reachable"):
            ios_delivery.select_ios_device(none_reachable, allow_missing=False)

    def test_verify_app_rejects_symlinks_and_non_macho(self) -> None:
        real_plist = self.sandbox / "real-Info.plist"
        with open(real_plist, "wb") as fh:
            plistlib.dump(
                {
                    "CFBundleIdentifier": "com.semanticcraft.koe.ios",
                    "CFBundleExecutable": "Koe",
                    "CFBundleShortVersionString": "2.8.3",
                    "CFBundleVersion": "21",
                },
                fh,
            )
        real_bin = self.sandbox / "real-Koe"
        real_bin.write_bytes(b"#!/bin/sh\n")

        sym_plist_app = self.sandbox / "SymPlist.app"
        sym_plist_app.mkdir()
        (sym_plist_app / "Info.plist").symlink_to(real_plist)
        (sym_plist_app / "Koe").write_bytes(MACHO_ARM64_MAGIC)
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "Info.plist must not be a symlink"):
            ios_delivery.verify_ios_app_bundle(sym_plist_app, repo_root=REPO_ROOT)

        sym_exe_app = self.sandbox / "SymExe.app"
        sym_exe_app.mkdir()
        (sym_exe_app / "Info.plist").write_bytes(real_plist.read_bytes())
        (sym_exe_app / "Koe").symlink_to(real_bin)
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "main executable must not be a symlink"):
            ios_delivery.verify_ios_app_bundle(sym_exe_app, repo_root=REPO_ROOT)

        non_macho_app = self.sandbox / "NonMachO.app"
        non_macho_app.mkdir()
        (non_macho_app / "Info.plist").write_bytes(real_plist.read_bytes())
        (non_macho_app / "Koe").write_bytes(b"#!/bin/sh\n")
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "expected Mach-O"):
            ios_delivery.verify_ios_app_bundle(non_macho_app, repo_root=REPO_ROOT, require_macho=True)

    def test_verify_ipa_rejects_zip_slip_and_symlinks(self) -> None:
        cases = (
            ("../evil.txt", b"x", stat.S_IFREG | 0o644),
            ("/abs/evil.txt", b"x", stat.S_IFREG | 0o644),
            ("Payload\\evil.txt", b"x", stat.S_IFREG | 0o644),
            ("Payload/Koe.app/link", b"/etc/passwd", stat.S_IFLNK | 0o777),
        )
        for idx, entry in enumerate(cases):
            ipa = self.sandbox / f"bad-{idx}.ipa"
            ipa.write_bytes(make_ipa_bytes(extra_entries=[entry]))
            with self.assertRaises(ios_delivery.DeliveryError):
                ios_delivery.verify_ios_ipa(ipa, repo_root=REPO_ROOT)

        enc_ipa = self.sandbox / "encrypted.ipa"
        raw = bytearray(make_ipa_bytes())
        cd_idx = raw.rfind(b"PK\x01\x02")
        raw[6] |= 0x01
        raw[cd_idx + 8] |= 0x01
        enc_ipa.write_bytes(bytes(raw))
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "failed extracting|invalid .ipa"):
            ios_delivery.verify_ios_ipa(enc_ipa, repo_root=REPO_ROOT)

        bomb_ipa = self.sandbox / "bomb.ipa"
        bomb_ipa.write_bytes(make_ipa_bytes(extra_entries=[("Payload/Koe.app/big.bin", b"A" * 1024, stat.S_IFREG | 0o644)]))
        with zipfile.ZipFile(bomb_ipa, "r") as zf:
            with self.assertRaisesRegex(ios_delivery.DeliveryError, "maximum extracted size"):
                ios_delivery._extract_safe_ipa(zf, self.sandbox / "bomb_out", max_total_bytes=256)

    def test_verify_app_strict_otool_codesign_and_version_boundaries(self) -> None:
        spaced_repo = self.sandbox / "koe (copy)" / "repo"
        spaced_repo.mkdir(parents=True)
        app_dir = self.sandbox / "Strict.app"
        app_dir.mkdir()
        with open(app_dir / "Info.plist", "wb") as fh:
            plistlib.dump(
                {
                    "CFBundleIdentifier": "com.semanticcraft.koe.ios",
                    "CFBundleExecutable": "Koe",
                    "CFBundleShortVersionString": "2.8.3",
                    "CFBundleVersion": "21",
                },
                fh,
            )
        (app_dir / "Koe").write_bytes(MACHO_ARM64_MAGIC)
        bdir = self.sandbox / "strict-bin"
        bdir.mkdir()
        lipo = bdir / "lipo"
        lipo.write_text("#!/bin/sh\necho 'Non-fat file: Koe is architecture: arm64'\n", encoding="utf-8")
        lipo.chmod(0o755)
        otool = bdir / "otool"
        otool.write_text(
            f"#!/bin/sh\necho 'Koe:'\necho '\t{spaced_repo}/target/ios/device/libkoe_host_api.dylib (compatibility version 1.0.0)'\n",
            encoding="utf-8",
        )
        otool.chmod(0o755)
        cs_missing_team = bdir / "cs-missing-team"
        cs_missing_team.write_text(
            "#!/bin/sh\nif [ \"$1\" = '-dvvv' ]; then echo 'Identifier=com.semanticcraft.koe.ios' >&2; echo 'Authority=Self' >&2; fi\n",
            encoding="utf-8",
        )
        cs_missing_team.chmod(0o755)
        cs_wrong_id = bdir / "cs-wrong-id"
        cs_wrong_id.write_text(
            "#!/bin/sh\nif [ \"$1\" = '-dvvv' ]; then echo 'Identifier=com.wrong.id' >&2; echo 'Authority=Apple Development' >&2; echo 'TeamIdentifier=LQAVR62TK2' >&2; fi\n",
            encoding="utf-8",
        )
        cs_wrong_id.chmod(0o755)
        otool_ok = bdir / "otool-ok"
        otool_ok.write_text("#!/bin/sh\necho 'Koe:'\necho '\t/usr/lib/libc++.1.dylib (compatibility version 1.0.0)'\n", encoding="utf-8")
        otool_ok.chmod(0o755)

        with self.assertRaisesRegex(ios_delivery.DeliveryError, "forbidden dynamic dependencies"):
            ios_delivery.verify_ios_app_bundle(
                app_dir,
                repo_root=spaced_repo,
                team_id="LQAVR62TK2",
                require_macho=True,
                codesign_bin=str(cs_missing_team),
                otool_bin=str(otool),
                lipo_bin=str(lipo),
            )
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "missing TeamIdentifier"):
            ios_delivery.verify_ios_app_bundle(
                app_dir,
                repo_root=spaced_repo,
                team_id="LQAVR62TK2",
                require_macho=True,
                codesign_bin=str(cs_missing_team),
                otool_bin=str(otool_ok),
                lipo_bin=str(lipo),
            )
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "Identifier mismatch"):
            ios_delivery.verify_ios_app_bundle(
                app_dir,
                repo_root=spaced_repo,
                team_id="LQAVR62TK2",
                require_macho=True,
                codesign_bin=str(cs_wrong_id),
                otool_bin=str(otool_ok),
                lipo_bin=str(lipo),
            )

        bad_ver_app = self.sandbox / "BadVer.app"
        bad_ver_app.mkdir()
        with open(bad_ver_app / "Info.plist", "wb") as fh:
            plistlib.dump(
                {
                    "CFBundleIdentifier": "com.semanticcraft.koe.ios",
                    "CFBundleExecutable": "Koe",
                    "CFBundleShortVersionString": "2.8.3/../evil",
                    "CFBundleVersion": "21",
                },
                fh,
            )
        (bad_ver_app / "Koe").write_bytes(MACHO_ARM64_MAGIC)
        with self.assertRaisesRegex(ios_delivery.DeliveryError, "invalid CFBundleShortVersionString"):
            ios_delivery.verify_ios_app_bundle(bad_ver_app, repo_root=REPO_ROOT)

    def test_materialize_asc_key_hides_secrets_and_enforces_modes(self) -> None:
        bad_envs = (
            {"ASC_ISSUER_ID": SECRET_ISSUER_ID, "ASC_KEY_ID": "bad/key!", "ASC_PRIVATE_KEY_B64": SECRET_KEY_B64},
            {"ASC_ISSUER_ID": "bad/issuer!", "ASC_KEY_ID": SECRET_KEY_ID, "ASC_PRIVATE_KEY_B64": SECRET_KEY_B64},
            {"ASC_ISSUER_ID": SECRET_ISSUER_ID, "ASC_KEY_ID": SECRET_KEY_ID, "ASC_PRIVATE_KEY_B64": "not@@@base64!!!"},
            {
                "ASC_ISSUER_ID": SECRET_ISSUER_ID,
                "ASC_KEY_ID": SECRET_KEY_ID,
                "ASC_PRIVATE_KEY_B64": base64.b64encode(b"plain-non-pem").decode("ascii"),
            },
        )
        for idx, env in enumerate(bad_envs):
            with self.assertRaises(ios_delivery.DeliveryError) as ctx:
                ios_delivery.materialize_asc_key(self.sandbox / f"bad-{idx}", environ=env)
            msg = str(ctx.exception)
            for secret in (*SECRET_CANARIES, "bad/key!", "bad/issuer!", "not@@@base64!!!"):
                self.assertNotIn(secret, msg)

        wrapped_b64 = "\n".join(SECRET_KEY_B64[i : i + 32] for i in range(0, len(SECRET_KEY_B64), 32))
        key_dir = self.sandbox / "asc-ok"
        key_path = ios_delivery.materialize_asc_key(
            key_dir,
            environ={
                "ASC_ISSUER_ID": SECRET_ISSUER_ID,
                "ASC_KEY_ID": SECRET_KEY_ID,
                "ASC_PRIVATE_KEY_B64": wrapped_b64,
            },
        )
        self.assertEqual(stat.S_IMODE(key_dir.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(key_path.stat().st_mode), 0o600)
        self.assertEqual(key_path.read_text(encoding="utf-8"), SECRET_PEM)

    def test_export_options_and_error_classification(self) -> None:
        std_plist = self.sandbox / "std.plist"
        ios_delivery.write_export_options(std_plist, team_id="LQAVR62TK2", internal_only=False)
        data = plistlib.loads(std_plist.read_bytes())
        self.assertEqual(data["method"], "app-store-connect")
        self.assertEqual(data["destination"], "export")
        self.assertEqual(data["signingStyle"], "automatic")
        self.assertEqual(data["teamID"], "LQAVR62TK2")
        self.assertIs(data["manageAppVersionAndBuildNumber"], False)
        self.assertNotIn("testFlightInternalTestingOnly", data)

        int_plist = self.sandbox / "internal.plist"
        ios_delivery.write_export_options(int_plist, team_id="LQAVR62TK2", internal_only=True)
        int_data = plistlib.loads(int_plist.read_bytes())
        self.assertIs(int_data["testFlightInternalTestingOnly"], True)

        self.assertIn("Unlock Hermes Pro", ios_delivery.classify_devicectl_error("The device is locked.", device_name="Hermes Pro") or "")
        self.assertIn("provisioning profile", ios_delivery.classify_devicectl_error("Device is unlocked; invalid provisioning profile") or "")
        self.assertIn("Developer Mode", ios_delivery.classify_devicectl_error("Developer Mode is disabled") or "")
        self.assertIn("Trust This Computer", ios_delivery.classify_devicectl_error("Device is not paired with host") or "")
        self.assertIn("--list-devices", ios_delivery.classify_devicectl_error("Connection timed out (unavailable)") or "")


class IosDeliveryScriptsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.sandbox = Path(tempfile.mkdtemp(prefix="koe-ios-script-test-", dir=CACHE_ROOT)).resolve()
        (self.sandbox / ".metadata_never_index").write_bytes(b"")
        self.addCleanup(shutil.rmtree, self.sandbox, True)

        self.temp_dir = self.sandbox / "tmp"
        self.temp_dir.mkdir()
        self.bin_dir = self.sandbox / "bin"
        self.bin_dir.mkdir()
        self.fake_home = self.sandbox / "home"
        self.fake_home.mkdir()
        (self.fake_home / ".private_keys").mkdir()
        (self.fake_home / ".private_keys" / f"AuthKey_{SECRET_KEY_ID}.p8").write_text("DO_NOT_READ\n", encoding="utf-8")

        self.spy_log = self.sandbox / "spy.jsonl"
        self.devices_json = self.sandbox / "devices.json"
        self.apps_json = self.sandbox / "apps.json"

        self.build_native_bin = self._write_exec("build-native.sh", STUB_BUILD_NATIVE)
        self.xcodegen_bin = self._write_exec("xcodegen", STUB_XCODEGEN)
        self.xcodebuild_bin = self._write_exec("xcodebuild", STUB_XCODEBUILD)
        self.xcrun_bin = self._write_exec("xcrun", STUB_XCRUN)
        self.codesign_bin = self._write_exec("codesign", STUB_CODESIGN)
        self.otool_bin = self._write_exec("otool", STUB_OTOOL)
        self.lipo_bin = self._write_exec("lipo", STUB_LIPO)
        self.with_secrets_bin = self._write_exec("with-secrets", STUB_WITH_SECRETS)
        self._write_exec("security", TRAP_SECURITY)

        self._write_devices(
            [
                make_device_entry(
                    identifier="UUID-HERMES-PRO",
                    udid="00008160-00045CAC3A90000A",
                    name="Hermes Pro",
                    transport_type="localNetwork",
                    tunnel_state="disconnected",
                ),
                make_device_entry(
                    identifier="UUID-IPAD",
                    udid="00008160-000925491A50000A",
                    name="Xianwei's iPad",
                    marketing_name="iPad mini (A20 Pro)",
                    transport_type="localNetwork",
                    tunnel_state="disconnected",
                ),
                make_device_entry(
                    identifier="UUID-SIM",
                    udid="SIM-1",
                    name="iPhone 17",
                    reality="simulated",
                    transport_type="sameMachine",
                ),
            ]
        )
        self._write_apps(
            [{"name": "Koe", "bundleIdentifier": "com.semanticcraft.koe.ios", "version": "2.8.3", "bundleVersion": "21"}]
        )

    def _write_exec(self, name: str, content: str) -> Path:
        path = self.bin_dir / name
        path.write_text(content, encoding="utf-8")
        path.chmod(0o755)
        return path

    def _write_devices(self, devices: list[dict[str, object]]) -> None:
        self.devices_json.write_text(json.dumps({"result": {"devices": devices}}), encoding="utf-8")

    def _write_apps(self, apps: list[dict[str, object]]) -> None:
        self.apps_json.write_text(json.dumps({"result": {"apps": apps}}), encoding="utf-8")

    def _read_spy(self) -> list[list[str]]:
        if not self.spy_log.exists():
            return []
        return [json.loads(line) for line in self.spy_log.read_text(encoding="utf-8").splitlines()]

    def _assert_clean_temp_and_no_secret_leak(self, proc: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual([p.name for p in self.temp_dir.iterdir()], [])
        combined = f"{proc.stdout}\n{proc.stderr}"
        for canary in SECRET_CANARIES:
            self.assertNotIn(canary, combined)
        self.assertFalse(any(call[0] == "security" for call in self._read_spy()))

    def _base_env(self, *, include_asc: bool = False, extra: dict[str, str] | None = None) -> dict[str, str]:
        py_dir = str(Path(sys.executable).resolve().parent)
        path_parts = [str(self.bin_dir), py_dir, "/usr/bin", "/bin"]
        env = {
            "PATH": os.pathsep.join(path_parts),
            "HOME": str(self.fake_home),
            "KOE_SPY_LOG": str(self.spy_log),
            "KOE_TEST_DEVICES_JSON": str(self.devices_json),
            "KOE_TEST_APPS_JSON": str(self.apps_json),
            "KOE_IOS_BUILD_NATIVE_SCRIPT": str(self.build_native_bin),
            "KOE_XCODEGEN_BIN": str(self.xcodegen_bin),
            "KOE_XCODEBUILD_BIN": str(self.xcodebuild_bin),
            "KOE_XCRUN_BIN": str(self.xcrun_bin),
            "KOE_CODESIGN_BIN": str(self.codesign_bin),
            "KOE_OTOOL_BIN": str(self.otool_bin),
            "KOE_LIPO_BIN": str(self.lipo_bin),
            "KOE_WITH_SECRETS_BIN": str(self.with_secrets_bin),
            "KOE_IOS_DERIVED_DATA": str(self.sandbox / "derived"),
            "KOE_IOS_PROJECT_DIR": str(self.sandbox / "proj"),
            "KOE_IOS_LOCK_DIR": str(self.sandbox / "lock"),
            "KOE_IOS_TEMP_DIR": str(self.temp_dir),
            "KOE_IOS_RELEASE_TEMP_DIR": str(self.temp_dir),
            "KOE_FAKE_ASC_ISSUER_ID": SECRET_ISSUER_ID,
            "KOE_FAKE_ASC_KEY_ID": SECRET_KEY_ID,
            "KOE_FAKE_ASC_PRIVATE_KEY_B64": SECRET_KEY_B64,
        }
        if include_asc:
            env["ASC_ISSUER_ID"] = SECRET_ISSUER_ID
            env["ASC_KEY_ID"] = SECRET_KEY_ID
            env["ASC_PRIVATE_KEY_B64"] = SECRET_KEY_B64
        if extra:
            env.update(extra)
        return env

    def _run_install(self, *args: str, include_asc: bool = False, extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(INSTALL_IOS_SCRIPT), *args],
            cwd=REPO_ROOT,
            env=self._base_env(include_asc=include_asc, extra=extra),
            capture_output=True,
            text=True,
            check=False,
        )

    def _run_release(self, *args: str, include_asc: bool = False, extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(RELEASE_IOS_SCRIPT), *args],
            cwd=REPO_ROOT,
            env=self._base_env(include_asc=include_asc, extra=extra),
            capture_output=True,
            text=True,
            check=False,
        )

    def test_install_list_devices_and_dry_run_variants(self) -> None:
        list_proc = self._run_install("--list-devices")
        self.assertEqual(list_proc.returncode, 0, list_proc.stderr)
        self.assertIn("Hermes Pro", list_proc.stdout)
        self.assertNotIn("iPhone 17", list_proc.stdout)
        self.assertEqual([c[0] for c in self._read_spy()], ["xcrun"])
        self._assert_clean_temp_and_no_secret_leak(list_proc)

        self.spy_log.unlink(missing_ok=True)
        dry_proc = self._run_install("--dry-run")
        self.assertEqual(dry_proc.returncode, 0, dry_proc.stderr)
        self.assertIn("Hermes Pro", dry_proc.stdout)
        calls = self._read_spy()
        self.assertIn(["build-native.sh", "device"], calls)
        self.assertFalse(any(c[:4] == ["xcrun", "devicectl", "device", "install"] for c in calls))
        self._assert_clean_temp_and_no_secret_leak(dry_proc)

        self.spy_log.unlink(missing_ok=True)
        self._write_devices([make_device_entry(identifier="U1", udid="UD1", name="iPhone 17", reality="simulated")])
        dry_zero = self._run_install("--dry-run")
        self.assertEqual(dry_zero.returncode, 0, dry_zero.stderr)
        self.assertIn("Resolved target: none", dry_zero.stdout)
        self._assert_clean_temp_and_no_secret_leak(dry_zero)

        dry_missing = self._run_install("--dry-run", "--device", "MissingPhone")
        self.assertNotEqual(dry_missing.returncode, 0)
        self.assertIn("not found", dry_missing.stderr)
        self._assert_clean_temp_and_no_secret_leak(dry_missing)

    def test_install_live_verify_launch_and_skip_flags(self) -> None:
        live_proc = self._run_install("--launch")
        self.assertEqual(live_proc.returncode, 0, live_proc.stderr)
        calls = self._read_spy()
        self.assertTrue(any(c[:5] == ["xcrun", "devicectl", "device", "install", "app"] and "UUID-HERMES-PRO" in c for c in calls))
        self.assertTrue(any(c[:5] == ["xcrun", "devicectl", "device", "info", "apps"] for c in calls))
        self.assertTrue(any(c[:5] == ["xcrun", "devicectl", "device", "process", "launch"] and "com.semanticcraft.koe.ios" in c for c in calls))
        self._assert_clean_temp_and_no_secret_leak(live_proc)

        self.spy_log.unlink(missing_ok=True)
        skip_rust_proc = self._run_install("--skip-rust", "--dry-run")
        self.assertEqual(skip_rust_proc.returncode, 0, skip_rust_proc.stderr)
        self.assertFalse(any(c[0] == "build-native.sh" for c in self._read_spy()))

        self.spy_log.unlink(missing_ok=True)
        skip_build_proc = self._run_install("--skip-build", "--dry-run")
        self.assertEqual(skip_build_proc.returncode, 0, skip_build_proc.stderr)
        self.assertFalse(any(c[0] in ("build-native.sh", "xcodegen", "xcodebuild") for c in self._read_spy()))

    def test_install_app_immutability_and_bundle_rejections(self) -> None:
        app_src = self.sandbox / "src" / "Koe.app"
        app_src.mkdir(parents=True)
        with open(app_src / "Info.plist", "wb") as fh:
            plistlib.dump(
                {
                    "CFBundleIdentifier": "com.semanticcraft.koe.ios",
                    "CFBundleExecutable": "Koe",
                    "CFBundleShortVersionString": "2.8.3",
                    "CFBundleVersion": "21",
                },
                fh,
            )
        (app_src / "Koe").write_bytes(MACHO_ARM64_MAGIC)
        sentinel = app_src / "sentinel.txt"
        sentinel.write_text("immutable", encoding="utf-8")

        ok_proc = self._run_install("--app", str(app_src), "--dry-run")
        self.assertEqual(ok_proc.returncode, 0, ok_proc.stderr)
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "immutable")

        self._write_devices(
            [
                make_device_entry(
                    identifier="UUID-DASH",
                    udid="UDID-DASH",
                    name="-dashphone",
                    transport_type="wired",
                )
            ]
        )
        dash_proc = self._run_install("--app", str(app_src), "--dry-run", "--device", "-dashphone")
        self.assertEqual(dash_proc.returncode, 0, dash_proc.stderr)
        self.assertIn("-dashphone", dash_proc.stdout)

        non_macho_app = self.sandbox / "src" / "Script.app"
        non_macho_app.mkdir(parents=True)
        (non_macho_app / "Info.plist").write_bytes((app_src / "Info.plist").read_bytes())
        (non_macho_app / "Koe").write_bytes(b"#!/bin/sh\necho fake\n")
        nm_proc = self._run_install("--app", str(non_macho_app), "--dry-run")
        self.assertNotEqual(nm_proc.returncode, 0)
        self.assertIn("expected Mach-O", nm_proc.stderr)

        self._write_devices(
            [
                make_device_entry(
                    identifier="UUID-HERMES-PRO",
                    udid="00008160-00045CAC3A90000A",
                    name="Hermes Pro",
                    transport_type="localNetwork",
                    tunnel_state="disconnected",
                ),
            ]
        )

        bad_envs = (
            {"KOE_TEST_ADHOC": "1"},
            {"KOE_TEST_TEAM_ID": "not set"},
            {"KOE_TEST_TEAM_ID": "WRONGTEAM1"},
            {"KOE_TEST_OTOOL_LIBS": "@rpath/libkoe_host_api.dylib"},
            {"KOE_TEST_OTOOL_LIBS": str(REPO_ROOT / "target" / "ios" / "device" / "libfoo.dylib")},
            {"KOE_TEST_BUNDLE_ID": "com.wrong.bundle"},
            {"KOE_TEST_LIPO_ARCH": "x86_64"},
        )
        for env in bad_envs:
            self.spy_log.unlink(missing_ok=True)
            proc = self._run_install(extra=env)
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(any(c[:4] == ["xcrun", "devicectl", "device", "install"] for c in self._read_spy()))
            self._assert_clean_temp_and_no_secret_leak(proc)

        symlink_app = self.sandbox / "src" / "Link.app"
        symlink_app.symlink_to(app_src)
        sym_proc = self._run_install("--app", str(symlink_app), "--dry-run")
        self.assertNotEqual(sym_proc.returncode, 0)

        self._write_apps(
            [{"name": "Koe", "bundleIdentifier": "com.semanticcraft.koe.ios", "version": "2.8.2", "bundleVersion": "20"}]
        )
        mismatch_proc = self._run_install()
        self.assertNotEqual(mismatch_proc.returncode, 0)
        self.assertIn("version mismatch", mismatch_proc.stderr)
        self._assert_clean_temp_and_no_secret_leak(mismatch_proc)

    def test_install_error_classification_and_asc_reexec_cleanup(self) -> None:
        locked_proc = self._run_install(extra={"KOE_TEST_INSTALL_FAIL_MSG": "CoreDeviceError: The device is locked."})
        self.assertNotEqual(locked_proc.returncode, 0)
        self.assertIn("Unlock Hermes Pro", locked_proc.stderr)
        self._assert_clean_temp_and_no_secret_leak(locked_proc)

        self.spy_log.unlink(missing_ok=True)
        fail_asc = self._run_install(
            "--use-asc-auth",
            include_asc=False,
            extra={"KOE_TEST_FAIL_XCODEBUILD": "1"},
        )
        self.assertNotEqual(fail_asc.returncode, 0)
        calls = self._read_spy()
        ws_calls = [c for c in calls if c[0] == "with-secrets"]
        self.assertEqual(len(ws_calls), 1)
        self.assertIn("ASC_ISSUER_ID,ASC_KEY_ID,ASC_PRIVATE_KEY_B64", ws_calls[0])
        self.assertNotIn("--project", ws_calls[0])
        xb_calls = [c for c in calls if c[0] == "xcodebuild"]
        self.assertEqual(len(xb_calls), 1)
        self.assertIn("-authenticationKeyPath", xb_calls[0])
        self._assert_clean_temp_and_no_secret_leak(fail_asc)

    def test_release_dry_run_archive_export_and_internal_only(self) -> None:
        out_dir = self.sandbox / "dist"
        copy_dir = self.sandbox / "captured_opts"
        proc = self._run_release(
            "--dry-run",
            "--internal-only",
            "--output-dir",
            str(out_dir),
            extra={"KOE_TEST_COPY_EXPORT_OPTIONS": str(copy_dir)},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self._assert_clean_temp_and_no_secret_leak(proc)

        calls = self._read_spy()
        ws_calls = [c for c in calls if c[0] == "with-secrets"]
        self.assertEqual(len(ws_calls), 1)
        self.assertNotIn("--project", ws_calls[0])
        self.assertFalse(any(c[0] == "xcrun" and c[1] == "altool" for c in calls))
        if Path("/usr/bin/rsync").exists():
            rsync_calls = [c for c in calls if c[0] == "export-rsync"]
            self.assertEqual(rsync_calls, [["export-rsync", str(Path("/usr/bin/rsync").resolve())]])

        exp_plist = plistlib.loads((copy_dir / "exportOptions.plist").read_bytes())
        self.assertIs(exp_plist["manageAppVersionAndBuildNumber"], False)
        self.assertIs(exp_plist["testFlightInternalTestingOnly"], True)

        self.spy_log.unlink(missing_ok=True)
        std_copy = self.sandbox / "captured_std_opts"
        std_proc = self._run_release(
            "--dry-run",
            "--skip-build",
            "--output-dir",
            str(out_dir),
            extra={"KOE_TEST_COPY_EXPORT_OPTIONS": str(std_copy)},
        )
        self.assertEqual(std_proc.returncode, 0, std_proc.stderr)
        std_calls = self._read_spy()
        self.assertFalse(any(c[0] in ("build-native.sh", "xcodegen") for c in std_calls))
        self.assertTrue(any(c[0] == "xcodebuild" and "archive" in c for c in std_calls))
        std_plist = plistlib.loads((std_copy / "exportOptions.plist").read_bytes())
        self.assertNotIn("testFlightInternalTestingOnly", std_plist)

        out_ipa = out_dir / "Koe-2.8.3-21-ios.ipa"
        self.assertTrue(out_ipa.is_file())
        sums = out_dir / "SHA256SUMS.txt"
        chk = subprocess.run(["shasum", "-a", "256", "-c", str(sums)], cwd=out_dir, capture_output=True, text=True, check=False)
        self.assertEqual(chk.returncode, 0, chk.stderr)

    def test_release_ipa_offline_validate_live_upload_and_rejections(self) -> None:
        ipa_src = self.sandbox / "input" / "Koe-2.8.3-21-ios.ipa"
        ipa_src.parent.mkdir(parents=True)
        ipa_src.write_bytes(make_ipa_bytes())
        before_sha = hashlib.sha256(ipa_src.read_bytes()).hexdigest()

        offline_out = self.sandbox / "offline_dist"
        offline_proc = self._run_release(
            "--ipa",
            str(ipa_src),
            "--dry-run",
            "--output-dir",
            str(offline_out),
            include_asc=False,
            extra={"KOE_WITH_SECRETS_BIN": "/nonexistent/with-secrets"},
        )
        self.assertEqual(offline_proc.returncode, 0, offline_proc.stderr)
        self.assertEqual(hashlib.sha256(ipa_src.read_bytes()).hexdigest(), before_sha)
        self.assertFalse(any(c[0] == "with-secrets" for c in self._read_spy()))
        self._assert_clean_temp_and_no_secret_leak(offline_proc)

        same_dir_proc = self._run_release(
            "--ipa",
            str(ipa_src),
            "--dry-run",
            "--output-dir",
            str(ipa_src.parent),
            include_asc=False,
            extra={"KOE_WITH_SECRETS_BIN": "/nonexistent/with-secrets"},
        )
        self.assertEqual(same_dir_proc.returncode, 0, same_dir_proc.stderr)
        self.assertEqual(hashlib.sha256(ipa_src.read_bytes()).hexdigest(), before_sha)
        self.assertTrue((ipa_src.parent / "SHA256SUMS.txt").is_file())

        self.spy_log.unlink(missing_ok=True)
        val_proc = self._run_release(
            "--ipa",
            str(ipa_src),
            "--validate-only",
            "--output-dir",
            str(self.sandbox / "val_dist"),
            include_asc=False,
            extra={
                "ASC_ISSUER_ID": f"  {SECRET_ISSUER_ID}\n",
                "ASC_KEY_ID": f"\t{SECRET_KEY_ID} ",
                "ASC_PRIVATE_KEY_B64": f"\n{SECRET_KEY_B64}\n",
            },
        )
        self.assertEqual(val_proc.returncode, 0, val_proc.stderr)
        altool_val = [c for c in self._read_spy() if c[:2] == ["xcrun", "altool"]]
        self.assertEqual(len(altool_val), 1)
        self.assertIn("--validate-app", altool_val[0])
        self.assertNotIn("--upload-package", altool_val[0])
        self.assertEqual(altool_val[0][altool_val[0].index("--api-key") + 1], SECRET_KEY_ID)
        self.assertEqual(altool_val[0][altool_val[0].index("--api-issuer") + 1], SECRET_ISSUER_ID)
        self._assert_clean_temp_and_no_secret_leak(val_proc)

        non_macho_ipa = self.sandbox / "non_macho.ipa"
        non_macho_ipa.write_bytes(make_ipa_bytes(macho=False))
        nm_ipa_proc = self._run_release("--ipa", str(non_macho_ipa), "--dry-run", "--output-dir", str(self.sandbox / "nm_out"))
        self.assertNotEqual(nm_ipa_proc.returncode, 0)
        self.assertIn("expected Mach-O", nm_ipa_proc.stderr)

        symlink_out = self.sandbox / "sym_out"
        symlink_out.mkdir()
        victim = self.sandbox / "victim.txt"
        victim.write_text("KEEP\n", encoding="utf-8")
        (symlink_out / "SHA256SUMS.txt").symlink_to(victim)
        sym_sums_proc = self._run_release(
            "--ipa",
            str(ipa_src),
            "--dry-run",
            "--output-dir",
            str(symlink_out),
            include_asc=False,
            extra={"KOE_WITH_SECRETS_BIN": "/nonexistent/with-secrets"},
        )
        self.assertNotEqual(sym_sums_proc.returncode, 0)
        self.assertEqual(victim.read_text(encoding="utf-8"), "KEEP\n")

        self.spy_log.unlink(missing_ok=True)
        up_proc = self._run_release("--wait", "--output-dir", str(self.sandbox / "up_dist"))
        self.assertEqual(up_proc.returncode, 0, up_proc.stderr)
        altool_up = [c for c in self._read_spy() if c[:2] == ["xcrun", "altool"]]
        self.assertEqual(len(altool_up), 1)
        self.assertIn("--upload-package", altool_up[0])
        self.assertIn("--wait", altool_up[0])
        self._assert_clean_temp_and_no_secret_leak(up_proc)

        bad_out = self.sandbox / "bad_dist"
        mutex_proc = self._run_release("--dry-run", "--validate-only", "--output-dir", str(bad_out))
        self.assertEqual(mutex_proc.returncode, 2)
        self.assertIn("mutually exclusive", mutex_proc.stderr)

        for env in (
            {"KOE_TEST_OMIT_NON_EXEMPT": "1"},
            {"KOE_TEST_NON_EXEMPT_TRUE": "1"},
            {"KOE_TEST_OMIT_PROFILE": "1"},
            {"KOE_TEST_ADHOC": "1"},
            {"KOE_TEST_OTOOL_LIBS": "@rpath/libkoe_host_api.dylib"},
            {"KOE_TEST_FAIL_ALTOOL": "1"},
        ):
            self.spy_log.unlink(missing_ok=True)
            bad_proc = self._run_release("--output-dir", str(bad_out), extra=env)
            self.assertNotEqual(bad_proc.returncode, 0)
            self.assertFalse((bad_out / "SHA256SUMS.txt").exists())
            self.assertFalse((bad_out / "Koe-2.8.3-21-ios.ipa").exists())
            self._assert_clean_temp_and_no_secret_leak(bad_proc)

        zip_slip_ipa = self.sandbox / "slip.ipa"
        zip_slip_ipa.write_bytes(make_ipa_bytes(extra_entries=[("../escape.txt", b"x", stat.S_IFREG | 0o644)]))
        slip_proc = self._run_release("--ipa", str(zip_slip_ipa), "--dry-run", "--output-dir", str(bad_out))
        self.assertNotEqual(slip_proc.returncode, 0)
        self.assertFalse((bad_out / "SHA256SUMS.txt").exists())
        self._assert_clean_temp_and_no_secret_leak(slip_proc)


if __name__ == "__main__":
    unittest.main()
