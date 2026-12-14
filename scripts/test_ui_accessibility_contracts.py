#!/usr/bin/env python3
"""Static anti-regression contract checks for KoeMacUI and macOS menu bar accessibility IDs."""
from collections import Counter
from pathlib import Path
import re
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent

MAC_UI_DIR_REL = Path('platforms/apple-shared/Sources/KoeMacUI')
REGISTRY_FILE_REL = MAC_UI_DIR_REL / 'AccessibilityIDs.swift'
MENUBAR_ICON_FILE_REL = Path('platforms/macos/Sources/Koe/KoeMenuBarIcon.swift')

NON_VIEW_HELPER_FILES = frozenset({
    'AccessibilityIDs.swift',
    'DesignKit.swift',
    'InfoTip.swift',
    'KoeMacUIExports.swift',
})

REQUIRED_ACCESSIBILITY_VALUE_FILES = (
    MAC_UI_DIR_REL / 'SidebarView.swift',
    MAC_UI_DIR_REL / 'ActiveCaptureBar.swift',
    MAC_UI_DIR_REL / 'PlayerBarView.swift',
    MAC_UI_DIR_REL / 'ReviewViews.swift',
    MAC_UI_DIR_REL / 'CaptureView.swift',
    MENUBAR_ICON_FILE_REL,
)

REQUIRED_LEGACY_STATIC_IDS = {
    'active-capture-bar',
    'live-caption-bar',
    'live-caption-text',
    'live-minutes-page',
    'record-detail-highlight-bar',
}

RAW_ACCESSIBILITY_ID_PATTERN = re.compile(
    r'(?:\.accessibilityIdentifier|AccessibilityAnchor\s*\(\s*identifier:|setAccessibilityIdentifier)\s*\(\s*"([^"]*)"'
)
STATIC_ID_DECL_PATTERN = re.compile(r'public\s+static\s+let\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]*)"')
ALL_STATIC_IDS_BLOCK_PATTERN = re.compile(
    r'public\s+static\s+let\s+allStaticIDs\s*:\s*\[String\]\s*=\s*\[(.*?)\]',
    re.DOTALL,
)
NAMESPACE_BLOCK_PATTERN = re.compile(r'public\s+enum\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{')
MENUBAR_STATUS_CONST_PATTERN = re.compile(
    r'public\s+enum\s+MenuBar\s*\{[^}]*public\s+static\s+let\s+statusButton\s*=\s*"([^"]+)"',
    re.DOTALL,
)
SET_AX_ID_CALL_PATTERN = re.compile(r'setAccessibilityIdentifier\s*\(\s*([^)]+)\s*\)')
DISCLOSURE_GROUP_START_PATTERN = re.compile(r'\bDisclosureGroup\b')
CONTAIN_ELEMENT_PATTERN = re.compile(r'\.accessibilityElement\s*\(\s*children:\s*\.contain\s*\)')


def strip_swift_comments(source: str) -> str:
    """Remove // and /* */ comments while preserving string literals."""
    out: list[str] = []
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
            depth = 1
            i += 2
            while i + 1 < n and depth > 0:
                if source[i] == '/' and source[i + 1] == '*':
                    depth += 1
                    i += 2
                elif source[i] == '*' and source[i + 1] == '/':
                    depth -= 1
                    i += 2
                else:
                    i += 1
        else:
            out.append(ch)
            i += 1
    return ''.join(out)


def _skip_balanced(source: str, start: int, open_ch: str, close_ch: str) -> int:
    """Return index immediately after the matching close_ch, respecting strings."""
    n = len(source)
    depth = 0
    i = start
    in_string = False
    while i < n:
        ch = source[i]
        if in_string:
            if ch == '\\' and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if ch == '"':
            in_string = True
        elif ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return n


def _skip_ws(source: str, i: int) -> int:
    n = len(source)
    while i < n and source[i].isspace():
        i += 1
    return i


