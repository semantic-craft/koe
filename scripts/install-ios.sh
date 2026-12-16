#!/usr/bin/env bash
set -euo pipefail

ORIG_ARGS=("$@")
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
IOS_DELIVERY_PY="$ROOT/scripts/lib/ios_delivery.py"

TEAM_ID="${TEAM_ID:-LQAVR62TK2}"
BUNDLE_ID="com.semanticcraft.koe.ios"
SCHEME="KoeiOSApp"
CONFIGURATION="Release"
DEFAULT_DEVICE="${KOE_IOS_DEFAULT_DEVICE:-Hermes Pro}"
REQUESTED_DEVICE="${KOE_IOS_DEVICE:-}"
DERIVED_DATA="${KOE_IOS_DERIVED_DATA:-$ROOT/build/ios}"
XCODEPROJ_DIR="${KOE_IOS_PROJECT_DIR:-$ROOT/platforms/ios}"
BUILD_NATIVE_SCRIPT="${KOE_IOS_BUILD_NATIVE_SCRIPT:-$ROOT/platforms/ios/build-native.sh}"

XCODEGEN_BIN="${KOE_XCODEGEN_BIN:-xcodegen}"
XCODEBUILD_BIN="${KOE_XCODEBUILD_BIN:-xcodebuild}"
XCRUN_BIN="${KOE_XCRUN_BIN:-xcrun}"
CODESIGN_BIN="${KOE_CODESIGN_BIN:-codesign}"
OTOOL_BIN="${KOE_OTOOL_BIN:-otool}"
LIPO_BIN="${KOE_LIPO_BIN:-lipo}"
DITTO_BIN="${KOE_DITTO_BIN:-ditto}"
WITH_SECRETS_BIN="${KOE_WITH_SECRETS_BIN:-}"

APP_INPUT=""
SKIP_BUILD=0
SKIP_RUST=0
LAUNCH=0
NO_VERIFY_DEVICE=0
USE_ASC_AUTH=0
DRY_RUN=0
LIST_DEVICES=0

usage() {
  cat <<'EOF'
Usage: scripts/install-ios.sh [options]

Builds, verifies, and installs Koe (com.semanticcraft.koe.ios) onto a physical
iOS device via xcrun devicectl.

Options:
  --device TARGET            Target physical device name, UDID, or CoreDevice UUID
                             (default: auto-select wired or "Hermes Pro")
  --team-id ID               Apple Developer Team ID (default: LQAVR62TK2)
  --configuration CFG        Build configuration: Release or Debug (default: Release)
  --app PATH                 Install an existing .app bundle (skips Rust/Xcode build)
  --skip-build               Reuse existing built .app under DerivedData
  --skip-rust                Skip platforms/ios/build-native.sh device
  --launch                   Launch the app on device after install and verification
  --no-verify-device         Skip post-install version verification via devicectl
  --use-asc-auth             Authenticate xcodebuild via ASC_* secrets (with-secrets)
  --dry-run                  Build/verify and resolve device without installing
  --list-devices             List physical iOS devices seen by devicectl and exit
  -h, --help                 Show this help text
EOF
}

require_arg_value() {
  local flag="$1"
  local remaining="$2"
  local value="${3:-}"
  if [[ "$remaining" -lt 2 || -z "${value// }" ]]; then
    echo "error: $flag requires a non-empty value" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --device)
      require_arg_value "$1" "$#" "${2:-}"
      REQUESTED_DEVICE="$2"
      shift
      ;;
    --team-id)
      require_arg_value "$1" "$#" "${2:-}"
      TEAM_ID="$2"
      shift
      ;;
    --configuration)
      require_arg_value "$1" "$#" "${2:-}"
      CONFIGURATION="$2"
      shift
      ;;
    --app)
      require_arg_value "$1" "$#" "${2:-}"
      APP_INPUT="$2"
      shift
      ;;
    --skip-build)
      SKIP_BUILD=1
      ;;
    --skip-rust)
      SKIP_RUST=1
      ;;
    --launch)
      LAUNCH=1
      ;;
    --no-verify-device)
      NO_VERIFY_DEVICE=1
      ;;
    --use-asc-auth)
      USE_ASC_AUTH=1
      ;;
    --dry-run)
      DRY_RUN=1
      ;;
    --list-devices)
      LIST_DEVICES=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

case "$CONFIGURATION" in
  Release|Debug) ;;
  *)
    echo "error: --configuration must be Release or Debug, got: $CONFIGURATION" >&2
    exit 2
    ;;
esac

if [[ -n "$APP_INPUT" ]]; then
  APP_INPUT="${APP_INPUT%/}"
  if [[ -z "$APP_INPUT" || -L "$APP_INPUT" || ! -d "$APP_INPUT" || "$APP_INPUT" != *.app ]]; then
    echo "error: --app must point to an existing .app directory (not a symlink): $APP_INPUT" >&2
    exit 1
  fi
