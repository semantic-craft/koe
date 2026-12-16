#!/usr/bin/env python3
"""Shared domain model, verification, and Apple tool wrappers for iOS delivery."""
from __future__ import annotations

import argparse
import base64
import binascii
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, replace
import json
import os
from pathlib import Path, PurePosixPath
import plistlib
import re
import stat
import subprocess
import sys
import tempfile
from xml.parsers.expat import ExpatError
import zipfile
import zlib

DEFAULT_BUNDLE_ID = "com.semanticcraft.koe.ios"
DEFAULT_PREFERRED_DEVICE = "Hermes Pro"
MAX_IPA_ENTRIES = 10_000
MAX_IPA_TOTAL_BYTES = 1024 * 1024 * 1024
IPA_COPY_CHUNK_BYTES = 256 * 1024

MACHO_MAGICS = frozenset(
    {
        b"\xfe\xed\xfa\xce",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"\xbe\xba\xfe\xca",
        b"\xca\xfe\xba\xbf",
        b"\xbf\xba\xfe\xca",
    }
)

ASC_KEY_ID_RE = re.compile(r"^[A-Za-z0-9]{6,20}$")
ASC_ISSUER_ID_RE = re.compile(
    r"^(?:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}|[A-Za-z0-9]{6,20})$"
)
TEAM_ID_RE = re.compile(r"^[A-Za-z0-9]{6,20}$")
VERSION_STR_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$")
PEM_BEGIN = "-----BEGIN PRIVATE KEY-----"
PEM_END = "-----END PRIVATE KEY-----"


class DeliveryError(RuntimeError):
    """Raised when iOS delivery inputs, artifacts, or devices fail validation."""


@dataclass(frozen=True)
class IosDevice:
    identifier: str
    udid: str
    name: str
    platform: str
    reality: str
    pairing_state: str
    tunnel_state: str
    transport_type: str | None
    os_version: str
    marketing_name: str
    developer_mode: str | None

    def to_selected_dict(self) -> dict[str, str | None]:
        return {
            "identifier": self.identifier,
            "udid": self.udid,
            "name": self.name,
            "marketingName": self.marketing_name,
            "osVersion": self.os_version,
            "transportType": self.transport_type,
            "tunnelState": self.tunnel_state,
            "developerMode": self.developer_mode,
        }


@dataclass(frozen=True)
class IosAppMetadata:
    bundle_id: str
    executable: str
    short_version: str
    build_number: str
    non_exempt_encryption: bool | None
    app_path: Path

    def to_dict(self) -> dict[str, object]:
        return {
            "bundleId": self.bundle_id,
            "executable": self.executable,
            "shortVersion": self.short_version,
            "buildNumber": self.build_number,
            "nonExemptEncryption": self.non_exempt_encryption,
            "appPath": str(self.app_path),
        }


def _opt_str(value: object) -> str | None:
    if value is None:
        return None
    text = str(value)
    return text if text else None


def _require_dict(value: object, context: str) -> dict[str, object]:
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise DeliveryError(f"expected JSON object for {context}")
    return value


def parse_devices_payload(payload: object) -> list[IosDevice]:
    root = _require_dict(payload, "devicectl output")
    result = _require_dict(root.get("result"), "devicectl result")
    raw_devices = result.get("devices")
    if not isinstance(raw_devices, list):
        raise DeliveryError("devicectl result.devices must be a JSON array")

    devices: list[IosDevice] = []
    for idx, entry in enumerate(raw_devices):
        if not isinstance(entry, dict):
            raise DeliveryError(f"devicectl result.devices[{idx}] must be a JSON object")
        hw = _require_dict(entry.get("hardwareProperties"), f"devices[{idx}].hardwareProperties")
        dev = _require_dict(entry.get("deviceProperties"), f"devices[{idx}].deviceProperties")
        conn = _require_dict(entry.get("connectionProperties"), f"devices[{idx}].connectionProperties")
        devices.append(
            IosDevice(
                identifier=str(entry.get("identifier") or ""),
                udid=str(hw.get("udid") or ""),
                name=str(dev.get("name") or ""),
                platform=str(hw.get("platform") or ""),
                reality=str(hw.get("reality") or ""),
                pairing_state=str(conn.get("pairingState") or ""),
                tunnel_state=str(conn.get("tunnelState") or ""),
                transport_type=_opt_str(conn.get("transportType")),
                os_version=str(dev.get("osVersionNumber") or ""),
                marketing_name=str(hw.get("marketingName") or ""),
                developer_mode=_opt_str(dev.get("developerModeStatus")),
            )
        )
    return devices


