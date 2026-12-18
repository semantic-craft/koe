#!/usr/bin/env python3
"""Behavioral regression tests for scripts/install-android.sh."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
INSTALL_ANDROID_SCRIPT = REPO_ROOT / "scripts" / "install-android.sh"

STUB_BUILD_NATIVE = r"""#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["build-native.sh", *sys.argv[1:]]) + "\n")
if os.environ.get("KOE_TEST_FAIL_NATIVE") == "1":
    sys.stderr.write("simulated native build failure\n")
    raise SystemExit(1)
"""

STUB_GRADLEW = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["gradlew", *args]) + "\n")

gradle_dir = Path.cwd()
for idx, arg in enumerate(args):
    if arg == "-p" and idx + 1 < len(args):
        gradle_dir = Path(args[idx + 1])
        break

if "assembleGithubRelease" in args:
    out = gradle_dir / "app/build/outputs/apk/github/release/app-github-release.apk"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(b"PK\x03\x04RELEASE_APK")
    raise SystemExit(0)

if "assembleGithubDebug" in args:
    out = gradle_dir / "app/build/outputs/apk/github/debug/app-github-debug.apk"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(b"PK\x03\x04DEBUG_APK")
    raise SystemExit(0)

sys.stderr.write(f"unexpected gradlew args: {args}\n")
raise SystemExit(2)
"""

STUB_GH = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import shutil
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["gh", *args]) + "\n")

if args[:2] != ["release", "download"]:
    sys.stderr.write(f"unexpected gh args: {args}\n")
    raise SystemExit(2)

out_dir = Path(".")
for idx, arg in enumerate(args):
    if arg in ("--dir", "-D") and idx + 1 < len(args):
        out_dir = Path(args[idx + 1])
        break
out_dir.mkdir(parents=True, exist_ok=True)

fixture_dir = Path(os.environ["KOE_TEST_RELEASE_DIR"])
for item in sorted(fixture_dir.iterdir()):
    if item.is_file():
        shutil.copy2(item, out_dir / item.name)
"""

STUB_AAPT2 = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["aapt2", *args]) + "\n")

if args[:2] == ["dump", "badging"] and len(args) == 3:
    override = os.environ.get("KOE_TEST_AAPT2_PKG")
    if override:
        pkg = override
    else:
        name = Path(args[2]).name
        pkg = "com.semanticcraft.koe.debug" if "debug" in name else "com.semanticcraft.koe"
    print(f"package: name='{pkg}' versionCode='21' versionName='2.8.3' platformBuildVersionName='16'")
    raise SystemExit(0)

sys.stderr.write(f"unexpected aapt2 args: {args}\n")
raise SystemExit(2)
"""

