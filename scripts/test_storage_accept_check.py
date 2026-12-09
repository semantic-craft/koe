#!/usr/bin/env python3
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import stat
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

SCRIPT = Path(__file__).with_name('storage-accept-check.py')
SPEC = importlib.util.spec_from_file_location('storage_accept_check', SCRIPT)
assert SPEC is not None and SPEC.loader is not None
tool = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(tool)


def make_legacy_payload(records=None, items=None, revision=10):
    if records is None:
        records = [
            {
                'id': 'rec-1',
                'title': '季度预算复盘',
                'origin': 'note',
                'mode': 'quick_note',
                'file_id': 0,
                'created_at': 1_800_000_000,
                'duration_ms': 10_000,
                'content_revision': 1,
                'segments': [
                    {
                        'id': 1,
                        'text': '讨论季度预算分配方案',
                        'original_text': None,
                        'start_ms': 0,
                        'end_ms': 5_000,
                        'language': 'zh',
                        'provider': 'manual',
                        'speaker': '我',
                        'translation': None,
                        'target_language': None,
                    }
                ],
                'capture_lanes': [],
                'archived': False,
                'trashed_at_ms': None,
                'minutes': None,
                'bookmarks': [],
                'highlighted_segments': [],
                'analysis': {'state': 'idle'},
                'final_keys': {},
                'completed_request': None,
            }
        ]
    if items is None:
        items = [
            {
                'id': 'item-1',
                'kind': 'task',
                'text': '确认预算表',
                'sources': [{'record_id': 'rec-1', 'segment_id': 1}],
                'review': 'accepted',
                'completed': False,
                'due': None,
            }
        ]
    return {
        'provider': None,
        'ble_auto_connect': True,
        'migrations': [],
        'purged_bean_file_ids': [],
        'version': 1,
        'revision': revision,
        'next_operation': 1,
        'records': records,
        'items': items,
        'ask': {
            'id': 'ask-1',
            'created_at': 0,
            'messages': [],
            'draft': '',
            'in_flight': False,
            'scope': None,
            'pending': None,
            'last_operation': None,
        },
    }


def write_private_json(path: Path, payload: dict) -> bytes:
    raw = json.dumps(payload, ensure_ascii=False).encode('utf-8')
    path.write_bytes(raw)
    os.chmod(path, 0o600)
    return raw


def create_sqlite_workspace(db_path: Path, payload: dict, mode: int = 0o600) -> None:
    conn = sqlite3.connect(str(db_path))
    try:
        conn.executescript(
            '''
            CREATE TABLE workspace_meta (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                schema_version INTEGER NOT NULL,
                migration_state TEXT NOT NULL,
                revision INTEGER NOT NULL
            );
            CREATE TABLE records (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                retention_kind TEXT NOT NULL,
                metadata_json TEXT NOT NULL
            );
            CREATE TABLE record_segments (
                record_id TEXT NOT NULL,
                segment_id INTEGER NOT NULL,
                text TEXT NOT NULL
            );
            CREATE TABLE sourced_items (
                id TEXT PRIMARY KEY
            );
            '''
        )
        conn.execute(
            "INSERT INTO workspace_meta (id, schema_version, migration_state, revision) VALUES (1, 1, 'complete', ?)",
            (payload['revision'],),
        )
        for rec in payload['records']:
            retention = 'trashed' if rec.get('trashed_at_ms') is not None else 'active'
            meta = json.dumps({'capture_lanes': rec.get('capture_lanes', [])})
            conn.execute(
                'INSERT INTO records (id, title, retention_kind, metadata_json) VALUES (?, ?, ?, ?)',
                (rec['id'], rec['title'], retention, meta),
            )
            for seg in rec.get('segments', []):
                conn.execute(
                    'INSERT INTO record_segments (record_id, segment_id, text) VALUES (?, ?, ?)',
                    (rec['id'], seg['id'], seg['text']),
                )
        for item in payload['items']:
            conn.execute('INSERT INTO sourced_items (id) VALUES (?)', (item['id'],))
        conn.commit()
    finally:
        conn.close()
    os.chmod(db_path, mode)


class StorageAcceptCheckTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_live_scorecard_pass_wait_and_fail_states(self):
        ws = self.root / 'ws'
        ws.mkdir()
        app_missing = self.root / 'NoKoe.app'
        payload = make_legacy_payload()
        write_private_json(ws / 'product-workspace.json', payload)

        report_wait = tool.run_live_check(ws, app_missing, None)
        self.assertEqual(report_wait['status'], 'WAIT')
        checks = {c['id']: c for c in report_wait['checks']}
        self.assertEqual(checks['migration']['status'], 'WAIT')
        self.assertEqual(checks['rollback_ready']['status'], 'WAIT')

        (ws / 'product-workspace.json').unlink()
        write_private_json(ws / 'product-workspace.json.bak', payload)
        create_sqlite_workspace(ws / 'workspace.db', payload)
        report_no_perf = tool.run_live_check(ws, app_missing, None)
        self.assertEqual(report_no_perf['status'], 'WAIT')
        checks = {c['id']: c for c in report_no_perf['checks']}
        self.assertEqual(checks['migration']['status'], 'PASS')
        self.assertEqual(checks['append_speed']['status'], 'WAIT')
        self.assertEqual(checks['cold_start']['status'], 'WAIT')
        self.assertEqual(checks['fts_search']['status'], 'WAIT')
        self.assertEqual(checks['rollback_ready']['status'], 'PASS')

        perf_path = self.root / 'perf.json'
        perf_path.write_text(
            json.dumps({
                'append_p50_ms': 0.087,
                'append_p99_ms': 0.42,
                'legacy_json_append_p50_ms': 140.0,
                'cold_start_p50_ms': 8.45,
                'cold_start_p99_ms': 12.1,
                'fts_cjk_p50_ms': 1.2,
                'fts_cjk_p99_ms': 2.8,
            }),
            encoding='utf-8',
        )
        out = io.StringIO()
        with redirect_stdout(out):
            code = tool.main([
                '--live',
                '--workspace',
                str(ws),
                '--app',
                str(app_missing),
                '--perf-json',
                str(perf_path),
            ])
        self.assertEqual(code, 0)
        rendered = out.getvalue()
        self.assertEqual(rendered.count('[PASS]'), 6)

        newer = make_legacy_payload(revision=15)
        (ws / 'workspace.db').unlink()
        create_sqlite_workspace(ws / 'workspace.db', newer)
        report_newer = tool.run_live_check(ws, app_missing, perf_path)
        self.assertEqual(report_newer['status'], 'PASS')

        os.chmod(ws / 'product-workspace.json.bak', 0o644)
        report_perm_fail = tool.run_live_check(ws, app_missing, perf_path)
        self.assertEqual(report_perm_fail['status'], 'FAIL')
        checks = {c['id']: c for c in report_perm_fail['checks']}
        self.assertEqual(checks['rollback_ready']['status'], 'FAIL')
        os.chmod(ws / 'product-workspace.json.bak', 0o600)

        mismatched = make_legacy_payload(records=[], items=[], revision=10)
        (ws / 'workspace.db').unlink()
        create_sqlite_workspace(ws / 'workspace.db', mismatched)
        report_mismatch = tool.run_live_check(ws, app_missing, perf_path)
        self.assertEqual(report_mismatch['status'], 'FAIL')
        checks = {c['id']: c for c in report_mismatch['checks']}
        self.assertEqual(checks['migration']['status'], 'FAIL')

    def test_rollback_restores_verified_json_archives_db_and_enforces_safety(self):
        ws = self.root / 'rb'
        ws.mkdir()
        payload = make_legacy_payload()
        bak_raw = write_private_json(ws / 'product-workspace.json.bak', payload)
        expected_sha = hashlib.sha256(bak_raw).hexdigest()
        create_sqlite_workspace(ws / 'workspace.db', payload)
        (ws / 'workspace.db-wal').write_bytes(b'wal')
        (ws / 'workspace.db-shm').write_bytes(b'shm')

        with patch.object(tool, 'is_koe_running', return_value=True):
            err = io.StringIO()
            with redirect_stderr(err):
                code = tool.main(['--rollback', '--workspace', str(ws)])
            self.assertEqual(code, 1)
            self.assertIn('请先退出 Koe 后再回滚', err.getvalue())
            self.assertTrue((ws / 'workspace.db').exists())

        with patch.object(tool, 'is_koe_running', return_value=False):
            result = tool.run_rollback(ws, force=False)
        self.assertEqual(result['status'], 'PASS')
        self.assertEqual(result['sha256'], expected_sha)
        self.assertTrue(result['private_mode'])
        self.assertFalse((ws / 'workspace.db').exists())
        self.assertFalse((ws / 'workspace.db-wal').exists())
        self.assertFalse((ws / 'workspace.db-shm').exists())
        self.assertTrue((ws / 'product-workspace.json.bak').is_file())
        restored = ws / 'product-workspace.json'
        self.assertEqual(hashlib.sha256(restored.read_bytes()).hexdigest(), expected_sha)
        self.assertEqual(stat.S_IMODE(restored.lstat().st_mode) & 0o077, 0)
        archive = Path(result['archive_dir'])
        self.assertTrue(archive.is_dir())
        self.assertEqual(
            sorted(result['archived_files']),
            ['workspace.db', 'workspace.db-shm', 'workspace.db-wal'],
        )

    def test_rollback_rejects_missing_bak_and_symlinks(self):
        empty_ws = self.root / 'empty-rb'
        empty_ws.mkdir()
        with self.assertRaises(ValueError):
            tool.run_rollback(empty_ws, force=True)

        sym_ws = self.root / 'sym-rb'
        sym_ws.mkdir()
        real_bak = self.root / 'real.json'
        write_private_json(real_bak, make_legacy_payload())
        (sym_ws / 'product-workspace.json.bak').symlink_to(real_bak)
        with self.assertRaises(ValueError):
            tool.run_rollback(sym_ws, force=True)

        target_sym_ws = self.root / 'target-sym-rb'
        target_sym_ws.mkdir()
        write_private_json(target_sym_ws / 'product-workspace.json.bak', make_legacy_payload())
        (target_sym_ws / 'product-workspace.json').symlink_to(real_bak)
        with self.assertRaises(ValueError):
            tool.run_rollback(target_sym_ws, force=True)

        dangling_ws = self.root / 'dangling-rb'
        dangling_ws.mkdir()
        write_private_json(dangling_ws / 'product-workspace.json.bak', make_legacy_payload())
        (dangling_ws / 'product-workspace.json').symlink_to(self.root / 'does-not-exist.json')
        with self.assertRaises(ValueError):
            tool.run_rollback(dangling_ws, force=True)

        dangling_wal_ws = self.root / 'dangling-wal-rb'
        dangling_wal_ws.mkdir()
        payload = make_legacy_payload()
        write_private_json(dangling_wal_ws / 'product-workspace.json.bak', payload)
        create_sqlite_workspace(dangling_wal_ws / 'workspace.db', payload)
        (dangling_wal_ws / 'workspace.db-wal').symlink_to(self.root / 'missing-wal')
        with self.assertRaises(ValueError):
            tool.run_rollback(dangling_wal_ws, force=True)

    def test_rollback_keeps_workspace_db_untouched_when_atomic_write_fails(self):
        ws = self.root / 'rb-write-fail'
        ws.mkdir()
        payload = make_legacy_payload()
        write_private_json(ws / 'product-workspace.json.bak', payload)
        create_sqlite_workspace(ws / 'workspace.db', payload)
        (ws / 'workspace.db-wal').write_bytes(b'wal-bytes')
        (ws / 'workspace.db-shm').write_bytes(b'shm-bytes')
        db_sha = hashlib.sha256((ws / 'workspace.db').read_bytes()).hexdigest()

        with patch.object(tool, 'atomic_write_private', side_effect=OSError('disk full')):
            with self.assertRaises(OSError):
                tool.run_rollback(ws, force=True)

        self.assertTrue((ws / 'workspace.db').is_file())
        self.assertEqual(hashlib.sha256((ws / 'workspace.db').read_bytes()).hexdigest(), db_sha)
        self.assertEqual((ws / 'workspace.db-wal').read_bytes(), b'wal-bytes')
        self.assertEqual((ws / 'workspace.db-shm').read_bytes(), b'shm-bytes')
        self.assertFalse((ws / 'product-workspace.json').exists())
        self.assertEqual(list(ws.glob('workspace.db.rollback.*')), [])

    def test_extract_sample_query_respects_alnum_word_boundaries(self):
        self.assertEqual(tool.extract_sample_query('123abc'), '123abc')
        self.assertEqual(tool.extract_sample_query('foo_bar'), 'foo')
        self.assertEqual(tool.extract_sample_query('the and 42xyz'), '42xyz')

    def test_seed_visual_generates_deterministic_non_sensitive_v1_workspace(self):
        out_dir = self.root / 'seeded'
        anchor = 1_800_000_000
        result = tool.seed_visual_workspace(out_dir, record_count=40, anchor_epoch=anchor)
        self.assertEqual(result['status'], 'PASS')
        self.assertEqual(result['record_count'], 40)
        self.assertFalse(result['migrated'])
        legacy_path = out_dir / 'product-workspace.json'
        info = tool.inspect_legacy_json(legacy_path)
        self.assertEqual(info['record_count'], 40)
        self.assertEqual(info['live_record_count'], 40)
        self.assertTrue(info['private_mode'])

        raw = json.loads(legacy_path.read_text(encoding='utf-8'))
        titles = {r['title']: r for r in raw['records']}
        self.assertIn('季度预算复盘与架构规划', titles)
        self.assertIn('读书笔记与深模块重构', titles)
        budget_rec = titles['季度预算复盘与架构规划']
        self.assertEqual(budget_rec['created_at'], anchor - 180 * 86_400)
        created_values = [r['created_at'] for r in raw['records']]
        self.assertGreaterEqual(max(created_values) - min(created_values), 360 * 86_400)

    def test_shadow_rehearse_migrates_clone_verifies_parity_and_leaves_source_untouched(self):
        source = self.root / 'source-ws'
        source.mkdir()
        (source / 'audio').mkdir()
        (source / 'audio/rec-1.wav').write_bytes(b'RIFFtest')
        payload = make_legacy_payload()
        orig_raw = write_private_json(source / 'product-workspace.json', payload)
        orig_sha = hashlib.sha256(orig_raw).hexdigest()

        fake_lib = self.root / 'libkoe_host_api.dylib'
        fake_lib.write_bytes(b'stub')

        class FakeHostApiClient:
            def __init__(self, _lib_path: Path) -> None:
                pass

            def open_and_probe(self, workspace: Path, search_query=None, now_sec=None):
                legacy = workspace / 'product-workspace.json'
                data = json.loads(legacy.read_text(encoding='utf-8'))
                (workspace / 'product-workspace.json.bak').write_bytes(legacy.read_bytes())
                os.chmod(workspace / 'product-workspace.json.bak', 0o600)
                create_sqlite_workspace(workspace / 'workspace.db', data)
                legacy.unlink()
                return {
                    'record_window': {'totalLiveCount': len(data['records'])},
                    'error': None,
                    'search_query': search_query,
                    'search_result': {
                        'query': search_query or '',
                        'totalHits': 1,
                        'hits': [{'record': {'id': 'rec-1'}, 'matchedSegmentId': 'S1'}],
                    },
                    'search_ms': 0.9,
                }

        with patch.object(tool, 'HostApiClient', FakeHostApiClient):
            report = tool.run_shadow_rehearse(source, fake_lib, None)

        self.assertEqual(report['status'], 'PASS', report)
        self.assertFalse(report['pre_migrated'])
        checks = {c['id']: c for c in report['checks']}
        self.assertEqual(checks['parity']['status'], 'PASS')
        self.assertEqual(checks['permissions']['status'], 'PASS')
        self.assertEqual(checks['audio_links']['status'], 'PASS')
        self.assertEqual(checks['live_search']['status'], 'PASS')
        self.assertEqual(checks['rollback_rehearse']['status'], 'PASS')

        self.assertTrue((source / 'product-workspace.json').is_file())
        self.assertFalse((source / 'workspace.db').exists())
        self.assertFalse((source / 'product-workspace.json.bak').exists())
        self.assertEqual(
            hashlib.sha256((source / 'product-workspace.json').read_bytes()).hexdigest(),
            orig_sha,
        )


if __name__ == '__main__':
    unittest.main()
