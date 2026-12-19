#!/usr/bin/env python3
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
ACCEPT_SCRIPT = REPO_ROOT / 'scripts' / 'koe-accept.py'
COMPAT_SCRIPT = REPO_ROOT / 'scripts' / 'dji-smoke-check.py'

SCHEMA_SQL = """
CREATE TABLE workspace_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    schema_version INTEGER NOT NULL,
    migration_state TEXT NOT NULL,
    revision INTEGER NOT NULL,
    next_operation INTEGER NOT NULL,
    ble_auto_connect INTEGER NOT NULL,
    provider_json TEXT NOT NULL,
    ask_scope_json TEXT NOT NULL,
    ask_session_json TEXT NOT NULL,
    pending_ask_json TEXT,
    last_ask_operation INTEGER,
    purged_bean_file_ids_json TEXT NOT NULL,
    migrations_json TEXT NOT NULL
);
CREATE TABLE records (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    origin TEXT NOT NULL,
    mode TEXT NOT NULL,
    project TEXT,
    all_day_run_id TEXT,
    all_day_ordinal INTEGER,
    retention_kind TEXT NOT NULL,
    trashed_at_ms INTEGER,
    file_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    segment_count INTEGER NOT NULL,
    first_segment_preview TEXT NOT NULL,
    last_segment_preview TEXT NOT NULL,
    analysis_kind TEXT NOT NULL,
    content_revision INTEGER NOT NULL,
    minutes_revision INTEGER,
    record_version INTEGER NOT NULL,
    metadata_json TEXT NOT NULL
);
CREATE TABLE record_segments (
    record_id TEXT NOT NULL,
    segment_id INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    speaker TEXT NOT NULL,
    text TEXT NOT NULL,
    original_text TEXT,
    language TEXT,
    provider TEXT,
    translation TEXT,
    target_language TEXT,
    PRIMARY KEY (record_id, segment_id)
);
CREATE TABLE record_minutes (
    record_id TEXT PRIMARY KEY,
    minutes_json TEXT NOT NULL
);
CREATE VIRTUAL TABLE record_search_fts USING fts5(
    record_id UNINDEXED,
    segment_id UNINDEXED,
    body,
    tokenize='unicode61'
);
"""


def load_accept_module():
    spec = importlib.util.spec_from_file_location('koe_accept', ACCEPT_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f'Unable to load {ACCEPT_SCRIPT}')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def build_fake_app(root: Path, version: str = '2.8.5', build: str = '23', payload: bytes = b'koe-macho-v23', mtime: int = 1_800_000_000) -> tuple[Path, str, int]:
    app = root / 'Koe.app'
    macos = app / 'Contents' / 'MacOS'
    macos.mkdir(parents=True, exist_ok=True)
    with (app / 'Contents' / 'Info.plist').open('wb') as fp:
        plistlib.dump({'CFBundleShortVersionString': version, 'CFBundleVersion': build}, fp)
    binary = macos / 'Koe'
    binary.write_bytes(payload)
    os.utime(binary, (mtime, mtime))
    st = binary.lstat()
    return app, hashlib.sha256(payload).hexdigest(), st.st_ino