fi

resolve_tool() {
  local bin="$1"
  local label="$2"
  if [[ "$bin" == */* ]]; then
    if [[ ! -x "$bin" ]]; then
      echo "error: $label not executable at $bin" >&2
      exit 1
    fi
    return 0
  fi
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "error: $label not found in PATH: $bin" >&2
    exit 1
  fi
}

resolve_with_secrets() {
  if [[ -n "$WITH_SECRETS_BIN" ]]; then
    resolve_tool "$WITH_SECRETS_BIN" "with-secrets"
    printf '%s\n' "$WITH_SECRETS_BIN"
    return 0
  fi
  local found=""
  if found="$(command -v with-secrets 2>/dev/null)"; then
    printf '%s\n' "$found"
    return 0
  fi
  if [[ -n "${HOME:-}" && -x "$HOME/.local/bin/with-secrets" ]]; then
    printf '%s\n' "$HOME/.local/bin/with-secrets"
    return 0
  fi
  echo "error: with-secrets not found; install with-secrets or provide ASC_* environment variables" >&2
  exit 1
}

trim_ws() {
  local raw="$1"
  raw="${raw#"${raw%%[![:space:]]*}"}"
  raw="${raw%"${raw##*[![:space:]]}"}"
  printf '%s' "$raw"
}

if [[ "$USE_ASC_AUTH" -eq 1 && "$LIST_DEVICES" -eq 0 ]]; then
  ASC_ISSUER_ID="$(trim_ws "${ASC_ISSUER_ID:-}")"
  ASC_KEY_ID="$(trim_ws "${ASC_KEY_ID:-}")"
  ASC_PRIVATE_KEY_B64="$(trim_ws "${ASC_PRIVATE_KEY_B64:-}")"
  if [[ -z "$ASC_ISSUER_ID" || -z "$ASC_KEY_ID" || -z "$ASC_PRIVATE_KEY_B64" ]]; then
    if [[ "${KOE_IOS_WITH_SECRETS_REEXEC:-0}" == "1" ]]; then
      echo "error: required ASC_* environment variables missing after with-secrets re-exec" >&2
      exit 1
    fi
    ws_bin="$(resolve_with_secrets)"
    export KOE_IOS_WITH_SECRETS_REEXEC=1
    exec "$ws_bin" --keys ASC_ISSUER_ID,ASC_KEY_ID,ASC_PRIVATE_KEY_B64 -- \
      "$0" ${ORIG_ARGS[@]+"${ORIG_ARGS[@]}"}
  fi
  export ASC_ISSUER_ID ASC_KEY_ID ASC_PRIVATE_KEY_B64
fi

[[ -f "$IOS_DELIVERY_PY" ]] || { echo "error: missing helper: $IOS_DELIVERY_PY" >&2; exit 1; }
resolve_tool "$XCRUN_BIN" "xcrun"

TEMP_ROOT="${KOE_IOS_TEMP_DIR:-$(/usr/bin/getconf DARWIN_USER_TEMP_DIR 2>/dev/null || echo "${TMPDIR:-/tmp}")}"
mkdir -p "$TEMP_ROOT"
STAGING="$(mktemp -d "${TEMP_ROOT%/}/koe-ios-install.XXXXXX")"
chmod 700 "$STAGING"
: > "$STAGING/.metadata_never_index"

BUILD_LOCK_DIR=""
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  if [[ -n "${BUILD_LOCK_DIR:-}" && -d "$BUILD_LOCK_DIR" ]]; then
    rm -rf "$BUILD_LOCK_DIR" || true
  fi
  if [[ -n "${STAGING:-}" && -e "$STAGING" ]]; then
    rm -rf "$STAGING" || status=1
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

acquire_build_lock() {
  local lock_parent="${KOE_IOS_LOCK_DIR:-$ROOT/build}"
  mkdir -p "$lock_parent"
  local lock_dir="$lock_parent/.koe-ios-build.lock"
  if mkdir "$lock_dir" 2>/dev/null; then
    printf '%s\n' "$$" > "$lock_dir/pid"
    BUILD_LOCK_DIR="$lock_dir"
    return 0
  fi
  local holder_pid=""
  if [[ -f "$lock_dir/pid" ]]; then
    holder_pid="$(cat "$lock_dir/pid" 2>/dev/null || true)"
  fi
  if [[ -n "$holder_pid" && "$holder_pid" =~ ^[0-9]+$ ]] && kill -0 "$holder_pid" 2>/dev/null; then
    echo "error: another iOS build is in progress (pid $holder_pid, lock: $lock_dir)" >&2
    exit 1
  fi
  rm -rf "$lock_dir"
  if mkdir "$lock_dir" 2>/dev/null; then
    printf '%s\n' "$$" > "$lock_dir/pid"
    BUILD_LOCK_DIR="$lock_dir"
    return 0
  fi
  echo "error: failed acquiring iOS build lock at $lock_dir" >&2
  exit 1
}

if [[ "$LIST_DEVICES" -eq 1 ]]; then
  devices_json="$STAGING/devices.json"
  "$XCRUN_BIN" devicectl list devices --json-output "$devices_json" >/dev/null
  python3 "$IOS_DELIVERY_PY" list-devices --devices-json "$devices_json"
  exit 0
fi

resolve_tool "$DITTO_BIN" "ditto"
export KOE_CODESIGN_BIN="$CODESIGN_BIN"
export KOE_OTOOL_BIN="$OTOOL_BIN"
export KOE_LIPO_BIN="$LIPO_BIN"

ASC_KEY_PATH=""
if [[ "$USE_ASC_AUTH" -eq 1 ]]; then
  asc_dir="$STAGING/asc"
  mkdir -p "$asc_dir"
  chmod 700 "$asc_dir"
  ASC_KEY_PATH="$(python3 "$IOS_DELIVERY_PY" materialize-asc-key --output-dir "$asc_dir")"
fi

SOURCE_APP="$APP_INPUT"
if [[ -z "$SOURCE_APP" ]]; then
  if [[ "$SKIP_BUILD" -eq 0 ]]; then
    acquire_build_lock
    if [[ "$SKIP_RUST" -eq 0 ]]; then
      [[ -x "$BUILD_NATIVE_SCRIPT" ]] || {
        echo "error: missing executable build-native script: $BUILD_NATIVE_SCRIPT" >&2
        exit 1
      }
      "$BUILD_NATIVE_SCRIPT" device
    fi
    resolve_tool "$XCODEGEN_BIN" "xcodegen"
    resolve_tool "$XCODEBUILD_BIN" "xcodebuild"
    "$XCODEGEN_BIN" generate --spec "$ROOT/platforms/ios/project.yml" --project "$XCODEPROJ_DIR"

    xcodebuild_args=(
      -project "$XCODEPROJ_DIR/KoeiOS.xcodeproj"
      -scheme "$SCHEME"
      -configuration "$CONFIGURATION"
      -sdk iphoneos
      -destination "generic/platform=iOS"
      -derivedDataPath "$DERIVED_DATA"
      CODE_SIGN_STYLE=Automatic
      "DEVELOPMENT_TEAM=$TEAM_ID"
      -allowProvisioningUpdates
    )
    if [[ "$USE_ASC_AUTH" -eq 1 ]]; then
      xcodebuild_args+=(
        -authenticationKeyPath "$ASC_KEY_PATH"
        -authenticationKeyID "$ASC_KEY_ID"
        -authenticationKeyIssuerID "$ASC_ISSUER_ID"
      )
    fi
    xcodebuild_args+=(build)
    "$XCODEBUILD_BIN" "${xcodebuild_args[@]}"
  fi
  SOURCE_APP="$DERIVED_DATA/Build/Products/${CONFIGURATION}-iphoneos/Koe.app"
fi

if [[ -L "$SOURCE_APP" || ! -d "$SOURCE_APP" ]]; then
  echo "error: built iOS app bundle missing or symlinked at $SOURCE_APP" >&2
  exit 1
fi

STAGED_APP="$STAGING/Koe.app"
"$DITTO_BIN" "$SOURCE_APP" "$STAGED_APP"

verify_args=(
  verify-app
  --app "$STAGED_APP"
  --repo-root "$ROOT"
  --bundle-id "$BUNDLE_ID"
  --team-id "$TEAM_ID"
)
if [[ "${KOE_IOS_REQUIRE_MACHO:-1}" != "0" ]]; then
  verify_args+=(--require-macho)
fi

verify_json="$(python3 "$IOS_DELIVERY_PY" "${verify_args[@]}")"
APP_VERSION=""
APP_BUILD=""
{
  IFS= read -r -d '' APP_VERSION &&
  IFS= read -r -d '' APP_BUILD
} < <(
  python3 - "$verify_json" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
sys.stdout.write(d["shortVersion"] + "\0" + d["buildNumber"] + "\0")
PY
)

devices_json="$STAGING/devices.json"
"$XCRUN_BIN" devicectl list devices --json-output "$devices_json" >/dev/null

select_args=(
  select-device
  "--devices-json=$devices_json"
  "--preferred-name=$DEFAULT_DEVICE"
)
if [[ -n "$REQUESTED_DEVICE" ]]; then
  select_args+=("--requested=$REQUESTED_DEVICE")
elif [[ "$DRY_RUN" -eq 1 ]]; then
  select_args+=(--allow-missing)
fi

selected_json="$(python3 "$IOS_DELIVERY_PY" "${select_args[@]}")"
DEVICE_ID=""
DEVICE_UDID=""
DEVICE_NAME=""
DEVICE_MARKETING=""
DEVICE_OS=""
DEVICE_TRANSPORT=""
DEVICE_TUNNEL=""
{
  IFS= read -r -d '' DEVICE_ID &&
  IFS= read -r -d '' DEVICE_UDID &&
  IFS= read -r -d '' DEVICE_NAME &&
  IFS= read -r -d '' DEVICE_MARKETING &&
  IFS= read -r -d '' DEVICE_OS &&
  IFS= read -r -d '' DEVICE_TRANSPORT &&
  IFS= read -r -d '' DEVICE_TUNNEL
} < <(
  python3 - "$selected_json" <<'PY'
import json, sys
s = json.loads(sys.argv[1]).get("selected") or {}
fields = (
    s.get("identifier") or "",
    s.get("udid") or "",
    s.get("name") or "",
    s.get("marketingName") or "",
    s.get("osVersion") or "",
    s.get("transportType") or "-",
    s.get("tunnelState") or "",
)
sys.stdout.write("\0".join(fields) + "\0")
PY
)

DEVICE_TARGET="${DEVICE_ID:-$DEVICE_UDID}"

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "Dry run verified iOS bundle: $BUNDLE_ID $APP_VERSION ($APP_BUILD)"
  echo "Source bundle: $SOURCE_APP"
  if [[ -n "$DEVICE_TARGET" ]]; then
    echo "Resolved target: $DEVICE_NAME ($DEVICE_MARKETING, iOS $DEVICE_OS, udid=$DEVICE_UDID, id=$DEVICE_ID, transport=$DEVICE_TRANSPORT, tunnel=$DEVICE_TUNNEL)"
    echo "Planned install: $XCRUN_BIN devicectl device install app --device $DEVICE_TARGET $STAGED_APP"
  else
    echo "Resolved target: none (no paired, reachable physical iOS device connected)"
  fi
  exit 0
fi

[[ -n "$DEVICE_TARGET" ]] || { echo "error: resolved target device has neither identifier nor udid" >&2; exit 1; }

install_log="$STAGING/devicectl-install.log"
install_rc=0
"$XCRUN_BIN" devicectl device install app --device "$DEVICE_TARGET" "$STAGED_APP" >"$install_log" 2>&1 || install_rc=$?
if [[ "$install_rc" -ne 0 ]]; then
  cat "$install_log" >&2
  hint="$(python3 "$IOS_DELIVERY_PY" classify-devicectl-error --log-file "$install_log" --device-name "$DEVICE_NAME" || true)"
  if [[ -n "$hint" ]]; then
    echo "hint: $hint" >&2
  fi
  exit "$install_rc"
fi
cat "$install_log"

if [[ "$NO_VERIFY_DEVICE" -eq 0 ]]; then
  installed_json="$STAGING/installed-apps.json"
  apps_log="$STAGING/devicectl-apps.log"
  apps_rc=0
  "$XCRUN_BIN" devicectl device info apps --device "$DEVICE_TARGET" --bundle-id "$BUNDLE_ID" --json-output "$installed_json" >"$apps_log" 2>&1 || apps_rc=$?
  if [[ "$apps_rc" -ne 0 ]]; then
    cat "$apps_log" >&2
    hint="$(python3 "$IOS_DELIVERY_PY" classify-devicectl-error --log-file "$apps_log" --device-name "$DEVICE_NAME" || true)"
    if [[ -n "$hint" ]]; then
      echo "hint: $hint" >&2
    fi
    exit "$apps_rc"
  fi
  python3 "$IOS_DELIVERY_PY" parse-installed-app \
    --apps-json "$installed_json" \
    --bundle-id "$BUNDLE_ID" \
    --expected-version "$APP_VERSION" \
    --expected-build "$APP_BUILD" >/dev/null
fi

if [[ "$LAUNCH" -eq 1 ]]; then
  launch_log="$STAGING/devicectl-launch.log"
  launch_rc=0
  "$XCRUN_BIN" devicectl device process launch --device "$DEVICE_TARGET" "$BUNDLE_ID" >"$launch_log" 2>&1 || launch_rc=$?
  if [[ "$launch_rc" -ne 0 ]]; then
    cat "$launch_log" >&2
    hint="$(python3 "$IOS_DELIVERY_PY" classify-devicectl-error --log-file "$launch_log" --device-name "$DEVICE_NAME" || true)"
    if [[ -n "$hint" ]]; then
      echo "hint: $hint" >&2
    fi
    exit "$launch_rc"
  fi
  cat "$launch_log"
fi

echo "Installed $BUNDLE_ID $APP_VERSION ($APP_BUILD) on $DEVICE_NAME ($DEVICE_UDID)"
