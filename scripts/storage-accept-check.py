#!/usr/bin/env python3
"""Koe 存储重构（SQLite WAL + FTS5）零摩擦验收、影子演练与一秒回滚工具。"""
from __future__ import annotations

import argparse
import ctypes
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import urllib.parse
from xml.parsers.expat import ExpatError

DEFAULT_WORKSPACE = Path.home() / (
    'Library/Containers/com.anker.ankerRecorder/Data/'
    'Library/Application Support/KoeWorkspace'
)
DEFAULT_APP = Path('/Applications/Koe.app')
REPO_ROOT = Path(__file__).resolve().parent.parent

LEGACY_JSON_NAME = 'product-workspace.json'
BACKUP_JSON_NAME = 'product-workspace.json.bak'
SQLITE_DB_NAME = 'workspace.db'
DB_SIDE_SUFFIXES = ('-wal', '-shm', '-journal')

CJK_STOP_PAIRS = frozenset({
    '什么', '怎么', '我们', '你们', '他们', '一下', '这个', '那个',
    '是不', '不是', '有没', '没有', '可以', '就是', '还是', '然后',
    '因为', '所以', '如果', '时候', '一个', '的话', '了吗', '是什',
    '么时', '吗？', '问一',
})
LATIN_STOP_WORDS = frozenset({
    'the', 'and', 'for', 'with', 'that', 'this', 'from', 'have',
    'will', 'your', 'about', 'into', 'were', 'been', 'they', 'them',
})
STATUS_MARK = {'PASS': '[PASS]', 'WAIT': '[WAIT]', 'FAIL': '[FAIL]'}
EXIT_CODE = {'PASS': 0, 'FAIL': 1, 'WAIT': 2}
OPERATIONAL_ERRORS = (
    OSError,
    sqlite3.Error,
    ValueError,
    KeyError,
    TypeError,
    AttributeError,
    RuntimeError,
    subprocess.SubprocessError,
    ExpatError,
)


def is_regular_no_follow(path: Path) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISREG(info.st_mode)


def is_private_mode(path: Path) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISREG(info.st_mode) and (stat.S_IMODE(info.st_mode) & 0o077) == 0


def read_regular_bytes(path: Path) -> bytes:
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError(f'非常规文件：{path}')
        with os.fdopen(fd, 'rb', closefd=False) as stream:
            return stream.read()
    finally:
        os.close(fd)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def reject_symlinks_for_db_family(db_path: Path) -> None:
    for candidate in (db_path, *(Path(f'{db_path}{suffix}') for suffix in DB_SIDE_SUFFIXES)):
        if os.path.lexists(candidate) and candidate.is_symlink():
            raise ValueError(f'拒绝跟随符号链接：{candidate}')


def open_sqlite_readonly(db_path: Path) -> sqlite3.Connection:
    reject_symlinks_for_db_family(db_path)
    if not is_regular_no_follow(db_path):
        raise FileNotFoundError(f'未找到数据库文件：{db_path}')
    uri = f'file:{urllib.parse.quote(str(db_path.resolve()))}?mode=ro'
    return sqlite3.connect(uri, uri=True, timeout=5.0)


def extract_sample_query(text: str) -> str | None:
    han_runs = re.findall(r'[\u4e00-\u9fff]{2,}', text)
    for run in han_runs:
        for i in range(len(run) - 1):
            pair = run[i : i + 2]
            if pair not in CJK_STOP_PAIRS:
                return pair
    for token in re.findall(r'(?<![A-Za-z0-9])[A-Za-z0-9]{3,}(?![A-Za-z0-9])', text):
        if token.lower() not in LATIN_STOP_WORDS:
            return token.lower()
    single_han = re.findall(r'[\u4e00-\u9fff]', text)
    if single_han:
        return single_han[0]
    return None


def parse_legacy_json_bytes(raw: bytes, path: Path, private_mode: bool) -> dict:
    digest = sha256_bytes(raw)
    try:
        data = json.loads(raw.decode('utf-8'))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f'JSON 解析失败：{exc}') from exc
    if not isinstance(data, dict):
        raise ValueError('工作区根对象必须是 JSON 对象')
    if data.get('version') != 1:
        raise ValueError(f'不支持的工作区版本：{data.get("version")!r}')
    records = data.get('records')
    items = data.get('items')
    revision = data.get('revision')
    if not isinstance(records, list) or not isinstance(items, list) or not isinstance(revision, int):
        raise ValueError('工作区缺少必需字段 records / items / revision')

    segment_count = 0
    live_record_count = 0
    sample_query: str | None = None
    live_audio_assets: dict[str, list[str]] = {}
    for rec in records:
        if not isinstance(rec, dict) or not isinstance(rec.get('id'), str):
            raise ValueError('记录条目格式无效')
        segs = rec.get('segments', [])
        if not isinstance(segs, list):
            raise ValueError('记录 segments 字段格式无效')
        segment_count += len(segs)
        if rec.get('trashed_at_ms') is None:
            live_record_count += 1
            rec_id = rec['id']
            assets = [rec_id]
            for lane in rec.get('capture_lanes', []) or []:
                if isinstance(lane, dict) and isinstance(lane.get('asset_id'), str):
                    assets.append(lane['asset_id'])
            live_audio_assets[rec_id] = assets
            if sample_query is None:
                for seg in segs:
                    if isinstance(seg, dict) and isinstance(seg.get('text'), str):
                        cand = extract_sample_query(seg['text'])
                        if cand:
                            sample_query = cand
                            break
                if sample_query is None and isinstance(rec.get('title'), str):
                    cand = extract_sample_query(rec['title'])
                    if cand:
                        sample_query = cand

    return {
        'path': str(path),
        'sha256': digest,
        'bytes': len(raw),
        'private_mode': private_mode,
        'version': 1,
        'revision': revision,
        'record_count': len(records),
        'live_record_count': live_record_count,
        'segment_count': segment_count,
        'item_count': len(items),
        'sample_query': sample_query,
        'live_audio_assets': live_audio_assets,
    }


