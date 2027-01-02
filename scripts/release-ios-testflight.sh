#!/usr/bin/env bash
set -euo pipefail

ORIG_ARGS=("$@")
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
IOS_DELIVERY_PY="$ROOT/scripts/lib/ios_delivery.py"

TEAM_ID="${TEAM_ID:-LQAVR62TK2}"
BUILD_NUMBER=""
BUNDLE_ID="com.semanticcraft.koe.ios"
SCHEME="KoeiOSApp"
DERIVED_DATA="${KOE_IOS_DERIVED_DATA:-$ROOT/build/ios-release}"
XCODEPROJ_DIR="${KOE_IOS_PROJECT_DIR:-$ROOT/platforms/ios}"
BUILD_NATIVE_SCRIPT="${KOE_IOS_BUILD_NATIVE_SCRIPT:-$ROOT/platforms/ios/build-native.sh}"

XCODEGEN_BIN="${KOE_XCODEGEN_BIN:-xcodegen}"
XCODEBUILD_BIN="${KOE_XCODEBUILD_BIN:-xcodebuild}"
XCRUN_BIN="${KOE_XCRUN_BIN:-xcrun}"
CODESIGN_BIN="${KOE_CODESIGN_BIN:-codesign}"
OTOOL_BIN="${KOE_OTOOL_BIN:-otool}"
LIPO_BIN="${KOE_LIPO_BIN:-lipo}"
WITH_SECRETS_BIN="${KOE_WITH_SECRETS_BIN:-}"

IPA_INPUT=""
OUTPUT_DIR="$ROOT/dist"
SKIP_BUILD=0
INTERNAL_ONLY=0
VALIDATE_ONLY=0
WAIT_FOR_PROCESSING=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: scripts/release-ios-testflight.sh [options]

Archives, exports, verifies, and uploads Koe iOS (com.semanticcraft.koe.ios)
to App Store Connect / TestFlight using ASC_* credentials via with-secrets.

Options:
  --ipa PATH             Verify and upload an existing .ipa (skips build/export)
  -o, --output-dir DIR   Directory for versioned .ipa and SHA256SUMS.txt (default: dist)
  --team-id ID           Apple Developer Team ID (default: LQAVR62TK2)
  --build-number NUM     Override archive build number (positive integer)
  --skip-build           Skip build-native.sh device and xcodegen before archive
  --internal-only        Set testFlightInternalTestingOnly=true in exportOptions
  --validate-only        Run xcrun altool --validate-app without uploading
  --wait                 Pass --wait to xcrun altool --upload-package
  --dry-run              Produce/verify .ipa and SHA256SUMS.txt without calling altool
  -h, --help             Show this help text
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
    --ipa)
      require_arg_value "$1" "$#" "${2:-}"
      IPA_INPUT="$2"
      shift
      ;;
    -o|--output-dir)
      require_arg_value "$1" "$#" "${2:-}"
      OUTPUT_DIR="$2"
      shift
      ;;
    --team-id)
      require_arg_value "$1" "$#" "${2:-}"
      TEAM_ID="$2"
      shift
      ;;
    --build-number)
      require_arg_value "$1" "$#" "${2:-}"
      if [[ ! "$2" =~ ^[1-9][0-9]*$ ]]; then
        echo "error: --build-number must be a positive integer" >&2
        exit 2
      fi
      BUILD_NUMBER="$2"
      shift
      ;;
    --skip-build)
      SKIP_BUILD=1
      ;;
    --internal-only)
      INTERNAL_ONLY=1
      ;;
    --validate-only)
      VALIDATE_ONLY=1
      ;;
    --wait)
      WAIT_FOR_PROCESSING=1
      ;;
    --dry-run)
      DRY_RUN=1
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

if [[ "$DRY_RUN" -eq 1 && "$VALIDATE_ONLY" -eq 1 ]]; then
  echo "error: --dry-run and --validate-only are mutually exclusive" >&2
  exit 2
fi

