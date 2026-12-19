#!/usr/bin/env python3
"""Static contract checks for SnapshotDto typing, Rust<->Swift<->Kotlin DTO parity, and JNI receipts."""
from __future__ import annotations

from pathlib import Path
import json
import re
from typing import Literal, NamedTuple
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent
RUST_RUNTIME_SRC = REPO_ROOT / 'crates/koe-runtime/src'
RUST_PROJECTION_MOD = RUST_RUNTIME_SRC / 'projection/mod.rs'
RUST_HOST_API_LIB = REPO_ROOT / 'crates/koe-host-api/src/lib.rs'
SWIFT_CORE_DIR = REPO_ROOT / 'platforms/apple-shared/Sources/KoeAppleCore'
KOTLIN_CORE_DIR = (
    REPO_ROOT / 'platforms/android/gradle-app/app/src/main/java/com/semanticcraft/koe/core'
)
KOTLIN_BRIDGE_CLIENT = KOTLIN_CORE_DIR / 'HostBridgeClient.kt'
KOTLIN_CONTRACT_TEST = (
    REPO_ROOT
    / 'platforms/android/gradle-app/app/src/test/java/com/semanticcraft/koe/core/RustSnapshotContractTest.kt'
)
ANDROID_CLIENT_JNI_CPP = REPO_ROOT / 'platforms/android/native/client_jni.cpp'

# Each ProjectionFragments field holds a pre-serialized RawValue for a typed Rust DTO root.
PROJECTION_FRAGMENT_FIELD_TYPES: dict[str, str] = {
    'records': 'LiveRecordRowDto',
    'record_window': 'RecordWindowDto',
    'record_search': 'RecordSearchDto',
    'trash_records': 'TrashRecordRowDto',
    'tasks': 'SourcedItemRowDto',
    'memories': 'SourcedItemRowDto',
    'review_counts': 'ReviewCountsDto',
    'workspaces': 'ModeWorkspacesDto',
}

# Structs whose wire fields are flattened into a parent DTO or serialized through a parent enum/wrapper.
FLATTENED_OR_INLINE_RUST_TYPES: frozenset[str] = frozenset(
    {
        'ProjectionFragments',
        'Telemetry',
        'DjiCaseSnapshot',
        'DayEventDto',
        'DetailSummaryDto',
    }
)

SNAPSHOT_DTO_PARITY_MAP: tuple[tuple[str, str, str], ...] = (
    ('SnapshotDto', 'HostSnapshot', 'HostSnapshot'),
    ('PlatformProfileDto', 'HostPlatformSnapshot', 'HostPlatformSnapshot'),
    ('SpeechSnapshotDto', 'SpeechSnapshot', 'SpeechSnapshot'),
    ('SpeechModelDto', 'SpeechModelSnapshot', 'SpeechModelSnapshot'),
    ('LifecycleSnapshotDto', 'LifecycleSnapshot', 'LifecycleSnapshot'),
    ('ActiveCapture', 'ActiveCaptureSnapshot', 'ActiveCaptureSnapshot'),
    ('MicrophoneSnapshotDto', 'MicrophoneSnapshot', 'MicrophoneSnapshot'),
    ('MicrophoneLaneDto', 'CaptureLaneSnapshot', 'CaptureLaneSnapshot'),
    ('CaptureStudioDto', 'CaptureStudioSnapshot', 'CaptureStudioSnapshot'),
    ('AudioInputDto', 'AudioInputSnapshot', 'AudioInputSnapshot'),
    ('AudioStorageDto', 'AudioStorageSnapshot', 'AudioStorageSnapshot'),
    ('LiveRecordRowDto', 'RecordSnapshot', 'RecordSnapshot'),
    ('RecordWindowDto', 'RecordWindowSnapshot', 'RecordWindowSnapshot'),
    ('RecordSearchDto', 'RecordSearchSnapshot', 'RecordSearchSnapshot'),
    ('RecordSearchHitDto', 'RecordSearchHitSnapshot', 'RecordSearchHitSnapshot'),
    ('TrashRecordRowDto', 'TrashRecordSnapshot', 'TrashRecordSnapshot'),
    ('SourcedItemRowDto', 'TaskSnapshot', 'TaskSnapshot'),
    ('SourcedItemRowDto', 'MemorySnapshot', 'MemorySnapshot'),
    ('ReviewCountsDto', 'ReviewCountsSnapshot', 'ReviewCountsSnapshot'),
    ('ModeWorkspacesDto', 'ModeWorkspacesSnapshot', 'ModeWorkspacesSnapshot'),
    ('ModePickerDto', 'ModePickerSnapshot', 'ModePickerSnapshot'),
    ('ModeCardDto', 'ModePickerCardSnapshot', 'ModePickerCardSnapshot'),
    ('QuickNoteDto', 'QuickNoteWorkspaceSnapshot', 'QuickNoteWorkspaceSnapshot'),
    ('ProjectCountDto', 'QuickNoteProjectCountSnapshot', 'QuickNoteProjectCountSnapshot'),
    ('QuickNoteCardDto', 'QuickNoteCardSnapshot', 'QuickNoteCardSnapshot'),
    ('QuickNoteTopicDto', 'QuickNoteTopicSnapshot', 'QuickNoteTopicSnapshot'),
    ('WorkspaceItemDto', 'WorkspaceSourcedItemSnapshot', 'WorkspaceSourcedItemSnapshot'),
    ('AllDayWorkspaceDto', 'AllDayWorkspaceSnapshot', 'AllDayWorkspaceSnapshot'),
    ('DaySpanDto', 'AllDaySpanSnapshot', 'AllDaySpanSnapshot'),
    ('DayEventSliceDto', 'AllDayEventSliceSnapshot', 'AllDayEventSliceSnapshot'),
    ('DayDecisionDto', 'AllDayDecisionSnapshot', 'AllDayDecisionSnapshot'),
    ('DailyReviewHighlightDto', 'AllDayDailyReviewHighlightSnapshot', 'AllDayDailyReviewHighlightSnapshot'),
    ('DailyReviewDto', 'AllDayDailyReviewSnapshot', 'AllDayDailyReviewSnapshot'),
    ('LiveMinutesWorkspaceDto', 'LiveMinutesWorkspaceSnapshot', 'LiveMinutesWorkspaceSnapshot'),
    ('CoverageDto', 'MeetingCoverageSnapshot', 'MeetingCoverageSnapshot'),
    ('PastMeetingDto', 'PastMeetingSnapshot', 'PastMeetingSnapshot'),
    ('TranscriptLine', 'SegmentSnapshot', 'SegmentSnapshot'),
    ('SourceView', 'SourceSnapshot', 'SourceSnapshot'),
    ('SummaryChapterDto', 'SummaryChapterSnapshot', 'SummaryChapterSnapshot'),
    ('StructuredPointDto', 'StructuredPointSnapshot', 'StructuredPointSnapshot'),
    ('StructuredTopicDto', 'StructuredTopicSnapshot', 'StructuredTopicSnapshot'),
    ('StructuredMinutesDto', 'StructuredMinutesSnapshot', 'StructuredMinutesSnapshot'),
    ('SummarySection', 'SummarySnapshot', 'SummarySnapshot'),
    ('ImportedSummaryDto', 'SummarySnapshot', 'SummarySnapshot'),
    ('UndoTrashDto', 'UndoTrashSnapshot', 'UndoTrashSnapshot'),
    ('RecordDetailDto', 'RecordDetailSnapshot', 'RecordDetailSnapshot'),
    ('SpeakerSummaryDto', 'SpeakerSummarySnapshot', 'SpeakerSummarySnapshot'),
    ('CaptureLaneDto', 'CaptureLaneDetailSnapshot', 'CaptureLaneDetailSnapshot'),
    ('CaptureSpanDto', 'CaptureSpanSnapshot', 'CaptureSpanSnapshot'),
    ('AskSnapshotDto', 'AskSnapshot', 'AskSnapshot'),
    ('AskMessageDto', 'AskMessageSnapshot', 'AskMessageSnapshot'),
    ('DeviceDto', 'DeviceSnapshot', 'DeviceSnapshot'),
    ('DeviceFileDto', 'DeviceFileSnapshot', 'DeviceFileSnapshot'),
    ('GuideDto', 'DeviceGuideSnapshot', 'DeviceGuideSnapshot'),
    ('DjiSnapshotDto', 'DjiSnapshot', 'DjiSnapshot'),
    ('Transmitter', 'DjiTransmitterSnapshot', 'DjiTransmitterSnapshot'),
    ('VolumeSnapshot', 'DjiVolumeSnapshot', 'DjiVolumeSnapshot'),
    ('Outbound', 'DjiOutboundSnapshot', 'DjiOutboundSnapshot'),
    ('LiveCaptionDto', 'LiveCaptionSnapshot', 'LiveCaptionSnapshot'),
    ('AppUpdateDto', 'AppUpdateSnapshot', 'AppUpdateSnapshot'),
    ('ProviderSnapshotDto', 'ProviderSnapshot', 'ProviderSnapshot'),
    ('ProviderCatalogDto', 'ProviderCatalogSnapshot', 'ProviderCatalogSnapshot'),
    ('QwenAsrModelOptionDto', 'QwenAsrModelOption', 'QwenAsrModelOption'),
    ('LlmModelOptionDto', 'LlmModelOption', 'LlmModelOption'),
    ('PlaybackSnapshotDto', 'PlaybackSnapshot', 'PlaybackSnapshot'),
    ('PlaybackLaneDto', 'PlaybackLaneSnapshot', 'PlaybackLaneSnapshot'),
    ('PlaybackAssetDto', 'PlaybackAssetSnapshot', 'PlaybackAssetSnapshot'),
    ('PlaybackSegmentDto', 'PlaybackSegmentSnapshot', 'PlaybackSegmentSnapshot'),
    ('InboxSyncDto', 'InboxSyncSnapshot', 'InboxSyncSnapshot'),
)