def inspect_legacy_json(path: Path) -> dict:
    raw = read_regular_bytes(path)
    return parse_legacy_json_bytes(raw, path, is_private_mode(path))


def inspect_sqlite_db(db_path: Path) -> dict:
    conn = open_sqlite_readonly(db_path)
    try:
        integrity_rows = [r[0] for r in conn.execute('PRAGMA integrity_check').fetchall()]
        integrity_ok = integrity_rows == ['ok']
        meta = conn.execute(
            'SELECT schema_version, migration_state, revision FROM workspace_meta WHERE id = 1'
        ).fetchone()
        if not meta:
            raise ValueError('workspace_meta 缺少主记录')
        schema_version, migration_state, revision = meta
        record_count = conn.execute('SELECT COUNT(*) FROM records').fetchone()[0]
        live_record_count = conn.execute(
            "SELECT COUNT(*) FROM records WHERE retention_kind != 'trashed'"
        ).fetchone()[0]
        segment_count = conn.execute('SELECT COUNT(*) FROM record_segments').fetchone()[0]
        item_count = conn.execute('SELECT COUNT(*) FROM sourced_items').fetchone()[0]

        sample_query: str | None = None
        live_audio_assets: dict[str, list[str]] = {}
        rows = conn.execute(
            "SELECT id, title, metadata_json FROM records WHERE retention_kind != 'trashed'"
        )
        for rec_id, title, meta_raw in rows:
            assets = [rec_id]
            meta_obj = json.loads(meta_raw) if meta_raw else {}
            if isinstance(meta_obj, dict):
                for lane in meta_obj.get('capture_lanes', []) or []:
                    if isinstance(lane, dict) and isinstance(lane.get('asset_id'), str):
                        assets.append(lane['asset_id'])
            live_audio_assets[rec_id] = assets
            if sample_query is None and isinstance(title, str):
                cand = extract_sample_query(title)
                if cand:
                    sample_query = cand

        seg_sample = conn.execute(
            "SELECT s.text FROM record_segments s "
            "JOIN records r ON r.id = s.record_id "
            "WHERE r.retention_kind != 'trashed' LIMIT 50"
        ).fetchall()
        for (text,) in seg_sample:
            cand = extract_sample_query(text or '')
            if cand:
                sample_query = cand
                break

        return {
            'path': str(db_path),
            'bytes': db_path.lstat().st_size,
            'private_mode': is_private_mode(db_path),
            'integrity_ok': integrity_ok,
            'integrity_detail': '; '.join(integrity_rows),
            'schema_version': schema_version,
            'migration_state': migration_state,
            'revision': revision,
            'record_count': record_count,
            'live_record_count': live_record_count,
            'segment_count': segment_count,
            'item_count': item_count,
            'sample_query': sample_query,
            'live_audio_assets': live_audio_assets,
        }
    finally:
        conn.close()


def collect_audio_links(root: Path, live_audio_assets: dict[str, list[str]]) -> set[str]:
    audio_dir = root / 'audio'
    found: set[str] = set()
    if not audio_dir.is_dir() or audio_dir.is_symlink():
        return found
    for assets in live_audio_assets.values():
        for asset_id in assets:
            if not re.fullmatch(r'[A-Za-z0-9_-]+', asset_id):
                continue
            for ext in ('.wav', '.opus'):
                candidate = audio_dir / f'{asset_id}{ext}'
                if is_regular_no_follow(candidate):
                    found.add(f'{asset_id}{ext}')
    return found


def resolve_host_api_lib(explicit: Path | None, koe_app: Path | None) -> Path | None:
    candidates: list[Path] = []
    if explicit is not None:
        candidates.append(explicit.expanduser())
    candidates.append(REPO_ROOT / 'target/release/libkoe_host_api.dylib')
    candidates.append(REPO_ROOT / 'target/debug/libkoe_host_api.dylib')
    if koe_app is not None:
        candidates.append(koe_app.expanduser() / 'Contents/Frameworks/libkoe_host_api.dylib')
    for path in candidates:
        if is_regular_no_follow(path):
            return path
    return None


