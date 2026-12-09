import importlib.util
import io
import json
from pathlib import Path
import plistlib
import sqlite3
import struct
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

SCRIPT = Path(__file__).with_name('dji-smoke-check.py')
SPEC = importlib.util.spec_from_file_location('dji_smoke', SCRIPT)
probe = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(probe)


def wav(tag, bits, firmware=False):
    stride = bits // 8
    fmt = struct.pack('<HHIIHH', tag, 1, 48000, 48000 * stride, stride, bits)
    samples = bytes(4800 * stride)
    body = (b'WAVEfmt ' + struct.pack('<I', 16) + fmt + b'bext\x01\0\0\0x\0'
            + b'data' + struct.pack('<I', len(samples) + 8 * firmware) + samples)
    return b'RIFF' + struct.pack('<I', len(body) + 8 * firmware) + body


class SmokeTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_header_only_formats_and_truncation(self):
        path = self.root / 'record.wav'
        for tag, bits, firmware, encoding in [(1, 24, True, 'PCM24'), (3, 32, False, 'Float32')]:
            raw = wav(tag, bits, firmware)
            path.write_bytes(raw)
            self.assertEqual(probe.wav_header(path), (encoding, 48000, 0.1))
            path.write_bytes(raw[:-2])
            with self.assertRaises(ValueError):
                probe.wav_header(path)

    def test_case_volume_requires_tx_names_and_skips_links(self):
        volume = self.root / 'NO NAME 1'
        folder = volume / 'TX_MIC001_20261206_100000'
        folder.mkdir(parents=True)
        (folder / 'TX02_MIC001_20261206_100000_orig.wav').write_bytes(wav(3, 32))
        (volume / 'ordinary.wav').write_bytes(b'ignored')
        (volume / 'TX01_MIC123.wav').symlink_to(volume / 'ordinary.wav')
        data = probe.volume_files(volume)
        self.assertEqual(len(data), 1)
        self.assertEqual((data[0]['tx'], data[0]['format']), (2, 'Float32'))

    def test_only_mounted_fat32_tx_volumes_count(self):
        for name in ('Mic Tx', 'Mic Tx 1', 'NO NAME', 'NO NAME 1'):
            mount = self.root / name
            mount.mkdir()
            if name != 'NO NAME':
                (mount / 'TX01_MIC123.wav').write_bytes(wav(3, 32))

        def disk_info(*args):
            name = Path(args[-1]).name
            return {'MountPoint': '/' if name == 'Mic Tx 1' else args[-1],
                    'FilesystemName': 'ExFAT' if name == 'Mic Tx' else 'MS-DOS FAT32'}

        with patch.object(probe, 'system_plist', side_effect=disk_info):
            case, audio = probe.volume_checks(self.root)
        self.assertEqual(case['status'], 'green')
        self.assertEqual(list(audio['evidence']['volumes']), ['NO NAME 1'])

    def test_workspace_correlates_live_records_assets_and_hashes(self):
        first, second = ('import-' + c * 64 for c in 'ab')
        audio = self.root / 'audio'
        audio.mkdir()
        for key in (first, second):
            (audio / (key + '.wav')).write_bytes(wav(1, 16))
        items = [dict(id=first, origin='audio', mode='all_day', created_at=100,
                      capture_lanes=[dict(lane='dji_tx1', asset_id=first),
                                     dict(lane='dji_tx2', asset_id=second)],
                      segments=[{'speaker': '我'}, {'speaker': '同事'}]),
                 dict(id='live', origin='microphone', created_at=80, capture_lanes=[
                     dict(lane='dji_backup_tx2', asset_id=first),
                     dict(lane='dji_backup', asset_id=second, interruption='已补全离桌断连尾段（+3 秒）')]),
                 dict(id='other', origin='audio', mode='quick_note', created_at=50),
                 dict(id=second, origin='audio', mode='quick_note', trashed_at_ms=10)]
        (self.root / 'product-workspace.json').write_text(json.dumps(dict(version=1, records=items)))
        (self.root / 'dji-preferences.json').write_text(json.dumps(dict(
            importedTxMeta={first: {'slot': 1}}, verifiedLocalSha256={second: 'f' * 64})))
        result = probe.workspace_data(self.root)
        self.assertEqual(result['recent'], [{'created_at': 100, 'mode': 'all_day'}])
        self.assertEqual((result['backup'], result['tail'], result['pairs']), (2, 1, 1))
        self.assertEqual(result['speakers'], ['同事', '我'])
        self.assertEqual(result['linked_hashes'], 1)
        (audio / (second + '.wav')).unlink()
        result = probe.workspace_data(self.root)
        self.assertEqual((result['linked_hashes'], result['pairs']), (0, 0))

    def test_workspace_reads_sqlite_workspace_db_when_present(self):
        first, second = ('import-' + c * 64 for c in 'cd')
        audio = self.root / 'audio'
        audio.mkdir()
        for key in (first, second):
            (audio / (key + '.wav')).write_bytes(wav(1, 16))
        db_path = self.root / 'workspace.db'
        conn = sqlite3.connect(str(db_path))
        try:
            conn.executescript(
                '''
                CREATE TABLE workspace_meta (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    schema_version INTEGER NOT NULL,
                    migration_state TEXT NOT NULL
                );
                CREATE TABLE records (
                    id TEXT PRIMARY KEY,
                    created_at INTEGER NOT NULL,
                    origin TEXT NOT NULL,
                    mode TEXT NOT NULL,
                    all_day_run_id TEXT,
                    trashed_at_ms INTEGER,
                    metadata_json TEXT NOT NULL
                );
                CREATE TABLE record_segments (
                    record_id TEXT NOT NULL,
                    segment_id INTEGER NOT NULL,
                    speaker TEXT NOT NULL
                );
                '''
            )
            conn.execute(
                "INSERT INTO workspace_meta (id, schema_version, migration_state) VALUES (1, 1, 'complete')"
            )
            conn.execute(
                'INSERT INTO records VALUES (?, ?, ?, ?, ?, ?, ?)',
                (
                    first,
                    200,
                    'audio',
                    'all_day',
                    'run-1',
                    None,
                    json.dumps({
                        'capture_lanes': [
                            {'lane': 'dji_tx1', 'asset_id': first},
                            {'lane': 'dji_tx2', 'asset_id': second},
                        ]
                    }),
                ),
            )
            conn.execute(
                'INSERT INTO records VALUES (?, ?, ?, ?, ?, ?, ?)',
                (
                    'live',
                    180,
                    'microphone',
                    'quick_note',
                    None,
                    None,
                    json.dumps({
                        'capture_lanes': [
                            {'lane': 'dji_backup_tx2', 'asset_id': first},
                            {
                                'lane': 'dji_backup',
                                'asset_id': second,
                                'interruption': '已补全离桌断连尾段（+4 秒）',
                            },
                        ]
                    }),
                ),
            )
            conn.execute(
                'INSERT INTO records VALUES (?, ?, ?, ?, ?, ?, ?)',
                (second, 120, 'audio', 'quick_note', None, 10, json.dumps({'capture_lanes': []})),
            )
            conn.executemany(
                'INSERT INTO record_segments VALUES (?, ?, ?)',
                [(first, 1, '我'), (first, 2, ''), (first, 3, '同事'), (first, 4, '我')],
            )
            conn.commit()
        finally:
            conn.close()
        (self.root / 'dji-preferences.json').write_text(json.dumps(dict(
            importedTxMeta={first: {'slot': 1}}, verifiedLocalSha256={second: 'e' * 64})))
        result = probe.workspace_data(self.root)
        self.assertEqual(result['recent'], [{'created_at': 200, 'mode': 'all_day'}])
        self.assertEqual((result['backup'], result['tail'], result['pairs']), (2, 1, 1))
        self.assertEqual(result['speakers'], ['同事', '我'])
        self.assertEqual(result['labelled'], 1)
        self.assertEqual(result['linked_hashes'], 1)
        self.assertEqual(result['missing'], 0)

    def test_coexistence_scopes_clients_to_interface_zero(self):
        def device(owner):
            def interface(number, name):
                return dict(bInterfaceNumber=number, IORegistryEntryChildren=[
                    {'IOUserClientCreator': 'pid 77, ' + name}])
            return dict(idVendor=0x2ca3, idProduct=0x4015, IORegistryEntryChildren=[
                interface(4, 'Koe'), interface(0, owner)])
        for owner, expected in [('Responsay', 'green'), ('Koe', 'red'), ('other', 'yellow')]:
            self.assertEqual(probe.coexistence([device(owner)], True, True)[0], expected)
        self.assertEqual(probe.coexistence([], True, True)[0], 'yellow')
        self.assertEqual(probe.coexistence([device('Responsay')], True, False)[0], 'yellow')
        device_ids = [{'idVendor': vendor, 'idProduct': product} for vendor, product in
                      [(0x2ca3, 0x4015), (0x2ca3, 0x4115), (0xabcd, 0x4015), (0x2ca3, 7)]]
        self.assertEqual(probe.receivers([{'IORegistryEntryChildren': device_ids}]), device_ids[:2])

    def test_shared_interface_never_confirms_exclusive_ownership(self):
        for second, expected in [('pid 79, Other', 'yellow'), ('', 'yellow'),
                                 ('pid 77, Responsay', 'green'), ('pid 78, Koe', 'red')]:
            with self.subTest(second=second):
                clients = [{'IOObjectClass': 'IOHIDLibUserClient', 'IOUserClientCreator': owner}
                           for owner in ('pid 77, Responsay', second)]
                interface = {'bInterfaceNumber': 0, 'IORegistryEntryChildren': clients}
                device = {'IORegistryEntryChildren': [interface]}
                self.assertEqual(probe.coexistence([device], True, True)[0], expected)

    def test_card_and_json_use_same_decision(self):
        rows = [probe.row('rx', '接收器', 'yellow', '未连接', '插入接收器')]
        report = probe.scorecard(rows)
        output = probe.render(report)
        self.assertIn('[🟡 等待物理动作]', output)
        self.assertIn('插入接收器', output.splitlines()[-1])
        self.assertLessEqual(len(output.splitlines()), 25)
        self.assertEqual(json.loads(json.dumps(report))['status'], 'yellow')

    def test_json_cli_preserves_other_checks_when_system_returns_bad_xml(self):
        contents = self.root / 'Koe.app/Contents'
        (contents / 'MacOS').mkdir(parents=True)
        (contents / 'MacOS/Koe').write_bytes(b'app')
        (contents / 'Info.plist').write_bytes(plistlib.dumps({
            'CFBundleShortVersionString': '2.7.1', 'CFBundleVersion': '17'}))
        (self.root / 'product-workspace.json').write_text('{"version":1,"records":[]}')

        def system(*args):
            output = b'<?xml version="1.0"?><plist><array>' if 'ioreg' in args[0] else b''
            return subprocess.CompletedProcess(args, 0, output)

        output = io.StringIO()
        with (patch.object(probe, 'APP', contents.parent),
              patch.object(probe, 'command', side_effect=system),
              patch.object(probe, 'volume_checks', return_value=[]),
              patch.object(sys, 'argv', [str(SCRIPT), '--workspace', str(self.root), '--json']),
              redirect_stdout(output)):
            self.assertEqual(probe.main(), 1)
        report = json.loads(output.getvalue())
        checks = {r['id']: r for r in report['checks']}
        self.assertEqual(checks['app']['status'], 'green')
        self.assertEqual(len(checks['app']['evidence']['executable_sha256']), 64)
        self.assertEqual(checks['rx']['status'], 'red')
        self.assertEqual(checks['imports']['status'], 'yellow')
        self.assertLessEqual(len(probe.render(report).splitlines()), 25)


if __name__ == '__main__':
    unittest.main()