# Bounded allowlist for intentional client-side omissions from shared Rust DTOs.
INTENTIONAL_CLIENT_OMISSIONS: dict[tuple[str, str], frozenset[str]] = {
    ('SourcedItemRowDto', 'MemorySnapshot'): frozenset({'completed', 'due'}),
}

RUST_SCALAR_STRING_ENUMS: frozenset[str] = frozenset(
    {
        'Page',
        'Readiness',
        'CaptureMode',
        'CaptureAction',
        'AudioInputTransport',
    }
)

RUST_SCALAR_OR_ENUM_TYPES: frozenset[str] = (
    frozenset(
        {
            'bool',
            'u8',
            'u16',
            'u32',
            'u64',
            'usize',
            'i8',
            'i16',
            'i32',
            'i64',
            'isize',
            'f32',
            'f64',
            'str',
            'String',
            'PathBuf',
            'RawValue',
            'Error',
        }
    )
    | RUST_SCALAR_STRING_ENUMS
)

KOTLIN_RECEIPT_FIELD_TO_RUST: dict[str, str] = {
    'level': 'level_milli',
}


class SerdeAttrs(NamedTuple):
    rename: str | None
    rename_all: str | None
    rename_all_fields: str | None
    tag: str | None
    flatten: bool
    skip: bool


class RustFieldDef(NamedTuple):
    rust_name: str
    wire_name: str
    raw_type: str
    flatten: bool
    skip: bool


class RustVariantDef(NamedTuple):
    name: str
    tuple_types: tuple[str, ...]
    struct_fields: tuple[RustFieldDef, ...]


class RustTypeDef(NamedTuple):
    name: str
    kind: Literal['struct', 'enum']
    source_path: str
    derives_serialize: bool
    repr_c: bool
    serde_attrs: SerdeAttrs
    fields: tuple[RustFieldDef, ...]
    variants: tuple[RustVariantDef, ...]


class KotlinClassDef(NamedTuple):
    name: str
    keys: frozenset[str]
    defaults: dict[str, str | None]


def _skip_literal(source: str, i: int) -> int | None:
    n = len(source)
    ch = source[i]
    if ch == '"':
        j = i + 1
        while j < n:
            if source[j] == '\\' and j + 1 < n:
                j += 2
                continue
            if source[j] == '"':
                return j + 1
            j += 1
        return n
    if ch in ('r', 'b') and (i == 0 or not (source[i - 1].isalnum() or source[i - 1] == '_')):
        j = i + 1
        if ch == 'b':
            if j < n and source[j] == 'r':
                j += 1
            else:
                return None
        hashes = 0
        while j < n and source[j] == '#':
            hashes += 1
            j += 1
        if j < n and source[j] == '"':
            j += 1
            closing = '"' + ('#' * hashes)
            end = source.find(closing, j)
            return n if end == -1 else end + len(closing)
        return None
    if ch == "'" and i + 2 < n:
        if source[i + 1] == '\\':
            j = i + 2
            limit = min(n, i + 14)
            while j < limit and source[j] != '\n':
                if source[j] == "'" and j > i + 2:
                    return j + 1
                j += 1
        elif source[i + 1] not in ("'", '\n') and source[i + 2] == "'":
            return i + 3
    return None


def strip_c_style_comments(source: str) -> str:
    out: list[str] = []
    i = 0
    n = len(source)
    while i < n:
        lit_end = _skip_literal(source, i)
        if lit_end is not None:
            out.append(source[i:lit_end])
            i = lit_end
            continue
        ch = source[i]
        if ch == '/' and i + 1 < n and source[i + 1] == '/':
            i += 2
            while i < n and source[i] != '\n':
                i += 1
            continue
        if ch == '/' and i + 1 < n and source[i + 1] == '*':
            i += 2
            depth = 1
            while i + 1 < n and depth > 0:
                if source[i] == '/' and source[i + 1] == '*':
                    depth += 1
                    i += 2
                elif source[i] == '*' and source[i + 1] == '/':
                    depth -= 1
                    i += 2
                else:
                    if source[i] == '\n':
                        out.append('\n')
                    i += 1
            continue
        out.append(ch)
        i += 1
    return ''.join(out)


def extract_balanced_block(
    text: str, open_idx: int, open_ch: str = '{', close_ch: str = '}'
) -> tuple[str, int]:
    if open_idx < 0 or open_idx >= len(text) or text[open_idx] != open_ch:
        raise ValueError(f'expected {open_ch!r} at index {open_idx}')
    depth = 0
    i = open_idx
    n = len(text)
    while i < n:
        lit_end = _skip_literal(text, i)
        if lit_end is not None:
            i = lit_end
            continue
        ch = text[i]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return text[open_idx + 1 : i], i + 1
        i += 1
    raise ValueError(f'unclosed {open_ch!r} starting at index {open_idx}')


def split_top_level(text: str, sep: str = ',') -> list[str]:
    parts: list[str] = []
    start = 0
    brace = paren = bracket = angle = 0
    i = 0
    n = len(text)
    while i < n:
        lit_end = _skip_literal(text, i)
        if lit_end is not None:
            i = lit_end
            continue
        ch = text[i]
        if ch == '{':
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
        elif ch == sep and brace == 0 and paren == 0 and bracket == 0 and angle == 0:
            parts.append(text[start:i])
            start = i + 1
        i += 1
    parts.append(text[start:])
    return [part.strip() for part in parts if part.strip()]