class HostApiClient:
    def __init__(self, lib_path: Path) -> None:
        self._lib = ctypes.CDLL(str(lib_path))
        self._lib.koe_host_session_create.argtypes = [ctypes.c_char_p]
        self._lib.koe_host_session_create.restype = ctypes.c_uint64
        self._lib.koe_host_session_destroy.argtypes = [ctypes.c_uint64]
        self._lib.koe_host_session_destroy.restype = ctypes.c_bool
        self._lib.koe_host_session_snapshot_json.argtypes = [ctypes.c_uint64, ctypes.c_uint64]
        self._lib.koe_host_session_snapshot_json.restype = ctypes.c_void_p
        self._lib.koe_host_session_dispatch_json.argtypes = [
            ctypes.c_uint64,
            ctypes.c_char_p,
            ctypes.c_uint64,
        ]
        self._lib.koe_host_session_dispatch_json.restype = ctypes.c_void_p
        self._lib.koe_host_string_free.argtypes = [ctypes.c_void_p]
        self._lib.koe_host_string_free.restype = None

    def open_and_probe(
        self,
        workspace: Path,
        search_query: str | None = None,
        now_sec: int | None = None,
    ) -> dict:
        epoch = int(time.time()) if now_sec is None else now_sec
        handle = self._lib.koe_host_session_create(str(workspace).encode('utf-8'))
        if not handle:
            raise RuntimeError(f'koe_host_session_create 打开工作区失败：{workspace}')
        try:
            snap_raw = self._take_string(self._lib.koe_host_session_snapshot_json(handle, epoch))
            snapshot = json.loads(snap_raw)
            search_result = None
            search_ms = None
            if search_query:
                cmd = json.dumps(
                    {'type': 'search_records', 'query': search_query, 'limit': 40},
                    ensure_ascii=False,
                ).encode('utf-8')
                start = time.perf_counter()
                out_raw = self._take_string(
                    self._lib.koe_host_session_dispatch_json(handle, cmd, epoch)
                )
                search_ms = (time.perf_counter() - start) * 1000.0
                out_snap = json.loads(out_raw)
                search_result = out_snap.get('recordSearch')
            return {
                'record_window': snapshot.get('recordWindow'),
                'error': snapshot.get('error'),
                'search_query': search_query,
                'search_result': search_result,
                'search_ms': search_ms,
            }
        finally:
            self._lib.koe_host_session_destroy(handle)

    def _take_string(self, ptr: int | None) -> str:
        if not ptr:
            raise RuntimeError('koe-host-api 返回空字符串指针')
        try:
            return ctypes.string_at(ptr).decode('utf-8')
        finally:
            self._lib.koe_host_string_free(ptr)


def clone_workspace(source: Path, dest: Path) -> str:
    cp_result = subprocess.run(
        ['/bin/cp', '-c', '-R', str(source), str(dest)],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=120,
    )
    if cp_result.returncode == 0:
        return 'apfs-cow'
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(source, dest, symlinks=True)
    return 'copytree-fallback'


def is_koe_running() -> bool:
    result = subprocess.run(
        ['/usr/bin/pgrep', '-x', 'Koe'],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=10,
    )
    if result.returncode not in (0, 1):
        raise RuntimeError('无法检查 Koe 进程状态')
    return result.returncode == 0


def atomic_write_private(target: Path, data: bytes, expected_sha256: str | None = None) -> str:
    if os.path.lexists(target) and target.is_symlink():
        raise ValueError(f'拒绝写入符号链接：{target}')
    parent = target.parent
    parent.mkdir(parents=True, exist_ok=True)
    tmp_path = parent / f'.{target.name}.restore.tmp'
    if os.path.lexists(tmp_path):
        tmp_path.unlink()
    fd = os.open(tmp_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    written = False
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, 'wb', closefd=False) as stream:
            stream.write(data)
            stream.flush()
            os.fsync(fd)
        written = True
    finally:
        os.close(fd)
        if not written:
            tmp_path.unlink(missing_ok=True)

    readback = read_regular_bytes(tmp_path)
    actual_sha = sha256_bytes(readback)
    if expected_sha256 is not None and actual_sha != expected_sha256:
        tmp_path.unlink(missing_ok=True)
        raise ValueError('回滚文件 SHA-256 校验不一致')
    os.replace(tmp_path, target)
    dir_fd = os.open(parent, os.O_RDONLY)
    try:
        os.fsync(dir_fd)
    finally:
        os.close(dir_fd)
    return actual_sha


def run_rollback(workspace: Path, force: bool = False) -> dict:
    workspace = workspace.expanduser()
    if not workspace.is_dir():
        raise ValueError(f'工作区目录不存在：{workspace}')
    if not force and is_koe_running():
        raise RuntimeError('请先退出 Koe 后再回滚')

    bak_path = workspace / BACKUP_JSON_NAME
    if not os.path.lexists(bak_path) or bak_path.is_symlink() or not is_regular_no_follow(bak_path):
        raise ValueError(f'未找到有效的回滚备份文件：{bak_path}')
    bak_bytes = read_regular_bytes(bak_path)
    bak_info = parse_legacy_json_bytes(bak_bytes, bak_path, is_private_mode(bak_path))
    expected_sha = bak_info['sha256']

    legacy_path = workspace / LEGACY_JSON_NAME
    if os.path.lexists(legacy_path) and legacy_path.is_symlink():
        raise ValueError(f'目标文件是符号链接，已拒绝回滚：{legacy_path}')
    db_path = workspace / SQLITE_DB_NAME
    reject_symlinks_for_db_family(db_path)

    restored_sha = atomic_write_private(legacy_path, bak_bytes, expected_sha256=expected_sha)
    verified_sha = sha256_bytes(read_regular_bytes(legacy_path))
    if restored_sha != expected_sha or verified_sha != expected_sha:
        raise ValueError('回滚文件落盘校验不一致，已保留原有数据库文件')

    db_family = [db_path, *(Path(f'{db_path}{suffix}') for suffix in DB_SIDE_SUFFIXES)]
    existing_db_files = [path for path in db_family if os.path.lexists(str(path))]
    moved_files: list[str] = []
    archive_dir: Path | None = None
    if existing_db_files:
        stamp = datetime.now(timezone.utc).strftime('%Y%m%d-%H%M%S')
        candidate_dir = workspace / f'{SQLITE_DB_NAME}.rollback.{stamp}'
        suffix_idx = 1
        while os.path.lexists(candidate_dir):
            candidate_dir = workspace / f'{SQLITE_DB_NAME}.rollback.{stamp}-{suffix_idx}'
            suffix_idx += 1
        candidate_dir.mkdir(mode=0o700, exist_ok=False)
        archive_dir = candidate_dir
        for src in existing_db_files:
            dest = archive_dir / src.name
            shutil.move(str(src), str(dest))
            moved_files.append(src.name)

    return {
        'status': 'PASS',
        'workspace': str(workspace),
        'restored_file': str(legacy_path),
        'sha256': verified_sha,
        'record_count': bak_info['record_count'],
        'segment_count': bak_info['segment_count'],
        'revision': bak_info['revision'],
        'archive_dir': str(archive_dir) if moved_files and archive_dir is not None else None,
        'archived_files': moved_files,
        'private_mode': is_private_mode(legacy_path),
    }