def load_devices_json(devices_json: Path) -> list[IosDevice]:
    try:
        raw = devices_json.read_text(encoding="utf-8")
        payload = json.loads(raw)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise DeliveryError(f"failed reading devicectl devices JSON {devices_json}: {exc}") from exc
    return parse_devices_payload(payload)


def filter_physical_ios_devices(devices: Sequence[IosDevice]) -> list[IosDevice]:
    return [
        dev
        for dev in devices
        if dev.reality.strip().lower() == "physical" and dev.platform.strip().lower() == "ios"
    ]


def format_devices_table(devices: Sequence[IosDevice]) -> str:
    if not devices:
        return "No physical iOS devices found."
    headers = ("NAME", "UDID", "DEVICE", "IOS", "TRANSPORT", "TUNNEL", "PAIRING")
    rows = [
        (
            dev.name or "-",
            dev.udid or dev.identifier or "-",
            dev.marketing_name or "-",
            dev.os_version or "-",
            dev.transport_type or "-",
            dev.tunnel_state or "-",
            dev.pairing_state or "-",
        )
        for dev in devices
    ]
    widths = [max(len(headers[i]), *(len(row[i]) for row in rows)) for i in range(len(headers))]
    lines = ["  ".join(headers[i].ljust(widths[i]) for i in range(len(headers)))]
    for row in rows:
        lines.append("  ".join(row[i].ljust(widths[i]) for i in range(len(headers))))
    return "\n".join(lines)


def _match_requested_device(physical: Sequence[IosDevice], requested: str) -> list[IosDevice]:
    stripped = requested.strip()
    if not stripped:
        raise DeliveryError("--device selector must not be empty")
    lowered = stripped.lower()
    folded = stripped.casefold()

    tiers = (
        [d for d in physical if d.udid and d.udid.strip().lower() == lowered],
        [d for d in physical if d.identifier and d.identifier.strip().lower() == lowered],
        [d for d in physical if d.name == requested],
        [d for d in physical if d.name.strip().casefold() == folded],
    )
    for matches in tiers:
        if matches:
            return matches
    return []


def select_ios_device(
    devices: Sequence[IosDevice],
    *,
    requested: str | None = None,
    preferred_name: str = DEFAULT_PREFERRED_DEVICE,
    allow_missing: bool = False,
) -> IosDevice | None:
    physical = filter_physical_ios_devices(devices)
    if requested is not None:
        matches = _match_requested_device(physical, requested)
        if not matches:
            raise DeliveryError(
                f"requested iOS device {requested!r} not found.\n"
                f"Physical iOS devices:\n{format_devices_table(physical)}"
            )
        if len(matches) > 1:
            raise DeliveryError(
                f"requested iOS device {requested!r} is ambiguous ({len(matches)} matches):\n"
                f"{format_devices_table(matches)}"
            )
        chosen = matches[0]
        if chosen.pairing_state.strip().lower() != "paired":
            raise DeliveryError(
                f"device {chosen.name!r} ({chosen.udid or chosen.identifier}) is not paired "
                f"(pairingState={chosen.pairing_state!r}).\n{format_devices_table(physical)}"
            )
        if chosen.tunnel_state.strip().lower() == "unavailable":
            raise DeliveryError(
                f"device {chosen.name!r} ({chosen.udid or chosen.identifier}) is unavailable "
                f"(tunnelState={chosen.tunnel_state!r}).\n{format_devices_table(physical)}"
            )
        return chosen

    eligible = [
        dev
        for dev in physical
        if dev.pairing_state.strip().lower() == "paired"
        and dev.tunnel_state.strip().lower() != "unavailable"
    ]
    if not eligible:
        if allow_missing:
            return None
        raise DeliveryError(
            "no paired, reachable physical iOS device found.\n"
            f"Physical iOS devices:\n{format_devices_table(physical)}"
        )
    if len(eligible) == 1:
        return eligible[0]

    wired = [dev for dev in eligible if (dev.transport_type or "").strip().lower() == "wired"]
    if len(wired) == 1:
        return wired[0]

    pref_stripped = preferred_name.strip()
    if pref_stripped:
        exact_pref = [dev for dev in eligible if dev.name == preferred_name]
        if len(exact_pref) == 1:
            return exact_pref[0]
        if not exact_pref:
            folded_pref = [dev for dev in eligible if dev.name.strip().casefold() == pref_stripped.casefold()]
            if len(folded_pref) == 1:
                return folded_pref[0]

    raise DeliveryError(
        "multiple reachable physical iOS devices found; pass --device <name|udid>:\n"
        f"{format_devices_table(eligible)}"
    )