def serde_snake_case(name: str) -> str:
    out: list[str] = []
    for i, ch in enumerate(name):
        if i > 0 and ch.isupper():
            out.append('_')
        out.append(ch.lower())
    return ''.join(out)


def serde_camel_case(name: str) -> str:
    parts = name.split('_')
    return parts[0] + ''.join(p[:1].upper() + p[1:] for p in parts[1:] if p)


def apply_serde_rule(name: str, rule: str | None) -> str:
    if not rule:
        return name
    if rule == 'snake_case':
        return serde_snake_case(name)
    if rule == 'camelCase':
        return serde_camel_case(name)
    if rule == 'kebab-case':
        return serde_snake_case(name).replace('_', '-')
    if rule == 'SCREAMING_SNAKE_CASE':
        return serde_snake_case(name).upper()
    if rule == 'lowercase':
        return name.lower()
    if rule == 'UPPERCASE':
        return name.upper()
    if rule == 'PascalCase':
        return ''.join(p[:1].upper() + p[1:] for p in name.split('_') if p)
    return name


def consume_rust_attributes(text: str, pos: int) -> tuple[str, int]:
    attrs: list[str] = []
    n = len(text)
    while pos < n:
        while pos < n and text[pos].isspace():
            pos += 1
        if text.startswith('#[', pos):
            inner, next_pos = extract_balanced_block(text, pos + 1, '[', ']')
            attrs.append(f'#[{inner}]')
            pos = next_pos
        else:
            break
    return '\n'.join(attrs), pos


def parse_serde_attrs(attr_text: str) -> SerdeAttrs:
    rename: str | None = None
    rename_all: str | None = None
    rename_all_fields: str | None = None
    tag: str | None = None
    flatten = False
    skip = False
    for match in re.finditer(r'#\[serde\(', attr_text):
        inner, _ = extract_balanced_block(attr_text, match.end() - 1, '(', ')')
        for item in split_top_level(inner):
            if m := re.fullmatch(r'rename_all\s*=\s*"([^"]+)"', item):
                rename_all = m.group(1)
            elif m := re.fullmatch(r'rename_all_fields\s*=\s*"([^"]+)"', item):
                rename_all_fields = m.group(1)
            elif m := re.fullmatch(r'rename\s*=\s*"([^"]+)"', item):
                rename = m.group(1)
            elif m := re.fullmatch(r'rename\s*\(\s*serialize\s*=\s*"([^"]+)"\s*\)', item):
                rename = m.group(1)
            elif m := re.fullmatch(r'tag\s*=\s*"([^"]+)"', item):
                tag = m.group(1)
            elif item == 'flatten':
                flatten = True
            elif item in ('skip', 'skip_serializing'):
                skip = True
    return SerdeAttrs(
        rename=rename,
        rename_all=rename_all,
        rename_all_fields=rename_all_fields,
        tag=tag,
        flatten=flatten,
        skip=skip,
    )


def has_derive_serialize(attr_text: str) -> bool:
    for match in re.finditer(r'#\[derive\(', attr_text):
        inner, _ = extract_balanced_block(attr_text, match.end() - 1, '(', ')')
        for item in split_top_level(inner):
            if item.split('::')[-1] == 'Serialize':
                return True
    return False


def has_repr_c(attr_text: str) -> bool:
    for match in re.finditer(r'#\[repr\(', attr_text):
        inner, _ = extract_balanced_block(attr_text, match.end() - 1, '(', ')')
        if 'C' in split_top_level(inner):
            return True
    return False


def strip_cfg_test_blocks(source: str) -> str:
    clean = strip_c_style_comments(source)
    out: list[str] = []
    i = 0
    n = len(clean)
    while i < n:
        m = re.search(r'#\[cfg\([^]]*\btest\b[^]]*\)\]\s*mod\s+[A-Za-z_][A-Za-z0-9_]*\s*\{', clean[i:])
        if not m:
            out.append(clean[i:])
            break
        out.append(clean[i : i + m.start()])
        brace_idx = i + m.end() - 1
        _, next_i = extract_balanced_block(clean, brace_idx, '{', '}')
        i = next_i
    return ''.join(out)


def parse_rust_struct_fields(body: str, rename_all: str | None) -> tuple[RustFieldDef, ...]:
    fields: list[RustFieldDef] = []
    for entry in split_top_level(body):
        attr_text, pos = consume_rust_attributes(entry, 0)
        rest = entry[pos:].strip()
        m = re.match(
            r'^(?:pub(?:\([^)]*\))?\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$',
            rest,
            re.DOTALL,
        )
        if not m:
            continue
        rust_name = m.group(1)
        raw_type = re.sub(r'\s+', ' ', m.group(2).strip())
        f_attrs = parse_serde_attrs(attr_text)
        wire_name = (
            f_attrs.rename
            if f_attrs.rename is not None
            else apply_serde_rule(rust_name, rename_all)
        )
        fields.append(
            RustFieldDef(
                rust_name=rust_name,
                wire_name=wire_name,
                raw_type=raw_type,
                flatten=f_attrs.flatten,
                skip=f_attrs.skip,
            )
        )
    return tuple(fields)


def parse_rust_enum_variants(
    body: str, rename_all_fields: str | None
) -> tuple[RustVariantDef, ...]:
    variants: list[RustVariantDef] = []
    for entry in split_top_level(body):
        attr_text, pos = consume_rust_attributes(entry, 0)
        rest = entry[pos:].strip()
        ident_match = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)', rest)
        if not ident_match:
            continue
        v_name = ident_match.group(1)
        v_attrs = parse_serde_attrs(attr_text)
        if v_attrs.skip:
            continue
        after = rest[ident_match.end() :].lstrip()
        tuple_types: tuple[str, ...] = ()
        struct_fields: tuple[RustFieldDef, ...] = ()
        if after.startswith('{'):
            block, _ = extract_balanced_block(after, 0, '{', '}')
            rule = v_attrs.rename_all if v_attrs.rename_all is not None else rename_all_fields
            struct_fields = parse_rust_struct_fields(block, rule)
        elif after.startswith('('):
            block, _ = extract_balanced_block(after, 0, '(', ')')
            tuple_types = tuple(re.sub(r'\s+', ' ', part.strip()) for part in split_top_level(block))
        variants.append(
            RustVariantDef(name=v_name, tuple_types=tuple_types, struct_fields=struct_fields)
        )
    return tuple(variants)


def parse_rust_types_in_source(
    source: str, source_path: str
) -> tuple[dict[str, RustTypeDef], dict[str, str]]:
    clean = strip_cfg_test_blocks(source)
    types: dict[str, RustTypeDef] = {}
    aliases: dict[str, str] = {}

    for m in re.finditer(
        r'(?:^|\n)\s*(?:pub(?:\([^)]*\))?\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)(?:<[^>]*>)?\s*=\s*([^;]+);',
        clean,
    ):
        aliases[m.group(1)] = re.sub(r'\s+', ' ', m.group(2).strip())

    decl_pattern = re.compile(
        r'((?:\s*#\[(?:[^\[\]]|\[[^\]]*\])*\])*)\s*(?:pub(?:\([^)]*\))?\s+)?'
        r'(struct|enum)\s+([A-Za-z_][A-Za-z0-9_]*)(?:<[^>{;]*>)?\s*(?:where[^{;]+)?\{'
    )
    for m in decl_pattern.finditer(clean):
        attr_text = m.group(1)
        kind = m.group(2)
        name = m.group(3)
        body, _ = extract_balanced_block(clean, m.end() - 1, '{', '}')
        s_attrs = parse_serde_attrs(attr_text)
        derives_ser = has_derive_serialize(attr_text)
        repr_c = has_repr_c(attr_text)
        if kind == 'struct':
            fields = parse_rust_struct_fields(body, s_attrs.rename_all)
            variants: tuple[RustVariantDef, ...] = ()
        else:
            fields = ()
            variants = parse_rust_enum_variants(body, s_attrs.rename_all_fields)
        types[name] = RustTypeDef(
            name=name,
            kind=kind,
            source_path=source_path,
            derives_serialize=derives_ser,
            repr_c=repr_c,
            serde_attrs=s_attrs,
            fields=fields,
            variants=variants,
        )
    return types, aliases


