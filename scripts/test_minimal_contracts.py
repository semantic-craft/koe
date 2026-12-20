#!/usr/bin/env python3
"""Minimal cross-host static contract guards (no synthetic meta-tests)."""
from __future__ import annotations

import ast
from collections import Counter
from pathlib import Path
import re
from typing import NamedTuple
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent
RUST_HOST_API_DIR = REPO_ROOT / 'crates/koe-host-api/src'
C_HOST_API_HEADER = REPO_ROOT / 'platforms/apple-shared/Sources/CKoeHostApi/include/koe_host_api.h'
RUST_RUNTIME_LIB_RS = REPO_ROOT / 'crates/koe-runtime/src/lib.rs'
RUST_LOCAL_BRIDGE_RS = REPO_ROOT / 'crates/koe-host-api/src/local_bridge.rs'
ANDROID_CLIENT_JNI_CPP = REPO_ROOT / 'platforms/android/native/client_jni.cpp'
PROJECTION_DIR = REPO_ROOT / 'crates/koe-runtime/src/projection'
ACCESSIBILITY_REGISTRY = REPO_ROOT / 'platforms/apple-shared/Sources/KoeMacUI/AccessibilityIDs.swift'

CLIENT_STATUS_CHECK_DIRS = (
    REPO_ROOT / 'platforms/apple-shared/Sources/KoeAppleCore',
    REPO_ROOT / 'platforms/apple-shared/Sources/KoeMacUI',
    REPO_ROOT / 'platforms/macos/Sources/Koe',
    REPO_ROOT / 'platforms/ios/App/Sources',
    REPO_ROOT / 'platforms/android/gradle-app/app/src/main/java',
)
FORBIDDEN_RECORD_STATUS_LITERALS = ('转写中', '整理中', '等待转写')
EXPECTED_MAX_COMMAND_JSON_BYTES = 2 * 1024 * 1024
REQUIRED_LEGACY_STATIC_IDS = frozenset(
    {
        'active-capture-bar',
        'live-caption-bar',
        'live-caption-text',
        'live-minutes-page',
        'record-detail-highlight-bar',
    }
)
RUST_PRIMITIVE_TO_C = {
    '()': 'void', 'bool': 'bool', 'u8': 'uint8_t', 'u16': 'uint16_t',
    'u32': 'uint32_t', 'u64': 'uint64_t', 'i8': 'int8_t', 'i16': 'int16_t',
    'i32': 'int32_t', 'i64': 'int64_t', 'usize': 'size_t', 'isize': 'ptrdiff_t',
    'c_char': 'char', 'c_void': 'void',
}
ATTR_STACK = r'((?:\s*#\[(?:[^\[\]]|\[[^\]]*\])*\])+)'


class CSignature(NamedTuple):
    return_type: str
    param_types: tuple[str, ...]


class CAbiSurface(NamedTuple):
    functions: dict[str, CSignature]
    structs: dict[str, tuple[tuple[str, str], ...]]
    callbacks: dict[str, CSignature]


def strip_comments(source: str, *, nested_block: bool = False) -> str:
    out: list[str] = []
    i, n, in_str = 0, len(source), False
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ''
        if in_str:
            out.append(ch)
            if ch == '\\' and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
        elif ch == '"':
            in_str = True
            out.append(ch)
            i += 1
        elif ch == "'" and nxt == '\\' and i + 3 < n and source[i + 3] == "'":
            out.append(source[i : i + 4])
            i += 4
        elif ch == "'" and i + 2 < n and nxt not in ('\\', "'", '\n', '\r') and source[i + 2] == "'":
            out.append(source[i : i + 3])
            i += 3
        elif ch == '/' and nxt == '/':
            i += 2
            while i < n and source[i] != '\n':
                i += 1
        elif ch == '/' and nxt == '*':
            depth, i = 1, i + 2
            while i < n and depth > 0:
                pair = source[i : i + 2]
                if nested_block and pair == '/*':
                    depth, i = depth + 1, i + 2
                elif pair == '*/':
                    depth, i = depth - 1, i + 2
                else:
                    if source[i] == '\n':
                        out.append('\n')
                    i += 1
        else:
            out.append(ch)
            i += 1
    return ''.join(out)


def extract_block(text: str, open_idx: int, open_ch: str, close_ch: str) -> tuple[str, int]:
    depth, in_str, i, n = 0, False, open_idx, len(text)
    while i < n:
        ch = text[i]
        if in_str:
            if ch == '\\' and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return text[open_idx + 1 : i], i + 1
        i += 1
    raise ValueError(f'unclosed {open_ch!r} at index {open_idx}')