def _extract_chained_modifiers(source: str, start: int) -> str:
    """Collect dot-chained SwiftUI modifiers attached directly after a view expression."""
    n = len(source)
    i = _skip_ws(source, start)
    begin = i
    while i < n and source[i] == '.':
        i += 1
        while i < n and (source[i].isalnum() or source[i] == '_'):
            i += 1
        ws_after_name = _skip_ws(source, i)
        if ws_after_name < n and source[ws_after_name] == '(':
            i = _skip_balanced(source, ws_after_name, '(', ')')
            ws_after_paren = _skip_ws(source, i)
            if ws_after_paren < n and source[ws_after_paren] == '{':
                i = _skip_balanced(source, ws_after_paren, '{', '}')
        elif ws_after_name < n and source[ws_after_name] == '{':
            i = _skip_balanced(source, ws_after_name, '{', '}')
        else:
            i = ws_after_name
        i = _skip_ws(source, i)
    return source[begin:i]


def check_disclosure_group_and_container_ax_rules(root: Path) -> list[str]:
    problems: list[str] = []
    ui_dir = root / MAC_UI_DIR_REL
    if not ui_dir.is_dir():
        return [f'{MAC_UI_DIR_REL}: missing KoeMacUI directory']

    for path in sorted(ui_dir.glob('*.swift')):
        if path.name == 'AccessibilityIDs.swift':
            continue
        cleaned = strip_swift_comments(path.read_text(encoding='utf-8'))
        rel = path.relative_to(root)

        for match in DISCLOSURE_GROUP_START_PATTERN.finditer(cleaned):
            pos = _skip_ws(cleaned, match.end())
            matched_group = False
            if pos < len(cleaned) and cleaned[pos] == '(':
                pos = _skip_balanced(cleaned, pos, '(', ')')
                pos = _skip_ws(cleaned, pos)
                matched_group = True
            if pos < len(cleaned) and cleaned[pos] == '{':
                pos = _skip_balanced(cleaned, pos, '{', '}')
                pos = _skip_ws(cleaned, pos)
                matched_group = True
                if cleaned.startswith('label:', pos):
                    pos = _skip_ws(cleaned, pos + len('label:'))
                    if pos < len(cleaned) and cleaned[pos] == '{':
                        pos = _skip_balanced(cleaned, pos, '{', '}')
            if not matched_group:
                continue
            modifiers = _extract_chained_modifiers(cleaned, pos)
            if '.accessibilityIdentifier(' in modifiers or '.accessibilityValue(' in modifiers:
                line_no = cleaned.count('\n', 0, match.start()) + 1
                problems.append(
                    f'{rel}:{line_no}: DisclosureGroup must not carry direct .accessibilityIdentifier/.accessibilityValue '
                    f'(attach .accessibilityIdentifier to its label view instead so expanded children keep their own IDs)'
                )

        for match in CONTAIN_ELEMENT_PATTERN.finditer(cleaned):
            modifiers = _extract_chained_modifiers(cleaned, match.end())
            if '.accessibilityValue(' in modifiers:
                line_no = cleaned.count('\n', 0, match.start()) + 1
                problems.append(
                    f'{rel}:{line_no}: .accessibilityElement(children: .contain) container must not attach dead .accessibilityValue'
                )

    return problems