def load_rust_runtime_types(
    src_dir: Path, overrides: dict[Path, str] | None = None
) -> tuple[dict[str, RustTypeDef], dict[str, str]]:
    override_map = {p.resolve(): txt for p, txt in (overrides or {}).items()}
    all_types: dict[str, RustTypeDef] = {}
    all_aliases: dict[str, str] = {}
    for rs_file in sorted(src_dir.rglob('*.rs')):
        rel_parts = rs_file.relative_to(src_dir).parts
        if 'tests' in rel_parts or rs_file.name == 'tests.rs':
            continue
        resolved = rs_file.resolve()
        text = override_map.get(resolved, rs_file.read_text(encoding='utf-8'))
        rel_str = str(rs_file.relative_to(src_dir))
        file_types, file_aliases = parse_rust_types_in_source(text, rel_str)
        all_types.update(file_types)
        all_aliases.update(file_aliases)
    return all_types, all_aliases


def unwrap_rust_type_name(raw_type: str, aliases: dict[str, str], seen: set[str] | None = None) -> str:
    visited = seen if seen is not None else set()
    t = raw_type.strip()
    while t.startswith('&'):
        t = t[1:].lstrip()
        if t.startswith("'"):
            t = re.sub(r"^'[A-Za-z_][A-Za-z0-9_]*\s*", '', t)
        if t.startswith('mut '):
            t = t[4:].lstrip()
    if t.startswith('[') and t.endswith(']'):
        inner = t[1:-1].strip()
        elem = split_top_level(inner, ';')[0]
        return unwrap_rust_type_name(elem, aliases, visited)

    generic_match = re.match(r'^([A-Za-z0-9_:]+)\s*<(.+)>$', t)
    if generic_match:
        outer = generic_match.group(1).split('::')[-1]
        args = split_top_level(generic_match.group(2), ',')
        if outer in ('Option', 'Vec', 'VecDeque', 'Box', 'Shared', 'Arc'):
            return unwrap_rust_type_name(args[0], aliases, visited)
        if outer == 'BTreeMap' and len(args) >= 2:
            return unwrap_rust_type_name(args[1], aliases, visited)
        if outer == 'Result' and args:
            return unwrap_rust_type_name(args[0], aliases, visited)
        if outer in aliases and outer not in visited:
            visited.add(outer)
            return unwrap_rust_type_name(aliases[outer], aliases, visited)
        return outer

    leaf = t.split('::')[-1]
    if leaf in aliases and leaf not in visited:
        visited.add(leaf)
        return unwrap_rust_type_name(aliases[leaf], aliases, visited)
    return leaf


def contains_untyped_json_value(raw_type: str, aliases: dict[str, str]) -> bool:
    if unwrap_rust_type_name(raw_type, aliases) == 'Value':
        return True
    return bool(re.search(r'\b(?:serde_json\s*::\s*)?Value\b', raw_type))


def resolve_rust_wire_keys(
    type_name: str,
    rust_types: dict[str, RustTypeDef],
    aliases: dict[str, str],
) -> frozenset[str]:
    if type_name not in rust_types:
        raise KeyError(f'Rust DTO type {type_name!r} not found')
    tdef = rust_types[type_name]
    if tdef.kind == 'struct':
        keys: set[str] = set()
        for field in tdef.fields:
            if field.skip:
                continue
            if field.flatten:
                target = unwrap_rust_type_name(field.raw_type, aliases)
                if target in rust_types:
                    keys.update(resolve_rust_wire_keys(target, rust_types, aliases))
                else:
                    raise ValueError(
                        f'Rust DTO {type_name}.{field.rust_name} flattens unknown type {field.raw_type!r}'
                    )
            else:
                keys.add(field.wire_name)
        return frozenset(keys)

    keys = set()
    if tdef.serde_attrs.tag:
        keys.add(tdef.serde_attrs.tag)
    for variant in tdef.variants:
        for field in variant.struct_fields:
            if not field.skip:
                keys.add(field.wire_name)
        for tuple_type in variant.tuple_types:
            target = unwrap_rust_type_name(tuple_type, aliases)
            if target in rust_types:
                keys.update(resolve_rust_wire_keys(target, rust_types, aliases))
    return frozenset(keys)


def _validate_and_enqueue_rust_type(
    source_path: str,
    owner_desc: str,
    raw_type: str,
    rust_types: dict[str, RustTypeDef],
    aliases: dict[str, str],
    visited: set[str],
    queue: list[str],
    problems: list[str],
) -> None:
    if contains_untyped_json_value(raw_type, aliases):
        problems.append(f'{source_path}: {owner_desc} uses untyped JSON Value ({raw_type!r})')
        return
    target = unwrap_rust_type_name(raw_type, aliases)
    if target in RUST_SCALAR_STRING_ENUMS:
        enum_def = rust_types.get(target)
        if enum_def is None or enum_def.kind != 'enum' or any(
            v.tuple_types or v.struct_fields for v in enum_def.variants
        ):
            problems.append(
                f'{source_path}: {owner_desc} scalar enum {target!r} is no longer a unit-only enum'
            )
        return
    if target in RUST_SCALAR_OR_ENUM_TYPES:
        return
    if target in rust_types:
        if target not in visited:
            queue.append(target)
    else:
        problems.append(f'{source_path}: {owner_desc} references unmapped type {target!r} ({raw_type!r})')


def discover_reachable_rust_dtos(
    rust_types: dict[str, RustTypeDef],
    aliases: dict[str, str],
) -> tuple[set[str], list[str]]:
    visited: set[str] = set()
    problems: list[str] = []
    queue: list[str] = ['SnapshotDto']
    while queue:
        current = queue.pop(0)
        if current in visited:
            continue
        if current not in rust_types:
            problems.append(f'reachable Rust DTO {current!r} could not be parsed')
            continue
        visited.add(current)
        tdef = rust_types[current]
        if current == 'ProjectionFragments':
            actual_fields = {f.rust_name for f in tdef.fields if not f.skip}
            expected_fields = set(PROJECTION_FRAGMENT_FIELD_TYPES)
            if actual_fields != expected_fields:
                problems.append(
                    f'ProjectionFragments fields drifted: actual={sorted(actual_fields)} '
                    f'expected={sorted(expected_fields)}'
                )
            for field in tdef.fields:
                if field.skip:
                    continue
                if contains_untyped_json_value(field.raw_type, aliases):
                    problems.append(
                        f'{tdef.source_path}: ProjectionFragments.{field.rust_name} uses untyped JSON Value '
                        f'({field.raw_type!r})'
                    )
                elif unwrap_rust_type_name(field.raw_type, aliases) != 'RawValue':
                    problems.append(
                        f'{tdef.source_path}: ProjectionFragments.{field.rust_name} must wrap RawValue, '
                        f'got {field.raw_type!r}'
                    )
            for target in PROJECTION_FRAGMENT_FIELD_TYPES.values():
                if target not in visited:
                    queue.append(target)
            continue

        if tdef.kind == 'struct':
            for field in tdef.fields:
                if field.skip:
                    continue
                _validate_and_enqueue_rust_type(
                    tdef.source_path,
                    f'{current}.{field.rust_name}',
                    field.raw_type,
                    rust_types,
                    aliases,
                    visited,
                    queue,
                    problems,
                )
        else:
            for variant in tdef.variants:
                for field in variant.struct_fields:
                    if field.skip:
                        continue
                    _validate_and_enqueue_rust_type(
                        tdef.source_path,
                        f'{current}::{variant.name}.{field.rust_name}',
                        field.raw_type,
                        rust_types,
                        aliases,
                        visited,
                        queue,
                        problems,
                    )
                for tuple_type in variant.tuple_types:
                    _validate_and_enqueue_rust_type(
                        tdef.source_path,
                        f'{current}::{variant.name}',
                        tuple_type,
                        rust_types,
                        aliases,
                        visited,
                        queue,
                        problems,
                    )
    return visited, problems