if [[ -n "$IPA_INPUT" ]]; then
  IPA_INPUT="${IPA_INPUT%/}"
  if [[ -z "$IPA_INPUT" || -L "$IPA_INPUT" || ! -f "$IPA_INPUT" || "$IPA_INPUT" != *.ipa ]]; then
    echo "error: --ipa must point to an existing .ipa file (not a symlink): $IPA_INPUT" >&2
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

NEEDS_ASC=0
if [[ -z "$IPA_INPUT" || "$DRY_RUN" -eq 0 ]]; then
  NEEDS_ASC=1
fi

if [[ "$NEEDS_ASC" -eq 1 ]]; then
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
export KOE_CODESIGN_BIN="$CODESIGN_BIN"
export KOE_OTOOL_BIN="$OTOOL_BIN"
export KOE_LIPO_BIN="$LIPO_BIN"

TEMP_ROOT="${KOE_IOS_RELEASE_TEMP_DIR:-$(/usr/bin/getconf DARWIN_USER_TEMP_DIR 2>/dev/null || echo "${TMPDIR:-/tmp}")}"
mkdir -p "$TEMP_ROOT"
STAGING="$(mktemp -d "${TEMP_ROOT%/}/koe-ios-release.XXXXXX")"
chmod 700 "$STAGING"
: > "$STAGING/.metadata_never_index"

BUILD_LOCK_DIR=""
PENDING_TMP_FILES=()
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  local tmp_file
  for tmp_file in ${PENDING_TMP_FILES[@]+"${PENDING_TMP_FILES[@]}"}; do
    if [[ -n "$tmp_file" && ( -e "$tmp_file" || -L "$tmp_file" ) ]]; then
      rm -f "$tmp_file" || true
    fi
  done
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

ASC_KEY_PATH=""
if [[ "$NEEDS_ASC" -eq 1 ]]; then
  asc_dir="$STAGING/asc"
  mkdir -p "$asc_dir"
  chmod 700 "$asc_dir"
  ASC_KEY_PATH="$(python3 "$IOS_DELIVERY_PY" materialize-asc-key --output-dir "$asc_dir")"
fi

if [[ "${KOE_IOS_REQUIRE_MACHO:-1}" != "0" ]]; then
  REQUIRE_MACHO=1
else
  REQUIRE_MACHO=0
fi

