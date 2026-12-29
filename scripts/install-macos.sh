#!/usr/bin/env bash
set -euo pipefail
export MACOSX_DEPLOYMENT_TARGET=14.0
CALLER_PWD="$(pwd -P)"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
TARGET="${MACOS_INSTALL_PATH:-/Applications/Koe.app}"
APP_NAME="Koe"
SKIP_BUILD=0
SKIP_SELF_CHECK=0
VALIDATE_PATHS_ONLY=0
DUMP_INFO_PLIST=0
DRY_RUN=0
IDENTITY="${MACOS_SIGN_IDENTITY:-}"

usage() {
  echo 'Usage: scripts/install-macos.sh [--skip-build] [--skip-self-check] [--dry-run] [--identity NAME] [--dump-info-plist] [--validate-paths-only]'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1 ;;
    --skip-self-check) SKIP_SELF_CHECK=1 ;;
    --dry-run) DRY_RUN=1 ;;
    --validate-paths-only) VALIDATE_PATHS_ONLY=1 ;;
    --dump-info-plist) DUMP_INFO_PLIST=1 ;;
    --identity) IDENTITY="${2:?--identity requires a certificate name}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
  esac
  shift
done
cd "$ROOT"

write_info_plist() {
  local out="$1"
  cat > "$out" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>Koe</string>
  <key>CFBundleExecutable</key>
  <string>Koe</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIconName</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.anker.ankerRecorder</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Koe</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>2.10.0</string>
  <key>CFBundleVersion</key>
  <string>26</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSBluetoothAlwaysUsageDescription</key>
  <string>Koe 需要蓝牙权限以连接 Soundcore Work D3200 录音豆。</string>
  <key>NSBluetoothPeripheralUsageDescription</key>
  <string>Koe 需要蓝牙外设权限以与 Soundcore Work D3200 录音豆通信。</string>
  <key>NSRemovableVolumesUsageDescription</key>
  <string>Koe 需要读取 DJI 充电仓中的录音，以导入到本机工作区。</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>Koe 需要麦克风权限以进行实时语音同传与本地录音。</string>
  <key>NSAudioCaptureUsageDescription</key>
  <string>Koe 需要音频采集权限以同步录制会议与系统音频。</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Koe 需要语音识别权限以提供端侧离线语音转写。</string>
</dict>
</plist>
PLIST
}

if [[ "$DUMP_INFO_PLIST" -eq 1 ]]; then
  write_info_plist /dev/stdout
  exit 0
fi

SOURCE="${KOE_BUILD_APP:-$ROOT/build/macos/Build/Products/Release/${APP_NAME}.app}"
SIGN_SCRIPT="${KOE_SIGN_SCRIPT:-$ROOT/scripts/sign-macos.sh}"
OTOOL_BIN="${KOE_OTOOL_BIN:-otool}"
OSASCRIPT_BIN="${KOE_OSASCRIPT_BIN:-osascript}"
OPEN_BIN="${KOE_OPEN_BIN:-open}"
QUIT_WAIT_SECONDS="${KOE_QUIT_WAIT_SECONDS:-15}"
LSREGISTER="${KOE_LSREGISTER:-/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister}"
export KOE_LSREGISTER="$LSREGISTER"
WAS_RUNNING=0

if ! { IFS= read -r -d '' TARGET && IFS= read -r -d '' SOURCE; } < <(
  python3 - "$ROOT" "$CALLER_PWD" "$TARGET" "$SOURCE" "${HOME:-}" <<'PY'
import os
from pathlib import Path
import sys

root_arg, caller_pwd_arg, target_arg, source_arg, home_arg = sys.argv[1:6]
sys.path.insert(0, str(Path(root_arg) / "scripts"))
import cleanup_app_registrations as car

try:
    target, source = car.validate_install_paths(
        target_arg, source_arg, root_arg, caller_pwd_arg, home_arg
    )
except ValueError as exc:
    sys.stderr.write(f"error: {exc}\n")
    raise SystemExit(1)

sys.stdout.buffer.write(
    os.fsencode(str(target)) + b"\0" + os.fsencode(str(source)) + b"\0"
)
PY
); then
  exit 1