def split_top_level(text: str, sep: str = ',') -> list[str]:
    parts: list[str] = []
    start = brace = paren = bracket = angle = 0
    in_str, i, n = False, 0, len(text)
    while i < n:
        ch = text[i]
        if in_str:
            if ch == '\\' and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == '{':
            brace += 1
        elif ch == '}':
            brace = max(0, brace - 1)
        elif ch == '(':
            paren += 1
        elif ch == ')':
            paren = max(0, paren - 1)
        elif ch == '[':
            bracket += 1
        elif ch == ']':
            bracket = max(0, bracket - 1)
        elif ch == '<':
            angle += 1
        elif ch == '>':
            angle = max(0, angle - 1)
        elif ch == sep and not (brace or paren or bracket or angle):
            parts.append(text[start:i])
            start = i + 1
        i += 1
    parts.append(text[start:])
    return [p.strip() for p in parts if p.strip()]


def eval_int_expr(expr: str) -> int:
    def _eval(node: ast.AST) -> int:
        if isinstance(node, ast.Constant) and isinstance(node.value, int) and not isinstance(node.value, bool):
            return node.value
        if isinstance(node, ast.BinOp):
            left, right = _eval(node.left), _eval(node.right)
            ops = {ast.Mult: left * right, ast.Add: left + right, ast.Sub: left - right, ast.LShift: left << right}
            if type(node.op) in ops:
                return ops[type(node.op)]
        raise ValueError(f'unsupported int expression: {expr!r}')

    return _eval(ast.parse(expr.strip().replace('_', ''), mode='eval').body)


def rust_type_to_c(type_expr: str, cb_names: frozenset[str]) -> str:
    expr = re.sub(r'\s+', ' ', type_expr.strip())
    if not expr or expr == '()':
        return 'void'
    if expr.startswith('[') and expr.endswith(']'):
        elem, count = expr[1:-1].rsplit(';', 1)
        return f'{rust_type_to_c(elem, cb_names)}[{eval_int_expr(count)}]'
    if expr.startswith('*const '):
        return f'const {rust_type_to_c(expr[7:], cb_names)}*'
    if expr.startswith('*mut '):
        return f'{rust_type_to_c(expr[5:], cb_names)}*'
    opt = re.fullmatch(r'(?:::(?:std|core)::option::|(?:std|core)::option::)?Option<\s*(.+?)\s*>', expr)
    if opt:
        inner = opt.group(1).strip().rsplit('::', 1)[-1]
        if inner in cb_names:
            return inner
        raise ValueError(f'unsupported Option<T> in C ABI signature: {expr}')
    leaf = expr.rsplit('::', 1)[-1]
    return RUST_PRIMITIVE_TO_C.get(leaf, leaf)


def normalize_c_type(raw: str) -> str:
    text = re.sub(r'\s+', ' ', raw.strip())
    return re.sub(r'\s*\]', ']', re.sub(r'\s*\[\s*', '[', re.sub(r'\s*\*\s*', '*', text)))


def parse_c_decl(decl: str) -> tuple[str, str]:
    clean = re.sub(r'\s+', ' ', decl.strip())
    suffix = ''
    while (m := re.search(r'\[\s*([^\]]+)\s*\]\s*$', clean)) is not None:
        suffix = f'[{eval_int_expr(m.group(1))}]' + suffix
        clean = clean[: m.start()].rstrip()
    name_m = re.search(r'([A-Za-z_][A-Za-z0-9_]*)\s*$', clean)
    if not name_m:
        raise ValueError(f'failed to parse C declarator: {decl!r}')
    return name_m.group(1), normalize_c_type(clean[: name_m.start()].strip() + suffix)


def parse_c_params(params: str) -> tuple[str, ...]:
    s = params.strip()
    return () if not s or s == 'void' else tuple(parse_c_decl(p)[1] for p in split_top_level(s))