def check_registry_uniqueness_and_legacy_ids(root: Path) -> list[str]:
    problems: list[str] = []
    registry_path = root / REGISTRY_FILE_REL
    if not registry_path.is_file():
        return [f'{REGISTRY_FILE_REL}: missing centralized KoeAccessibilityID registry']

    cleaned = strip_swift_comments(registry_path.read_text(encoding='utf-8'))
    declarations = STATIC_ID_DECL_PATTERN.findall(cleaned)
    if not declarations:
        return [f'{REGISTRY_FILE_REL}: no public static let accessibility IDs found']

    values = [value for _, value in declarations]
    counts = Counter(values)
    for value, count in sorted(counts.items()):
        if count > 1:
            problems.append(f'{REGISTRY_FILE_REL}: duplicate static accessibility ID {value!r} ({count} occurrences)')
    for name, value in declarations:
        if not value.strip() or value != value.strip():
            problems.append(f'{REGISTRY_FILE_REL}: invalid empty/padded static ID {name}={value!r}')

    missing_legacy = sorted(REQUIRED_LEGACY_STATIC_IDS - set(values))
    for legacy in missing_legacy:
        problems.append(f'{REGISTRY_FILE_REL}: missing required legacy accessibility ID {legacy!r}')

    all_static_match = ALL_STATIC_IDS_BLOCK_PATTERN.search(cleaned)
    if not all_static_match:
        problems.append(f'{REGISTRY_FILE_REL}: missing public static let allStaticIDs: [String] = [...]')
    else:
        registered_refs = set(re.findall(r'\b([A-Za-z_][A-Za-z0-9_]*\.[A-Za-z_][A-Za-z0-9_]*)\b', all_static_match.group(1)))
        declared_refs: set[str] = set()
        current_namespace: str | None = None
        brace_depth = 0
        for line in cleaned.splitlines():
            stripped = line.strip()
            if brace_depth == 1:
                ns_match = NAMESPACE_BLOCK_PATTERN.match(stripped)
                if ns_match:
                    current_namespace = ns_match.group(1)
            if brace_depth == 2 and current_namespace:
                decl_match = STATIC_ID_DECL_PATTERN.search(stripped)
                if decl_match:
                    declared_refs.add(f'{current_namespace}.{decl_match.group(1)}')
            brace_depth += stripped.count('{') - stripped.count('}')
            if brace_depth <= 1:
                current_namespace = None

        missing_from_all = sorted(declared_refs - registered_refs)
        if missing_from_all:
            problems.append(
                f'{REGISTRY_FILE_REL}: static IDs missing from allStaticIDs: {missing_from_all}'
            )

    return problems


def check_no_raw_string_identifiers_and_view_coverage(root: Path) -> list[str]:
    problems: list[str] = []
    ui_dir = root / MAC_UI_DIR_REL
    if not ui_dir.is_dir():
        return [f'{MAC_UI_DIR_REL}: missing KoeMacUI directory']

    swift_files = sorted(ui_dir.glob('*.swift'))
    for path in swift_files:
        if path.name == 'AccessibilityIDs.swift':
            continue
        cleaned = strip_swift_comments(path.read_text(encoding='utf-8'))
        rel = path.relative_to(root)
        for match in RAW_ACCESSIBILITY_ID_PATTERN.finditer(cleaned):
            problems.append(
                f'{rel}: raw string accessibility identifier {match.group(1)!r} forbidden; use KoeAccessibilityID.*'
            )
        if path.name not in NON_VIEW_HELPER_FILES and 'KoeAccessibilityID.' not in cleaned:
            problems.append(f'{rel}: interactive view file must reference KoeAccessibilityID.*')

    return problems


def check_stateful_accessibility_values(root: Path) -> list[str]:
    problems: list[str] = []
    for rel in REQUIRED_ACCESSIBILITY_VALUE_FILES:
        path = root / rel
        if not path.is_file():
            problems.append(f'{rel}: missing required stateful view file')
            continue
        cleaned = strip_swift_comments(path.read_text(encoding='utf-8'))
        has_swiftui_value = '.accessibilityValue(' in cleaned
        has_appkit_value = '.setAccessibilityValue(' in cleaned
        if not (has_swiftui_value or has_appkit_value):
            problems.append(f'{rel}: stateful controls must attach semantic accessibilityValue')
    return problems