def _run_tool(cmd: Sequence[str], *, tool_label: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            list(cmd),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        raise DeliveryError(f"failed to invoke {tool_label} ({cmd[0]}): {exc}") from exc


def _check_macho_and_linkage(
    exe_path: Path,
    *,
    repo_root: Path,
    require_macho: bool,
    lipo_bin: str,
    otool_bin: str,
) -> None:
    try:
        with exe_path.open("rb") as fh:
            header = fh.read(4)
    except OSError as exc:
        raise DeliveryError(f"failed reading executable {exe_path}: {exc}") from exc

    if header not in MACHO_MAGICS:
        if require_macho:
            raise DeliveryError(f"expected Mach-O executable at {exe_path}")
        return

    lipo_proc = _run_tool([lipo_bin, "-info", str(exe_path)], tool_label="lipo")
    lipo_out = f"{lipo_proc.stdout}\n{lipo_proc.stderr}".strip()
    if lipo_proc.returncode != 0:
        raise DeliveryError(f"lipo -info failed for {exe_path}: {lipo_out}")
    if not re.search(r"\barm64\b", lipo_out):
        raise DeliveryError(f"iOS executable {exe_path} is missing arm64 architecture: {lipo_out}")

    otool_proc = _run_tool([otool_bin, "-L", str(exe_path)], tool_label="otool")
    if otool_proc.returncode != 0:
        detail = (otool_proc.stderr or otool_proc.stdout).strip()
        raise DeliveryError(f"otool -L failed for {exe_path}: {detail}")

    target_prefixes = (
        f"{str(repo_root).rstrip('/')}/target/",
        f"{str(repo_root.resolve()).rstrip('/')}/target/",
    )
    offenders: list[str] = []
    for raw_line in otool_proc.stdout.splitlines():
        if not raw_line[:1].isspace():
            continue
        dylib_path = raw_line.strip().rsplit(" (", 1)[0].strip()
        if not dylib_path:
            continue
        if (
            "libkoe_host_api" in dylib_path
            or any(dylib_path.startswith(prefix) for prefix in target_prefixes)
            or "/target/debug/" in dylib_path
            or "/target/release/" in dylib_path
            or "/target/ios/" in dylib_path
        ):
            offenders.append(dylib_path)

    if offenders:
        joined = "\n  - ".join(offenders)
        raise DeliveryError(
            "Koe iOS binary must statically link libkoe_host_api.a; "
            f"forbidden dynamic dependencies found:\n  - {joined}"
        )


def _check_codesign(
    app_path: Path,
    *,
    codesign_bin: str,
    bundle_id: str,
    team_id: str | None,
) -> None:
    verify_proc = _run_tool(
        [codesign_bin, "--verify", "--deep", "--strict", str(app_path)],
        tool_label="codesign",
    )
    if verify_proc.returncode != 0:
        detail = (verify_proc.stderr or verify_proc.stdout).strip()
        raise DeliveryError(f"codesign --verify --deep --strict failed for {app_path}: {detail}")

    info_proc = _run_tool([codesign_bin, "-dvvv", str(app_path)], tool_label="codesign")
    details = f"{info_proc.stdout}\n{info_proc.stderr}"
    if info_proc.returncode != 0:
        raise DeliveryError(f"codesign -dvvv failed for {app_path}: {details.strip()}")

    if re.search(r"^Signature=adhoc\b", details, re.M):
        raise DeliveryError(f"ad-hoc code signature is forbidden for iOS delivery: {app_path}")
    if not re.search(r"^Authority=\S", details, re.M):
        raise DeliveryError(f"signed bundle missing Authority metadata: {app_path}")

    ident_match = re.search(r"^Identifier=(.+)$", details, re.M)
    if not ident_match:
        raise DeliveryError(f"signed bundle missing Identifier metadata: {app_path}")
    actual_ident = ident_match.group(1).strip()
    if actual_ident != bundle_id:
        raise DeliveryError(
            f"signed bundle Identifier mismatch: expected {bundle_id!r}, got {actual_ident!r}"
        )

    team_match = re.search(r"^TeamIdentifier=(.+)$", details, re.M)
    if not team_match:
        if team_id:
            raise DeliveryError(f"signed bundle missing TeamIdentifier metadata: {app_path}")
        return
    actual_team = team_match.group(1).strip()
    if not actual_team or actual_team.lower() == "not set":
        raise DeliveryError(f"signed bundle has unset TeamIdentifier: {app_path}")
    if team_id and actual_team != team_id:
        raise DeliveryError(
            f"bundle TeamIdentifier mismatch: expected {team_id!r}, got {actual_team!r}"
        )


def _non_empty_plist_str(plist: Mapping[str, object], key: str, source: Path) -> str:
    val = plist.get(key)
    if not isinstance(val, str) or not val.strip():
        raise DeliveryError(f"{source} missing non-empty string key {key}")
    return val.strip()


def verify_ios_app_bundle(
    app_path: Path,
    *,
    repo_root: Path,
    bundle_id: str = DEFAULT_BUNDLE_ID,
    team_id: str | None = None,
    require_macho: bool = False,
    require_non_exempt_false: bool = False,
    require_provisioning_profile: bool = False,
    codesign_bin: str | None = None,
    otool_bin: str | None = None,
    lipo_bin: str | None = None,
) -> IosAppMetadata:
    if app_path.is_symlink():
        raise DeliveryError(f"app bundle must not be a symlink: {app_path}")
    if not app_path.is_dir():
        raise DeliveryError(f"app bundle directory missing: {app_path}")

    info_plist = app_path / "Info.plist"
    if info_plist.is_symlink():
        raise DeliveryError(f"Info.plist must not be a symlink: {info_plist}")
    if not info_plist.is_file():
        raise DeliveryError(f"Info.plist missing in {app_path}")

    try:
        with info_plist.open("rb") as fh:
            plist = plistlib.load(fh)
    except (OSError, plistlib.InvalidFileException, ExpatError, ValueError) as exc:
        raise DeliveryError(f"failed reading {info_plist}: {exc}") from exc
    if not isinstance(plist, dict):
        raise DeliveryError(f"Info.plist must be a dictionary: {info_plist}")

    actual_bundle_id = _non_empty_plist_str(plist, "CFBundleIdentifier", info_plist)
    if actual_bundle_id != bundle_id:
        raise DeliveryError(
            f"CFBundleIdentifier mismatch: expected {bundle_id!r}, got {actual_bundle_id!r}"
        )

    executable = _non_empty_plist_str(plist, "CFBundleExecutable", info_plist)
    if "/" in executable or "\\" in executable or "\x00" in executable or executable in (".", ".."):
        raise DeliveryError(f"invalid CFBundleExecutable {executable!r} in {info_plist}")
    short_version = _non_empty_plist_str(plist, "CFBundleShortVersionString", info_plist)
    build_number = _non_empty_plist_str(plist, "CFBundleVersion", info_plist)
    if not VERSION_STR_RE.fullmatch(short_version) or ".." in short_version:
        raise DeliveryError(
            f"invalid CFBundleShortVersionString {short_version!r} in {info_plist}"
        )
    if not VERSION_STR_RE.fullmatch(build_number) or ".." in build_number:
        raise DeliveryError(f"invalid CFBundleVersion {build_number!r} in {info_plist}")

    raw_non_exempt = plist.get("ITSAppUsesNonExemptEncryption")
    if raw_non_exempt is not None and not isinstance(raw_non_exempt, bool):
        raise DeliveryError(f"ITSAppUsesNonExemptEncryption must be boolean in {info_plist}")
    if require_non_exempt_false and raw_non_exempt is not False:
        raise DeliveryError(
            f"ITSAppUsesNonExemptEncryption must be false in {info_plist} for TestFlight"
        )

    exe_path = app_path / executable
    if exe_path.is_symlink():
        raise DeliveryError(f"main executable must not be a symlink: {exe_path}")
    if not exe_path.is_file():
        raise DeliveryError(f"main executable missing at {exe_path}")

    if require_provisioning_profile:
        prov_path = app_path / "embedded.mobileprovision"
        if prov_path.is_symlink() or not prov_path.is_file():
            raise DeliveryError(
                f"embedded.mobileprovision must be a regular non-symlink file: {prov_path}"
            )

    _check_macho_and_linkage(
        exe_path,
        repo_root=repo_root,
        require_macho=require_macho,
        lipo_bin=lipo_bin or os.environ.get("KOE_LIPO_BIN") or "lipo",
        otool_bin=otool_bin or os.environ.get("KOE_OTOOL_BIN") or "otool",
    )
    _check_codesign(
        app_path,
        codesign_bin=codesign_bin or os.environ.get("KOE_CODESIGN_BIN") or "codesign",
        bundle_id=actual_bundle_id,
        team_id=team_id,
    )

    return IosAppMetadata(
        bundle_id=actual_bundle_id,
        executable=executable,
        short_version=short_version,
        build_number=build_number,
        non_exempt_encryption=raw_non_exempt,
        app_path=app_path,
    )


def _validate_zip_entry(info: zipfile.ZipInfo) -> PurePosixPath:
    name = info.filename
    if not name or "\x00" in name or "\\" in name or name.startswith("/"):
        raise DeliveryError(f"unsafe zip entry path in .ipa: {name!r}")
    if len(name) >= 2 and name[1] == ":" and name[0].isalpha():
        raise DeliveryError(f"unsafe drive-prefixed zip entry path in .ipa: {name!r}")
    posix = PurePosixPath(name)
    if ".." in posix.parts:
        raise DeliveryError(f"zip-slip traversal entry forbidden in .ipa: {name!r}")
    unix_mode = info.external_attr >> 16
    if stat.S_ISLNK(unix_mode):
        raise DeliveryError(f"symlink entry forbidden in .ipa: {name!r}")
    mode_type = stat.S_IFMT(unix_mode)
    if mode_type not in (0, stat.S_IFREG, stat.S_IFDIR):
        raise DeliveryError(f"unsupported file type in .ipa zip entry: {name!r}")
    return posix


def _extract_safe_ipa(
    zf: zipfile.ZipFile,
    dest_root: Path,
    *,
    max_entries: int = MAX_IPA_ENTRIES,
    max_total_bytes: int = MAX_IPA_TOTAL_BYTES,
) -> None:
    resolved_root = dest_root.resolve()
    entries = zf.infolist()
    if len(entries) > max_entries:
        raise DeliveryError(
            f".ipa archive exceeds maximum entry limit ({len(entries)} > {max_entries})"
        )
    total_written = 0
    for info in entries:
        rel = _validate_zip_entry(info)
        if not rel.parts:
            continue
        target = dest_root.joinpath(*rel.parts)
        resolved_target = target.resolve()
        if not resolved_target.is_relative_to(resolved_root):
            raise DeliveryError(f"zip entry escapes extraction directory: {info.filename!r}")
        if info.is_dir():
            if target.is_symlink():
                raise DeliveryError(f"symlink collision extracting directory: {info.filename!r}")
            target.mkdir(parents=True, exist_ok=True)
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.parent.is_symlink() or target.is_symlink():
            raise DeliveryError(f"symlink collision extracting file: {info.filename!r}")
        perm = ((info.external_attr >> 16) & 0o777) | 0o600
        fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, perm)
        try:
            with os.fdopen(fd, "wb") as out_fh, zf.open(info, "r") as in_fh:
                while True:
                    chunk = in_fh.read(IPA_COPY_CHUNK_BYTES)
                    if not chunk:
                        break
                    total_written += len(chunk)
                    if total_written > max_total_bytes:
                        raise DeliveryError(
                            f".ipa archive exceeds maximum extracted size ({max_total_bytes} bytes)"
                        )
                    out_fh.write(chunk)
        except (OSError, RuntimeError, NotImplementedError, EOFError, zlib.error, zipfile.BadZipFile) as exc:
            if isinstance(exc, DeliveryError):
                raise
            raise DeliveryError(f"failed extracting {info.filename!r}: {exc}") from exc