fi

if [[ "$VALIDATE_PATHS_ONLY" -eq 1 ]]; then
  exit 0
fi

if [[ "$(uname -s)" == "Darwin" && ! -x "$LSREGISTER" ]]; then
  echo "error: lsregister not found or not executable at $LSREGISTER" >&2
  exit 1
fi

# shellcheck source=scripts/lib/macos-signing.sh
source "$ROOT/scripts/lib/macos-signing.sh"

wait_for_target_quit() {
  local wait_raw="${1:-0}"
  python3 - "$ROOT" "$TARGET" "$APP_NAME" "$wait_raw" <<'PY'
from pathlib import Path
import sys
import time

root_arg, target_arg, app_name, wait_raw = sys.argv[1:5]
sys.path.insert(0, str(Path(root_arg) / "scripts"))
import cleanup_app_registrations as car

try:
    wait_seconds = float(wait_raw)
except ValueError as exc:
    sys.stderr.write(f"error: invalid KOE_QUIT_WAIT_SECONDS={wait_raw!r}: {exc}\n")
    raise SystemExit(2)

deadline = time.monotonic() + max(0.0, wait_seconds)
target_path = Path(target_arg)
try:
    while car.has_running_bundle(target_path, app_name):
        if time.monotonic() >= deadline:
            raise SystemExit(1)
        time.sleep(0.05)
except OSError as exc:
    sys.stderr.write(f"error: failed checking running bundle {target_path}: {exc}\n")
    raise SystemExit(2)
PY
}