def build_workspace(
    root: Path,
    *,
    created_at: int = 1_800_000_100,
    include_quick: bool = True,
    include_all_day: bool = True,
    include_double_tap: bool = True,
    include_minutes: bool = True,
    include_diagnostics: bool = True,
    leave_wal_open: bool = False,
) -> tuple[Path, sqlite3.Connection | None]:
    ws = root / 'workspace'
    audio = ws / 'audio'
    audio.mkdir(parents=True, exist_ok=True)
    db_path = ws / 'workspace.db'
    conn = sqlite3.connect(db_path)
    conn.execute('PRAGMA journal_mode=WAL')
    conn.executescript(SCHEMA_SQL)
    conn.execute(
        "INSERT INTO workspace_meta VALUES (1, 1, 'complete', 10, 11, 1, '{}', 'null', '{}', NULL, NULL, '[]', '[]')"
    )

    def add_record(rec_id: str, mode: str, run_id: str | None, file_id: int, marks: list[int], rec_created: int) -> None:
        meta = json.dumps({
            'capture_lanes': [],
            'bookmarks': marks,
            'highlighted_segments': [1] if marks else [],
            'analysis': {'state': 'ready', 'input_revision': 1},
            'final_keys': {},
            'completed_request': None,
        })
        conn.execute(
            'INSERT INTO records VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)',
            (
                rec_id,
                rec_created,
                240_000 if run_id else 30_000,
                'bean',
                mode,
                None,
                run_id,
                1 if run_id else None,
                'live',
                None,
                file_id,
                f'Title {rec_id}',
                2,
                'seg1',
                'seg2',
                'ready' if include_minutes else 'idle',
                2,
                2 if include_minutes else None,
                1,
                meta,
            ),
        )
        conn.execute(
            'INSERT INTO record_segments VALUES (?,?,?,?,?,?,?,?,?,?,?)',
            (rec_id, 1, 0, 5000, 'Speaker 1', 'Segment body', None, 'zh', 'qwen', None, None),
        )
        conn.execute(
            'INSERT INTO record_search_fts(record_id, segment_id, body) VALUES (?,?,?)',
            (rec_id, 1, 'speaker segment body'),
        )
        if include_minutes:
            conn.execute(
                'INSERT INTO record_minutes VALUES (?,?)',
                (
                    rec_id,
                    json.dumps({
                        'schemaVersion': 1,
                        'title': 'Minutes',
                        'overview': 'Grounded overview',
                        'topics': [{'text': 'Key point', 'sources': ['S1']}],
                    }),
                ),
            )
        opus = audio / f'{rec_id}.opus'
        opus.write_bytes(b'OggS-valid-opus-payload')
        os.utime(opus, (rec_created, rec_created))

    if include_quick:
        add_record('bean-quick-1', 'quick_note', None, 101, [4000] if include_double_tap else [], created_at)
    if include_all_day:
        add_record('bean-allday-1', 'all_day', 'run-1', 102, [], created_at + 10)

    conn.commit()
    (ws / 'retention-settings.json').write_text(
        json.dumps({'configuredRetentionDays': 30, 'evictedBeanFileIds': []}),
        encoding='utf-8',
    )
    (ws / 'inbox-bridge.json').write_text(
        json.dumps({'enabled': True, 'ingestedCount': 1 if include_diagnostics else 0, 'pendingTransitCount': 0}),
        encoding='utf-8',
    )
    if include_diagnostics:
        lines = [
            json.dumps({'timestampEpochMs': created_at * 1000, 'pid': 4242, 'event': ev, 'detail': 'cause=wake'})
            for ev in ('ble_auto_reconnected', 'ble_yield_clean_60s', 'inbox_pack_ingested')
        ]
        (ws / 'host-diagnostics.jsonl').write_text('\n'.join(lines) + '\n', encoding='utf-8')

    if leave_wal_open:
        conn.execute("UPDATE workspace_meta SET revision = 11 WHERE id = 1")
        conn.commit()
        return ws, conn
    conn.close()
    return ws, None