def verify_ios_ipa(
    ipa_path: Path,
    *,
    repo_root: Path,
    bundle_id: str = DEFAULT_BUNDLE_ID,
    team_id: str | None = None,
    require_macho: bool = False,
    codesign_bin: str | None = None,
    otool_bin: str | None = None,
    lipo_bin: str | None = None,
) -> IosAppMetadata:
    if ipa_path.is_symlink():
        raise DeliveryError(f".ipa path must not be a symlink: {ipa_path}")
    if not ipa_path.is_file():
        raise DeliveryError(f".ipa file missing: {ipa_path}")

    with tempfile.TemporaryDirectory(prefix="koe-ipa-verify-") as tmp_dir:
        tmp_root = Path(tmp_dir)
        os.chmod(tmp_root, 0o700)
        try:
            with zipfile.ZipFile(ipa_path, "r") as zf:
                _extract_safe_ipa(zf, tmp_root)
        except (
            OSError,
            zipfile.BadZipFile,
            zipfile.LargeZipFile,
            ValueError,
            RuntimeError,
            NotImplementedError,
            EOFError,
            zlib.error,
        ) as exc:
            if isinstance(exc, DeliveryError):
                raise
            raise DeliveryError(f"invalid .ipa archive {ipa_path}: {exc}") from exc

        payload_dir = tmp_root / "Payload"
        if payload_dir.is_symlink() or not payload_dir.is_dir():
            raise DeliveryError(f".ipa missing Payload directory: {ipa_path}")
        apps = [p for p in payload_dir.iterdir() if p.name.endswith(".app")]
        if len(apps) != 1:
            raise DeliveryError(
                f".ipa must contain exactly one Payload/*.app bundle, found {len(apps)}"
            )
        app_bundle = apps[0]
        meta = verify_ios_app_bundle(
            app_bundle,
            repo_root=repo_root,
            bundle_id=bundle_id,
            team_id=team_id,
            require_macho=require_macho,
            require_non_exempt_false=True,
            require_provisioning_profile=True,
            codesign_bin=codesign_bin,
            otool_bin=otool_bin,
            lipo_bin=lipo_bin,
        )
        return replace(meta, app_path=ipa_path)


