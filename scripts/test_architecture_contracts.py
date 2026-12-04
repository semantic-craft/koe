#!/usr/bin/env python3
"""Executable architecture, layering, safety, and build-hygiene contract checks."""
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent

ALLOWED_INTERNAL_DEPS = {
    'koe-engine': set(),
    'koe-opus': {'koe-engine'},
    'koe-client-base': set(),
    'koe-client-providers': {'koe-engine'},
    'koe-client-services': {'koe-client-base', 'koe-engine'},
    'koe-runtime': {
        'koe-client-base',
        'koe-client-providers',
        'koe-client-services',
        'koe-engine',
        'koe-opus',
    },
    'koe-host-api': {'koe-runtime'},
    'koe-cli': {'koe-client-base', 'koe-engine', 'koe-opus', 'koe-runtime'},
}

PURE_ZERO_EXTERNAL_DEP_CRATES = {'koe-engine'}

FORBID_UNSAFE_CRATE_ROOTS = {
    'koe-engine': 'crates/koe-engine/src/lib.rs',
    'koe-client-base': 'crates/koe-client-base/src/lib.rs',
    'koe-client-services': 'crates/koe-client-services/src/lib.rs',
    'koe-client-providers': 'crates/koe-client-providers/src/lib.rs',
    'koe-runtime': 'crates/koe-runtime/src/lib.rs',
    'koe-cli': 'crates/koe-cli/src/main.rs',
}

REQUIRED_WORKSPACE_RUST_LINTS = {'unsafe_code': 'deny'}
REQUIRED_WORKSPACE_CLIPPY_LINTS = {
    'unwrap_used': 'deny',
    'expect_used': 'deny',
    'todo': 'deny',
    'unimplemented': 'deny',
    'dbg_macro': 'deny',
    'undocumented_unsafe_blocks': 'deny',
    'disallowed_methods': 'deny',
    'disallowed_types': 'deny',
}

REQUIRED_UNSET_CLOUD_KEYS = (
    'DASHSCOPE_API_KEY',
    'DEEPSEEK_API_KEY',
    'ARK_API_KEY',
    'DOUBAO_API_KEY',
    'DOUBAO_TTS_API_KEY',
)

PRODUCTION_CURL_PATTERNS = (
    re.compile(r'/usr/bin/curl'),
    re.compile(r'Command::new\(\s*"curl"\s*\)'),
    re.compile(r'ProcessBuilder\(\s*(?:listOf\()?\s*"curl"'),
    re.compile(r'Runtime\.getRuntime\(\)\.exec\([^)]*"curl"'),
)

FORBIDDEN_PROCESS_KILL_RE = re.compile(r'\b(?:pkill|killall)\b')
BEGIN_ACTIVITY_REASON_RE = re.compile(
    r'beginActivity\s*\([^)]*?reason\s*:\s*"([^"]*)"',
    re.DOTALL,
)


def strip_c_style_comments(source: str) -> str:
    """Remove // and /* */ comments while preserving string literals."""
    out = []
    i = 0
    n = len(source)
    in_string = False
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ''
        if in_string:
            out.append(ch)
            if ch == '\\' and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
        elif ch == '/' and nxt == '/':
            i += 2
            while i < n and source[i] != '\n':
                i += 1
        elif ch == '/' and nxt == '*':
            i += 2
            while i + 1 < n and not (source[i] == '*' and source[i + 1] == '/'):
                i += 1
            i += 2
        else:
            out.append(ch)
            i += 1
    return ''.join(out)


def strip_shell_comments(source: str) -> str:
    """Drop whole-line # comments from shell/python scripts."""
    lines = []
    for line in source.splitlines():
        if line.lstrip().startswith('#'):
            continue
        lines.append(line)
    return '\n'.join(lines)