class KoeAcceptContractTests(unittest.TestCase):
    def test_line_budget_strictly_at_most_220_lines(self) -> None:
        self.assertTrue(ACCEPT_SCRIPT.is_file(), f'Missing {ACCEPT_SCRIPT}')
        line_count = len(ACCEPT_SCRIPT.read_text(encoding='utf-8').splitlines())
        self.assertLessEqual(line_count, 220, f'scripts/koe-accept.py exceeded 220-line budget: {line_count}')

    def test_all_green_fixture_and_unplugged_dji_neutral(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            env = mod.ProbeEnv(
                codesign_ok=lambda p: p == app,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            report = mod.collect(ws, app=app, env=env)
            self.assertEqual(report['status'], 'green', report)
            self.assertGreaterEqual(len(report['checks']), 6)
            self.assertLessEqual(len(report['checks']), 8)
            by_id = {c['id']: c for c in report['checks']}
            self.assertEqual(by_id['storage_efficiency']['status'], 'green')
            self.assertEqual(by_id['index_scaling']['status'], 'green')
            self.assertEqual(by_id['dji']['status'], 'neutral')
            self.assertEqual(by_id['mobile']['status'], 'neutral')
            rendered = mod.render(report)
            self.assertIn('[-]', rendered)
            self.assertLessEqual(len(rendered.splitlines()), 9)

    def test_stale_prebuild_records_do_not_fake_green(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root, mtime=1_800_500_000)
            ws, _ = build_workspace(root, created_at=1_800_000_100)
            env = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            report = mod.collect(ws, app=app, env=env)
            self.assertEqual(report['status'], 'yellow')
            by_id = {c['id']: c for c in report['checks']}
            self.assertEqual(by_id['bean_routing']['status'], 'yellow')

    def test_stale_pid_hash_or_inode_mismatch_refuses_false_green(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            stale_sha = hashlib.sha256(b'old-koe-binary').hexdigest()
            env_hash = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [9999] if name == 'Koe' else [],
                pid_binary=lambda pid: (Path('/tmp/OldKoe'), stale_sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            rep_hash = mod.collect(ws, app=app, env=env_hash)
            self.assertEqual(rep_hash['status'], 'red')
            self.assertFalse(rep_hash['checks'][0]['evidence']['pid_match'])

            env_inode = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [9999] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino + 1),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            rep_inode = mod.collect(ws, app=app, env=env_inode)
            self.assertEqual(rep_inode['status'], 'red')
            self.assertFalse(rep_inode['checks'][0]['evidence']['pid_match'])

    def test_missing_double_tap_mark_outputs_single_cue_under_30_cjk_chars_and_exits_2(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root, include_double_tap=False)
            env = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            report = mod.collect(ws, app=app, env=env)
            self.assertEqual(report['status'], 'yellow')
            self.assertEqual(mod.exit_code(report), 2)
            cue = report['next_action']
            cjk_chars = re.findall(r'[\u4e00-\u9fff]', cue)
            self.assertGreater(len(cjk_chars), 0)
            self.assertLess(len(cjk_chars), 30, f'Cue exceeded 30 Chinese chars: {cue!r}')
            rendered = mod.render(report)
            cue_lines = [ln for ln in rendered.splitlines() if ln.startswith('下一步')]
            self.assertEqual(len(cue_lines), 1, rendered)

    def test_strict_readonly_sqlite_preserves_db_and_wal_mtime_and_bytes(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, holder_conn = build_workspace(root, leave_wal_open=True)
            assert holder_conn is not None
            try:
                db_path = ws / 'workspace.db'
                wal_path = ws / 'workspace.db-wal'
                self.assertTrue(wal_path.is_file())
                past_ns = 1_750_000_000_000_000_000
                os.utime(db_path, ns=(past_ns, past_ns))
                os.utime(wal_path, ns=(past_ns, past_ns))
                db_before = (db_path.lstat().st_mtime_ns, db_path.read_bytes())
                wal_before = (wal_path.lstat().st_mtime_ns, wal_path.read_bytes())

                env = mod.ProbeEnv(
                    codesign_ok=lambda p: True,
                    running_pids=lambda name: [4242] if name == 'Koe' else [],
                    pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                    usb_tree=lambda full=False: [],
                    mount_root=root / 'empty-volumes',
                    mobile_devices=lambda: [],
                )
                report = mod.collect(ws, app=app, env=env)
                self.assertEqual(report['status'], 'green')

                db_after = (db_path.lstat().st_mtime_ns, db_path.read_bytes())
                wal_after = (wal_path.lstat().st_mtime_ns, wal_path.read_bytes())
                self.assertEqual(db_before, db_after)
                self.assertEqual(wal_before, wal_after)
            finally:
                holder_conn.close()

    def test_dji_plugged_in_detects_if0_coexistence_and_conflict(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            rx_clean = [{
                'idVendor': 0x2CA3,
                'idProduct': 0x4015,
                'IORegistryEntryChildren': [{
                    'bInterfaceNumber': 0,
                    'IORegistryEntryChildren': [{'IOUserClientCreator': 'pid 777, Responsay'}],
                }],
            }]
            env_ok = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242] if name in ('Koe', 'Responsay') else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: rx_clean,
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            rep_ok = mod.collect(ws, app=app, env=env_ok)
            by_id_ok = {c['id']: c for c in rep_ok['checks']}
            self.assertEqual(by_id_ok['dji']['status'], 'green')

            rx_conflict = [{
                'idVendor': 0x2CA3,
                'idProduct': 0x4015,
                'IORegistryEntryChildren': [{
                    'bInterfaceNumber': 0,
                    'IORegistryEntryChildren': [{'IOUserClientCreator': 'pid 4242, Koe'}],
                }],
            }]
            env_bad = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: rx_conflict,
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
            )
            rep_bad = mod.collect(ws, app=app, env=env_bad)
            self.assertEqual(rep_bad['status'], 'red')

    def test_dji_smoke_check_wrapper_forwards_cleanly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ws, _ = build_workspace(root)
            res = subprocess.run(
                [sys.executable, str(COMPAT_SCRIPT), '--workspace', str(ws), '--json'],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=15,
            )
            self.assertIn(res.returncode, (0, 1, 2), res.stderr)
            payload = json.loads(res.stdout)
            self.assertIn(payload['status'], ('green', 'yellow', 'red'))
            self.assertTrue(any(c['id'] == 'bean_routing' for c in payload['checks']), payload)

    def test_readonly_0555_directory_partial_jsonl_null_retention_and_lsof_failure(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            (ws / 'retention-settings.json').write_text(
                json.dumps({'configuredRetentionDays': None, 'evictedBeanFileIds': []}),
                encoding='utf-8',
            )
            with (ws / 'host-diagnostics.jsonl').open('a', encoding='utf-8') as fp:
                fp.write('{"timestampEpochMs":1800000100\n[]\n')

            db_path = ws / 'workspace.db'
            past_ns = 1_750_000_000_000_000_000
            os.utime(db_path, ns=(past_ns, past_ns))
            os.chmod(db_path, 0o444)
            os.chmod(ws, 0o555)
            try:
                os.utime(ws, ns=(past_ns, past_ns))
            except OSError:
                pass
            try:
                env = mod.ProbeEnv(
                    codesign_ok=lambda p: True,
                    running_pids=lambda name: [4242] if name == 'Koe' else [],
                    pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                    usb_tree=lambda full=False: [],
                    mount_root=root / 'empty-volumes',
                    mobile_devices=lambda: [],
                )
                rep = mod.collect(ws, app=app, env=env)
                self.assertEqual(rep['status'], 'green', rep)
                diag_row = next(c for c in rep['checks'] if c['id'] == 'retention_diagnostics')
                self.assertEqual(diag_row['evidence']['retention_days'], 30)
                self.assertIn('保留 30 天', diag_row['detail'])
                self.assertEqual(db_path.lstat().st_mtime_ns, past_ns)
            finally:
                os.chmod(ws, 0o755)
                os.chmod(db_path, 0o644)

            orig_cmd = mod.command
            try:
                mod.command = lambda *a, **kw: subprocess.CompletedProcess(a, 1, b'', b'')
                env_lsof_fail = mod.ProbeEnv(
                    codesign_ok=lambda p: True,
                    running_pids=lambda name: [os.getpid()] if name == 'Koe' else [],
                    pid_binary=mod.host_pid_binary,
                    usb_tree=lambda full=False: [],
                    mount_root=root / 'empty-volumes',
                    mobile_devices=lambda: [],
                )
                rep_fail = mod.collect(ws, app=app, env=env_lsof_fail)
                self.assertEqual(rep_fail['status'], 'red')
            finally:
                mod.command = orig_cmd

    def test_storage_efficiency_green_neutral_yellow_and_red_branches(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            now = 1_800_010_000
            make_env = lambda free_b: mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
                free_bytes=lambda _r: free_b,
                now_sec=lambda: now,
            )

            audio = ws / 'audio'
            (audio / 'bean-quick-1.wav').write_bytes(b'RIFFpaired-preview')
            os.utime(audio / 'bean-quick-1.wav', (now - 3600, now - 3600))
            (audio / 'active-rec.wav').write_bytes(b'RIFFactive')
            (audio / 'active-rec.capture').write_bytes(b'staging')
            os.utime(audio / 'active-rec.wav', (now - 3600, now - 3600))
            rep_green = mod.collect(ws, app=app, env=make_env(10 * 1024 ** 3))
            self.assertEqual(rep_green['status'], 'green', rep_green)
            st_green = next(c for c in rep_green['checks'] if c['id'] == 'storage_efficiency')
            self.assertEqual(st_green['status'], 'green')
            self.assertEqual(st_green['evidence']['stuck_wav_count'], 0)

            stuck_wav = audio / 'old-uncompacted.wav'
            stuck_wav.write_bytes(b'RIFFold-wav')
            os.utime(stuck_wav, (now - 700, now - 700))
            rep_yellow = mod.collect(ws, app=app, env=make_env(10 * 1024 ** 3))
            self.assertEqual(rep_yellow['status'], 'yellow')
            self.assertEqual(mod.exit_code(rep_yellow), 2)
            st_yellow = next(c for c in rep_yellow['checks'] if c['id'] == 'storage_efficiency')
            self.assertEqual(st_yellow['status'], 'yellow')
            self.assertEqual(st_yellow['evidence']['stuck_wav_count'], 1)
            self.assertLess(len(re.findall(r'[\u4e00-\u9fff]', rep_yellow['next_action'])), 30)

            rep_red = mod.collect(ws, app=app, env=make_env(256 * 1024 * 1024))
            self.assertEqual(rep_red['status'], 'red')
            self.assertEqual(mod.exit_code(rep_red), 1)
            st_red = next(c for c in rep_red['checks'] if c['id'] == 'storage_efficiency')
            self.assertEqual(st_red['status'], 'red')

            stuck_wav.unlink()
            for f in list(audio.iterdir()):
                f.unlink()
            st_neutral = mod.storage_efficiency_check(ws, make_env(10 * 1024 ** 3))
            self.assertEqual(st_neutral['status'], 'neutral')

            decoy = root / 'decoy.wav'
            decoy.write_bytes(b'x')
            (audio / 'sneaky.wav').symlink_to(decoy)
            st_link = mod.storage_efficiency_check(ws, make_env(10 * 1024 ** 3))
            self.assertEqual(st_link['status'], 'red')

    def test_index_scaling_detects_fts_drift_corruption_diag_error_and_slow_probe(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            env = mod.ProbeEnv(
                codesign_ok=lambda p: True,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
                free_bytes=lambda _r: 10 * 1024 ** 3,
                now_sec=lambda: 1_800_010_000,
            )

            rep_ok = mod.collect(ws, app=app, env=env)
            idx_ok = next(c for c in rep_ok['checks'] if c['id'] == 'index_scaling')
            self.assertEqual(idx_ok['status'], 'green')
            self.assertEqual(idx_ok['evidence']['fts_segments'], 2)
            self.assertEqual(idx_ok['evidence']['live_segments'], 2)

            orig_perf = mod.time.perf_counter
            ticks = iter([1.0, 1.075])
            try:
                mod.time.perf_counter = lambda: next(ticks)
                rep_slow = mod.collect(ws, app=app, env=env)
                self.assertEqual(rep_slow['status'], 'yellow')
                self.assertEqual(mod.exit_code(rep_slow), 2)
                idx_slow = next(c for c in rep_slow['checks'] if c['id'] == 'index_scaling')
                self.assertEqual(idx_slow['status'], 'yellow')
                self.assertGreaterEqual(idx_slow['evidence']['probe_ms'], 50.0)
            finally:
                mod.time.perf_counter = orig_perf

            with (ws / 'host-diagnostics.jsonl').open('a', encoding='utf-8') as fp:
                fp.write(json.dumps({'timestampEpochMs': 1_800_000_200_000, 'event': 'fts_corrupt'}) + '\n')
            rep_diag = mod.collect(ws, app=app, env=env)
            self.assertEqual(rep_diag['status'], 'red')
            idx_diag = next(c for c in rep_diag['checks'] if c['id'] == 'index_scaling')
            self.assertEqual(idx_diag['status'], 'red')
            self.assertEqual(idx_diag['evidence']['fts_errors'], 1)

            (ws / 'host-diagnostics.jsonl').write_text('', encoding='utf-8')
            conn = sqlite3.connect(ws / 'workspace.db')
            conn.execute('DELETE FROM record_search_fts')
            conn.commit()
            conn.close()
            rep_drift = mod.collect(ws, app=app, env=env)
            self.assertEqual(rep_drift['status'], 'red')
            self.assertEqual(mod.exit_code(rep_drift), 1)
            idx_drift = next(c for c in rep_drift['checks'] if c['id'] == 'index_scaling')
            self.assertEqual(idx_drift['status'], 'red')

            ws_corrupt, _ = build_workspace(root / 'corrupt-sub')
            conn = sqlite3.connect(ws_corrupt / 'workspace.db')
            conn.execute("UPDATE record_search_fts_data SET block = X'deadbeefcafebabe' WHERE id > 1")
            conn.commit()
            conn.close()
            rep_corrupt = mod.collect(ws_corrupt, app=app, env=env)
            self.assertEqual(rep_corrupt['status'], 'red')
            idx_corrupt = next(c for c in rep_corrupt['checks'] if c['id'] == 'index_scaling')
            self.assertEqual(idx_corrupt['status'], 'red')

    def test_enriched_wave2_metrics_stay_within_8_scorecard_rows(self) -> None:
        mod = load_accept_module()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app, sha, ino = build_fake_app(root)
            ws, _ = build_workspace(root)
            conn = sqlite3.connect(ws / 'workspace.db')
            conn.execute(
                'CREATE TABLE fts_maintenance_meta (id INTEGER PRIMARY KEY, pending_fts_writes INTEGER, last_optimized_at_sec INTEGER, optimize_count INTEGER)'
            )
            conn.execute('INSERT INTO fts_maintenance_meta VALUES (1, 0, 1800000100, 3)')
            dual_meta = json.dumps({
                'capture_lanes': [
                    {'lane': 'microphone', 'asset_id': 'mic-dual-1'},
                    {'lane': 'system', 'asset_id': 'mic-dual-1-system'},
                ],
            })
            conn.execute(
                'INSERT INTO records VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)',
                ('mic-dual-1', 1_800_000_120, 60_000, 'microphone', 'meeting', None, None, None, 'live', None, 0, '双路例会', 2, 'a', 'b', 'ready', 1, 1, 1, dual_meta),
            )
            conn.commit()
            conn.close()
            (ws / 'daily-rollups.json').write_text(
                json.dumps({'rollups': {'2026-11-15': {'date': '2026-11-15', 'requestKey': 'k1'}}}),
                encoding='utf-8',
            )
            env = mod.ProbeEnv(
                codesign_ok=lambda p: p == app,
                running_pids=lambda name: [4242] if name == 'Koe' else [],
                pid_binary=lambda pid: (app / 'Contents/MacOS/Koe', sha, ino),
                usb_tree=lambda full=False: [],
                mount_root=root / 'empty-volumes',
                mobile_devices=lambda: [],
                metal_ready=lambda: True,
            )
            rep = mod.collect(ws, app=app, env=env)
            self.assertEqual(rep['status'], 'green', rep)
            self.assertEqual(len(rep['checks']), 8)
            by_id = {c['id']: c for c in rep['checks']}
            self.assertTrue(by_id['app_pid']['evidence']['metal_ready'])
            self.assertIn('Metal', by_id['app_pid']['detail'])
            self.assertEqual(by_id['bean_routing']['evidence']['dual_lane_records'], 1)
            self.assertIn('双路 1', by_id['bean_routing']['detail'])
            self.assertEqual(by_id['marks_minutes']['evidence']['daily_rollups'], 1)
            self.assertIn('日报 1', by_id['marks_minutes']['detail'])
            self.assertEqual(by_id['index_scaling']['evidence']['fts_optimize_count'], 3)
            self.assertIn('优化 3 次', by_id['index_scaling']['detail'])


if __name__ == '__main__':
    unittest.main()