def check_signed_app(app_path: Path) -> dict:
    app_path = app_path.expanduser()
    if not app_path.is_dir():
        return {'present': False, 'signed': False, 'detail': '未安装 /Applications/Koe.app'}
    try:
        info_bytes = read_regular_bytes(app_path / 'Contents/Info.plist')
        info = plistlib.loads(info_bytes)
        version = str(info.get('CFBundleShortVersionString', '?'))
        build = str(info.get('CFBundleVersion', '?'))
    except (OSError, ValueError, TypeError, AttributeError, ExpatError):
        version, build = '?', '?'
    signed = (
        subprocess.run(
            ['/usr/bin/codesign', '--verify', '--deep', '--strict', str(app_path)],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=15,
        ).returncode
        == 0
    )
    return {
        'present': True,
        'signed': signed,
        'version': version,
        'build': build,
        'detail': f'{version}（{build}）· {"签名有效" if signed else "签名无效"}',
    }


def scorecard_row(row_id: str, title: str, status: str, detail: str, **evidence: object) -> dict:
    return {
        'id': row_id,
        'title': title,
        'status': status,
        'detail': detail,
        'evidence': evidence,
    }


def overall_status(rows: list[dict]) -> str:
    statuses = {r['status'] for r in rows}
    if 'FAIL' in statuses:
        return 'FAIL'
    if 'WAIT' in statuses:
        return 'WAIT'
    return 'PASS'