def parse_swift_coding_keys(struct_body: str) -> dict[str, str]:
    match = re.search(r'\benum\s+CodingKeys\b[^{]*\{', struct_body)
    if not match:
        return {}
    block, _ = extract_balanced_block(struct_body, match.end() - 1, '{', '}')
    keys: dict[str, str] = {}
    for line in block.splitlines():
        stripped = line.strip()
        if not stripped.startswith('case '):
            continue
        rest = stripped[len('case ') :].rstrip(';')
        for item in split_top_level(rest, ','):
            if m := re.fullmatch(r'([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]+)"', item):
                keys[m.group(1)] = m.group(2)
            elif m := re.fullmatch(r'([A-Za-z_][A-Za-z0-9_]*)', item):
                keys[m.group(1)] = m.group(1)
    return keys


def parse_swift_stored_properties(struct_body: str) -> frozenset[str]:
    keys: set[str] = set()
    i = 0
    n = len(struct_body)
    brace = paren = bracket = 0
    lines: list[str] = []
    line_start = 0
    in_string = False
    while i < n:
        ch = struct_body[i]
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
        elif ch == '{':
            if brace == 0 and paren == 0 and bracket == 0:
                lines.append(struct_body[line_start : i + 1])
            brace += 1
        elif ch == '}':
            brace = max(0, brace - 1)
            if brace == 0:
                line_start = i + 1
        elif ch == '(':
            paren += 1
        elif ch == ')':
            paren = max(0, paren - 1)
        elif ch == '[':
            bracket += 1
        elif ch == ']':
            bracket = max(0, bracket - 1)
        elif ch == '\n' and brace == 0 and paren == 0 and bracket == 0:
            lines.append(struct_body[line_start:i])
            line_start = i + 1
        i += 1
    if line_start < n and brace == 0:
        lines.append(struct_body[line_start:])

    for raw_line in lines:
        line = raw_line.strip()
        if not line or re.search(r'\bstatic\b', line):
            continue
        m = re.match(
            r'^(?:(?:public|internal|private|fileprivate)\s+)*(?:let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$',
            line,
        )
        if not m:
            continue
        prop_name = m.group(1)
        rest = m.group(2).strip()
        # Computed properties open `{` without a default initializer `=`.
        if rest.endswith('{') and '=' not in rest:
            continue
        keys.add(prop_name)
    return frozenset(keys)


def parse_swift_snapshot_structs_in_source(source: str) -> dict[str, frozenset[str]]:
    clean = strip_c_style_comments(source)
    structs: dict[str, frozenset[str]] = {}
    pattern = re.compile(
        r'\b(?:public\s+|internal\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*([^{]+)\{'
    )
    for m in pattern.finditer(clean):
        name = m.group(1)
        conformances = {part.strip() for part in m.group(2).split(',')}
        if not ({'Codable', 'Decodable'} & conformances):
            continue
        body, _ = extract_balanced_block(clean, m.end() - 1, '{', '}')
        coding_keys = parse_swift_coding_keys(body)
        if coding_keys:
            structs[name] = frozenset(coding_keys.values())
        else:
            structs[name] = parse_swift_stored_properties(body)
    return structs


def load_swift_snapshot_structs(
    swift_dir: Path, overrides: dict[Path, str] | None = None
) -> dict[str, frozenset[str]]:
    override_map = {p.resolve(): txt for p, txt in (overrides or {}).items()}
    structs: dict[str, frozenset[str]] = {}
    for swift_file in sorted(swift_dir.glob('*.swift')):
        resolved = swift_file.resolve()
        text = override_map.get(resolved, swift_file.read_text(encoding='utf-8'))
        structs.update(parse_swift_snapshot_structs_in_source(text))
    return structs


def consume_kotlin_annotation(text: str, pos: int) -> tuple[str, int]:
    n = len(text)
    start = pos
    pos += 1
    while pos < n and (text[pos].isalnum() or text[pos] in ('_', '.', ':')):
        pos += 1
    ws_pos = pos
    while ws_pos < n and text[ws_pos].isspace():
        ws_pos += 1
    if ws_pos < n and text[ws_pos] == '(':
        _, pos = extract_balanced_block(text, ws_pos, '(', ')')
    return text[start:pos], pos


def parse_kotlin_serializable_classes_in_source(source: str) -> dict[str, KotlinClassDef]:
    clean = strip_c_style_comments(source)
    classes: dict[str, KotlinClassDef] = {}
    pattern = re.compile(
        r'@Serializable\b\s*(?:(?:public|internal|private)\s+)?data\s+class\s+([A-Za-z_][A-Za-z0-9_]*)\s*\('
    )
    for m in pattern.finditer(clean):
        name = m.group(1)
        params_text, _ = extract_balanced_block(clean, m.end() - 1, '(', ')')
        keys: set[str] = set()
        defaults: dict[str, str | None] = {}
        for param in split_top_level(params_text):
            pos = 0
            n = len(param)
            annotations: list[str] = []
            while pos < n:
                while pos < n and param[pos].isspace():
                    pos += 1
                if pos < n and param[pos] == '@':
                    ann, pos = consume_kotlin_annotation(param, pos)
                    annotations.append(ann)
                    continue
                break
            if any(re.match(r'^@(?:[A-Za-z0-9_.]*\.)?Transient\b', ann) for ann in annotations):
                continue
            rest = param[pos:].strip()
            vm = re.match(
                r'^(?:(?:override|public|internal|private)\s+)*(?:val|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$',
                rest,
                re.DOTALL,
            )
            if not vm:
                continue
            prop_name = vm.group(1)
            type_and_default = vm.group(2).strip()
            default_expr: str | None = None
            eq_parts = split_top_level(type_and_default, '=')
            if len(eq_parts) >= 2:
                default_expr = '='.join(eq_parts[1:]).strip()
            serial_name: str | None = None
            for ann in annotations:
                if sm := re.match(r'^@(?:[A-Za-z0-9_.]*\.)?SerialName\s*\(\s*"([^"]+)"\s*\)$', ann):
                    serial_name = sm.group(1)
            wire_key = serial_name if serial_name is not None else prop_name
            keys.add(wire_key)
            defaults[wire_key] = default_expr
        classes[name] = KotlinClassDef(name=name, keys=frozenset(keys), defaults=defaults)
    return classes


def load_kotlin_snapshot_classes(
    kotlin_dir: Path, overrides: dict[Path, str] | None = None
) -> dict[str, KotlinClassDef]:
    override_map = {p.resolve(): txt for p, txt in (overrides or {}).items()}
    classes: dict[str, KotlinClassDef] = {}
    for kt_file in sorted(kotlin_dir.glob('*.kt')):
        resolved = kt_file.resolve()
        text = override_map.get(resolved, kt_file.read_text(encoding='utf-8'))
        classes.update(parse_kotlin_serializable_classes_in_source(text))
    return classes


