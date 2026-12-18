#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
ANDROID_DIR="$ROOT/platforms/android"
GRADLE_DIR="${KOE_ANDROID_GRADLE_DIR:-$ANDROID_DIR/gradle-app}"
BUILD_NATIVE_SCRIPT="${KOE_ANDROID_BUILD_NATIVE_SCRIPT:-$ANDROID_DIR/build-native.sh}"
GRADLEW_BIN="${KOE_GRADLEW_BIN:-$GRADLE_DIR/gradlew}"

ADB_BIN="${KOE_ADB_BIN:-}"
GH_BIN="${KOE_GH_BIN:-gh}"
AAPT2_BIN="${KOE_AAPT2_BIN:-}"
APKANALYZER_BIN="${KOE_APKANALYZER_BIN:-}"

REPO="semantic-craft/koe"
RELEASE_TAG="latest"
SOURCE_MODE=""
APK_INPUT=""
REQUESTED_SERIAL="${KOE_ANDROID_SERIAL:-}"

LIST_DEVICES=0
SKIP_NATIVE=0
SKIP_BUILD=0
LAUNCH=0
NO_VERIFY_DEVICE=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: scripts/install-android.sh [options]

Installs Koe onto a physical or wireless Android device via non-destructive
`adb install -r` (never calls `adb uninstall`).

Source modes (mutually exclusive; default: --from-release latest):
  --from-release <tag|latest>  Download signed APK from GitHub Releases and verify SHA-256
  --apk <path.apk>             Install an existing local APK file
  --local-release              Build and sign githubRelease locally (requires KOE_ANDROID_KEYSTORE_*)
  --debug                      Build and install com.semanticcraft.koe.debug side-by-side

Options:
  --repo <owner/repo>          GitHub repository for --from-release (default: semantic-craft/koe)
  --serial <serial>            Target ADB serial or host:port (default: KOE_ANDROID_SERIAL or auto)
  --list-devices               List `adb devices -l` and `adb mdns services` and exit
  --skip-native                Skip platforms/android/build-native.sh arm64-v8a
  --skip-build                 Reuse existing built APK without running native or Gradle builds
  --launch                     Launch MainActivity after install
  --no-verify-device           Skip post-install dumpsys package verification
  --dry-run                    Resolve source and target device without installing
  -h, --help                   Show this help text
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

set_source_mode() {
  local mode="$1"
  if [[ -n "$SOURCE_MODE" ]]; then
    echo "error: conflicting source flags (--from-release, --apk, --local-release, --debug are mutually exclusive)" >&2
    exit 2
  fi
  SOURCE_MODE="$mode"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --from-release)
      require_arg_value "$1" "$#" "${2:-}"
      set_source_mode "release"
      RELEASE_TAG="$2"
      shift
      ;;
    --repo)
      require_arg_value "$1" "$#" "${2:-}"
      REPO="$2"
      shift
      ;;
    --apk)
      require_arg_value "$1" "$#" "${2:-}"
      set_source_mode "apk"
      APK_INPUT="$2"
      shift
      ;;
    --local-release)
      set_source_mode "local-release"
      ;;
    --debug)
      set_source_mode "debug"
      ;;
    --serial)
      require_arg_value "$1" "$#" "${2:-}"
      REQUESTED_SERIAL="$2"
      shift
      ;;
    --list-devices)
      LIST_DEVICES=1
      ;;
    --skip-native)
      SKIP_NATIVE=1
      ;;
    --skip-build)
      SKIP_BUILD=1
      ;;
    --launch)
      LAUNCH=1
      ;;
    --no-verify-device)
      NO_VERIFY_DEVICE=1
      ;;
    --dry-run)
      DRY_RUN=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

if [[ -z "$SOURCE_MODE" ]]; then
  SOURCE_MODE="release"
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

resolve_adb() {
  if [[ -n "$ADB_BIN" ]]; then
    resolve_tool "$ADB_BIN" "adb"
    return 0
  fi
  if command -v adb >/dev/null 2>&1; then
    ADB_BIN="$(command -v adb)"
    return 0
  fi
  local candidate
  for candidate in \
    "${ANDROID_SDK_ROOT:-}/platform-tools/adb" \
    "${ANDROID_HOME:-}/platform-tools/adb" \
    "${HOME:-}/Library/Android/sdk/platform-tools/adb" \
    "${HOME:-}/Android/Sdk/platform-tools/adb"
  do
    if [[ -n "$candidate" && -x "$candidate" ]]; then
      ADB_BIN="$candidate"
      return 0
    fi
  done
  echo "error: adb not found in PATH or Android SDK platform-tools; set KOE_ADB_BIN or install platform-tools" >&2
  exit 1
}