def check_menubar_status_identifier_contract(root: Path) -> list[str]:
    problems: list[str] = []
    registry_path = root / REGISTRY_FILE_REL
    menubar_path = root / MENUBAR_ICON_FILE_REL
    if not registry_path.is_file():
        return [f'{REGISTRY_FILE_REL}: missing registry']
    if not menubar_path.is_file():
        return [f'{MENUBAR_ICON_FILE_REL}: missing menu bar icon file']

    registry_cleaned = strip_swift_comments(registry_path.read_text(encoding='utf-8'))
    menubar_cleaned = strip_swift_comments(menubar_path.read_text(encoding='utf-8'))

    status_match = MENUBAR_STATUS_CONST_PATTERN.search(registry_cleaned)
    if not status_match:
        problems.append(f'{REGISTRY_FILE_REL}: missing MenuBar.statusButton constant')
        return problems
    expected_literal = f'"{status_match.group(1)}"'

    id_calls = [m.group(1).strip() for m in SET_AX_ID_CALL_PATTERN.finditer(menubar_cleaned)]
    valid_refs = {'KoeAccessibilityID.MenuBar.statusButton', expected_literal}
    if not any(arg in valid_refs for arg in id_calls):
        problems.append(
            f'{MENUBAR_ICON_FILE_REL}: must set status bar identifier to KoeAccessibilityID.MenuBar.statusButton '
            f'({expected_literal}), found {id_calls}'
        )
    if '.setAccessibilityValue(' not in menubar_cleaned:
        problems.append(f'{MENUBAR_ICON_FILE_REL}: must set semantic accessibility value on NSStatusBarButton')

    return problems


def check_all_accessibility_contracts(root: Path) -> list[str]:
    return [
        *check_registry_uniqueness_and_legacy_ids(root),
        *check_no_raw_string_identifiers_and_view_coverage(root),
        *check_disclosure_group_and_container_ax_rules(root),
        *check_stateful_accessibility_values(root),
        *check_menubar_status_identifier_contract(root),
    ]