def check_detail_summary_custom_serialize(
    projection_mod_source: str,
    rust_types: dict[str, RustTypeDef],
    aliases: dict[str, str],
) -> list[str]:
    clean = strip_c_style_comments(projection_mod_source)
    problems: list[str] = []
    if not re.search(r'\bimpl\s+Serialize\s+for\s+DetailSummaryDto\b', clean):
        problems.append('projection/mod.rs: missing impl Serialize for DetailSummaryDto')
        return problems
    imported_keys = resolve_rust_wire_keys('ImportedSummaryDto', rust_types, aliases)
    minutes_keys = resolve_rust_wire_keys('SummarySection', rust_types, aliases)
    if imported_keys != minutes_keys:
        problems.append(
            f'DetailSummaryDto element schemas drifted: ImportedSummaryDto={sorted(imported_keys)} '
            f'vs SummarySection={sorted(minutes_keys)}'
        )
    return problems


def check_snapshot_dto_parity(
    rust_src_dir: Path = RUST_RUNTIME_SRC,
    swift_dir: Path = SWIFT_CORE_DIR,
    kotlin_dir: Path = KOTLIN_CORE_DIR,
    rust_overrides: dict[Path, str] | None = None,
    swift_overrides: dict[Path, str] | None = None,
    kotlin_overrides: dict[Path, str] | None = None,
) -> list[str]:
    resolved_rust_overrides = {p.resolve(): txt for p, txt in (rust_overrides or {}).items()}
    rust_types, aliases = load_rust_runtime_types(rust_src_dir, resolved_rust_overrides)
    swift_structs = load_swift_snapshot_structs(swift_dir, swift_overrides)
    kotlin_classes = load_kotlin_snapshot_classes(kotlin_dir, kotlin_overrides)

    problems: list[str] = []
    proj_mod_path = (rust_src_dir / 'projection/mod.rs').resolve()
    proj_source = resolved_rust_overrides.get(proj_mod_path)
    if proj_source is None:
        proj_source = proj_mod_path.read_text(encoding='utf-8')
    problems.extend(check_detail_summary_custom_serialize(proj_source, rust_types, aliases))

    reachable, reach_problems = discover_reachable_rust_dtos(rust_types, aliases)
    problems.extend(reach_problems)

    mapped_rust_names = {rust_name for rust_name, _, _ in SNAPSHOT_DTO_PARITY_MAP}
    unmapped = sorted(reachable - mapped_rust_names - FLATTENED_OR_INLINE_RUST_TYPES)
    if unmapped:
        problems.append(
            f'reachable Rust SnapshotDto types missing from SNAPSHOT_DTO_PARITY_MAP: {unmapped}'
        )

    for rust_name, swift_name, kotlin_name in SNAPSHOT_DTO_PARITY_MAP:
        if rust_name not in rust_types:
            problems.append(f'missing Rust DTO {rust_name}')
            continue
        if swift_name not in swift_structs:
            problems.append(f'missing Swift snapshot struct {swift_name} (for Rust {rust_name})')
            continue
        if kotlin_name not in kotlin_classes:
            problems.append(f'missing Kotlin @Serializable data class {kotlin_name} (for Rust {rust_name})')
            continue

        rust_keys = resolve_rust_wire_keys(rust_name, rust_types, aliases)
        allowed_omit = INTENTIONAL_CLIENT_OMISSIONS.get((rust_name, swift_name), frozenset())
        if not allowed_omit.issubset(rust_keys):
            problems.append(
                f'stale allowlist omission for ({rust_name}, {swift_name}): '
                f'{sorted(allowed_omit - rust_keys)}'
            )
        expected_client_keys = rust_keys - allowed_omit

        swift_keys = swift_structs[swift_name]
        missing_swift = sorted(expected_client_keys - swift_keys)
        extra_swift = sorted(swift_keys - expected_client_keys)
        if missing_swift or extra_swift:
            problems.append(
                f'Swift {swift_name} drifted from Rust {rust_name}: '
                f'missing={missing_swift} extra={extra_swift}'
            )

        kotlin_keys = kotlin_classes[kotlin_name].keys
        missing_kotlin = sorted(expected_client_keys - kotlin_keys)
        extra_kotlin = sorted(kotlin_keys - expected_client_keys)
        if missing_kotlin or extra_kotlin:
            problems.append(
                f'Kotlin {kotlin_name} drifted from Rust {rust_name}: '
                f'missing={missing_kotlin} extra={extra_kotlin}'
            )

    for name in ('DjiVolumeDescriptor', 'DjiVolumeSnapshot'):
        volume = kotlin_classes.get(name)
        if volume is None or volume.defaults.get('stagedReadOnly') != 'false':
            problems.append(f'Kotlin {name}.stagedReadOnly must default to false')

    speech_model = kotlin_classes.get('SpeechModelSnapshot')
    if speech_model is not None and speech_model.defaults.get('state') != '"missing"':
        problems.append(
            f'Kotlin SpeechModelSnapshot.state default must be "missing", '
            f'got {speech_model.defaults.get("state")!r}'
        )

    device_snapshot = kotlin_classes.get('DeviceSnapshot')
    if device_snapshot is not None and device_snapshot.defaults.get('storageLabel') != '"—"':
        problems.append(
            f'Kotlin DeviceSnapshot.storageLabel default must be "—", '
            f'got {device_snapshot.defaults.get("storageLabel")!r}'
        )

    return problems


def parse_rust_repr_c_fields(source: str, struct_name: str) -> list[str]:
    types, _ = parse_rust_types_in_source(source, 'crates/koe-host-api/src/lib.rs')
    tdef = types.get(struct_name)
    if tdef is None or tdef.kind != 'struct':
        raise ValueError(f'failed to locate Rust struct {struct_name}')
    if not tdef.repr_c:
        raise ValueError(f'Rust struct {struct_name} must declare #[repr(C)]')
    return [f.rust_name for f in tdef.fields if f.rust_name != 'reserved']


def parse_cpp_receipt_packer(source: str, fn_name: str) -> tuple[int, int, int, list[str]]:
    clean = strip_c_style_comments(source)
    m = re.search(rf'\bjlongArray\s+{re.escape(fn_name)}\s*\([^)]*\)\s*\{{', clean)
    if not m:
        raise ValueError(f'failed to locate C++ function {fn_name}')
    body, _ = extract_balanced_block(clean, m.end() - 1, '{', '}')
    new_len_m = re.search(r'NewLongArray\s*\(\s*(\d+)\s*\)', body)
    arr_m = re.search(r'\bconst\s+jlong\s+values\s*\[\s*(\d+)\s*\]\s*=\s*\{', body)
    set_len_m = re.search(r'SetLongArrayRegion\s*\(\s*out\s*,\s*0\s*,\s*(\d+)\s*,\s*values\s*\)', body)
    if not (new_len_m and arr_m and set_len_m):
        raise ValueError(f'failed to parse jlongArray packing lengths in C++ {fn_name}')
    arr_block, _ = extract_balanced_block(body, arr_m.end() - 1, '{', '}')
    fields: list[str] = []
    for entry in split_top_level(arr_block, ','):
        fm = re.search(r'\breceipt\.([A-Za-z_][A-Za-z0-9_]*)\b', entry)
        if not fm:
            raise ValueError(f'unexpected values[] initializer entry in C++ {fn_name}: {entry!r}')
        fields.append(fm.group(1))
    return int(new_len_m.group(1)), int(arr_m.group(1)), int(set_len_m.group(1)), fields


