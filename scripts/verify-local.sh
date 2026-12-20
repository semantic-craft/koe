#!/usr/bin/env bash
set -euo pipefail
export MACOSX_DEPLOYMENT_TARGET=14.0

unset DASHSCOPE_API_KEY DEEPSEEK_API_KEY ARK_API_KEY DOUBAO_API_KEY DOUBAO_TTS_API_KEY
root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$root"

quick=0
with_jni=0
for arg in "$@"; do
  case "$arg" in
    --quick) quick=1 ;;
    --with-tests) quick=0 ;;
    --with-jni) with_jni=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

cargo_offline_args=()
if [[ "${KOE_CARGO_OFFLINE:-0}" == "1" ]]; then
  cargo_offline_args=(--offline)
fi

note() { printf '\n=== %s ===\n' "$1"; }

note "architecture contracts"
python3 scripts/test_architecture_contracts.py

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
python3 scripts/test_cleanup_app_registrations.py
python3 scripts/test_install_macos.py
python3 scripts/test_release_macos.py
python3 scripts/test_host_contracts.py
python3 scripts/test_snapshot_and_jni_contracts.py
python3 scripts/test_ui_accessibility_contracts.py
python3 scripts/test_mac_ax.py
python3 scripts/test_android_harness.py
python3 scripts/test_android_app_harness.py
python3 scripts/test_android_native_scripts.py
python3 scripts/test_ios_harness.py
python3 scripts/test_install_ios.py
python3 scripts/test_install_android.py
python3 scripts/test_mobile_e2e_verifier.py
python3 scripts/test_run_mobile_e2e.py
python3 scripts/test_koe_accept.py
if [[ "${KOE_SKIP_PROGRESS_CHECK:-0}" != "1" ]]; then
  python3 progress/progress.py check
fi

note "test: rust workspace"
cargo test --workspace ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --quiet
note "smoke test: koe-host-api (--no-default-features)"
cargo test -p koe-host-api --lib --no-default-features ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} -- session_tests::no_default_features_session_dispatches_and_reports_offline_speech_unavailable --exact

if [[ -d "$root/platforms/macos" && -f "$root/platforms/macos/Package.swift" && "$(uname -s)" == "Darwin" ]]; then
  note "native host: platforms/apple-shared & platforms/macos"
  swift scripts/generate-app-icons.swift --check
  cargo build --package koe-host-api ${cargo_offline_args[@]+"${cargo_offline_args[@]}"} --quiet
  swift test --package-path "$root/platforms/apple-shared" --no-parallel
  swift test --package-path "$root/platforms/macos"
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