def parse_rust_c_abi(sources: list[str]) -> CAbiSurface:
    cleaned = [strip_comments(s) for s in sources]
    callbacks: dict[str, CSignature] = {}
    structs: dict[str, tuple[tuple[str, str], ...]] = {}
    functions: dict[str, CSignature] = {}
    cb_re = re.compile(r'\bpub\s+type\s+([A-Za-z_]\w*)\s*=\s*(?:unsafe\s+)?extern\s+"C"\s+fn\s*\(')
    for src in cleaned:
        for m in cb_re.finditer(src):
            params, after = extract_block(src, m.end() - 1, '(', ')')
            tail = src[after : src.index(';', after)].strip()
            ret = tail[2:].strip() if tail.startswith('->') else '()'
            p_types = tuple(rust_type_to_c(p.split(':', 1)[-1], frozenset()) for p in split_top_level(params))
            callbacks[m.group(1)] = CSignature(rust_type_to_c(ret, frozenset()), p_types)
    cb_names = frozenset(callbacks)
    for src in cleaned:
        for m in re.finditer(ATTR_STACK + r'\s*pub\s+struct\s+([A-Za-z_]\w*)\s*\{', src):
            if not any('C' in [t.strip() for t in split_top_level(extract_block(m.group(1), r.end() - 1, '(', ')')[0])]
                       for r in re.finditer(r'#\[repr\s*\(', m.group(1))):
                continue
            body, _ = extract_block(src, m.end() - 1, '{', '}')
            fields: list[tuple[str, str]] = []
            for entry in split_top_level(body):
                pos = 0
                while True:
                    while pos < len(entry) and entry[pos].isspace():
                        pos += 1
                    if not entry.startswith('#[', pos):
                        break
                    _, pos = extract_block(entry, pos + 1, '[', ']')
                fm = re.match(r'^(?:pub(?:\([^)]*\))?\s+)?([A-Za-z_]\w*)\s*:\s*(.+)$', entry[pos:].strip(), re.S)
                if not fm:
                    raise ValueError(f'bad #[repr(C)] field in {m.group(2)}: {entry!r}')
                fields.append((fm.group(1), rust_type_to_c(fm.group(2), cb_names)))
            structs[m.group(2)] = tuple(fields)
        for m in re.finditer(ATTR_STACK + r'\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?extern\s+"C"\s+fn\s+([A-Za-z_]\w*)\s*\(', src):
            attrs = m.group(1)
            exp = re.search(r'#\[(?:unsafe\s*\(\s*export_name\s*=\s*"([^"]+)"\s*\)|export_name\s*=\s*"([^"]+)")\]', attrs)
            fn_name = (exp.group(1) or exp.group(2)) if exp else (m.group(2) if re.search(r'#\[(?:unsafe\s*\(\s*no_mangle\s*\)|no_mangle)\]', attrs) else None)
            if not fn_name:
                continue
            params, after = extract_block(src, m.end() - 1, '(', ')')
            tail = src[after : src.index('{', after)].strip()
            ret = tail[2:].strip() if tail.startswith('->') else '()'
            p_types = tuple(rust_type_to_c(p.split(':', 1)[1], cb_names) for p in split_top_level(params))
            functions[fn_name] = CSignature(rust_type_to_c(ret, cb_names), p_types)
    return CAbiSurface(functions=functions, structs=structs, callbacks=callbacks)


def parse_c_header_abi(header: str) -> CAbiSurface:
    lines = [ln for ln in strip_comments(header).splitlines() if not ln.lstrip().startswith('#')]
    body = '\n'.join(lines)
    while (em := re.search(r'\bextern\s+"C"\s*\{', body)) is not None:
        inner, after = extract_block(body, em.end() - 1, '{', '}')
        body = body[: em.start()] + '\n' + inner + '\n' + body[after:]
    body = re.sub(r'\bextern\s+"C"\s+', '', body)
    callbacks: dict[str, CSignature] = {}
    structs: dict[str, tuple[tuple[str, str], ...]] = {}
    functions: dict[str, CSignature] = {}
    i, n = 0, len(body)
    while i < n:
        while i < n and (body[i].isspace() or body[i] == ';'):
            i += 1
        if i >= n:
            break
        if re.match(r'typedef\s+struct\b', body[i:]):
            brace = body.index('{', i)
            s_body, after = extract_block(body, brace, '{', '}')
            semi = body.index(';', after)
            structs[body[after:semi].strip()] = tuple(parse_c_decl(s) for s in split_top_level(s_body, ';'))
            i = semi + 1
            continue
        semi = body.index(';', i)
        stmt = re.sub(r'\s+', ' ', body[i:semi].strip())
        i = semi + 1
        if cb := re.fullmatch(r'typedef\s+(.+?)\s*\(\s*\*\s*([A-Za-z_]\w*)\s*\)\s*\((.*)\)', stmt):
            callbacks[cb.group(2)] = CSignature(normalize_c_type(cb.group(1)), parse_c_params(cb.group(3)))
        elif fn := re.fullmatch(r'(.+?)\s*\((.*)\)', stmt):
            name, ret = parse_c_decl(fn.group(1))
            functions[name] = CSignature(ret, parse_c_params(fn.group(2)))
        else:
            raise ValueError(f'unrecognized C declaration: {stmt!r}')
    return CAbiSurface(functions=functions, structs=structs, callbacks=callbacks)