compute_sha256() {
  local file="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  else
    echo "error: neither shasum nor sha256sum found in PATH" >&2
    exit 1
  fi
}

extract_expected_sha256() {
  local checksum_file="$1"
  local target_name="$2"
  local allow_bare="$3"
  local line="" first="" rest="" cleaned=""

  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    [[ -n "${line//[[:space:]]/}" ]] || continue
    read -r first rest <<< "$line"
    if [[ -z "$rest" ]]; then
      if [[ "$allow_bare" -eq 1 ]]; then
        printf '%s\n' "$first" | tr '[:upper:]' '[:lower:]'
        return 0
      fi
      continue
    fi
    cleaned="${rest#\*}"
    cleaned="${cleaned#./}"
    if [[ "$cleaned" == "$target_name" || "$(basename "$cleaned")" == "$target_name" ]]; then
      printf '%s\n' "$first" | tr '[:upper:]' '[:lower:]'
      return 0
    fi
  done < "$checksum_file"
  return 1
}

verify_checksum_file() {
  local checksum_file="$1"
  local apk_name="$2"
  local actual_sha="$3"
  local allow_bare="$4"
  local expected_sha=""

  if ! expected_sha="$(extract_expected_sha256 "$checksum_file" "$apk_name" "$allow_bare")"; then
    return 1
  fi
  if [[ ! "$expected_sha" =~ ^[0-9a-f]{64}$ ]]; then
    echo "error: malformed SHA-256 entry for $apk_name in $(basename "$checksum_file")" >&2
    exit 1
  fi
  if [[ "$actual_sha" != "$expected_sha" ]]; then
    echo "error: SHA-256 mismatch for $apk_name (expected $expected_sha, got $actual_sha)" >&2
    exit 1
  fi
  return 0
}

verify_release_checksums() {
  local apk_path="$1"
  local download_dir="$2"
  local apk_name actual_sha verified=0

  apk_name="$(basename "$apk_path")"
  actual_sha="$(compute_sha256 "$apk_path")"

  if [[ -f "$download_dir/${apk_name}.sha256" ]]; then
    if ! verify_checksum_file "$download_dir/${apk_name}.sha256" "$apk_name" "$actual_sha" 1; then
      echo "error: ${apk_name}.sha256 did not contain a valid digest for $apk_name" >&2
      exit 1
    fi
    verified=1
  fi

  if [[ -f "$download_dir/SHA256SUMS.txt" ]]; then
    if verify_checksum_file "$download_dir/SHA256SUMS.txt" "$apk_name" "$actual_sha" 0; then
      verified=1
    fi
  fi

  if [[ "$verified" -eq 1 ]]; then
    echo "Verified SHA-256 for $apk_name ($actual_sha)"
  else
    echo "warning: no SHA-256 checksum asset found for $apk_name in release" >&2
  fi
}

inspect_apk_package() {
  local apk_path="$1"
  local explicit_aapt2=0
  local explicit_analyzer=0
  local tool="" badging="" pkg=""

  if [[ -n "$AAPT2_BIN" ]]; then
    explicit_aapt2=1
    resolve_tool "$AAPT2_BIN" "aapt2"
    tool="$AAPT2_BIN"
  elif [[ -n "$APKANALYZER_BIN" ]]; then
    explicit_analyzer=1
    resolve_tool "$APKANALYZER_BIN" "apkanalyzer"
    tool="$APKANALYZER_BIN"
  else
    if command -v aapt2 >/dev/null 2>&1; then
      tool="$(command -v aapt2)"
    else
      local sdk_root="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME:-}/Library/Android/sdk}}"
      if [[ -d "$sdk_root/build-tools" ]]; then
        local cand
        for cand in "$sdk_root"/build-tools/*/aapt2; do
          if [[ -x "$cand" ]]; then
            tool="$cand"
          fi
        done
      fi
    fi
    if [[ -z "$tool" ]]; then
      if command -v apkanalyzer >/dev/null 2>&1; then
        tool="$(command -v apkanalyzer)"
      elif [[ -x "${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME:-}/Library/Android/sdk}}/cmdline-tools/latest/bin/apkanalyzer" ]]; then
        tool="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME:-}/Library/Android/sdk}}/cmdline-tools/latest/bin/apkanalyzer"
      fi
    fi
  fi

  [[ -n "$tool" ]] || return 1

  if [[ "$explicit_analyzer" -eq 1 || "$(basename "$tool")" == *apkanalyzer* ]]; then
    if pkg="$("$tool" manifest application-id "$apk_path" 2>/dev/null | tr -d '\r' | sed -n '1p')" && [[ -n "$pkg" ]]; then
      printf '%s\n' "$pkg"
      return 0
    fi
    if [[ "$explicit_analyzer" -eq 1 ]]; then
      echo "error: failed to read applicationId from $apk_path via $tool" >&2
      exit 1
    fi
    return 1
  fi

  if badging="$("$tool" dump badging "$apk_path" 2>/dev/null)"; then
    pkg="$(sed -nE "s/^package: name='([^']+)'.*/\1/p" <<< "$badging" | head -n 1)"
    if [[ -n "$pkg" ]]; then
      printf '%s\n' "$pkg"
      return 0
    fi
  fi
  if [[ "$explicit_aapt2" -eq 1 ]]; then
    echo "error: failed to read package name from $apk_path via $tool" >&2
    exit 1
  fi
  return 1
}