def check_crate_dependency_dag(root: Path) -> list[str]:
    problems: list[str] = []
    crates_dir = root / 'crates'
    found_crates: set[str] = set()
    for manifest in sorted(crates_dir.glob('*/Cargo.toml')):
        data = tomllib.loads(manifest.read_text(encoding='utf-8'))
        name = data['package']['name']
        found_crates.add(name)
        deps = data.get('dependencies', {})
        if name not in ALLOWED_INTERNAL_DEPS:
            problems.append(f'{manifest.relative_to(root)}: unregistered crate {name!r}; update ALLOWED_INTERNAL_DEPS')
            continue
        internal_deps = {dep for dep in deps if dep.startswith('koe-')}
        forbidden = sorted(internal_deps - ALLOWED_INTERNAL_DEPS[name])
        if forbidden:
            problems.append(
                f'{manifest.relative_to(root)}: crate {name!r} violates 4-layer dependency DAG with {forbidden}'
            )
        if name in PURE_ZERO_EXTERNAL_DEP_CRATES and deps:
            problems.append(
                f'{manifest.relative_to(root)}: pure engine crate {name!r} must have zero external dependencies, found {sorted(deps)}'
            )
    missing = sorted(set(ALLOWED_INTERNAL_DEPS) - found_crates)
    if missing:
        problems.append(f'crates/: missing expected workspace crates {missing}')
    return problems


def check_unsafe_and_workspace_lints(root: Path) -> list[str]:
    problems: list[str] = []
    cargo_toml = root / 'Cargo.toml'
    data = tomllib.loads(cargo_toml.read_text(encoding='utf-8'))
    lints = data.get('workspace', {}).get('lints', {})
    rust_lints = lints.get('rust', {})
    clippy_lints = lints.get('clippy', {})
    for key, expected in REQUIRED_WORKSPACE_RUST_LINTS.items():
        if rust_lints.get(key) != expected:
            problems.append(f'Cargo.toml: [workspace.lints.rust] {key} must be {expected!r}')
    for key, expected in REQUIRED_WORKSPACE_CLIPPY_LINTS.items():
        if clippy_lints.get(key) != expected:
            problems.append(f'Cargo.toml: [workspace.lints.clippy] {key} must be {expected!r}')

    for crate, rel_root in FORBID_UNSAFE_CRATE_ROOTS.items():
        root_file = root / rel_root
        if not root_file.is_file():
            problems.append(f'missing crate root: {rel_root}')
            continue
        content = strip_c_style_comments(root_file.read_text(encoding='utf-8'))
        if '#![forbid(unsafe_code)]' not in content:
            problems.append(f'{rel_root}: non-FFI crate {crate!r} must declare #![forbid(unsafe_code)]')
        src_dir = root_file.parent
        for rs_file in sorted(src_dir.rglob('*.rs')):
            rs_content = strip_c_style_comments(rs_file.read_text(encoding='utf-8'))
            if 'allow(unsafe_code)' in rs_content:
                problems.append(f'{rs_file.relative_to(root)}: allow(unsafe_code) forbidden in non-FFI crate {crate!r}')
    return problems


def check_no_production_curl(root: Path) -> list[str]:
    problems: list[str] = []
    scan_dirs = [
        *(root / 'crates').glob('*/src'),
        root / 'platforms/apple-shared/Sources',
        root / 'platforms/macos/Sources',
        root / 'platforms/ios/App/Sources',
        root / 'platforms/android/gradle-app/app/src/main',
    ]
    extensions = {'.rs', '.swift', '.kt', '.java'}
    for base in scan_dirs:
        if not base.is_dir():
            continue
        for path in sorted(base.rglob('*')):
            if not path.is_file() or path.suffix not in extensions:
                continue
            cleaned = strip_c_style_comments(path.read_text(encoding='utf-8'))
            for pattern in PRODUCTION_CURL_PATTERNS:
                if pattern.search(cleaned):
                    problems.append(
                        f'{path.relative_to(root)}: forbidden curl subprocess pattern {pattern.pattern!r}'
                    )
    return problems


def check_no_pkill_in_scripts(root: Path) -> list[str]:
    problems: list[str] = []
    candidates = [
        *(root / 'scripts').glob('*.sh'),
        *(root / 'scripts').glob('lib/*.sh'),
        *(root / 'platforms').glob('*/*.sh'),
        *(root / 'platforms').glob('*/*/*.sh'),
    ]
    if (root / 'scripts/ref').is_file():
        candidates.append(root / 'scripts/ref')
    for path in sorted(set(candidates)):
        if not path.is_file():
            continue
        cleaned = strip_shell_comments(path.read_text(encoding='utf-8'))
        if FORBIDDEN_PROCESS_KILL_RE.search(cleaned):
            problems.append(f'{path.relative_to(root)}: forbidden pkill/killall; stop only owned PIDs or process groups')
    return problems