def validate_c_abi_parity(rust: CAbiSurface, header: CAbiSurface) -> list[str]:
    errs: list[str] = []
    for label, r_map, h_map in (('callback', rust.callbacks, header.callbacks), ('function', rust.functions, header.functions)):
        for name in sorted(set(r_map) - set(h_map)):
            errs.append(f'Rust exports {label} {name!r}, missing from koe_host_api.h')
        for name in sorted(set(h_map) - set(r_map)):
            errs.append(f'header declares {label} {name!r}, missing from Rust')
        for name in sorted(set(r_map) & set(h_map)):
            if r_map[name] != h_map[name]:
                errs.append(f'{label} {name!r} mismatch: Rust={r_map[name]!r}, header={h_map[name]!r}')
    for name in sorted(set(rust.structs) ^ set(header.structs)):
        errs.append(f'struct {name!r} present on only one side of C ABI')
    for name in sorted(set(rust.structs) & set(header.structs)):
        if rust.structs[name] != header.structs[name]:
            errs.append(f'struct {name!r} layout mismatch: Rust={rust.structs[name]!r}, header={header.structs[name]!r}')
    return errs


def validate_command_size_limits(runtime_src: str, bridge_src: str, jni_src: str) -> list[str]:
    errs: list[str] = []
    for src, pat, label in (
        (runtime_src, r'\bpub\s+const\s+MAX_COMMAND_JSON_BYTES\s*:\s*usize\s*=\s*([^;]+);', 'MAX_COMMAND_JSON_BYTES'),
        (bridge_src, r'\b(?:pub\s+)?const\s+MAX_LINE_BYTES\s*:\s*u64\s*=\s*([^;]+);', 'MAX_LINE_BYTES'),
        (jni_src, r'\bconstexpr\s+size_t\s+kMaxCommandJsonBytes\s*=\s*([^;]+);', 'kMaxCommandJsonBytes'),
    ):
        m = re.search(pat, strip_comments(src))
        if not m:
            errs.append(f'missing constant {label}')
        elif (val := eval_int_expr(m.group(1))) != EXPECTED_MAX_COMMAND_JSON_BYTES:
            errs.append(f'{label} is {val}, expected {EXPECTED_MAX_COMMAND_JSON_BYTES}')
    return errs


def find_forbidden_status_literals(files: list[tuple[str, str]]) -> list[str]:
    pat = re.compile('"(?:' + '|'.join(re.escape(t) for t in FORBIDDEN_RECORD_STATUS_LITERALS) + ')"')
    hits: list[str] = []
    for rel, src in files:
        for lineno, line in enumerate(strip_comments(src).splitlines(), start=1):
            for m in pat.finditer(line):
                hits.append(f'{rel}:{lineno}: forbidden client record status literal {m.group(0)}')
    return hits


def find_projection_untyped_values(files: list[tuple[str, str]]) -> list[str]:
    hits: list[str] = []
    for rel, src in files:
        clean = strip_comments(src)
        for m in re.finditer(r'\bserde_json\s*::\s*Value\b', clean):
            line = clean.count('\n', 0, m.start()) + 1
            hits.append(f'{rel}:{line}: forbidden serde_json::Value in projection')
        for sm in re.finditer(r'\bstruct\s+([A-Za-z_]\w*(?:Dto|ProjectionFragments))\b[^{]*\{', clean):
            body, _ = extract_block(clean, sm.end() - 1, '{', '}')
            if re.search(r'\bValue\b', body):
                line = clean.count('\n', 0, sm.start()) + 1
                hits.append(f'{rel}:{line}: struct {sm.group(1)} must not hold untyped Value')
    return hits