def parse_installed_app(
    apps_json: Path,
    *,
    bundle_id: str = DEFAULT_BUNDLE_ID,
    expected_version: str | None = None,
    expected_build: str | None = None,
) -> dict[str, str]:
    try:
        payload = json.loads(apps_json.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise DeliveryError(f"failed reading installed apps JSON {apps_json}: {exc}") from exc

    root = _require_dict(payload, "devicectl apps output")
    result = _require_dict(root.get("result"), "devicectl apps result")
    raw_apps = result.get("apps")
    if not isinstance(raw_apps, list):
        raise DeliveryError("devicectl apps result.apps must be a JSON array")

    matches = [
        item
        for item in raw_apps
        if isinstance(item, dict) and item.get("bundleIdentifier") == bundle_id
    ]
    if not matches:
        raise DeliveryError(f"app {bundle_id!r} not found in installed device apps")
    if len(matches) > 1:
        raise DeliveryError(f"multiple installed entries found for {bundle_id!r}")

    app = matches[0]
    version = str(app.get("version") or "")
    bundle_version = str(app.get("bundleVersion") or "")
    name = str(app.get("name") or "")

    if expected_version and version != expected_version:
        raise DeliveryError(
            f"installed app version mismatch: expected {expected_version!r}, got {version!r}"
        )
    if expected_build and bundle_version != expected_build:
        raise DeliveryError(
            f"installed app build mismatch: expected {expected_build!r}, got {bundle_version!r}"
        )

    return {
        "name": name,
        "bundleIdentifier": bundle_id,
        "version": version,
        "bundleVersion": bundle_version,
    }


def write_export_options(output_path: Path, *, team_id: str, internal_only: bool = False) -> Path:
    cleaned_team = team_id.strip()
    if not TEAM_ID_RE.fullmatch(cleaned_team):
        raise DeliveryError(f"invalid Apple team ID format: {team_id!r}")
    if output_path.is_symlink():
        raise DeliveryError(f"exportOptions path must not be a symlink: {output_path}")

    payload: dict[str, object] = {
        "method": "app-store-connect",
        "destination": "export",
        "signingStyle": "automatic",
        "teamID": cleaned_team,
        "uploadSymbols": True,
        "stripSwiftSymbols": True,
        "manageAppVersionAndBuildNumber": False,
    }
    if internal_only:
        payload["testFlightInternalTestingOnly"] = True

    try:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        with output_path.open("wb") as fh:
            plistlib.dump(payload, fh)
    except OSError as exc:
        raise DeliveryError(f"failed writing exportOptions plist {output_path}: {exc}") from exc
    return output_path


def materialize_asc_key(output_dir: Path, environ: Mapping[str, str] | None = None) -> Path:
    env = os.environ if environ is None else environ
    issuer_id = env.get("ASC_ISSUER_ID", "").strip()
    key_id = env.get("ASC_KEY_ID", "").strip()
    private_b64 = env.get("ASC_PRIVATE_KEY_B64", "").strip()

    if not issuer_id:
        raise DeliveryError("missing required environment variable: ASC_ISSUER_ID")
    if not key_id:
        raise DeliveryError("missing required environment variable: ASC_KEY_ID")
    if not private_b64:
        raise DeliveryError("missing required environment variable: ASC_PRIVATE_KEY_B64")

    if not ASC_ISSUER_ID_RE.fullmatch(issuer_id):
        raise DeliveryError("invalid ASC_ISSUER_ID format")
    if not ASC_KEY_ID_RE.fullmatch(key_id):
        raise DeliveryError("invalid ASC_KEY_ID format")

    compact_b64 = "".join(private_b64.split())
    if not compact_b64:
        raise DeliveryError("missing required environment variable: ASC_PRIVATE_KEY_B64")

    try:
        decoded = base64.b64decode(compact_b64, validate=True)
    except (binascii.Error, ValueError):
        raise DeliveryError("ASC_PRIVATE_KEY_B64 is not valid base64") from None

    try:
        pem_text = decoded.decode("utf-8").replace("\r\n", "\n")
    except UnicodeDecodeError:
        raise DeliveryError("ASC_PRIVATE_KEY_B64 decoded content is not valid UTF-8") from None

    begin_idx = pem_text.find(PEM_BEGIN)
    end_idx = pem_text.find(PEM_END)
    if begin_idx < 0 or end_idx <= begin_idx:
        raise DeliveryError("ASC_PRIVATE_KEY_B64 does not contain a PKCS#8 PEM private key")
    pem_body = pem_text[begin_idx + len(PEM_BEGIN) : end_idx].strip()
    if not pem_body:
        raise DeliveryError("ASC_PRIVATE_KEY_B64 contains an empty PEM private key")
    if not pem_text.endswith("\n"):
        pem_text += "\n"

    if output_dir.is_symlink():
        raise DeliveryError(f"ASC key output directory must not be a symlink: {output_dir}")
    try:
        output_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        if output_dir.is_symlink() or not output_dir.is_dir():
            raise DeliveryError(f"ASC key output path is not a real directory: {output_dir}")
        os.chmod(output_dir, 0o700)
        dir_mode = stat.S_IMODE(output_dir.lstat().st_mode)
        if (dir_mode & 0o077) != 0:
            raise DeliveryError(f"ASC key output directory must be 0700: {output_dir}")
    except OSError as exc:
        raise DeliveryError(f"failed preparing ASC key directory {output_dir}: {exc}") from exc

    key_path = output_dir / f"AuthKey_{key_id}.p8"
    try:
        fd = os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    except OSError as exc:
        raise DeliveryError(f"failed creating ephemeral .p8 file {key_path}: {exc}") from exc

    wrote = False
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(pem_text.encode("utf-8"))
        wrote = True
    except OSError as exc:
        raise DeliveryError(f"failed writing ephemeral .p8 file {key_path}: {exc}") from exc
    finally:
        if not wrote:
            try:
                key_path.unlink(missing_ok=True)
            except OSError:
                pass
    return key_path


def classify_devicectl_error(log_text: str, *, device_name: str | None = None) -> str | None:
    target = device_name.strip() if device_name and device_name.strip() else "the target iOS device"
    lowered = log_text.lower()

    if re.search(r"\b(?:device is locked|passcode|must be unlocked|locked)\b", lowered):
        return f"Unlock {target} (enter passcode) and keep the screen awake, then retry."
    if any(tok in lowered for tok in ("developer mode", "developermode")):
        return (
            f"Enable Developer Mode on {target} "
            "(Settings -> Privacy & Security -> Developer Mode), reboot if prompted, and retry."
        )
    if any(
        tok in lowered
        for tok in ("not paired", "unpaired", "untrusted", "trust this computer", "host is not trusted")
    ):
        return (
            f"Unlock {target}, connect via USB if needed, tap 'Trust This Computer' when prompted, "
            "and verify pairing in Xcode Devices & Simulators."
        )
    if any(
        tok in lowered
        for tok in (
            "unavailable",
            "timed out",
            "timeout",
            "no route to host",
            "cannot connect",
            "disconnected",
            "not connected",
            "offline",
        )
    ):
        return (
            f"Ensure {target} is awake, on the same local network or connected via USB-C cable, "
            "and visible in './scripts/install-ios.sh --list-devices'."
        )
    if any(
        tok in lowered
        for tok in ("provisioning profile", "unable to install", "code signature", "entitlements")
    ):
        return (
            f"Verify Apple signing and provisioning profile for {DEFAULT_BUNDLE_ID} "
            "(or retry with --use-asc-auth / --team-id)."
        )
    return None


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Koe iOS delivery helper")
    sub = parser.add_subparsers(dest="command", required=True)

    p_list = sub.add_parser("list-devices")
    p_list.add_argument("--devices-json", required=True, type=Path)

    p_sel = sub.add_parser("select-device")
    p_sel.add_argument("--devices-json", required=True, type=Path)
    p_sel.add_argument("--requested")
    p_sel.add_argument("--preferred-name", default=DEFAULT_PREFERRED_DEVICE)
    p_sel.add_argument("--allow-missing", action="store_true")

    p_app = sub.add_parser("verify-app")
    p_app.add_argument("--app", required=True, type=Path)
    p_app.add_argument("--repo-root", required=True, type=Path)
    p_app.add_argument("--bundle-id", default=DEFAULT_BUNDLE_ID)
    p_app.add_argument("--team-id")
    p_app.add_argument("--require-macho", action="store_true")
    p_app.add_argument("--require-non-exempt-false", action="store_true")
    p_app.add_argument("--require-provisioning-profile", action="store_true")

    p_ipa = sub.add_parser("verify-ipa")
    p_ipa.add_argument("--ipa", required=True, type=Path)
    p_ipa.add_argument("--repo-root", required=True, type=Path)
    p_ipa.add_argument("--bundle-id", default=DEFAULT_BUNDLE_ID)
    p_ipa.add_argument("--team-id")
    p_ipa.add_argument("--require-macho", action="store_true")

    p_inst = sub.add_parser("parse-installed-app")
    p_inst.add_argument("--apps-json", required=True, type=Path)
    p_inst.add_argument("--bundle-id", default=DEFAULT_BUNDLE_ID)
    p_inst.add_argument("--expected-version")
    p_inst.add_argument("--expected-build")

    p_exp = sub.add_parser("write-export-options")
    p_exp.add_argument("--output", required=True, type=Path)
    p_exp.add_argument("--team-id", required=True)
    p_exp.add_argument("--internal-only", action="store_true")

    p_key = sub.add_parser("materialize-asc-key")
    p_key.add_argument("--output-dir", required=True, type=Path)

    p_cls = sub.add_parser("classify-devicectl-error")
    p_cls.add_argument("--log-file", required=True, type=Path)
    p_cls.add_argument("--device-name")

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)

    try:
        if args.command == "list-devices":
            physical = filter_physical_ios_devices(load_devices_json(args.devices_json))
            print(format_devices_table(physical))
            return 0
        if args.command == "select-device":
            selected = select_ios_device(
                load_devices_json(args.devices_json),
                requested=args.requested,
                preferred_name=args.preferred_name,
                allow_missing=args.allow_missing,
            )
            payload = {"selected": selected.to_selected_dict() if selected is not None else None}
            print(json.dumps(payload))
            return 0
        if args.command == "verify-app":
            meta = verify_ios_app_bundle(
                args.app,
                repo_root=args.repo_root,
                bundle_id=args.bundle_id,
                team_id=args.team_id,
                require_macho=args.require_macho,
                require_non_exempt_false=args.require_non_exempt_false,
                require_provisioning_profile=args.require_provisioning_profile,
            )
            print(json.dumps(meta.to_dict()))
            return 0
        if args.command == "verify-ipa":
            meta = verify_ios_ipa(
                args.ipa,
                repo_root=args.repo_root,
                bundle_id=args.bundle_id,
                team_id=args.team_id,
                require_macho=args.require_macho,
            )
            print(json.dumps(meta.to_dict()))
            return 0
        if args.command == "parse-installed-app":
            info = parse_installed_app(
                args.apps_json,
                bundle_id=args.bundle_id,
                expected_version=args.expected_version,
                expected_build=args.expected_build,
            )
            print(json.dumps(info))
            return 0
        if args.command == "write-export-options":
            write_export_options(
                args.output,
                team_id=args.team_id,
                internal_only=args.internal_only,
            )
            return 0
        if args.command == "materialize-asc-key":
            key_path = materialize_asc_key(args.output_dir)
            print(str(key_path))
            return 0
        if args.command == "classify-devicectl-error":
            try:
                log_text = args.log_file.read_text(encoding="utf-8", errors="replace")
            except OSError as exc:
                raise DeliveryError(f"failed reading log file {args.log_file}: {exc}") from exc
            hint = classify_devicectl_error(log_text, device_name=args.device_name)
            if hint:
                print(hint)
            return 0
    except DeliveryError as exc:
        sys.stderr.write(f"error: {exc}\n")
        return 1

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