class UiAccessibilityContractsTest(unittest.TestCase):
    def _write(self, root: Path, rel: Path | str, content: str) -> None:
        dest = root / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content, encoding='utf-8')

    def test_repository_passes_all_ui_accessibility_contracts(self) -> None:
        problems = check_all_accessibility_contracts(REPO_ROOT)
        self.assertEqual(problems, [], '\n'.join(problems))

    def test_rejects_raw_string_identifier_drift_and_ignores_comments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(
                root,
                MAC_UI_DIR_REL / 'GoodView.swift',
                '// .accessibilityIdentifier("commented-out")\n'
                'let id = KoeAccessibilityID.Workspace.root\n',
            )
            self._write(
                root,
                MAC_UI_DIR_REL / 'BadView.swift',
                'struct BadView { let x = view.accessibilityIdentifier("raw-drift") }\n',
            )
            problems = check_no_raw_string_identifiers_and_view_coverage(root)
            self.assertTrue(any('BadView.swift' in p and 'raw-drift' in p for p in problems), problems)
            self.assertFalse(any('GoodView.swift' in p for p in problems), problems)

    def test_rejects_duplicate_static_ids_and_missing_legacy_ids(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(
                root,
                REGISTRY_FILE_REL,
                'public enum KoeAccessibilityID {\n'
                '    public enum Workspace {\n'
                '        public static let a = "koe.dup.id"\n'
                '        public static let b = "koe.dup.id"\n'
                '    }\n'
                '    public static let allStaticIDs: [String] = [\n'
                '        Workspace.a,\n'
                '    ]\n'
                '}\n',
            )
            problems = check_registry_uniqueness_and_legacy_ids(root)
            self.assertTrue(any('duplicate static accessibility ID' in p and 'koe.dup.id' in p for p in problems), problems)
            self.assertTrue(any('active-capture-bar' in p for p in problems), problems)
            self.assertTrue(any('Workspace.b' in p and 'allStaticIDs' in p for p in problems), problems)

    def test_rejects_missing_view_coverage(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(root, MAC_UI_DIR_REL / 'InfoTip.swift', 'struct InfoTip {}\n')
            self._write(root, MAC_UI_DIR_REL / 'UncoveredView.swift', 'struct UncoveredView { var body: Int { 0 } }\n')
            problems = check_no_raw_string_identifiers_and_view_coverage(root)
            self.assertTrue(any('UncoveredView.swift' in p for p in problems), problems)
            self.assertFalse(any('InfoTip.swift' in p for p in problems), problems)

    def test_rejects_disclosure_group_direct_accessibility_identifier_and_container_value(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(
                root,
                MAC_UI_DIR_REL / 'GoodDisclosure.swift',
                'struct GoodDisclosure {\n'
                '    var body: some View {\n'
                '        DisclosureGroup(isExpanded: $open) {\n'
                '            TextField("x", text: $t).accessibilityIdentifier(KoeAccessibilityID.Settings.credentialsCustomChatEndpointField)\n'
                '        } label: {\n'
                '            Text("Advanced").accessibilityIdentifier(KoeAccessibilityID.Settings.credentialsAdvancedDisclosure)\n'
                '        }\n'
                '    }\n'
                '}\n',
            )
            self._write(
                root,
                MAC_UI_DIR_REL / 'BadDisclosure.swift',
                'struct BadDisclosure {\n'
                '    var body: some View {\n'
                '        DisclosureGroup("Advanced", isExpanded: $open) {\n'
                '            TextField("x", text: $t)\n'
                '        }\n'
                '        .font(.caption)\n'
                '        .accessibilityIdentifier(KoeAccessibilityID.Settings.credentialsAdvancedDisclosure)\n'
                '        VStack { Text("hi") }\n'
                '            .accessibilityElement(children: .contain)\n'
                '            .accessibilityIdentifier(KoeAccessibilityID.Today.timelineSection)\n'
                '            .accessibilityValue("3")\n'
                '    }\n'
                '}\n',
            )
            self._write(
                root,
                MAC_UI_DIR_REL / 'BadTrailingDisclosure.swift',
                'struct BadTrailingDisclosure {\n'
                '    var body: some View {\n'
                '        DisclosureGroup {\n'
                '            Toggle("x", isOn: $flag)\n'
                '        } label: {\n'
                '            Text("More")\n'
                '        }\n'
                '        .accessibilityIdentifier(KoeAccessibilityID.Dji.moreReceiverDisclosure)\n'
                '    }\n'
                '}\n',
            )
            problems = check_disclosure_group_and_container_ax_rules(root)
            self.assertFalse(any('GoodDisclosure.swift' in p for p in problems), problems)
            self.assertTrue(any('BadDisclosure.swift' in p and 'DisclosureGroup' in p for p in problems), problems)
            self.assertTrue(any('BadTrailingDisclosure.swift' in p and 'DisclosureGroup' in p for p in problems), problems)
            self.assertTrue(any('BadDisclosure.swift' in p and 'contain' in p for p in problems), problems)

    def test_rejects_missing_stateful_accessibility_values_and_menubar_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._write(
                root,
                REGISTRY_FILE_REL,
                'public enum KoeAccessibilityID {\n'
                '    public enum MenuBar { public static let statusButton = "koe.menubar.status" }\n'
                '}\n',
            )
            for rel in REQUIRED_ACCESSIBILITY_VALUE_FILES:
                self._write(root, rel, 'struct Stub {}\n')
            self._write(
                root,
                MENUBAR_ICON_FILE_REL,
                'func apply(_ button: Any) { button.setAccessibilityIdentifier("wrong.id") }\n',
            )
            value_problems = check_stateful_accessibility_values(root)
            self.assertEqual(len(value_problems), len(REQUIRED_ACCESSIBILITY_VALUE_FILES), value_problems)

            menubar_problems = check_menubar_status_identifier_contract(root)
            self.assertTrue(any('statusButton' in p for p in menubar_problems), menubar_problems)
            self.assertTrue(any('accessibility value' in p for p in menubar_problems), menubar_problems)


if __name__ == '__main__':
    unittest.main()
