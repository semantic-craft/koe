#!/usr/bin/env bash
set -euo pipefail
export MACOSX_DEPLOYMENT_TARGET=14.0

unset DASHSCOPE_API_KEY DEEPSEEK_API_KEY ARK_API_KEY DOUBAO_API_KEY DOUBAO_TTS_API_KEY
root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$root"

quick=0
with_jni=0
mode="full"
for arg in "$@"; do
  case "$arg" in
    --quick) quick=1 ;;
    --with-tests) quick=0 ;;
    --with-jni) with_jni=1 ;;
    --rust-only)
      if [[ "$mode" == "macos-only" ]]; then
        echo "error: --rust-only and --macos-only are mutually exclusive" >&2
        exit 2
      fi
      mode="rust-only"
      ;;
    --macos-only)
      if [[ "$mode" == "rust-only" ]]; then
        echo "error: --rust-only and --macos-only are mutually exclusive" >&2
        exit 2
      fi
      mode="macos-only"
      ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

if [[ "$quick" -eq 1 && "$mode" == "macos-only" ]]; then
  echo "error: --quick and --macos-only are mutually exclusive" >&2
  exit 2
fi

cargo_offline_args=()
if [[ "${KOE_CARGO_OFFLINE:-0}" == "1" ]]; then
  cargo_offline_args=(--offline)
fi

note() { printf '\n=== %s ===\n' "$1"; }

run_exact_rust_test() {
  local pkg="$1"
  local target_flag="$2"
  local target_name="$3"
  local test_path="$4"
  local output
  if [[ -n "$target_name" ]]; then
    output="$(cargo test -p "$pkg" "$target_flag" "$target_name" ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- "$test_path" --exact 2>&1)" || {
      printf '%s\n' "$output" >&2
      return 1
    }
  else
    output="$(cargo test -p "$pkg" "$target_flag" ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- "$test_path" --exact 2>&1)" || {
      printf '%s\n' "$output" >&2
      return 1
    }
  fi
  printf '%s\n' "$output"
  if ! grep -Eq 'test result: ok\. [1-9][0-9]* passed;' <<< "$output"; then
    echo "error: expected >=1 passed test for ${pkg} (${test_path}), got 0" >&2
    return 1
  fi
}

run_macos_host_suite() {
  note "native host: platforms/apple-shared & platforms/macos"
  swift scripts/generate-app-icons.swift --check
  cargo build --package koe-host-api ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --quiet
  swift test --package-path "$root/platforms/apple-shared" --scratch-path "$root/platforms/macos/.build" --disable-index-store --no-parallel
  swift test --package-path "$root/platforms/macos" --scratch-path "$root/platforms/macos/.build" --disable-index-store
}

if [[ "$mode" == "macos-only" ]]; then
  if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "error: --macos-only requires macOS (Darwin), got $(uname -s)" >&2
    exit 1
  fi
  note "test: Apple-only Rust tests (macOS/Apple cfg parity)"
  python3 scripts/test_mac_ax_permissions.py
  run_exact_rust_test koe-client-providers --lib "" "offline_speech::worker::tests::macos_prefers_metal_then_cpu_and_registers_static_backends"
  run_exact_rust_test koe-runtime --lib "" "device::custody::tests::d3200_stop_reports_pause_and_zero_end_but_short_preview_needs_original"
  run_exact_rust_test koe-runtime --lib "" "tests::lifecycle_tests::offline_busy_requests_one_link_reset_then_waits_for_reconnect"
  run_exact_rust_test koe-runtime --lib "" "tests::device_bridge_tests::offline_priority::busy_err4_reset_keeps_reconnecting_phase_across_disconnect_until_ready"
  run_exact_rust_test koe-runtime --lib "" "tests::mcp_surface_contract_tests::mcp_import_export_and_settings_security_table"
  run_exact_rust_test koe-client-services --test "recording_assets" "transcription_skips_large_ancillary_chunk_with_bounded_memory"
  run_macos_host_suite
  echo "verify-local (--macos-only): all macOS host gates passed."
  exit 0
fi

note "architecture contracts"
python3 scripts/test_architecture_contracts.py
if [[ "$(uname -s)" == "Darwin" ]]; then
  python3 scripts/test_mac_ax_permissions.py
fi

note "compile & clippy: rust workspace"
if [[ "${KOE_RUN_DESLOP:-0}" == "1" || "${GITHUB_ACTIONS:-}" == "true" ]]; then
  if command -v deslop-please >/dev/null 2>&1 && [[ -f "$root/.deslop-please.allow" ]]; then
    deslop-please --lang rust --allow "$root/.deslop-please.allow"
  fi
fi
cargo clippy --workspace --all-targets ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- -D warnings
cargo clippy --workspace --lib --bins ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- -D clippy::panic -D warnings
cargo clippy -p koe-host-api -p koe-runtime -p koe-client-providers --no-default-features --all-targets ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- -D warnings

if [[ "$quick" -eq 1 ]]; then
  echo "verify-local (--quick): all compile and contract gates passed."
  exit 0
fi

note "contracts & tooling tests"
python3 scripts/test_minimal_contracts.py
if [[ "${KOE_SKIP_PROGRESS_CHECK:-0}" != "1" ]]; then
  python3 progress/progress.py check
fi

note "test: rust workspace"
if command -v cargo-nextest >/dev/null 2>&1; then
  cargo nextest run --workspace ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --no-fail-fast --status-level fail
  cargo test --workspace --doc ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --quiet
else
  cargo test --workspace ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --quiet
fi
note "smoke test: koe-host-api (--no-default-features)"
cargo test -p koe-host-api --lib --no-default-features ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- session_tests::no_default_features_session_dispatches_and_reports_offline_speech_unavailable --exact

if [[ "$mode" == "rust-only" ]]; then
  echo "verify-local (--rust-only): all rust and contract gates passed."
  exit 0
fi

if [[ -d "$root/platforms/macos" && -f "$root/platforms/macos/Package.swift" && "$(uname -s)" == "Darwin" ]]; then
  run_macos_host_suite
fi

if [[ -x "$root/platforms/android/tests/jni/test-jni-host.sh" ]]; then
  if [[ "$with_jni" -eq 1 || "${KOE_RUN_JNI_HOST:-0}" == "1" ]]; then
    note "native jni host: platforms/android/tests/jni"
    if "$root/platforms/android/tests/jni/test-jni-host.sh" --check-jdk >/dev/null 2>&1; then
      "$root/platforms/android/tests/jni/test-jni-host.sh"
    else
      echo "error: JDK 17+ not detected; install openjdk@17 or set JAVA_HOME to run desktop JVM JNI tests." >&2
      exit 1
    fi
  else
    echo "skip: desktop JVM JNI host tests run in CI/android; pass --with-jni (or KOE_RUN_JNI_HOST=1) to run locally."
  fi
fi

echo "verify-local (full): all gates passed."