run_gradle_assemble() {
  local task="$1"
  # shellcheck source=scripts/lib/java-env.sh
  source "$ROOT/scripts/lib/java-env.sh"

  if [[ "$SKIP_NATIVE" -eq 0 ]]; then
    [[ -x "$BUILD_NATIVE_SCRIPT" ]] || {
      echo "error: build-native script not executable: $BUILD_NATIVE_SCRIPT" >&2
      exit 1
    }
    "$BUILD_NATIVE_SCRIPT" arm64-v8a
  fi

  [[ -x "$GRADLEW_BIN" ]] || {
    echo "error: gradlew not executable: $GRADLEW_BIN" >&2
    exit 1
  }

  local resolved_java=""
  if resolved_java="$(resolve_java_home 2>/dev/null)"; then
    export JAVA_HOME="$resolved_java"
  fi
  export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-${HOME:-}/Library/Android/sdk}}"
  export ANDROID_HOME="$ANDROID_SDK_ROOT"

  "$GRADLEW_BIN" -p "$GRADLE_DIR" "$task" --no-daemon
}

collect_online_serials() {
  "$ADB_BIN" devices 2>/dev/null | awk 'NR > 1 && $2 == "device" { print $1 }' | tr -d '\r'
}

collect_mdns_endpoints() {
  "$ADB_BIN" mdns services 2>/dev/null \
    | awk '$2 ~ /^_adb-tls-connect\._tcp\.?$/ && NF >= 3 { print $3 }' \
    | tr -d '\r' \
    | awk '!seen[$0]++'
}

resolve_device_serial() {
  if [[ -n "$REQUESTED_SERIAL" ]]; then
    SERIAL="$REQUESTED_SERIAL"
    return 0
  fi

  local online=()
  local line=""
  while IFS= read -r line; do
    [[ -n "$line" ]] && online+=("$line")
  done < <(collect_online_serials)

  if [[ "${#online[@]}" -eq 1 ]]; then
    SERIAL="${online[0]}"
    return 0
  fi

  if [[ "${#online[@]}" -gt 1 ]]; then
    echo "error: multiple online Android devices found; pass --serial <serial>:" >&2
    printf '  %s\n' "${online[@]}" >&2
    exit 1
  fi

  local endpoints=()
  while IFS= read -r line; do
    [[ -n "$line" ]] && endpoints+=("$line")
  done < <(collect_mdns_endpoints)

  if [[ "${#endpoints[@]}" -eq 1 ]]; then
    local endpoint="${endpoints[0]}"
    if [[ "$DRY_RUN" -eq 1 ]]; then
      SERIAL="$endpoint"
      return 0
    fi
    local connect_out=""
    connect_out="$("$ADB_BIN" connect "$endpoint" 2>&1)" || {
      echo "error: failed to connect to wireless ADB endpoint $endpoint: $connect_out" >&2
      exit 1
    }
    if grep -Eiq 'failed to connect|cannot connect|unable to connect' <<< "$connect_out"; then
      echo "error: failed to connect to wireless ADB endpoint $endpoint: $connect_out" >&2
      exit 1
    fi
    local after=()
    while IFS= read -r line; do
      [[ -n "$line" ]] && after+=("$line")
    done < <(collect_online_serials)
    local s
    for s in ${after[@]+"${after[@]}"}; do
      if [[ "$s" == "$endpoint" ]]; then
        SERIAL="$endpoint"
        return 0
      fi
    done
    if [[ "${#after[@]}" -eq 1 ]]; then
      SERIAL="${after[0]}"
      return 0
    fi
    SERIAL="$endpoint"
    return 0
  fi

  if [[ "${#endpoints[@]}" -gt 1 ]]; then
    echo "error: multiple wireless ADB mDNS services found; pass --serial <host:port>:" >&2
    printf '  %s\n' "${endpoints[@]}" >&2
    exit 1
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    SERIAL=""
    return 0
  fi

  echo "error: no online Android device or wireless ADB mDNS service found; connect a device or pass --serial <serial>" >&2
  exit 1
}