target_has_active_session() {
  python3 - <<'PY'
import errno
import json
import os
import socket
import stat
import sys

MAX_STATUS_LINE_BYTES = 4 * 1024 * 1024

raw_env = os.environ.get("KOE_BRIDGE_SOCKET")
if raw_env is not None:
    trimmed = raw_env.strip()
    if not trimmed or trimmed == "0" or trimmed.lower() == "off":
        raise SystemExit(0)
    candidates = [trimmed]
else:
    candidates = []
    home = os.environ.get("HOME", "")
    if home:
        container_koe = os.path.join(home, "Library", "Containers", "com.anker.ankerRecorder", "Data", ".koe")
        candidates.append(os.path.join(container_koe, "koe.sock"))
        candidates.append(os.path.join(container_koe, "koe-dev.sock"))
    workspace = os.environ.get("KOE_WORKSPACE", "").strip()
    if workspace:
        candidates.append(os.path.join(workspace, "koe.sock"))

seen = set()
for sock_arg in candidates:
    if not sock_arg or sock_arg in seen:
        continue
    seen.add(sock_arg)
    try:
        st = os.stat(sock_arg)
    except OSError as exc:
        if exc.errno in (errno.ENOENT, errno.ENOTDIR):
            continue
        sys.stderr.write(f"Failed inspecting bridge socket {sock_arg}: {exc}\n")
        raise SystemExit(10)
    if not stat.S_ISSOCK(st.st_mode):
        continue

    conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        conn.settimeout(3.0)
        try:
            conn.connect(sock_arg)
        except OSError as exc:
            if exc.errno in (errno.ENOENT, errno.ECONNREFUSED):
                continue
            sys.stderr.write(f"Failed connecting to live bridge socket {sock_arg}: {exc}\n")
            raise SystemExit(10)

        try:
            conn.sendall(b'{"jsonrpc":"2.0","id":1,"method":"koe/status","params":{}}\n')
            buf = bytearray()
            while b"\n" not in buf and len(buf) <= MAX_STATUS_LINE_BYTES:
                chunk = conn.recv(65536)
                if not chunk:
                    break
                buf.extend(chunk)
        except OSError as exc:
            sys.stderr.write(f"Timed out or failed reading live bridge status from {sock_arg}: {exc}\n")
            raise SystemExit(10)
    finally:
        conn.close()

    if not buf:
        sys.stderr.write(f"Received empty status response from live bridge socket {sock_arg}.\n")
        raise SystemExit(10)
    if b"\n" not in buf and len(buf) > MAX_STATUS_LINE_BYTES:
        sys.stderr.write(f"Bridge status response exceeded {MAX_STATUS_LINE_BYTES} bytes on {sock_arg}.\n")
        raise SystemExit(10)
    try:
        payload = json.loads(bytes(buf).split(b"\n", 1)[0].decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        sys.stderr.write(f"Malformed JSON status from live bridge socket {sock_arg}: {exc}\n")
        raise SystemExit(10)

    result = payload.get("result")
    if not isinstance(result, dict):
        sys.stderr.write(f"Missing result object in bridge status from {sock_arg}.\n")
        raise SystemExit(10)
    device = result.get("device") if isinstance(result.get("device"), dict) else {}
    mic = result.get("microphone") if isinstance(result.get("microphone"), dict) else {}
    dji = result.get("dji") if isinstance(result.get("dji"), dict) else {}
    lifecycle = result.get("lifecycle") if isinstance(result.get("lifecycle"), dict) else {}
    transfer_phase = str(device.get("transferPhase") or "idle").lower()
    mic_phase = str(mic.get("phase") or "idle").lower()
    quit_phase = str(lifecycle.get("quitPhase") or "running").lower()
    volumes = dji.get("volumes") if isinstance(dji.get("volumes"), list) else []
    dji_importing = any(isinstance(v, dict) and bool(v.get("importing")) for v in volumes)
    busy = (
        result.get("activeCapture") is not None
        or bool(device.get("recording"))
        or bool(device.get("busy"))
        or bool(device.get("stopping"))
        or transfer_phase not in ("idle", "failed")
        or mic_phase not in ("idle", "")
        or dji_importing
        or bool(lifecycle.get("keepAwake"))
        or quit_phase in ("draining", "blocked")
    )
    if busy:
        raise SystemExit(10)

raise SystemExit(0)
PY
}

ensure_target_not_running() {
  local wait_rc=0
  wait_for_target_quit 0 || wait_rc=$?
  if [[ "$wait_rc" -eq 0 ]]; then
    return 0
  elif [[ "$wait_rc" -eq 2 ]]; then
    exit 1
  fi
  WAS_RUNNING=1
  local sock_rc=0
  target_has_active_session || sock_rc=$?
  if [[ "$sock_rc" -ne 0 ]]; then
    echo "Quit ${APP_NAME} before installing." >&2
    echo "${APP_NAME} is actively recording or transferring; refused to send quit." >&2
    exit 1
  fi
  local osa_err=""
  local osa_rc=0
  osa_err="$("$OSASCRIPT_BIN" \
    -e 'on run argv' \
    -e 'with timeout of 3 seconds' \
    -e 'if application (item 1 of argv) is running then tell application (item 1 of argv) to quit' \
    -e 'end timeout' \
    -e 'end run' "$TARGET" 2>&1)" || osa_rc=$?
  if [[ "$osa_rc" -ne 0 && "$osa_err" != *"(-1712)"* ]]; then
    [[ -n "$osa_err" ]] && echo "$osa_err" >&2
    echo "Failed sending AppleEvent quit to ${APP_NAME}." >&2
    exit 1
  fi
  wait_rc=0
  wait_for_target_quit "$QUIT_WAIT_SECONDS" || wait_rc=$?
  if [[ "$wait_rc" -eq 0 ]]; then
    return 0
  elif [[ "$wait_rc" -eq 2 ]]; then
    exit 1
  fi
  echo "Quit ${APP_NAME} before installing." >&2
  echo "${APP_NAME} remained running after AppleEvent quit request." >&2
  exit 1
}

atomic_swap_or_move() {
  python3 - "$ROOT" "$1" "$2" <<'PY'
from pathlib import Path
import sys

root_arg, src_arg, dst_arg = sys.argv[1:4]
sys.path.insert(0, str(Path(root_arg) / "scripts"))
import cleanup_app_registrations as car

sys.stdout.write(car.atomic_swap_or_move(Path(src_arg), Path(dst_arg)))
PY
}

verify_static_host_api_link() {
  local binary="$1"
  local require_macho="${2:-0}"
  [[ -f "$binary" ]] || { echo "error: executable missing: $binary" >&2; exit 1; }
  if ! command -v "$OTOOL_BIN" >/dev/null 2>&1; then
    if [[ "$require_macho" -eq 1 && "$(uname -s)" == "Darwin" ]]; then
      echo "error: otool not found: $OTOOL_BIN" >&2
      exit 1
    fi
    return 0
  fi
  python3 - "$OTOOL_BIN" "$ROOT" "$binary" "$require_macho" <<'PY'
from pathlib import Path
import subprocess
import sys

otool_bin, root_arg, binary_arg, require_macho_arg = sys.argv[1:5]
require_macho = require_macho_arg == "1"
binary_path = Path(binary_arg)
with binary_path.open("rb") as fh:
    header = fh.read(4)

macho_magics = {
    b"\xfe\xed\xfa\xce",
    b"\xce\xfa\xed\xfe",
    b"\xfe\xed\xfa\xcf",
    b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
    b"\xbe\xba\xfe\xca",
    b"\xca\xfe\xba\xbf",
    b"\xbf\xba\xfe\xca",
}
if header not in macho_magics:
    if require_macho:
        sys.stderr.write(f"error: expected Mach-O executable at {binary_path}\n")
        raise SystemExit(1)
    raise SystemExit(0)

proc = subprocess.run(
    [otool_bin, "-L", str(binary_path)],
    capture_output=True,
    text=True,
    check=False,
)
if proc.returncode != 0:
    detail = (proc.stderr or proc.stdout).strip()
    sys.stderr.write(f"error: otool -L failed for {binary_path}: {detail}\n")
    raise SystemExit(1)

target_prefixes = (
    f"{root_arg.rstrip('/')}/target/",
    f"{Path(root_arg).resolve()}/target/",
)
offenders: list[str] = []
for raw_line in proc.stdout.splitlines():
    if not raw_line[:1].isspace():
        continue
    dylib_path = raw_line.strip().split(" (", 1)[0].strip()
    if not dylib_path:
        continue
    if (
        "libkoe_host_api" in dylib_path
        or any(dylib_path.startswith(prefix) for prefix in target_prefixes)
        or "/target/debug/" in dylib_path
        or "/target/release/" in dylib_path
    ):
        offenders.append(dylib_path)

if offenders:
    sys.stderr.write(
        "error: Koe must statically link libkoe_host_api.a; "
        "forbidden dynamic dependencies found in LC_LOAD_DYLIB:\n"
    )
    for path in offenders:
        sys.stderr.write(f"  - {path}\n")
    raise SystemExit(1)
PY
}

resolve_cli_link_path() {
  python3 - "$ROOT" "$TARGET" "$APP_NAME" "${KOE_CLI_LINK_PATH:-}" "${HOME:-}" <<'PY'
from pathlib import Path
import sys

root_arg, target_arg, app_name, explicit_link, home_arg = sys.argv[1:6]
if explicit_link:
    sys.stdout.write(explicit_link)
    raise SystemExit(0)

sys.path.insert(0, str(Path(root_arg) / "scripts"))
import cleanup_app_registrations as car

try:
    resolved_home = car.resolve_home_dir(home_arg or None)
except ValueError:
    raise SystemExit(0)

default_targets = {
    f"/Applications/{app_name}.app",
    str(resolved_home / "Applications" / f"{app_name}.app"),
}
if target_arg in default_targets:
    sys.stdout.write(str(resolved_home / ".local" / "bin" / "koe"))
PY
}

manage_cli_symlink() {
  local mode="$1"
  local link_path="$2"
  local cli_target="${3:-}"
  python3 - "$ROOT" "$CALLER_PWD" "$mode" "$link_path" "$cli_target" "${HOME:-}" <<'PY'
import os
from pathlib import Path
import secrets
import sys

root_arg, caller_pwd_arg, mode, link_raw, target_raw, home_arg = sys.argv[1:7]
sys.path.insert(0, str(Path(root_arg) / "scripts"))
import cleanup_app_registrations as car

if not link_raw or "\x00" in link_raw:
    sys.stderr.write(f"error: invalid CLI link path ({link_raw!r})\n")
    raise SystemExit(1)
if ".." in Path(link_raw).parts:
    sys.stderr.write(f"error: CLI link path must not contain '..' ({link_raw})\n")
    raise SystemExit(1)

try:
    resolved_home = car.resolve_home_dir(home_arg or None)
except ValueError as exc:
    sys.stderr.write(f"error: {exc}\n")
    raise SystemExit(1)

if link_raw == "~" or link_raw.startswith("~/"):
    rel = link_raw[1:].lstrip("/")
    if not rel or ".." in Path(rel).parts:
        sys.stderr.write(f"error: invalid CLI link path ({link_raw})\n")
        raise SystemExit(1)
    link_path = resolved_home / Path(rel)
elif link_raw.startswith("~"):
    sys.stderr.write(f"error: CLI link path must not use ~user expansion ({link_raw})\n")
    raise SystemExit(1)
else:
    raw_path = Path(link_raw)
    if raw_path.is_absolute():
        link_path = raw_path
    else:
        pwd_path = Path(caller_pwd_arg)
        if not pwd_path.is_absolute() or ".." in pwd_path.parts:
            sys.stderr.write(f"error: caller working directory must be absolute ({caller_pwd_arg})\n")
            raise SystemExit(1)
        link_path = pwd_path / raw_path

if link_path == Path("/") or not link_path.name or ".." in link_path.parts:
    sys.stderr.write(f"error: invalid CLI link path ({link_raw})\n")
    raise SystemExit(1)

allowed_root_links = frozenset({Path("/tmp"), Path("/var")})
cur = Path(link_path.anchor)
for part in link_path.parent.parts[1:]:
    cur = cur / part
    if cur in allowed_root_links:
        continue
    if cur.is_symlink():
        sys.stderr.write(f"error: refusing to create CLI link under symlinked parent {cur}\n")
        raise SystemExit(1)
    if cur.exists() and not cur.is_dir():
        sys.stderr.write(f"error: parent path is not a directory: {cur}\n")
        raise SystemExit(1)

if os.path.lexists(link_path) and not os.path.islink(link_path):
    sys.stderr.write(
        f"error: refusing to overwrite existing non-symlink at {link_path}; "
        "move or remove it and retry\n"
    )
    raise SystemExit(1)

if mode == "validate":
    raise SystemExit(0)

cli_target = Path(target_raw)
if cli_target.is_symlink() or not cli_target.is_file():
    sys.stderr.write(f"error: bundled CLI binary missing or invalid at {cli_target}\n")
    raise SystemExit(1)

link_path.parent.mkdir(parents=True, exist_ok=True)
if link_path.parent.is_symlink() or not link_path.parent.is_dir():
    sys.stderr.write(f"error: refusing symlinked or non-directory parent {link_path.parent}\n")
    raise SystemExit(1)

tmp_link = link_path.parent / f".{link_path.name}.tmp.{os.getpid()}.{secrets.token_hex(6)}"
replaced = False
try:
    os.symlink(str(cli_target), tmp_link)
    if os.path.lexists(link_path) and not os.path.islink(link_path):
        sys.stderr.write(
            f"error: refusing to overwrite existing non-symlink at {link_path}; "
            "move or remove it and retry\n"
        )
        raise SystemExit(1)
    os.replace(tmp_link, link_path)
    replaced = True
except OSError as exc:
    sys.stderr.write(f"error: failed installing CLI symlink {link_path} -> {cli_target}: {exc}\n")
    raise SystemExit(1)
finally:
    if not replaced:
        try:
            if os.path.lexists(tmp_link):
                os.unlink(tmp_link)
        except OSError:
            pass
PY
}

DARWIN_TEMP="$(/usr/bin/getconf DARWIN_USER_TEMP_DIR 2>/dev/null || echo "${TMPDIR:-/tmp}")"
STAGING="$(mktemp -d "${DARWIN_TEMP%/}/koe-install.XXXXXX")"
TARGET_STAGE=""
ROLLBACK_MODE=""
ACTOOL_OUT=""
cleanup_stage() {
  local status=$?
  trap - EXIT
  set +e
  if [[ -n "${ACTOOL_OUT:-}" && -e "$ACTOOL_OUT" ]]; then
    rm -rf "$ACTOOL_OUT" || status=1
  fi
  if [[ "${ROLLBACK_MODE:-}" == "swap" && -n "${TARGET_STAGE:-}" && -d "$TARGET_STAGE/${APP_NAME}.app" ]]; then
    if atomic_swap_or_move "$TARGET_STAGE/${APP_NAME}.app" "$TARGET" >/dev/null 2>&1; then
      "$LSREGISTER" -f "$TARGET" >/dev/null 2>&1 || true
      if [[ -d "$TARGET_STAGE/${APP_NAME}.app" ]]; then
        "$LSREGISTER" -u "$TARGET_STAGE/${APP_NAME}.app" >/dev/null 2>&1 || true
      fi
      rm -rf "$TARGET_STAGE" || status=1
    else
      echo "rollback failed; previous app retained at $TARGET_STAGE/${APP_NAME}.app" >&2
      status=1
    fi
  elif [[ "${ROLLBACK_MODE:-}" == "new" ]]; then
    "$LSREGISTER" -u "$TARGET" >/dev/null 2>&1 || true
    rm -rf "$TARGET" || true
    if [[ -n "${TARGET_STAGE:-}" && -e "$TARGET_STAGE" ]]; then
      rm -rf "$TARGET_STAGE" || status=1
    fi
  elif [[ -n "${TARGET_STAGE:-}" && -e "$TARGET_STAGE" ]]; then
    if [[ -d "$TARGET_STAGE/${APP_NAME}.app" ]]; then
      "$LSREGISTER" -u "$TARGET_STAGE/${APP_NAME}.app" >/dev/null 2>&1 || true
    fi
    rm -rf "$TARGET_STAGE" || status=1
  fi
  if [[ -n "${STAGING:-}" && -e "$STAGING" ]]; then
    if ! python3 "$ROOT/scripts/cleanup_app_registrations.py" --remove "$STAGING"; then
      echo "cleanup: retained $STAGING; unregister failed or the build is running" >&2
      [[ "$status" != 0 ]] || status=1
    fi
  fi
  exit "$status"
}
trap cleanup_stage EXIT
: > "$STAGING/.metadata_never_index"

CLI_LINK_PATH=""
if [[ "$DRY_RUN" -eq 0 ]]; then
  CLI_LINK_PATH="$(resolve_cli_link_path)"
  if [[ -n "$CLI_LINK_PATH" && ( "$SKIP_BUILD" -eq 0 || -f "$SOURCE/Contents/MacOS/koe-cli" ) ]]; then
    manage_cli_symlink validate "$CLI_LINK_PATH"
  fi
  ensure_target_not_running
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  if [[ "$DRY_RUN" -eq 1 ]]; then
    SOURCE="$STAGING/Build/${APP_NAME}.app"
  fi
  mkdir -p "$ROOT/build"
  : > "$ROOT/build/.metadata_never_index"
  cargo build --manifest-path "$ROOT/Cargo.toml" --package koe-host-api --release --offline \
    || cargo build --manifest-path "$ROOT/Cargo.toml" --package koe-host-api --release
  cargo build --manifest-path "$ROOT/Cargo.toml" --package koe-cli --release --offline \
    || cargo build --manifest-path "$ROOT/Cargo.toml" --package koe-cli --release
  swift build --package-path "$ROOT/platforms/macos" -c release
  verify_static_host_api_link "$ROOT/platforms/macos/.build/release/${APP_NAME}" 1
  rm -rf "$SOURCE"
  mkdir -p "$SOURCE/Contents/MacOS" "$SOURCE/Contents/Resources/product"
  cp "$ROOT/platforms/macos/.build/release/${APP_NAME}" "$SOURCE/Contents/MacOS/${APP_NAME}"
  chmod +x "$SOURCE/Contents/MacOS/${APP_NAME}"
  cp "$ROOT/target/release/koe" "$SOURCE/Contents/MacOS/koe-cli"
  chmod +x "$SOURCE/Contents/MacOS/koe-cli"
  verify_static_host_api_link "$SOURCE/Contents/MacOS/koe-cli" 1
  swift "$ROOT/scripts/generate-app-icons.swift" >/dev/null
  iconutil -c icns "$ROOT/build/macos/AppIcon.iconset" -o "$SOURCE/Contents/Resources/AppIcon.icns"
  ACTOOL_OUT="$(mktemp -d "${TMPDIR:-/tmp}/koe-actool.XXXXXX")"
  xcrun actool "$ROOT/assets/artwork/AppIcon.icon" \
    --compile "$ACTOOL_OUT" \
    --app-icon AppIcon \
    --enable-on-demand-resources NO \
    --development-region zh_CN \
    --target-device mac \
    --minimum-deployment-target 14.0 \
    --platform macosx \
    --output-partial-info-plist "$ACTOOL_OUT/partial.plist" >/dev/null
  cp "$ACTOOL_OUT/Assets.car" "$SOURCE/Contents/Resources/Assets.car"
  rm -rf "$ACTOOL_OUT"
  ACTOOL_OUT=""
  cp "$ROOT/assets/product/"*.webp "$ROOT/assets/product/"*.png "$SOURCE/Contents/Resources/product/"
  printf 'APPL????' > "$SOURCE/Contents/PkgInfo"
  write_info_plist "$SOURCE/Contents/Info.plist"
fi

[[ -d "$SOURCE" ]] || { echo 'Release build missing.' >&2; exit 1; }
if [[ "$DRY_RUN" -eq 0 ]]; then
  "$LSREGISTER" -u "$SOURCE" >/dev/null 2>&1 || true
fi

APP="$STAGING/${APP_NAME}.app"
ditto "$SOURCE" "$APP"
if [[ -L "$APP/Contents" || -L "$APP/Contents/MacOS" || -L "$APP/Contents/Resources" ]]; then
  echo 'error: bundle Contents, Contents/MacOS and Contents/Resources must be real directories, not symlinks.' >&2
  exit 1
fi
if [[ -L "$APP/Contents/MacOS/koe-cli" ]]; then
  echo 'error: bundle Contents/MacOS/koe-cli must not be a symlink.' >&2
  exit 1
fi
verify_static_host_api_link "$APP/Contents/MacOS/${APP_NAME}" 0
if [[ -f "$APP/Contents/MacOS/koe-cli" ]]; then
  verify_static_host_api_link "$APP/Contents/MacOS/koe-cli" 0
fi
LICENSES="$APP/Contents/Resources/Licenses"
rm -rf "$LICENSES"
mkdir -p "$LICENSES/assets"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$LICENSES/"
ditto "$ROOT/assets/licenses" "$LICENSES/assets/licenses"
if [[ -n "$IDENTITY" ]]; then
  "$SIGN_SCRIPT" --identity "$IDENTITY" "$APP"
else
  "$SIGN_SCRIPT" "$APP"
fi

NEXT="$(designated_requirement "$APP")"
if [[ -e "$TARGET" ]]; then
  PREVIOUS="$(designated_requirement "$TARGET")"
  if [[ "$PREVIOUS" == "$NEXT" ]]; then
    echo 'Existing install shares this code requirement; saved Keychain access stays valid.'
  else
    echo 'NOTE: the installed build carries a different code requirement:'
    echo "  installed: $PREVIOUS"
    echo "  new:       $NEXT"
    echo 'The first read of an existing Keychain item needs a one-time authorization in the app.'
  fi
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  "$SIGN_SCRIPT" --verify-only "$APP"
  if [[ "$SKIP_SELF_CHECK" -eq 0 ]]; then
    "$APP/Contents/MacOS/$APP_NAME" --verify-self
    "$APP/Contents/MacOS/$APP_NAME" --smoke-test
  fi
  echo 'Dry run passed; staged bundle verified without touching running app or target.'
  exit 0
fi

mkdir -p "$(dirname "$TARGET")"
TARGET_PARENT="$(cd "$(dirname "$TARGET")" && pwd -P)"
ensure_target_not_running
for orphan_stage in "$TARGET_PARENT"/."${APP_NAME}".stage.*; do
  [[ -e "$orphan_stage" || -L "$orphan_stage" ]] || continue
  if [[ -d "$orphan_stage" && ! -L "$orphan_stage" ]]; then
    for orphan_app in "$orphan_stage"/*.app; do
      if [[ -d "$orphan_app" && ! -L "$orphan_app" ]]; then
        "$LSREGISTER" -u "$orphan_app" >/dev/null 2>&1 || true
      fi
    done
  fi
  rm -rf "$orphan_stage"
done

TARGET_STAGE="$(mktemp -d "$TARGET_PARENT/.${APP_NAME}.stage.XXXXXX")"
: > "$TARGET_STAGE/.metadata_never_index"
ditto "$APP" "$TARGET_STAGE/${APP_NAME}.app"
"$SIGN_SCRIPT" --verify-only "$TARGET_STAGE/${APP_NAME}.app"
if [[ "$SKIP_SELF_CHECK" -eq 0 ]]; then
  "$TARGET_STAGE/${APP_NAME}.app/Contents/MacOS/$APP_NAME" --verify-self
  "$TARGET_STAGE/${APP_NAME}.app/Contents/MacOS/$APP_NAME" --smoke-test
fi

ensure_target_not_running
ROLLBACK_MODE="$(atomic_swap_or_move "$TARGET_STAGE/${APP_NAME}.app" "$TARGET")"

"$SIGN_SCRIPT" --verify-only "$TARGET"
"$LSREGISTER" -f "$TARGET"
if [[ "$SKIP_SELF_CHECK" -eq 0 ]]; then
  "$TARGET/Contents/MacOS/$APP_NAME" --verify-self
  "$TARGET/Contents/MacOS/$APP_NAME" --smoke-test
fi

if [[ -n "$CLI_LINK_PATH" && -f "$TARGET/Contents/MacOS/koe-cli" && ! -L "$TARGET/Contents/MacOS/koe-cli" ]]; then
  manage_cli_symlink install "$CLI_LINK_PATH" "$TARGET/Contents/MacOS/koe-cli"
fi

ROLLBACK_MODE=""
if [[ "$TARGET" == "/Applications/${APP_NAME}.app" || "$TARGET" == "$HOME/Applications/${APP_NAME}.app" ]]; then
  DARWIN_CACHE="$(/usr/bin/getconf DARWIN_USER_CACHE_DIR 2>/dev/null || true)"
  if [[ -n "$DARWIN_CACHE" && -d "$DARWIN_CACHE" ]]; then
    rm -f "${DARWIN_CACHE%/}"/com.apple.dock.iconcache* || true
  fi
fi
if [[ -d "$TARGET_STAGE/${APP_NAME}.app" ]]; then
  "$LSREGISTER" -u "$TARGET_STAGE/${APP_NAME}.app" >/dev/null 2>&1 || true
fi
rm -rf "$TARGET_STAGE"
TARGET_STAGE=""
if [[ "$SOURCE" != "$STAGING"/* ]]; then
  python3 "$ROOT/scripts/cleanup_app_registrations.py" "$SOURCE"
fi
if [[ "$WAS_RUNNING" -eq 1 ]]; then
  "$OPEN_BIN" -n "$TARGET"
fi

echo 'Installed signed macOS Release; existing app data retained.'