STUB_ADB = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
log_path = os.environ.get("KOE_SPY_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(["adb", *args]) + "\n")

state_file = Path(os.environ["KOE_TEST_ADB_STATE"])
state = json.loads(state_file.read_text(encoding="utf-8"))

if args == ["devices"]:
    print("List of devices attached")
    for serial, status in state.get("devices", []):
        print(f"{serial}\t{status}")
    raise SystemExit(0)

if args == ["devices", "-l"]:
    print("List of devices attached")
    for serial, status in state.get("devices", []):
        print(f"{serial}  {status} product:mustang model:Pixel_11_Pro")
    raise SystemExit(0)

if args == ["mdns", "services"]:
    print("List of discovered mdns services")
    for name, svc, endpoint in state.get("mdns", []):
        print(f"{name}\t{svc}\t{endpoint}")
    raise SystemExit(0)

if len(args) == 2 and args[0] == "connect":
    endpoint = args[1]
    if state.get("connect_fail"):
        print(f"failed to connect to {endpoint}")
        raise SystemExit(1)
    devices = state.setdefault("devices", [])
    if not any(item[0] == endpoint for item in devices):
        devices.append([endpoint, "device"])
        state_file.write_text(json.dumps(state), encoding="utf-8")
    print(f"connected to {endpoint}")
    raise SystemExit(0)

if len(args) >= 3 and args[0] == "-s":
    serial = args[1]
    rest = args[2:]

    if rest and rest[0] == "uninstall":
        sys.stderr.write("FATAL: adb uninstall must never be called\n")
        raise SystemExit(99)

    if len(rest) >= 2 and rest[0] == "install":
        mode = state.get("install_mode", "ok")
        if mode == "sig_mismatch_rc1":
            sys.stderr.write("adb: failed to install: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package signatures do not match newer version; ignoring!]\n")
            raise SystemExit(1)
        if mode == "sig_mismatch_rc0":
            print("Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: signatures do not match]")
            raise SystemExit(0)
        print("Performing Streamed Install")
        print("Success")
        raise SystemExit(0)

    if len(rest) == 4 and rest[:3] == ["shell", "dumpsys", "package"]:
        pkg = rest[3]
        installed = state.get("installed_packages", {})
        if pkg not in installed:
            print(f"Unable to find package: {pkg}")
            raise SystemExit(0)
        info = installed[pkg]
        print(f"Packages:\n  Package [{pkg}]:\n    versionCode={info['versionCode']} minSdk=29 targetSdk=36\n    versionName={info['versionName']}")
        raise SystemExit(0)

    if len(rest) >= 4 and rest[:3] == ["shell", "am", "start"]:
        print("Starting: Intent { cmp=" + rest[-1] + " }")
        print("Status: ok")
        raise SystemExit(0)

sys.stderr.write(f"unexpected adb args: {args}\n")
raise SystemExit(2)
"""


class InstallAndroidScriptTest(unittest.TestCase):
    def setUp(self) -> None:
        self.sandbox = Path(tempfile.mkdtemp(prefix="koe-android-install-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.sandbox, True)

        self.bin_dir = self.sandbox / "bin"
        self.bin_dir.mkdir()
        self.gradle_dir = self.sandbox / "gradle-app"
        self.gradle_dir.mkdir()
        self.release_dir = self.sandbox / "release-assets"
        self.release_dir.mkdir()
        self.spy_log = self.sandbox / "spy.jsonl"
        self.adb_state = self.sandbox / "adb-state.json"

        self.adb_bin = self._write_exec("adb", STUB_ADB)
        self.gh_bin = self._write_exec("gh", STUB_GH)
        self.build_native = self._write_exec("build-native.sh", STUB_BUILD_NATIVE)
        self.gradlew_bin = self._write_exec("gradlew", STUB_GRADLEW)
        self.aapt2_bin = self._write_exec("aapt2", STUB_AAPT2)

        self._set_adb_state(
            devices=[["192.168.50.167:41259", "device"]],
            mdns=[],
            installed_packages={
                "com.semanticcraft.koe": {"versionCode": "21", "versionName": "2.8.3"},
                "com.semanticcraft.koe.debug": {"versionCode": "21", "versionName": "2.8.3"},
            },
        )

    def _write_exec(self, name: str, content: str) -> Path:
        path = self.bin_dir / name
        path.write_text(content, encoding="utf-8")
        path.chmod(0o755)
        return path

    def _set_adb_state(self, **state: object) -> None:
        self.adb_state.write_text(json.dumps(state), encoding="utf-8")

    def _read_calls(self) -> list[list[str]]:
        if not self.spy_log.exists():
            return []
        return [json.loads(line) for line in self.spy_log.read_text(encoding="utf-8").splitlines() if line]

    def _run(self, args: list[str], extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ)
        for key in (
            "KOE_ANDROID_KEYSTORE_PATH",
            "KOE_ANDROID_KEYSTORE_PASSWORD",
            "KOE_ANDROID_KEY_ALIAS",
            "KOE_ANDROID_KEY_PASSWORD",
            "KOE_ANDROID_SERIAL",
            "KOE_APKANALYZER_BIN",
        ):
            env.pop(key, None)
        env.update(
            {
                "KOE_ADB_BIN": str(self.adb_bin),
                "KOE_GH_BIN": str(self.gh_bin),
                "KOE_ANDROID_BUILD_NATIVE_SCRIPT": str(self.build_native),
                "KOE_GRADLEW_BIN": str(self.gradlew_bin),
                "KOE_ANDROID_GRADLE_DIR": str(self.gradle_dir),
                "KOE_AAPT2_BIN": str(self.aapt2_bin),
                "KOE_SPY_LOG": str(self.spy_log),
                "KOE_TEST_ADB_STATE": str(self.adb_state),
                "KOE_TEST_RELEASE_DIR": str(self.release_dir),
            }
        )
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [str(INSTALL_ANDROID_SCRIPT), *args],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )

    def _populate_release(self, apk_name: str = "Koe-2.8.3-android-arm64.apk", *, sums_mode: str = "SHA256SUMS.txt", corrupt: bool = False) -> Path:
        for child in self.release_dir.iterdir():
            child.unlink()
        apk = self.release_dir / apk_name
        apk.write_bytes(b"PK\x03\x04SIGNED_RELEASE_APK_BYTES")
        digest = hashlib.sha256(apk.read_bytes()).hexdigest()
        if corrupt:
            digest = ("0" if digest[0] != "0" else "1") + digest[1:]
        if sums_mode == "SHA256SUMS.txt":
            (self.release_dir / "SHA256SUMS.txt").write_text(f"{digest}  {apk_name}\n", encoding="utf-8")
        elif sums_mode == "sidecar":
            (self.release_dir / f"{apk_name}.sha256").write_text(f"{digest}  {apk_name}\n", encoding="utf-8")
        return apk

    def test_conflicting_source_flags_exit_2(self) -> None:
        cases = (
            ["--debug", "--local-release"],
            ["--from-release", "latest", "--debug"],
            ["--apk", "/tmp/a.apk", "--debug"],
            ["--from-release", "v2.8.3", "--apk", "/tmp/a.apk"],
            ["--from-release", "v2.8.2", "--from-release", "v2.8.3"],
            ["--unknown-flag"],
        )
        for args in cases:
            with self.subTest(args=args):
                res = self._run(args)
                self.assertEqual(res.returncode, 2, res.stderr)
        self.assertEqual(self._read_calls(), [])

    def test_local_release_requires_keystore_env_before_build(self) -> None:
        res = self._run(["--local-release"])
        self.assertNotEqual(res.returncode, 0)
        for name in (
            "KOE_ANDROID_KEYSTORE_PATH",
            "KOE_ANDROID_KEYSTORE_PASSWORD",
            "KOE_ANDROID_KEY_ALIAS",
            "KOE_ANDROID_KEY_PASSWORD",
        ):
            self.assertIn(name, res.stderr)
        self.assertEqual(self._read_calls(), [])

        keystore = self.sandbox / "release.jks"
        keystore.write_bytes(b"FAKE_JKS")
        secret_pw = "super-secret-store-pass-999"
        partial = self._run(
            ["--local-release"],
            extra_env={
                "KOE_ANDROID_KEYSTORE_PATH": str(keystore),
                "KOE_ANDROID_KEYSTORE_PASSWORD": secret_pw,
            },
        )
        self.assertNotEqual(partial.returncode, 0)
        self.assertIn("KOE_ANDROID_KEY_ALIAS", partial.stderr)
        self.assertNotIn(secret_pw, partial.stderr)
        self.assertNotIn(secret_pw, partial.stdout)
        self.assertEqual(self._read_calls(), [])

        ok = self._run(
            ["--local-release"],
            extra_env={
                "KOE_ANDROID_KEYSTORE_PATH": str(keystore),
                "KOE_ANDROID_KEYSTORE_PASSWORD": secret_pw,
                "KOE_ANDROID_KEY_ALIAS": "koe-release",
                "KOE_ANDROID_KEY_PASSWORD": "super-secret-key-pass-888",
            },
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        calls = self._read_calls()
        self.assertIn(["build-native.sh", "arm64-v8a"], calls)
        self.assertTrue(any(c[0] == "gradlew" and "assembleGithubRelease" in c for c in calls))
        self.assertTrue(any(c[:4] == ["adb", "-s", "192.168.50.167:41259", "install"] and "-r" in c for c in calls))
        self.assertIn("Installed com.semanticcraft.koe", ok.stdout)

    def test_from_release_verifies_sha256_and_rejects_mismatch(self) -> None:
        self._populate_release(sums_mode="SHA256SUMS.txt", corrupt=True)
        bad = self._run(["--from-release", "v2.8.3"])
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("SHA-256 mismatch", bad.stderr)
        calls_bad = self._read_calls()
        self.assertTrue(any(c[:3] == ["gh", "release", "download"] and "v2.8.3" in c for c in calls_bad))
        self.assertFalse(any(c[0] == "adb" and "install" in c for c in calls_bad))

        self.spy_log.unlink(missing_ok=True)
        self._populate_release(sums_mode="sidecar", corrupt=False)
        ok = self._run([])
        self.assertEqual(ok.returncode, 0, ok.stderr)
        calls_ok = self._read_calls()
        gh_call = next(c for c in calls_ok if c[0] == "gh")
        self.assertNotIn("latest", gh_call)
        self.assertIn("--repo", gh_call)
        self.assertIn("semantic-craft/koe", gh_call)
        self.assertIn("Verified SHA-256", ok.stdout)
        self.assertTrue(any(c[:4] == ["adb", "-s", "192.168.50.167:41259", "install"] and "-r" in c for c in calls_ok))

    def test_mdns_auto_discovery_connects_when_adb_devices_empty(self) -> None:
        self._set_adb_state(
            devices=[],
            mdns=[["adb-67241FDKX003EH-xGltKt", "_adb-tls-connect._tcp", "192.168.50.167:41259"]],
            installed_packages={"com.semanticcraft.koe": {"versionCode": "21", "versionName": "2.8.3"}},
        )
        apk = self.sandbox / "Koe-2.8.3-android-arm64.apk"
        apk.write_bytes(b"PK\x03\x04LOCAL_APK")

        res = self._run(["--apk", str(apk)])
        self.assertEqual(res.returncode, 0, res.stderr)
        calls = self._read_calls()
        connect_idx = calls.index(["adb", "connect", "192.168.50.167:41259"])
        install_idx = next(
            i for i, c in enumerate(calls) if c[:4] == ["adb", "-s", "192.168.50.167:41259", "install"] and "-r" in c
        )
        self.assertLess(connect_idx, install_idx)

        self.spy_log.unlink(missing_ok=True)
        self._set_adb_state(
            devices=[],
            mdns=[
                ["adb-1", "_adb-tls-connect._tcp", "192.168.50.10:40001"],
                ["adb-2", "_adb-tls-connect._tcp", "192.168.50.11:40002"],
            ],
            installed_packages={},
        )
        ambiguous = self._run(["--apk", str(apk)])
        self.assertNotEqual(ambiguous.returncode, 0)
        self.assertIn("--serial", ambiguous.stderr)
        self.assertFalse(any(c[0] == "adb" and "install" in c for c in self._read_calls()))

    def test_signature_mismatch_never_calls_adb_uninstall(self) -> None:
        script_text = INSTALL_ANDROID_SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("$ADB_BIN\" -s \"$SERIAL\" uninstall", script_text)
        self.assertNotIn(" uninstall ", script_text)

        apk = self.sandbox / "Koe-2.8.3-android-arm64.apk"
        apk.write_bytes(b"PK\x03\x04LOCAL_APK")
        for mode in ("sig_mismatch_rc1", "sig_mismatch_rc0"):
            with self.subTest(mode=mode):
                self.spy_log.unlink(missing_ok=True)
                self._set_adb_state(
                    devices=[["192.168.50.167:41259", "device"]],
                    mdns=[],
                    install_mode=mode,
                    installed_packages={},
                )
                res = self._run(["--apk", str(apk)])
                self.assertNotEqual(res.returncode, 0)
                self.assertIn("INSTALL_FAILED_UPDATE_INCOMPATIBLE", res.stderr)
                self.assertIn("--debug", res.stderr)
                calls = self._read_calls()
                self.assertFalse(any(c[0] == "adb" and "uninstall" in c for c in calls), calls)

    def test_debug_mode_targets_debug_package_and_explicit_activity(self) -> None:
        res = self._run(["--debug", "--skip-native", "--launch"])
        self.assertEqual(res.returncode, 0, res.stderr)
        calls = self._read_calls()
        self.assertFalse(any(c[0] == "build-native.sh" for c in calls))
        self.assertTrue(any(c[0] == "gradlew" and "assembleGithubDebug" in c for c in calls))
        self.assertIn(
            ["adb", "-s", "192.168.50.167:41259", "shell", "dumpsys", "package", "com.semanticcraft.koe.debug"],
            calls,
        )
        self.assertIn(
            [
                "adb", "-s", "192.168.50.167:41259", "shell", "am", "start", "-W", "-n",
                "com.semanticcraft.koe.debug/com.semanticcraft.koe.MainActivity",
            ],
            calls,
        )
        self.assertIn("Installed com.semanticcraft.koe.debug", res.stdout)

        self.spy_log.unlink(missing_ok=True)
        bad_pkg = self._run(
            ["--debug", "--skip-build"],
            extra_env={"KOE_TEST_AAPT2_PKG": "com.semanticcraft.koe"},
        )
        self.assertNotEqual(bad_pkg.returncode, 0)
        self.assertIn("package mismatch", bad_pkg.stderr)
        self.assertFalse(any(c[0] == "adb" and "install" in c for c in self._read_calls()))

    def test_dry_run_and_list_devices_perform_no_install(self) -> None:
        self._populate_release(sums_mode="SHA256SUMS.txt", corrupt=False)
        dry = self._run(["--from-release", "latest", "--dry-run", "--launch"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn("Dry run Android install", dry.stdout)
        self.assertIn("Package: com.semanticcraft.koe", dry.stdout)
        self.assertIn("Resolved target: 192.168.50.167:41259", dry.stdout)
        calls = self._read_calls()
        self.assertFalse(any(c[0] == "adb" and "install" in c for c in calls))
        self.assertFalse(any(c[0] == "adb" and "am" in c for c in calls))

        self.spy_log.unlink(missing_ok=True)
        listed = self._run(["--list-devices"])
        self.assertEqual(listed.returncode, 0, listed.stderr)
        self.assertIn("adb devices -l", listed.stdout)
        self.assertIn("adb mdns services", listed.stdout)
        self.assertEqual(
            self._read_calls(),
            [["adb", "devices", "-l"], ["adb", "mdns", "services"]],
        )


if __name__ == "__main__":
    unittest.main()