def check_macos_activity_reasons_ascii(root: Path) -> list[str]:
    problems: list[str] = []
    for rel_dir in ('platforms/macos/Sources', 'platforms/apple-shared/Sources'):
        base = root / rel_dir
        if not base.is_dir():
            continue
        for path in sorted(base.rglob('*.swift')):
            cleaned = strip_c_style_comments(path.read_text(encoding='utf-8'))
            for match in BEGIN_ACTIVITY_REASON_RE.finditer(cleaned):
                reason = match.group(1)
                if not reason.strip() or not all(32 <= ord(c) < 127 for c in reason):
                    problems.append(
                        f'{path.relative_to(root)}: beginActivity reason {reason!r} must be non-empty printable ASCII for pmset visibility'
                    )
    return problems


def check_build_target_and_opus_parity(root: Path) -> list[str]:
    problems: list[str] = []
    cargo_cfg = root / '.cargo/config.toml'
    if not cargo_cfg.is_file():
        return ['.cargo/config.toml: missing Cargo env configuration']
    cfg = tomllib.loads(cargo_cfg.read_text(encoding='utf-8'))
    env = cfg.get('env', {})
    libopus = env.get('LIBOPUS_NO_PKG')
    libopus_val = libopus.get('value') if isinstance(libopus, dict) else libopus
    if libopus_val != '1':
        problems.append('.cargo/config.toml: LIBOPUS_NO_PKG must be forced to "1"')
    macos_target = env.get('MACOSX_DEPLOYMENT_TARGET')
    macos_val = macos_target.get('value') if isinstance(macos_target, dict) else macos_target
    if macos_val != '14.0':
        problems.append(f'.cargo/config.toml: MACOSX_DEPLOYMENT_TARGET must be "14.0", got {macos_val!r}')

    verify_sh = root / 'scripts/verify-local.sh'
    if verify_sh.is_file():
        text = verify_sh.read_text(encoding='utf-8')
        if '-D clippy::panic' not in text:
            problems.append('scripts/verify-local.sh: must enforce -D clippy::panic on production --lib --bins')
        build_idx = text.find('cargo build --package koe-host-api')
        swift_idx = text.find('swift test --package-path "$root/platforms/apple-shared"')
        if build_idx == -1 or (swift_idx != -1 and build_idx > swift_idx):
            problems.append(
                'scripts/verify-local.sh: must rebuild koe-host-api static library before running Apple SwiftPM tests'
            )
        if 'MACOSX_DEPLOYMENT_TARGET=14.0' not in text:
            problems.append('scripts/verify-local.sh: must export MACOSX_DEPLOYMENT_TARGET=14.0')
        for key in REQUIRED_UNSET_CLOUD_KEYS:
            if not re.search(rf'unset\b[^\n]*\b{re.escape(key)}\b', text):
                problems.append(f'scripts/verify-local.sh: must unset ambient cloud key {key}')
    else:
        problems.append('scripts/verify-local.sh: missing')

    for pkg_rel in ('platforms/macos/Package.swift', 'platforms/apple-shared/Package.swift'):
        pkg = root / pkg_rel
        if pkg.is_file() and '.macOS(.v14)' not in pkg.read_text(encoding='utf-8'):
            problems.append(f'{pkg_rel}: must target .macOS(.v14) to match MACOSX_DEPLOYMENT_TARGET=14.0')
    return problems


def check_no_tracked_env_files(root: Path) -> list[str]:
    if not (root / '.git').exists():
        return []
    tracked = subprocess.check_output(['git', 'ls-files'], cwd=root, text=True).splitlines()
    problems = []
    for path in tracked:
        name = Path(path).name
        if name in ('.env', '.envrc') or name.startswith('.env.'):
            problems.append(f'{path}: secret environment file must never be committed')
    return problems