if [[ "$LIST_DEVICES" -eq 1 ]]; then
  resolve_adb
  echo "=== adb devices -l ==="
  "$ADB_BIN" devices -l
  echo "=== adb mdns services ==="
  "$ADB_BIN" mdns services || true
  exit 0
fi

STAGING="$(mktemp -d "${TMPDIR:-/tmp}/koe-android-install.XXXXXX")"
chmod 700 "$STAGING"
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  if [[ -n "${STAGING:-}" && -e "$STAGING" ]]; then
    rm -rf "$STAGING" || true
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

APK_PATH=""
EXPECTED_PACKAGE=""

case "$SOURCE_MODE" in
  release)
    resolve_tool "$GH_BIN" "gh"
    download_dir="$STAGING/release"
    mkdir -p "$download_dir"
    gh_args=(release download)
    if [[ "$RELEASE_TAG" != "latest" ]]; then
      gh_args+=("$RELEASE_TAG")
    fi
    gh_args+=(
      --repo "$REPO"
      --pattern "Koe-*-android-arm64.apk"
      --pattern "Koe-*-android-arm64.apk.sha256"
      --pattern "SHA256SUMS.txt"
      --dir "$download_dir"
    )
    "$GH_BIN" "${gh_args[@]}"
    shopt -s nullglob
    downloaded_apks=("$download_dir"/Koe-*-android-arm64.apk)
    shopt -u nullglob
    if [[ "${#downloaded_apks[@]}" -ne 1 ]]; then
      echo "error: expected exactly 1 Koe-*-android-arm64.apk in release '$RELEASE_TAG' ($REPO), found ${#downloaded_apks[@]}" >&2
      exit 1
    fi
    APK_PATH="${downloaded_apks[0]}"
    verify_release_checksums "$APK_PATH" "$download_dir"
    EXPECTED_PACKAGE="com.semanticcraft.koe"
    ;;
  apk)
    if [[ ! -f "$APK_INPUT" ]]; then
      echo "error: APK file not found: $APK_INPUT" >&2
      exit 1
    fi
    APK_PATH="$APK_INPUT"
    ;;
  local-release)
    missing_vars=()
    [[ -n "${KOE_ANDROID_KEYSTORE_PATH:-}" ]] || missing_vars+=(KOE_ANDROID_KEYSTORE_PATH)
    [[ -n "${KOE_ANDROID_KEYSTORE_PASSWORD:-}" ]] || missing_vars+=(KOE_ANDROID_KEYSTORE_PASSWORD)
    [[ -n "${KOE_ANDROID_KEY_ALIAS:-}" ]] || missing_vars+=(KOE_ANDROID_KEY_ALIAS)
    [[ -n "${KOE_ANDROID_KEY_PASSWORD:-}" ]] || missing_vars+=(KOE_ANDROID_KEY_PASSWORD)
    if [[ "${#missing_vars[@]}" -gt 0 ]]; then
      echo "error: --local-release requires environment variables: ${missing_vars[*]}" >&2
      exit 1
    fi
    if [[ "$SKIP_BUILD" -eq 0 ]]; then
      if [[ ! -f "$KOE_ANDROID_KEYSTORE_PATH" ]]; then
        echo "error: keystore file not found at KOE_ANDROID_KEYSTORE_PATH" >&2
        exit 1
      fi
      run_gradle_assemble "assembleGithubRelease"
    fi
    APK_PATH="$GRADLE_DIR/app/build/outputs/apk/github/release/app-github-release.apk"
    EXPECTED_PACKAGE="com.semanticcraft.koe"
    ;;
  debug)
    if [[ "$SKIP_BUILD" -eq 0 ]]; then
      run_gradle_assemble "assembleGithubDebug"
    fi
    APK_PATH="$GRADLE_DIR/app/build/outputs/apk/github/debug/app-github-debug.apk"
    EXPECTED_PACKAGE="com.semanticcraft.koe.debug"
    ;;