STAGED_IPA="$STAGING/staged.ipa"
if [[ -z "$IPA_INPUT" ]]; then
  acquire_build_lock
  if [[ "$SKIP_BUILD" -eq 0 ]]; then
    [[ -x "$BUILD_NATIVE_SCRIPT" ]] || {
      echo "error: missing executable build-native script: $BUILD_NATIVE_SCRIPT" >&2
      exit 1
    }
    "$BUILD_NATIVE_SCRIPT" device
    resolve_tool "$XCODEGEN_BIN" "xcodegen"
    "$XCODEGEN_BIN" generate --spec "$ROOT/platforms/ios/project.yml" --project "$XCODEPROJ_DIR"
  elif [[ ! -d "$XCODEPROJ_DIR/KoeiOS.xcodeproj" ]]; then
    echo "error: --skip-build requires existing Xcode project at $XCODEPROJ_DIR/KoeiOS.xcodeproj" >&2
    exit 1
  fi

  resolve_tool "$XCODEBUILD_BIN" "xcodebuild"
  archive_path="$STAGING/KoeiOSApp.xcarchive"
  "$XCODEBUILD_BIN" \
    -project "$XCODEPROJ_DIR/KoeiOS.xcodeproj" \
    -scheme "$SCHEME" \
    -configuration Release \
    -sdk iphoneos \
    -destination "generic/platform=iOS" \
    -derivedDataPath "$DERIVED_DATA" \
    -archivePath "$archive_path" \
    CODE_SIGN_STYLE=Automatic \
    "DEVELOPMENT_TEAM=$TEAM_ID" \
    -allowProvisioningUpdates \
    -authenticationKeyPath "$ASC_KEY_PATH" \
    -authenticationKeyID "$ASC_KEY_ID" \
    -authenticationKeyIssuerID "$ASC_ISSUER_ID" \
    ${BUILD_NUMBER:+"CURRENT_PROJECT_VERSION=$BUILD_NUMBER"} \
    archive

  archive_apps_dir="$archive_path/Products/Applications"
  archive_app=""
  if [[ -d "$archive_apps_dir/Koe.app" && ! -L "$archive_apps_dir/Koe.app" ]]; then
    archive_app="$archive_apps_dir/Koe.app"
  else
    found_apps=()
    if [[ -d "$archive_apps_dir" ]]; then
      while IFS= read -r candidate; do
        [[ -n "$candidate" ]] && found_apps+=("$candidate")
      done < <(find "$archive_apps_dir" -mindepth 1 -maxdepth 1 -type d -name '*.app' 2>/dev/null | sort)
    fi
    if [[ ${#found_apps[@]} -ne 1 ]]; then
      echo "error: expected exactly one .app in $archive_apps_dir, found ${#found_apps[@]}" >&2
      exit 1
    fi
    archive_app="${found_apps[0]}"
  fi

  archive_verify_args=(
    verify-app
    --app "$archive_app"
    --repo-root "$ROOT"
    --bundle-id "$BUNDLE_ID"
    --team-id "$TEAM_ID"
    --require-non-exempt-false
  )
  if [[ "$REQUIRE_MACHO" -eq 1 ]]; then
    archive_verify_args+=(--require-macho)
  fi
  python3 "$IOS_DELIVERY_PY" "${archive_verify_args[@]}" >/dev/null

  export_options="$STAGING/exportOptions.plist"
  export_opts_args=(write-export-options --output "$export_options" --team-id "$TEAM_ID")
  if [[ "$INTERNAL_ONLY" -eq 1 ]]; then
    export_opts_args+=(--internal-only)
  fi
  python3 "$IOS_DELIVERY_PY" "${export_opts_args[@]}"

  export_dir="$STAGING/export"
  mkdir -p "$export_dir"
  export_path_env="$PATH"
  if [[ -x /usr/bin/rsync ]]; then
    apple_rsync_dir="$STAGING/apple-bin"
    mkdir -p "$apple_rsync_dir"
    ln -s /usr/bin/rsync "$apple_rsync_dir/rsync"
    export_path_env="$apple_rsync_dir:$PATH"
  fi
  PATH="$export_path_env" "$XCODEBUILD_BIN" \
    -exportArchive \
    -archivePath "$archive_path" \
    -exportPath "$export_dir" \
    -exportOptionsPlist "$export_options" \
    -allowProvisioningUpdates \
    -authenticationKeyPath "$ASC_KEY_PATH" \
    -authenticationKeyID "$ASC_KEY_ID" \
    -authenticationKeyIssuerID "$ASC_ISSUER_ID"

  exported_ipa=""
  if [[ -f "$export_dir/Koe.ipa" && ! -L "$export_dir/Koe.ipa" ]]; then
    exported_ipa="$export_dir/Koe.ipa"
  else
    found_ipas=()
    while IFS= read -r candidate; do
      [[ -n "$candidate" ]] && found_ipas+=("$candidate")
    done < <(find "$export_dir" -mindepth 1 -maxdepth 1 -type f -name '*.ipa' 2>/dev/null | sort)
    if [[ ${#found_ipas[@]} -ne 1 ]]; then
      echo "error: expected exactly one .ipa in $export_dir, found ${#found_ipas[@]}" >&2
      exit 1
    fi
    exported_ipa="${found_ipas[0]}"
  fi
  cp "$exported_ipa" "$STAGED_IPA"
else
  cp "$IPA_INPUT" "$STAGED_IPA"
fi

verify_ipa_args=(
  verify-ipa
  --ipa "$STAGED_IPA"
  --repo-root "$ROOT"
  --bundle-id "$BUNDLE_ID"
  --team-id "$TEAM_ID"
)
if [[ "$REQUIRE_MACHO" -eq 1 ]]; then
  verify_ipa_args+=(--require-macho)
fi

verify_json="$(python3 "$IOS_DELIVERY_PY" "${verify_ipa_args[@]}")"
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

ipa_name="Koe-${APP_VERSION}-${APP_BUILD}-ios.ipa"
upload_ipa="$STAGING/$ipa_name"
cp "$STAGED_IPA" "$upload_ipa"

publish_artifact() {
  if [[ -L "$OUTPUT_DIR" ]]; then
    echo "error: output directory must not be a symlink: $OUTPUT_DIR" >&2
    exit 1
  fi
  mkdir -p "$OUTPUT_DIR"
  OUTPUT_DIR="$(cd "$OUTPUT_DIR" && pwd -P)"
  local out_ipa="$OUTPUT_DIR/$ipa_name"
  local sums_path="$OUTPUT_DIR/SHA256SUMS.txt"
  if [[ -L "$out_ipa" ]]; then
    echo "error: refusing to overwrite symlinked artifact path: $out_ipa" >&2
    exit 1
  fi
  if [[ -L "$sums_path" ]]; then
    echo "error: refusing to overwrite symlinked checksum file: $sums_path" >&2
    exit 1
  fi
  if [[ -z "$IPA_INPUT" || ! "$IPA_INPUT" -ef "$out_ipa" ]]; then
    local tmp_out
    tmp_out="$(mktemp "$OUTPUT_DIR/.${ipa_name}.tmp.XXXXXX")"
    PENDING_TMP_FILES+=("$tmp_out")
    cp "$upload_ipa" "$tmp_out"
    mv -f "$tmp_out" "$out_ipa"
  fi
  local tmp_sums
  tmp_sums="$(mktemp "$OUTPUT_DIR/.SHA256SUMS.tmp.XXXXXX")"
  PENDING_TMP_FILES+=("$tmp_sums")
  (cd "$OUTPUT_DIR" && shasum -a 256 "$ipa_name") > "$tmp_sums"
  mv -f "$tmp_sums" "$sums_path"
  PUBLISHED_IPA="$out_ipa"
}

PUBLISHED_IPA=""
if [[ "$DRY_RUN" -eq 1 ]]; then
  publish_artifact
  echo "Dry run verified iOS TestFlight package: $BUNDLE_ID $APP_VERSION ($APP_BUILD)"
  echo "Artifact: $PUBLISHED_IPA"
  echo "Checksums: $OUTPUT_DIR/SHA256SUMS.txt"
  echo "Team ID: $TEAM_ID (internal_only=$INTERNAL_ONLY)"
  echo "Upload skipped (--dry-run); altool was not invoked."
  exit 0
fi

resolve_tool "$XCRUN_BIN" "xcrun"
if [[ "$VALIDATE_ONLY" -eq 1 ]]; then
  "$XCRUN_BIN" altool \
    --validate-app "$upload_ipa" \
    --api-key "$ASC_KEY_ID" \
    --api-issuer "$ASC_ISSUER_ID" \
    --p8-file-path "$ASC_KEY_PATH" \
    --output-format json
  publish_artifact
  echo "Validated iOS TestFlight package: $PUBLISHED_IPA"
  echo "Checksums: $OUTPUT_DIR/SHA256SUMS.txt"
  exit 0
fi

altool_args=(
  altool
  --upload-package "$upload_ipa"
  --api-key "$ASC_KEY_ID"
  --api-issuer "$ASC_ISSUER_ID"
  --p8-file-path "$ASC_KEY_PATH"
  --output-format json
)
if [[ "$WAIT_FOR_PROCESSING" -eq 1 ]]; then
  altool_args+=(--wait)
fi
"$XCRUN_BIN" "${altool_args[@]}"
publish_artifact

echo "Uploaded iOS TestFlight package: $PUBLISHED_IPA ($BUNDLE_ID $APP_VERSION ($APP_BUILD))"
echo "Checksums: $OUTPUT_DIR/SHA256SUMS.txt"