def parse_kotlin_receipt_unpacker(
    source: str, fn_name: str, ctor_name: str
) -> tuple[int, dict[int, str]]:
    clean = strip_c_style_comments(source)
    m = re.search(rf'\binternal\s+fun\s+{re.escape(fn_name)}\s*\([^)]*\)\s*:\s*[^{{]+\{{', clean)
    if not m:
        raise ValueError(f'failed to locate Kotlin helper {fn_name}')
    body, _ = extract_balanced_block(clean, m.end() - 1, '{', '}')
    size_m = re.search(r'\bvalues\.size\s*<\s*(\d+)\b', body)
    if not size_m:
        raise ValueError(f'failed to locate values.size guard in Kotlin {fn_name}')
    guard_size = int(size_m.group(1))

    # Locate the non-fallback constructor invocation that indexes `values[...]`.
    ctor_blocks: list[str] = []
    for cm in re.finditer(rf'\b{re.escape(ctor_name)}\s*\(', body):
        args_block, _ = extract_balanced_block(body, cm.end() - 1, '(', ')')
        if 'values[' in args_block:
            ctor_blocks.append(args_block)
    if len(ctor_blocks) != 1:
        raise ValueError(
            f'expected exactly 1 unpacking {ctor_name}(...) call in Kotlin {fn_name}, '
            f'found {len(ctor_blocks)}'
        )

    index_to_rust_field: dict[int, str] = {}
    for arg in split_top_level(ctor_blocks[0], ','):
        am = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.+)$', arg, re.DOTALL)
        if not am:
            raise ValueError(f'Kotlin {fn_name} must use named arguments for {ctor_name}: {arg!r}')
        kt_field = am.group(1)
        expr = am.group(2)
        indices = [int(i) for i in re.findall(r'\bvalues\s*\[\s*(\d+)\s*\]', expr)]
        if len(indices) != 1:
            raise ValueError(
                f'Kotlin {fn_name}.{kt_field} must reference exactly one values[i], got {expr!r}'
            )
        idx = indices[0]
        rust_field = KOTLIN_RECEIPT_FIELD_TO_RUST.get(kt_field, serde_snake_case(kt_field))
        if idx in index_to_rust_field:
            raise ValueError(
                f'Kotlin {fn_name} reuses values[{idx}] for both {index_to_rust_field[idx]!r} '
                f'and {rust_field!r}'
            )
        index_to_rust_field[idx] = rust_field
    return guard_size, index_to_rust_field


def check_jni_receipt_parity(
    rust_host_api_source: str,
    cpp_jni_source: str,
    kotlin_bridge_source: str,
    kotlin_contract_test_source: str,
) -> list[str]:
    problems: list[str] = []
    specs = (
        (
            'KoePcmReceipt',
            8,
            'make_pcm_receipt_array',
            'unpackPcmReceipt',
            'PcmIngestReceipt',
        ),
        (
            'KoePlaybackReceipt',
            7,
            'make_playback_receipt_array',
            'unpackPlaybackReceipt',
            'PlaybackProgressReceipt',
        ),
    )
    for rust_struct, expected_len, cpp_fn, kt_fn, kt_ctor in specs:
        rust_fields = parse_rust_repr_c_fields(rust_host_api_source, rust_struct)
        if len(rust_fields) != expected_len:
            problems.append(
                f'Rust {rust_struct} expected {expected_len} non-reserved fields, got '
                f'{len(rust_fields)}: {rust_fields}'
            )

        new_len, arr_len, set_len, cpp_fields = parse_cpp_receipt_packer(cpp_jni_source, cpp_fn)
        if not (new_len == arr_len == set_len == len(rust_fields)):
            problems.append(
                f'C++ {cpp_fn} array lengths mismatch Rust {rust_struct}: '
                f'NewLongArray={new_len}, values[]={arr_len}, SetLongArrayRegion={set_len}, '
                f'rust={len(rust_fields)}'
            )
        if cpp_fields != rust_fields:
            problems.append(
                f'C++ {cpp_fn} field order drifted from Rust {rust_struct}: '
                f'cpp={cpp_fields} rust={rust_fields}'
            )

        guard_size, kt_map = parse_kotlin_receipt_unpacker(kotlin_bridge_source, kt_fn, kt_ctor)
        if guard_size != len(rust_fields):
            problems.append(
                f'Kotlin {kt_fn} values.size guard ({guard_size}) != Rust {rust_struct} '
                f'field count ({len(rust_fields)})'
            )
        expected_indices = list(range(len(rust_fields)))
        if sorted(kt_map) != expected_indices:
            problems.append(
                f'Kotlin {kt_fn} indices {sorted(kt_map)} != expected {expected_indices}'
            )
        else:
            kt_ordered = [kt_map[i] for i in expected_indices]
            if kt_ordered != rust_fields:
                mismatches = [
                    f'[{i}] kt={kt_ordered[i]} vs rust={rust_fields[i]}'
                    for i in expected_indices
                    if kt_ordered[i] != rust_fields[i]
                ]
                problems.append(
                    f'Kotlin {kt_fn} index mapping drifted from Rust {rust_struct}: '
                    + ', '.join(mismatches)
                )

    for source_label, source_text, class_name in (
        ('HostBridgeClient.kt', kotlin_bridge_source, 'JniHostBridgeClient'),
        ('RustSnapshotContractTest.kt', kotlin_contract_test_source, 'RecordingHostJniBridgeClient'),
    ):
        clean_src = strip_c_style_comments(source_text)
        cls_match = re.search(rf'\bclass\s+{class_name}\b[^{{]*\{{', clean_src)
        if not cls_match:
            problems.append(f'{source_label}: missing {class_name}')
            continue
        cls_body, _ = extract_balanced_block(clean_src, cls_match.end() - 1, '{', '}')
        if 'unpackPcmReceipt(' not in cls_body or 'unpackPlaybackReceipt(' not in cls_body:
            problems.append(
                f'{source_label}: {class_name} must delegate to unpackPcmReceipt and unpackPlaybackReceipt'
            )
        if re.search(r'\braw\s*\[\s*\d+\s*\]', cls_body):
            problems.append(
                f'{source_label}: {class_name} must not duplicate raw[i] JNI unpacking'
            )
    return problems