class ArchitectureContractsTest(unittest.TestCase):
    def _write(self, root: Path, rel: str, content: str) -> None:
        dest = root / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content, encoding='utf-8')

    def test_repository_passes_all_architecture_contracts(self) -> None:
        problems = [
            *check_crate_dependency_dag(REPO_ROOT),
            *check_unsafe_and_workspace_lints(REPO_ROOT),
            *check_no_production_curl(REPO_ROOT),
            *check_no_pkill_in_scripts(REPO_ROOT),
            *check_macos_activity_reasons_ascii(REPO_ROOT),
            *check_build_target_and_opus_parity(REPO_ROOT),
            *check_no_tracked_env_files(REPO_ROOT),
        ]
        self.assertEqual(problems, [], '\n'.join(problems))

    def test_rejects_layer_violation_and_engine_external_dependency(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ALLOWED_INTERNAL_DEPS:
                self._write(root, f'crates/{name}/Cargo.toml', f'[package]\nname = "{name}"\n')
            self._write(
                root,
                'crates/koe-client-providers/Cargo.toml',
                '[package]\nname = "koe-client-providers"\n[dependencies]\nkoe-client-services = { path = "../koe-client-services" }\n',
            )
            self._write(
                root,
                'crates/koe-engine/Cargo.toml',
                '[package]\nname = "koe-engine"\n[dependencies]\nreqwest = "0.12"\n',
            )
            problems = check_crate_dependency_dag(root)
            self.assertTrue(any('koe-client-providers' in p and 'koe-client-services' in p for p in problems), problems)
            self.assertTrue(any('koe-engine' in p and 'reqwest' in p for p in problems), problems)

    def test_rejects_missing_forbid_unsafe_and_missing_panic_deny(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(root, 'Cargo.toml', '[workspace.lints.rust]\nunsafe_code = "warn"\n[workspace.lints.clippy]\n')
            for rel in FORBID_UNSAFE_CRATE_ROOTS.values():
                self._write(root, rel, 'pub fn ok() {}\n')
            self._write(root, 'crates/koe-engine/src/lib.rs', '#![forbid(unsafe_code)]\n')
            self._write(root, 'crates/koe-engine/src/bad.rs', '#[allow(unsafe_code)]\nfn f() {}\n')
            problems = check_unsafe_and_workspace_lints(root)
            self.assertTrue(any('todo' in p for p in problems), problems)
            self.assertTrue(any('allow(unsafe_code)' in p for p in problems), problems)
            self.assertTrue(any('koe-runtime' in p for p in problems), problems)

    def test_rejects_curl_subprocess_and_ignores_comments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(root, 'crates/koe-runtime/src/ok.rs', '// never use /usr/bin/curl\n')
            self._write(root, 'platforms/macos/Sources/Bad.swift', 'let p = "/usr/bin/curl"\n')
            self._write(root, 'crates/koe-cli/src/bad.rs', 'let _ = Command::new("curl");\n')
            problems = check_no_production_curl(root)
            self.assertEqual(len(problems), 2, problems)
            self.assertFalse(any('ok.rs' in p for p in problems), problems)

    def test_rejects_pkill_in_scripts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(root, 'scripts/safe.sh', '# never run pkill\necho ok\n')
            self._write(root, 'scripts/bad.sh', 'pkill -f Koe\n')
            problems = check_no_pkill_in_scripts(root)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn('scripts/bad.sh', problems[0])

    def test_rejects_non_ascii_macos_activity_reason(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(
                root,
                'platforms/macos/Sources/Koe/Bad.swift',
                'ProcessInfo.processInfo.beginActivity(options: [.idleSystemSleepDisabled], reason: "正在录音")\n',
            )
            problems = check_macos_activity_reasons_ascii(root)
            self.assertEqual(len(problems), 1, problems)
            self.assertIn('ASCII', problems[0])

    def test_rejects_missing_opus_guard_and_ambient_key_unset(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(root, '.cargo/config.toml', '[env]\nMACOSX_DEPLOYMENT_TARGET = "13.0"\n')
            self._write(root, 'scripts/verify-local.sh', 'export MACOSX_DEPLOYMENT_TARGET=14.0\nunset DASHSCOPE_API_KEY\n')
            self._write(root, 'platforms/macos/Package.swift', 'platforms: [.macOS(.v13)]\n')
            problems = check_build_target_and_opus_parity(root)
            self.assertTrue(any('LIBOPUS_NO_PKG' in p for p in problems), problems)
            self.assertTrue(any('MACOSX_DEPLOYMENT_TARGET' in p for p in problems), problems)
            self.assertTrue(any('DEEPSEEK_API_KEY' in p for p in problems), problems)
            self.assertTrue(any('clippy::panic' in p for p in problems), problems)
            self.assertTrue(any('koe-host-api' in p for p in problems), problems)
            self.assertTrue(any('Package.swift' in p for p in problems), problems)


if __name__ == '__main__':
    unittest.main()
