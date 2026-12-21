#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage: platforms/ios/build-native.sh [device|simulator|--device|--simulator] [--release|--debug]

Cross-compiles libkoe_host_api.a (--no-default-features) for iOS arm64
(device: aarch64-apple-ios, simulator: aarch64-apple-ios-sim) and verifies
arm64 architecture and all 19 exported C ABI v2 symbols.

Environment:
  KOE_IOS_CARGO_PROFILE  Cargo profile: release (default) or dev/debug.
                         Explicit --release / --debug flags override this.
                         Device builds strictly require release profile.
USAGE
}

die() {
  printf 'ios build-native error: %s\n' "$*" >&2
  exit 1
}

VARIANT=""
PROFILE_CLI=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    device|--device)
      [[ -z "$VARIANT" ]] || die "variant already specified as '$VARIANT' (unexpected '$1')"
      VARIANT="device"
      ;;
    simulator|--simulator)
      [[ -z "$VARIANT" ]] || die "variant already specified as '$VARIANT' (unexpected '$1')"
      VARIANT="simulator"
      ;;
    --release)
      [[ -z "$PROFILE_CLI" ]] || die "profile flag already specified as '$PROFILE_CLI' (unexpected '$1')"
      PROFILE_CLI="release"
      ;;
    --debug)
      [[ -z "$PROFILE_CLI" ]] || die "profile flag already specified as '$PROFILE_CLI' (unexpected '$1')"
      PROFILE_CLI="dev"
      ;;
    *)
      die "unsupported argument '$1' (expected device|simulator|--device|--simulator|--release|--debug)"
      ;;
  esac
  shift
done

VARIANT="${VARIANT:-simulator}"
case "$VARIANT" in
  device)
    RUST_TARGET="aarch64-apple-ios"
    SDK="iphoneos"
    ;;
  simulator)
    RUST_TARGET="aarch64-apple-ios-sim"
    SDK="iphonesimulator"
    ;;
esac

RAW_PROFILE="${PROFILE_CLI:-${KOE_IOS_CARGO_PROFILE:-release}}"
case "$RAW_PROFILE" in
  release)
    CARGO_PROFILE="release"
    CARGO_PROFILE_DIR="release"
    ;;
  dev|debug)
    CARGO_PROFILE="dev"
    CARGO_PROFILE_DIR="debug"
    ;;
  *)
    die "unsupported cargo profile '$RAW_PROFILE' (expected release or dev)"
    ;;
esac

if [[ "$VARIANT" == "device" && "$CARGO_PROFILE" != "release" ]]; then
  die "device builds strictly require release profile (refused profile='$CARGO_PROFILE')"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel 2>/dev/null || (cd "$SCRIPT_DIR/../.." && pwd))"

export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.0}"
SDK_PATH="$(xcrun --sdk "$SDK" --show-sdk-path)"
CC_BIN="$(xcrun --sdk "$SDK" --find clang)"
CXX_BIN="$(xcrun --sdk "$SDK" --find clang++)"
AR_BIN="$(xcrun --sdk "$SDK" --find ar)"

export SDKROOT="$SDK_PATH"
TARGET_UNDERSCORE="${RUST_TARGET//-/_}"
export "CC_${TARGET_UNDERSCORE}=$CC_BIN"
export "CXX_${TARGET_UNDERSCORE}=$CXX_BIN"
export "AR_${TARGET_UNDERSCORE}=$AR_BIN"
export CARGO_TARGET_DIR="$REPO_ROOT/target/ios-cargo/$VARIANT"

cargo_args=(
  build
  --manifest-path "$REPO_ROOT/Cargo.toml"
  -p koe-host-api
  --no-default-features
  --target "$RUST_TARGET"
  --locked
)
if [[ "$CARGO_PROFILE" == "release" ]]; then
  cargo_args+=(--release)
fi
if [[ "${KOE_CARGO_OFFLINE:-0}" == "1" ]]; then
  cargo_args+=(--offline)
fi

cargo "${cargo_args[@]}"

BUILT_LIB="$CARGO_TARGET_DIR/$RUST_TARGET/$CARGO_PROFILE_DIR/libkoe_host_api.a"
[[ -f "$BUILT_LIB" ]] || die "expected Rust staticlib missing: $BUILT_LIB"

OUTPUT_DIR="$REPO_ROOT/target/ios/$VARIANT"
mkdir -p "$OUTPUT_DIR"
OUTPUT_LIB="$OUTPUT_DIR/libkoe_host_api.a"
rm -f "$OUTPUT_LIB"
cp -c "$BUILT_LIB" "$OUTPUT_LIB" 2>/dev/null || cp "$BUILT_LIB" "$OUTPUT_LIB"

LIPO_INFO="$(lipo -info "$OUTPUT_LIB")"
grep -Eq '\barm64\b' <<< "$LIPO_INFO" || die "expected arm64 slice in $OUTPUT_LIB, got: $LIPO_INFO"

REQUIRED_SYMBOLS=(
  "_koe_host_api_version"
  "_koe_host_session_create"
  "_koe_host_session_create_with_credentials"
  "_koe_host_session_destroy"
  "_koe_host_session_generation"
  "_koe_host_session_snapshot_json"
  "_koe_host_session_export_diagnostics_json"
  "_koe_host_session_dispatch_json"
  "_koe_host_session_ingest_ble"
  "_koe_host_session_ingest_dji_usb"
  "_koe_host_session_ingest_pcm"
  "_koe_host_session_report_playback_progress"
  "_koe_host_session_drain_ble_tx"
  "_koe_host_session_drain_local_asr"
  "_koe_host_session_poll_timers"
  "_koe_host_session_set_wakeup_callback"
  "_koe_host_session_next_timer_delay_ms"
  "_koe_host_bytes_free"
  "_koe_host_string_free"
)

# Skip embedded LLVM bitcode so newer rustc LLVM attributes do not trip Xcode's older Apple LLVM nm.
missing_symbol="$(nm -gU --no-llvm-bc "$OUTPUT_LIB" | awk -v required="${REQUIRED_SYMBOLS[*]}" '
  NF == 3 && $3 ~ /^_koe_host_/ { seen[$3] = 1 }
  END {
    n = split(required, symbols)
    for (i = 1; i <= n; i++) {
      if (!(symbols[i] in seen)) {
        print symbols[i]
        break
      }
    }
  }
')"
[[ -z "$missing_symbol" ]] || die "$OUTPUT_LIB: missing exported symbol '$missing_symbol'"

printf 'ios build-native passed: variant=%s profile=%s target=%s lib=%s (%d symbols, arm64)\n' \
  "$VARIANT" "$CARGO_PROFILE" "$RUST_TARGET" "$OUTPUT_LIB" "${#REQUIRED_SYMBOLS[@]}"