class SnapshotAndJniContractsTest(unittest.TestCase):
    def test_snapshot_dto_has_zero_untyped_values_and_100_percent_cross_platform_parity(
        self,
    ) -> None:
        problems = check_snapshot_dto_parity()
        self.assertEqual(problems, [], '\n'.join(problems))

    def test_doubao_provider_fixtures(self) -> None:
        for path in ('platforms/android/tests/fixtures/android-rich-snapshot.json',
                     'platforms/ios/Tests/Fixtures/ios-rich-snapshot.json'):
            provider = json.loads((REPO_ROOT / path).read_text(encoding='utf-8'))['provider']
            self.assertFalse(provider['doubaoConfigured'])
            self.assertEqual(provider['doubaoCredentialState'], 'missing')
            self.assertNotIn('doubaoApiKey', provider)
            catalog = provider['catalog']
            models = catalog['doubaoAsrModels']
            self.assertEqual([m['id'] for m in models], ['volc.seedasr.sauc.duration', 'volc.bigasr.auc_turbo'])
            self.assertEqual(catalog['defaultDoubaoAsrModel'], models[0]['id'])
            for model in models:
                self.assertFalse(model['isRealtime'])
                self.assertTrue(model['nonRealtimeWarning'])
            self.assertEqual(models[0]['path'], '/api/v3/sauc/bigmodel_nostream')
            self.assertEqual(models[0]['endpointLabel'], '豆包录音转写（WebSocket）')
            self.assertEqual(models[1]['path'], '/api/v3/auc/bigmodel/recognize/flash')
            self.assertEqual(models[1]['endpointLabel'], '豆包录音文件识别（HTTP）')
            self.assertEqual(catalog['defaultDoubaoAsrEndpoint'], 'wss://openspeech.bytedance.com' + models[0]['path'])

    def test_jni_receipt_field_index_parity(self) -> None:
        problems = check_jni_receipt_parity(
            RUST_HOST_API_LIB.read_text(encoding='utf-8'),
            ANDROID_CLIENT_JNI_CPP.read_text(encoding='utf-8'),
            KOTLIN_BRIDGE_CLIENT.read_text(encoding='utf-8'),
            KOTLIN_CONTRACT_TEST.read_text(encoding='utf-8'),
        )
        self.assertEqual(problems, [], '\n'.join(problems))

    def test_rejects_untyped_value_field_on_snapshot_dto(self) -> None:
        original = RUST_PROJECTION_MOD.read_text(encoding='utf-8')
        mutated = original.replace(
            '    notice: Option<&\'a str>,',
            '    notice: Option<&\'a str>,\n    leaked_dynamic: serde_json::Value,',
            1,
        )
        self.assertNotEqual(original, mutated)
        problems = check_snapshot_dto_parity(rust_overrides={RUST_PROJECTION_MOD: mutated})
        self.assertTrue(
            any('leaked_dynamic' in p and 'Value' in p for p in problems),
            problems,
        )

    def test_rejects_rust_dto_added_or_renamed_field(self) -> None:
        platform_rs = RUST_RUNTIME_SRC / 'host/platform.rs'
        original = platform_rs.read_text(encoding='utf-8')
        mutated = original.replace(
            '    native_speech_label: &\'a str,',
            '    native_speech_label: &\'a str,\n    extra_flag: bool,',
            1,
        )
        self.assertNotEqual(original, mutated)
        problems = check_snapshot_dto_parity(rust_overrides={platform_rs: mutated})
        self.assertTrue(
            any('HostPlatformSnapshot' in p and 'extraFlag' in p for p in problems),
            problems,
        )

    def test_rejects_swift_dto_dropped_field(self) -> None:
        host_snapshot_swift = SWIFT_CORE_DIR / 'HostSnapshot.swift'
        original = host_snapshot_swift.read_text(encoding='utf-8')
        mutated = original.replace(
            'case level, error, interruption, epoch, clockNs, includeSystem, stereoSplit, lanes',
            'case level, error, interruption, epoch, clockNs, stereoSplit, lanes',
            1,
        )
        self.assertNotEqual(original, mutated)
        problems = check_snapshot_dto_parity(swift_overrides={host_snapshot_swift: mutated})
        self.assertTrue(
            any('Swift MicrophoneSnapshot' in p and 'includeSystem' in p for p in problems),
            problems,
        )

    def test_rejects_kotlin_dto_dropped_field_and_drifted_defaults(self) -> None:
        models_kt = KOTLIN_CORE_DIR / 'HostSnapshotModels.kt'
        device_kt = KOTLIN_CORE_DIR / 'HostDeviceAndCaptureModels.kt'
        mutated_models = models_kt.read_text(encoding='utf-8').replace(
            '    val project: String? = null,\n'
            '    val runId: String? = null,\n'
            '    val ordinal: Long? = null,\n'
            '    val segments: List<SegmentSnapshot> = emptyList(),',
            '    val project: String? = null,\n'
            '    val ordinal: Long? = null,\n'
            '    val segments: List<SegmentSnapshot> = emptyList(),',
            1,
        )
        mutated_device = (
            device_kt.read_text(encoding='utf-8')
            .replace('val state: String = "missing",', 'val state: String = "not_downloaded",', 1)
            .replace('val storageLabel: String = "—",', 'val storageLabel: String = "-",', 1)
        )
        problems = check_snapshot_dto_parity(
            kotlin_overrides={models_kt: mutated_models, device_kt: mutated_device}
        )
        self.assertTrue(
            any('Kotlin RecordDetailSnapshot' in p and 'runId' in p for p in problems),
            problems,
        )
        self.assertTrue(
            any('SpeechModelSnapshot.state' in p and 'not_downloaded' in p for p in problems),
            problems,
        )
        self.assertTrue(
            any('DeviceSnapshot.storageLabel' in p for p in problems),
            problems,
        )

    def test_rejects_swapped_jni_indices_and_length_mismatch_in_cpp_and_kotlin(self) -> None:
        rust_src = RUST_HOST_API_LIB.read_text(encoding='utf-8')
        cpp_src = ANDROID_CLIENT_JNI_CPP.read_text(encoding='utf-8')
        kt_src = KOTLIN_BRIDGE_CLIENT.read_text(encoding='utf-8')
        test_src = KOTLIN_CONTRACT_TEST.read_text(encoding='utf-8')

        swapped_cpp = cpp_src.replace(
            '      static_cast<jlong>(receipt.next_sequence),\n'
            '      static_cast<jlong>(receipt.duration_ms),',
            '      static_cast<jlong>(receipt.duration_ms),\n'
            '      static_cast<jlong>(receipt.next_sequence),',
            1,
        )
        self.assertNotEqual(cpp_src, swapped_cpp)
        cpp_problems = check_jni_receipt_parity(rust_src, swapped_cpp, kt_src, test_src)
        self.assertTrue(
            any('make_pcm_receipt_array' in p and 'duration_ms' in p for p in cpp_problems),
            cpp_problems,
        )

        short_cpp = cpp_src.replace('jlongArray out = env->NewLongArray(8);', 'jlongArray out = env->NewLongArray(7);', 1)
        self.assertNotEqual(cpp_src, short_cpp)
        len_problems = check_jni_receipt_parity(rust_src, short_cpp, kt_src, test_src)
        self.assertTrue(
            any('NewLongArray=7' in p and 'make_pcm_receipt_array' in p for p in len_problems),
            len_problems,
        )

        swapped_kt = kt_src.replace(
            '        isPlaying = values[4] != 0L,\n        applied = values[5] != 0L,',
            '        isPlaying = values[5] != 0L,\n        applied = values[4] != 0L,',
            1,
        )
        self.assertNotEqual(kt_src, swapped_kt)
        kt_problems = check_jni_receipt_parity(rust_src, cpp_src, swapped_kt, test_src)
        self.assertTrue(
            any('unpackPlaybackReceipt' in p and 'is_playing' in p and 'applied' in p for p in kt_problems),
            kt_problems,
        )

        inline_prod_kt = kt_src.replace(
            'return unpackPcmReceipt(raw, nowEpochSec)',
            'return PcmIngestReceipt(raw!![0], raw[1], raw[2], raw[3], raw[4], 0.0, PcmIngestStatus.ACCEPTED, false)',
            1,
        )
        self.assertNotEqual(kt_src, inline_prod_kt)
        prod_problems = check_jni_receipt_parity(rust_src, cpp_src, inline_prod_kt, test_src)
        self.assertTrue(
            any('JniHostBridgeClient' in p and 'unpackPcmReceipt' in p for p in prod_problems),
            prod_problems,
        )

    def test_strip_comments_handles_rust_char_and_raw_string_literals(self) -> None:
        sample = 'let q = \'"\';\nlet s = r#"// not a comment /* " still raw "#;\n// real comment\nstruct Keep { x: u64 }'
        cleaned = strip_c_style_comments(sample)
        self.assertIn('r#"// not a comment /* " still raw "#', cleaned)
        self.assertNotIn('real comment', cleaned)
        self.assertIn('struct Keep { x: u64 }', cleaned)


if __name__ == '__main__':
    unittest.main()