esac

if [[ ! -f "$APK_PATH" ]]; then
  echo "error: APK not found at $APK_PATH" >&2
  exit 1
fi

DETECTED_PACKAGE=""
if DETECTED_PACKAGE="$(inspect_apk_package "$APK_PATH")"; then
  if [[ -n "$EXPECTED_PACKAGE" && "$DETECTED_PACKAGE" != "$EXPECTED_PACKAGE" ]]; then
    echo "error: APK package mismatch: expected '$EXPECTED_PACKAGE' for mode '$SOURCE_MODE', got '$DETECTED_PACKAGE'" >&2
    exit 1
  fi
  TARGET_PACKAGE="$DETECTED_PACKAGE"
elif [[ -n "$EXPECTED_PACKAGE" ]]; then
  TARGET_PACKAGE="$EXPECTED_PACKAGE"
elif [[ "$(basename "$APK_PATH")" == *debug*.apk ]]; then
  TARGET_PACKAGE="com.semanticcraft.koe.debug"
else
  TARGET_PACKAGE="com.semanticcraft.koe"
fi

if [[ ! "$TARGET_PACKAGE" =~ ^[A-Za-z0-9._]+$ ]]; then
  echo "error: invalid target package name: $TARGET_PACKAGE" >&2
  exit 1
fi

resolve_adb
SERIAL=""
resolve_device_serial

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "Dry run Android install (mode=$SOURCE_MODE)"
  echo "APK: $APK_PATH"
  echo "Package: $TARGET_PACKAGE"
  if [[ -n "$SERIAL" ]]; then
    echo "Resolved target: $SERIAL"
    echo "Planned install: $ADB_BIN -s $SERIAL install -r $APK_PATH"
    if [[ "$LAUNCH" -eq 1 ]]; then
      echo "Planned launch: $ADB_BIN -s $SERIAL shell am start -W -n ${TARGET_PACKAGE}/com.semanticcraft.koe.MainActivity"
    fi
  else
    echo "Resolved target: none"
  fi
  exit 0
fi

install_log="$STAGING/adb-install.log"
install_rc=0
"$ADB_BIN" -s "$SERIAL" install -r "$APK_PATH" >"$install_log" 2>&1 || install_rc=$?
if [[ "$install_rc" -ne 0 ]] || grep -q "INSTALL_FAILED_" "$install_log"; then
  cat "$install_log" >&2
  if grep -q "INSTALL_FAILED_UPDATE_INCOMPATIBLE" "$install_log"; then
    echo "error: signature mismatch (INSTALL_FAILED_UPDATE_INCOMPATIBLE) for $TARGET_PACKAGE on $SERIAL; existing app data was NOT removed. Use --debug for side-by-side testing (com.semanticcraft.koe.debug) or install a release APK signed with the matching release keystore." >&2
  fi
  if [[ "$install_rc" -eq 0 ]]; then
    install_rc=1
  fi
  exit "$install_rc"
fi
cat "$install_log"

VERIFIED_VERSION=""
if [[ "$NO_VERIFY_DEVICE" -eq 0 ]]; then
  dumpsys_out="$("$ADB_BIN" -s "$SERIAL" shell dumpsys package "$TARGET_PACKAGE" 2>&1 | tr -d '\r')" || {
    echo "error: failed to verify installed package $TARGET_PACKAGE on $SERIAL" >&2
    exit 1
  }
  ver_code="$(sed -nE 's/.*versionCode=([0-9]+).*/\1/p' <<< "$dumpsys_out" | head -n 1)"
  ver_name="$(sed -nE 's/.*versionName=([^[:space:]]+).*/\1/p' <<< "$dumpsys_out" | head -n 1)"
  if [[ -z "$ver_code" && -z "$ver_name" ]]; then
    echo "error: post-install verification did not find $TARGET_PACKAGE on $SERIAL" >&2
    exit 1
  fi
  VERIFIED_VERSION=" versionName=${ver_name:-unknown} versionCode=${ver_code:-unknown}"
fi

if [[ "$LAUNCH" -eq 1 ]]; then
  "$ADB_BIN" -s "$SERIAL" shell am start -W -n "${TARGET_PACKAGE}/com.semanticcraft.koe.MainActivity"
fi

echo "Installed $TARGET_PACKAGE${VERIFIED_VERSION} on $SERIAL"