def run_live_check(workspace: Path, app_path: Path, perf_json: Path | None) -> dict:
    workspace = workspace.expanduser()
    app_info = check_signed_app(app_path)
    db_path = workspace / SQLITE_DB_NAME
    bak_path = workspace / BACKUP_JSON_NAME
    legacy_path = workspace / LEGACY_JSON_NAME

    db_info: dict | None = None
    db_err: str | None = None
    if os.path.lexists(db_path):
        try:
            db_info = inspect_sqlite_db(db_path)
        except (OSError, sqlite3.Error, ValueError, KeyError, TypeError) as exc:
            db_err = str(exc)

    bak_info: dict | None = None
    bak_err: str | None = None
    if os.path.lexists(bak_path):
        try:
            bak_info = inspect_legacy_json(bak_path)
        except (OSError, ValueError, KeyError, TypeError) as exc:
            bak_err = str(exc)

    if db_err:
        row1 = scorecard_row('migration', '数据零丢失迁移', 'FAIL', f'SQLite 检查失败：{db_err}')
    elif db_info is None:
        if is_regular_no_follow(legacy_path):
            row1 = scorecard_row(
                'migration', '数据零丢失迁移', 'WAIT', '仍为旧版 JSON，尚未迁移到 SQLite'
            )
        else:
            row1 = scorecard_row('migration', '数据零丢失迁移', 'WAIT', '工作区尚未初始化')
    elif (
        not db_info['integrity_ok']
        or db_info['schema_version'] != 1
        or db_info['migration_state'] != 'complete'
        or not db_info['private_mode']
    ):
        row1 = scorecard_row(
            'migration',
            '数据零丢失迁移',
            'FAIL',
            (
                f'完整性={db_info["integrity_detail"]} schema={db_info["schema_version"]} '
                f'state={db_info["migration_state"]} 0600={db_info["private_mode"]}'
            ),
            db=db_info,
        )
    elif bak_info is not None:
        if db_info['revision'] == bak_info['revision']:
            parity = (
                db_info['record_count'] == bak_info['record_count']
                and db_info['segment_count'] == bak_info['segment_count']
                and db_info['item_count'] == bak_info['item_count']
            )
            if parity:
                row1 = scorecard_row(
                    'migration',
                    '数据零丢失迁移',
                    'PASS',
                    (
                        f'{db_info["record_count"]} 条记录 / {db_info["segment_count"]} 分段 / '
                        f'{db_info["item_count"]} 事项 · rev {db_info["revision"]} 与 .bak 100% 一致 · integrity ok'
                    ),
                    db_records=db_info['record_count'],
                    db_segments=db_info['segment_count'],
                    db_items=db_info['item_count'],
                    revision=db_info['revision'],
                )
            else:
                row1 = scorecard_row(
                    'migration',
                    '数据零丢失迁移',
                    'FAIL',
                    (
                        f'与 .bak 计数不一致：db=({db_info["record_count"]}/{db_info["segment_count"]}/'
                        f'{db_info["item_count"]}) vs bak=({bak_info["record_count"]}/'
                        f'{bak_info["segment_count"]}/{bak_info["item_count"]})'
                    ),
                )
        elif db_info['revision'] > bak_info['revision']:
            row1 = scorecard_row(
                'migration',
                '数据零丢失迁移',
                'PASS',
                (
                    f'已迁移并持续写入：{db_info["record_count"]} 条 / {db_info["segment_count"]} 段 / '
                    f'rev {db_info["revision"]}（.bak 基线 {bak_info["record_count"]} 条 / rev {bak_info["revision"]}）· integrity ok'
                ),
                db_records=db_info['record_count'],
                db_segments=db_info['segment_count'],
                revision=db_info['revision'],
                backup_revision=bak_info['revision'],
            )
        else:
            row1 = scorecard_row(
                'migration',
                '数据零丢失迁移',
                'FAIL',
                f'数据库 revision ({db_info["revision"]}) 落后于 .bak ({bak_info["revision"]})',
            )
    else:
        row1 = scorecard_row(
            'migration',
            '数据零丢失迁移',
            'PASS',
            (
                f'全新 SQLite 库：{db_info["record_count"]} 条 / {db_info["segment_count"]} 段 / '
                f'rev {db_info["revision"]} · integrity ok'
            ),
            db_records=db_info['record_count'],
            db_segments=db_info['segment_count'],
            revision=db_info['revision'],
        )

    perf: dict | None = None
    perf_err: str | None = None
    if perf_json is not None:
        try:
            perf = json.loads(read_regular_bytes(perf_json.expanduser()).decode('utf-8'))
            if not isinstance(perf, dict):
                raise ValueError('性能回执必须是 JSON 对象')
        except (OSError, ValueError) as exc:
            perf_err = str(exc)

    if perf_err:
        row2 = scorecard_row('append_speed', '单句落库速度', 'FAIL', f'无法读取性能回执：{perf_err}')
    elif perf and isinstance(perf.get('append_p50_ms'), (int, float)):
        p50 = float(perf['append_p50_ms'])
        p99 = perf.get('append_p99_ms')
        legacy_p50 = perf.get('legacy_json_append_p50_ms')
        passed = p50 < 5.0 and (p99 is None or float(p99) < 20.0)
        parts = [f'P50 {p50:.3f} ms']
        if isinstance(p99, (int, float)):
            parts.append(f'P99 {float(p99):.3f} ms')
        if isinstance(legacy_p50, (int, float)) and p50 > 0:
            parts.append(f'较旧 JSON ({float(legacy_p50):.1f} ms) 提速 {float(legacy_p50) / p50:.0f}x')
        row2 = scorecard_row(
            'append_speed',
            '单句落库速度',
            'PASS' if passed else 'FAIL',
            ' · '.join(parts),
            append_p50_ms=p50,
            append_p99_ms=p99,
        )
    else:
        row2 = scorecard_row(
            'append_speed', '单句落库速度', 'WAIT', '未传 --perf-json（3,000 条库基准回执待核验）'
        )

    if perf_err:
        row3 = scorecard_row('cold_start', '冷启动速度', 'FAIL', f'无法读取性能回执：{perf_err}')
    elif perf and isinstance(perf.get('cold_start_p50_ms'), (int, float)):
        p50 = float(perf['cold_start_p50_ms'])
        p99 = perf.get('cold_start_p99_ms')
        passed = p50 < 50.0
        detail = f'P50 {p50:.2f} ms（阈值 < 50 ms）'
        if isinstance(p99, (int, float)):
            detail += f' · P99 {float(p99):.2f} ms'
        row3 = scorecard_row(
            'cold_start',
            '冷启动速度',
            'PASS' if passed else 'FAIL',
            detail,
            cold_start_p50_ms=p50,
            cold_start_p99_ms=p99,
        )
    else:
        row3 = scorecard_row(
            'cold_start', '冷启动速度', 'WAIT', '未传 --perf-json（3,000 条库冷启动 P50 < 50 ms 待核验）'
        )

    fts_p50 = perf.get('fts_cjk_p50_ms', perf.get('fts_p50_ms')) if perf else None
    fts_p99 = perf.get('fts_cjk_p99_ms', perf.get('fts_p99_ms')) if perf else None
    if perf_err:
        row4 = scorecard_row('fts_search', '全历史中文检索', 'FAIL', f'无法读取性能回执：{perf_err}')
    elif isinstance(fts_p50, (int, float)):
        p50 = float(fts_p50)
        p99_val = float(fts_p99) if isinstance(fts_p99, (int, float)) else None
        passed = p50 < 5.0 and (p99_val is None or p99_val < 5.0)
        detail = f'P50 {p50:.3f} ms'
        if p99_val is not None:
            detail += f' · P99 {p99_val:.3f} ms'
        detail += '（阈值 < 5 ms）'
        row4 = scorecard_row(
            'fts_search',
            '全历史中文检索',
            'PASS' if passed else 'FAIL',
            detail,
            fts_cjk_p50_ms=p50,
            fts_cjk_p99_ms=p99_val,
        )
    else:
        row4 = scorecard_row(
            'fts_search', '全历史中文检索', 'WAIT', '未传 --perf-json（12 万分段中文 FTS5 < 5 ms 待核验）'
        )

    if bak_err:
        row5 = scorecard_row('rollback_ready', '一秒无损回退', 'FAIL', f'.bak 校验失败：{bak_err}')
    elif bak_info is None:
        if db_info is None:
            row5 = scorecard_row('rollback_ready', '一秒无损回退', 'WAIT', '尚未生成 product-workspace.json.bak')
        else:
            row5 = scorecard_row(
                'rollback_ready', '一秒无损回退', 'WAIT', '未找到 product-workspace.json.bak（非旧版迁移库）'
            )
    elif not bak_info['private_mode']:
        row5 = scorecard_row(
            'rollback_ready', '一秒无损回退', 'FAIL', 'product-workspace.json.bak 权限非 0600'
        )
    else:
        row5 = scorecard_row(
            'rollback_ready',
            '一秒无损回退',
            'PASS',
            (
                f'.bak 有效且权限 0600（{bak_info["record_count"]} 条记录，'
                f'SHA-256 {bak_info["sha256"][:12]}…）'
            ),
            sha256=bak_info['sha256'],
            record_count=bak_info['record_count'],
        )

    rows = [row1, row2, row3, row4, row5]
    return {
        'mode': 'live',
        'status': overall_status(rows),
        'workspace': str(workspace),
        'app': app_info,
        'checks': rows,
    }