def check_accessibility_registry(source: str, label: str) -> list[str]:
    clean = strip_comments(source, nested_block=True)
    decl_re = re.compile(r'public\s+static\s+let\s+([A-Za-z_]\w*)\s*=\s*"([^"]*)"')
    decls = decl_re.findall(clean)
    if not decls:
        return [f'{label}: no public static let accessibility IDs found']
    errs: list[str] = []
    values = [v for _, v in decls]
    for val, count in sorted(Counter(values).items()):
        if count > 1:
            errs.append(f'{label}: duplicate static accessibility ID {val!r} ({count}x)')
    for name, val in decls:
        if not val.strip() or val != val.strip():
            errs.append(f'{label}: invalid empty/padded static ID {name}={val!r}')
    for legacy in sorted(REQUIRED_LEGACY_STATIC_IDS - set(values)):
        errs.append(f'{label}: missing required legacy accessibility ID {legacy!r}')
    all_m = re.search(r'public\s+static\s+let\s+allStaticIDs\s*:\s*\[String\]\s*=\s*\[(.*?)\]', clean, re.S)
    if not all_m:
        errs.append(f'{label}: missing allStaticIDs')
    else:
        registered = set(re.findall(r'\b([A-Za-z_]\w*\.[A-Za-z_]\w*)\b', all_m.group(1)))
        declared: set[str] = set()
        namespace, depth = None, 0
        for raw in clean.splitlines():
            line = raw.strip()
            if depth == 1 and (ns := re.match(r'public\s+enum\s+([A-Za-z_]\w*)\s*\{', line)):
                namespace = ns.group(1)
            if depth == 2 and namespace and (dm := decl_re.search(line)):
                declared.add(f'{namespace}.{dm.group(1)}')
            depth += line.count('{') - line.count('}')
            if depth <= 1:
                namespace = None
        if missing := sorted(declared - registered):
            errs.append(f'{label}: static IDs missing from allStaticIDs: {missing}')
    return errs


class MinimalContractsTest(unittest.TestCase):
    def test_c_header_abi_parity(self) -> None:
        sources = [
            p.read_text(encoding='utf-8')
            for p in sorted(RUST_HOST_API_DIR.rglob('*.rs'))
            if not p.name.endswith('_tests.rs') and p.name != 'tests.rs' and 'tests' not in p.relative_to(RUST_HOST_API_DIR).parts[:-1]
        ]
        rust_abi = parse_rust_c_abi(sources)
        header_abi = parse_c_header_abi(C_HOST_API_HEADER.read_text(encoding='utf-8'))
        self.assertEqual(len(rust_abi.functions), 19)
        self.assertEqual(set(rust_abi.structs), {'KoePcmReceipt', 'KoePlaybackReceipt', 'KoeOwnedBytes'})
        self.assertEqual(set(rust_abi.callbacks), {'KoeCredentialCallback', 'KoeWakeupCallback'})
        self.assertEqual(validate_c_abi_parity(rust_abi, header_abi), [])

    def test_command_size_limits_parity(self) -> None:
        errs = validate_command_size_limits(
            RUST_RUNTIME_LIB_RS.read_text(encoding='utf-8'),
            RUST_LOCAL_BRIDGE_RS.read_text(encoding='utf-8'),
            ANDROID_CLIENT_JNI_CPP.read_text(encoding='utf-8'),
        )
        self.assertEqual(errs, [], '\n'.join(errs))

    def test_no_client_chinese_record_status_checks(self) -> None:
        files = [
            (str(p.relative_to(REPO_ROOT)), p.read_text(encoding='utf-8'))
            for d in CLIENT_STATUS_CHECK_DIRS
            for ext in ('*.swift', '*.kt')
            for p in sorted(d.rglob(ext))
        ]
        self.assertGreaterEqual(len(files), 40)
        hits = find_forbidden_status_literals(files)
        self.assertEqual(hits, [], '\n'.join(hits))

    def test_projection_no_untyped_serde_value(self) -> None:
        files = [
            (str(p.relative_to(REPO_ROOT)), p.read_text(encoding='utf-8'))
            for p in sorted(PROJECTION_DIR.glob('*.rs'))
        ]
        self.assertGreaterEqual(len(files), 5)
        hits = find_projection_untyped_values(files)
        self.assertEqual(hits, [], '\n'.join(hits))

    def test_accessibility_static_ids_unique_and_legacy(self) -> None:
        errs = check_accessibility_registry(
            ACCESSIBILITY_REGISTRY.read_text(encoding='utf-8'),
            str(ACCESSIBILITY_REGISTRY.relative_to(REPO_ROOT)),
        )
        self.assertEqual(errs, [], '\n'.join(errs))


if __name__ == '__main__':
    unittest.main()