def run_shadow_rehearse(
    source: Path,
    lib_path: Path | None,
    koe_app: Path | None,
) -> dict:
    source = source.expanduser()
    if not source.is_dir():
        raise ValueError(f'源工作区不存在：{source}')
    resolved_lib = resolve_host_api_lib(lib_path, koe_app)

    with tempfile.TemporaryDirectory(prefix='koe-shadow-rehearse-') as tmp_root:
        clone_dir = Path(tmp_root) / 'workspace'
        clone_method = clone_workspace(source, clone_dir)
        lock_file = clone_dir / '.koe-workspace.lock'
        if lock_file.exists() and not lock_file.is_symlink():
            lock_file.unlink()

        db_path = clone_dir / SQLITE_DB_NAME
        legacy_path = clone_dir / LEGACY_JSON_NAME
        bak_path = clone_dir / BACKUP_JSON_NAME
        pre_migrated = is_regular_no_follow(db_path)

        rows: list[dict] = []
        if not pre_migrated:
            if not is_regular_no_follow(legacy_path):
                raise ValueError(f'克隆工作区中既无 {SQLITE_DB_NAME} 也无 {LEGACY_JSON_NAME}')
            baseline = inspect_legacy_json(legacy_path)
            before_audio = collect_audio_links(clone_dir, baseline['live_audio_assets'])
            if resolved_lib is None:
                raise RuntimeError(
                    '未找到 libkoe_host_api.dylib（请先运行 cargo build --release -p koe-host-api 或传 --lib）'
                )
            client = HostApiClient(resolved_lib)
            probe = client.open_and_probe(clone_dir, search_query=baseline['sample_query'])
        else:
            if not is_regular_no_follow(bak_path):
                raise ValueError(f'已迁移工作区缺少备份文件：{bak_path}')
            baseline = inspect_legacy_json(bak_path)
            db_before = inspect_sqlite_db(db_path)
            before_audio = collect_audio_links(clone_dir, db_before['live_audio_assets'])
            probe = None
            if resolved_lib is not None:
                client = HostApiClient(resolved_lib)
                probe = client.open_and_probe(clone_dir, search_query=db_before['sample_query'])

        db_after = inspect_sqlite_db(db_path)
        bak_after = inspect_legacy_json(bak_path)
        after_audio = collect_audio_links(clone_dir, db_after['live_audio_assets'])

        if not pre_migrated or db_after['revision'] == baseline['revision']:
            parity_ok = (
                db_after['integrity_ok']
                and db_after['schema_version'] == 1
                and db_after['migration_state'] == 'complete'
                and db_after['record_count'] == baseline['record_count']
                and db_after['segment_count'] == baseline['segment_count']
                and db_after['item_count'] == baseline['item_count']
                and db_after['revision'] == baseline['revision']
                and bak_after['sha256'] == baseline['sha256']
            )
            parity_detail = (
                f'records={db_after["record_count"]}/{baseline["record_count"]} '
                f'segments={db_after["segment_count"]}/{baseline["segment_count"]} '
                f'items={db_after["item_count"]}/{baseline["item_count"]} '
                f'rev={db_after["revision"]}/{baseline["revision"]} '
                f'integrity={db_after["integrity_detail"]}'
            )
        else:
            parity_ok = (
                db_after['integrity_ok']
                and db_after['schema_version'] == 1
                and db_after['migration_state'] == 'complete'
                and db_after['revision'] > baseline['revision']
            )
            parity_detail = (
                f'已迁移库继续写入：records={db_after["record_count"]} '
                f'segments={db_after["segment_count"]} rev={db_after["revision"]} '
                f'(bak rev={baseline["revision"]}) integrity={db_after["integrity_detail"]}'
            )
        rows.append(
            scorecard_row('parity', '迁移计数与完整性', 'PASS' if parity_ok else 'FAIL', parity_detail)
        )

        perms_ok = db_after['private_mode'] and bak_after['private_mode']
        rows.append(
            scorecard_row(
                'permissions',
                '0600 私有权限',
                'PASS' if perms_ok else 'FAIL',
                f'workspace.db={db_after["private_mode"]} .bak={bak_after["private_mode"]}',
            )
        )

        missing_audio = sorted(before_audio - after_audio)
        rows.append(
            scorecard_row(
                'audio_links',
                '音频文件链接',
                'PASS' if not missing_audio else 'FAIL',
                (
                    f'已核验 {len(before_audio)} 个音频文件零断链'
                    if not missing_audio
                    else f'缺失 {len(missing_audio)} 个音频：{missing_audio[:5]}'
                ),
            )
        )

        if probe is None:
            rows.append(
                scorecard_row(
                    'live_search',
                    'FTS5 实测检索',
                    'FAIL',
                    '未加载 libkoe_host_api.dylib，无法验证 SearchRecords',
                )
            )
        elif probe['error']:
            rows.append(
                scorecard_row('live_search', 'FTS5 实测检索', 'FAIL', f'运行时错误：{probe["error"]}')
            )
        elif probe['search_query'] is None:
            rows.append(
                scorecard_row(
                    'live_search',
                    'FTS5 实测检索',
                    'PASS',
                    '空工作区无需关键词命中，快照与窗口契约正常',
                )
            )
        else:
            search_res = probe['search_result'] or {}
            hits = search_res.get('hits') or []
            window_ok = (probe['record_window'] or {}).get('totalLiveCount') == db_after[
                'live_record_count'
            ]
            search_ok = window_ok and search_res.get('totalHits', 0) >= 1 and len(hits) >= 1
            rows.append(
                scorecard_row(
                    'live_search',
                    'FTS5 实测检索',
                    'PASS' if search_ok else 'FAIL',
                    (
                        f'query="{probe["search_query"]}" hits={search_res.get("totalHits", 0)} '
                        f'耗时={probe["search_ms"]:.2f} ms totalLiveCount='
                        f'{(probe["record_window"] or {}).get("totalLiveCount")}'
                    ),
                )
            )

        rb = run_rollback(clone_dir, force=True)
        rb_ok = (
            rb['sha256'] == bak_after['sha256']
            and rb['private_mode']
            and is_regular_no_follow(clone_dir / LEGACY_JSON_NAME)
            and not (clone_dir / SQLITE_DB_NAME).exists()
        )
        rows.append(
            scorecard_row(
                'rollback_rehearse',
                '克隆一秒回滚演练',
                'PASS' if rb_ok else 'FAIL',
                f'已恢复 product-workspace.json（SHA-256 一致 {rb["sha256"][:12]}…，归档 {len(rb["archived_files"])} 个 DB 文件）',
            )
        )

        return {
            'mode': 'shadow-rehearse',
            'status': overall_status(rows),
            'source': str(source),
            'clone_method': clone_method,
            'pre_migrated': pre_migrated,
            'checks': rows,
        }


def seed_visual_workspace(
    target_dir: Path,
    record_count: int = 3000,
    lib_path: Path | None = None,
    koe_app: Path | None = None,
    anchor_epoch: int | None = None,
) -> dict:
    if record_count < 2:
        raise ValueError('--records 至少需要 2 条记录')
    target_dir = target_dir.expanduser()
    target_dir.mkdir(parents=True, exist_ok=True)
    now_sec = int(time.time()) if anchor_epoch is None else anchor_epoch
    day = 86_400

    projects = ['产品规划', '架构演进', '阅读笔记', '客户访谈', None]
    modes = ['quick_note', 'meeting', 'all_day']
    records: list[dict] = []

    def make_record(
        rec_id: str,
        title: str,
        created_at: int,
        mode: str,
        project: str | None,
        seg_texts: list[str],
        all_day_ordinal: int | None = None,
    ) -> dict:
        segments = []
        for idx, text in enumerate(seg_texts, start=1):
            start_ms = (idx - 1) * 8_000
            end_ms = start_ms + 7_500
            segments.append({
                'id': idx,
                'text': text,
                'original_text': None,
                'start_ms': start_ms,
                'end_ms': end_ms,
                'language': 'zh',
                'provider': 'seed',
                'speaker': '我' if idx % 2 == 1 else None,
                'translation': None,
                'target_language': None,
            })
        return {
            'mode': mode,
            'project': project if mode == 'quick_note' else None,
            'speech_engine': None,
            'speech_model_id': None,
            'all_day_run_id': f'seed-run-{created_at // day}' if mode == 'all_day' else None,
            'all_day_ordinal': all_day_ordinal if mode == 'all_day' else None,
            'capture_lanes': [],
            'archived': False,
            'trashed_at_ms': None,
            'id': rec_id,
            'title': title,
            'origin': 'note',
            'file_id': 0,
            'created_at': created_at,
            'duration_ms': max(len(segments) * 8_000, 10_000),
            'content_revision': len(segments),
            'segments': segments,
            'minutes': None,
            'bookmarks': [],
            'highlighted_segments': [],
            'analysis': {'state': 'idle'},
            'final_keys': {},
            'completed_request': None,
        }

    six_months_ago = now_sec - 180 * day
    records.append(
        make_record(
            'seed-anchor-budget',
            '季度预算复盘与架构规划',
            six_months_ago,
            'meeting',
            None,
            [
                '今天完成季度预算复盘与架构规划，明确存储升级节奏与研发配额。',
                'We completed quarterly budget planning and storage architecture milestones.',
            ],
        )
    )
    records.append(
        make_record(
            'seed-anchor-reading',
            '读书笔记与深模块重构',
            six_months_ago - 3_600,
            'quick_note',
            '阅读笔记',
            [
                '重读软件设计哲学这本书，重点记录深模块接口收窄与复杂度控制要点。',
                '核心原则是让接口保持简洁，把状态管理沉淀到单一真源模块。',
            ],
        )
    )

    span_seconds = 365 * day
    remaining = record_count - 2
    all_day_ordinals: dict[int, int] = {}
    for i in range(remaining):
        offset = int((i * span_seconds) / max(remaining - 1, 1))
        created = now_sec - offset
        mode = modes[i % len(modes)]
        project = projects[i % len(projects)]
        ordinal = None
        if mode == 'all_day':
            day_key = created // day
            ordinal = all_day_ordinals.get(day_key, 0) + 1
            all_day_ordinals[day_key] = ordinal
        records.append(
            make_record(
                f'seed-{i + 1:04d}',
                f'合成示例记录 #{i + 1:04d}',
                created,
                mode,
                project,
                [
                    f'合成示例第 {i + 1} 条第一段：核对任务进度与界面交互验收清单。',
                    f'合成示例第 {i + 1} 条第二段：记录下一步行动项并确认交付节点。',
                ],
                all_day_ordinal=ordinal,
            )
        )

    payload = {
        'provider': None,
        'ble_auto_connect': True,
        'migrations': [],
        'purged_bean_file_ids': [],
        'version': 1,
        'revision': record_count + 1,
        'next_operation': 1,
        'records': records,
        'items': [],
        'ask': {
            'id': 'ask-seed',
            'created_at': 0,
            'messages': [],
            'draft': '',
            'in_flight': False,
            'scope': None,
            'pending': None,
            'last_operation': None,
        },
    }
    raw = json.dumps(payload, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
    legacy_path = target_dir / LEGACY_JSON_NAME
    digest = atomic_write_private(legacy_path, raw)

    migrated = False
    snapshot_window = None
    if lib_path is not None:
        resolved = resolve_host_api_lib(lib_path, koe_app)
        if resolved is None:
            raise RuntimeError(f'指定的动态库不存在：{lib_path}')
        probe = HostApiClient(resolved).open_and_probe(
            target_dir, search_query='预算', now_sec=now_sec
        )
        if probe['error']:
            raise RuntimeError(f'迁移演练返回错误：{probe["error"]}')
        migrated = is_regular_no_follow(target_dir / SQLITE_DB_NAME)
        snapshot_window = probe['record_window']

    return {
        'status': 'PASS',
        'mode': 'seed-visual',
        'workspace': str(target_dir),
        'record_count': len(records),
        'sha256': digest,
        'migrated': migrated,
        'record_window': snapshot_window,
    }


def render_scorecard(report: dict) -> str:
    mode = report.get('mode', '')
    header = f'Koe · 存储重构 System 1 验收 ({mode})  {STATUS_MARK[report["status"]]}'
    lines = [header]
    app = report.get('app')
    if isinstance(app, dict) and app.get('detail'):
        lines.append(f'应用：{app["detail"]}')
    for check in report.get('checks', []):
        lines.append(f'{STATUS_MARK[check["status"]]} {check["title"]}  {check["detail"]}')
    return '\n'.join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument('--shadow-rehearse', action='store_true', help='在 APFS CoW 克隆上零风险预演迁移与回滚')
    group.add_argument('--live', action='store_true', help='只读核验实机 SQLite 工作区与性能评分卡')
    group.add_argument('--rollback', action='store_true', help='一秒无损回退到 product-workspace.json')
    group.add_argument('--seed-visual', type=Path, metavar='DIR', help='生成无敏感合成 3,000 条验收工作区')

    parser.add_argument('--source', type=Path, default=DEFAULT_WORKSPACE, help='影子演练源工作区')
    parser.add_argument('--workspace', type=Path, default=DEFAULT_WORKSPACE, help='实机/回滚目标工作区')
    parser.add_argument('--app', type=Path, default=DEFAULT_APP, help='已安装 Koe.app 路径')
    parser.add_argument('--koe-app', type=Path, default=DEFAULT_APP, help='影子演练可选 Koe.app 路径')
    parser.add_argument('--lib', type=Path, default=None, help='libkoe_host_api.dylib 路径')
    parser.add_argument('--perf-json', type=Path, default=None, help='基准性能 JSON 回执路径')
    parser.add_argument('--records', type=int, default=3000, help='--seed-visual 生成记录条数')
    parser.add_argument('--force', action='store_true', help='跳过 Koe 进程运行检查（仅测试或确认退出时使用）')
    parser.add_argument('--json', action='store_true', help='输出机器可读 JSON')
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.shadow_rehearse:
            report = run_shadow_rehearse(args.source, args.lib, args.koe_app)
            print(json.dumps(report, ensure_ascii=False, indent=2) if args.json else render_scorecard(report))
            return EXIT_CODE[report['status']]
        if args.live:
            report = run_live_check(args.workspace, args.app, args.perf_json)
            print(json.dumps(report, ensure_ascii=False, indent=2) if args.json else render_scorecard(report))
            return EXIT_CODE[report['status']]
        if args.rollback:
            result = run_rollback(args.workspace, force=args.force)
            if args.json:
                print(json.dumps(result, ensure_ascii=False, indent=2))
            else:
                print(
                    f'[PASS] 已回滚至 {result["restored_file"]} '
                    f'（{result["record_count"]} 条记录，SHA-256 {result["sha256"][:12]}…）'
                )
            return 0
        if args.seed_visual is not None:
            result = seed_visual_workspace(
                args.seed_visual,
                record_count=args.records,
                lib_path=args.lib,
                koe_app=args.koe_app,
            )
            if args.json:
                print(json.dumps(result, ensure_ascii=False, indent=2))
            else:
                state = '并已迁移到 workspace.db' if result['migrated'] else '（待 Koe --workspace-root 自动迁移）'
                print(
                    f'[PASS] 已生成 {result["record_count"]} 条无敏感合成记录：{result["workspace"]} {state}'
                )
            return 0
    except OPERATIONAL_ERRORS as exc:
        if args.json:
            print(json.dumps({'status': 'FAIL', 'error': str(exc)}, ensure_ascii=False))
        else:
            print(f'[FAIL] {exc}', file=sys.stderr)
        return 1
    return 1


if __name__ == '__main__':
    raise SystemExit(main())
