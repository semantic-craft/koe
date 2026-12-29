from contextlib import closing
from pathlib import Path
import runpy
import sqlite3
import tempfile
import unittest


workspace_checks = runpy.run_path(str(Path(__file__).with_name('koe-accept.py')))['workspace_checks']


class WorkspaceChecksTests(unittest.TestCase):
    def check_workspace(self, version, state):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with closing(sqlite3.connect(root / 'workspace.db')) as db:
                db.executescript("""
                    CREATE TABLE workspace_meta (id INTEGER PRIMARY KEY, schema_version INTEGER, migration_state TEXT);
                    CREATE TABLE records (
                        id, created_at, mode, all_day_run_id, file_id, segment_count,
                        metadata_json, trashed_at_ms, origin
                    );
                    CREATE TABLE record_minutes (record_id);
                    CREATE TABLE record_segments (record_id);
                    INSERT INTO records (id) VALUES ('rec');
                    INSERT INTO record_segments VALUES ('rec');
                """)
                db.execute('INSERT INTO workspace_meta VALUES (1, ?, ?)', (version, state))
                db.commit()
            return {row['id']: row for row in workspace_checks(root, since_sec=0)}

    def test_v2_complete(self):
        checks = self.check_workspace(2, 'complete')
        self.assertEqual(checks['index_scaling']['evidence']['live_segments'], 1)

    def test_v1_complete(self):
        checks = self.check_workspace(1, 'complete')
        self.assertEqual(checks['index_scaling']['evidence']['live_segments'], 1)

    def test_rejects_unsupported_versions(self):
        for version in (0, 3):
            with self.subTest(version=version):
                with self.assertRaisesRegex(ValueError, '^无法识别工作区版本$'):
                    self.check_workspace(version, 'complete')

    def test_rejects_incomplete_migration(self):
        for version in (1, 2):
            with self.subTest(version=version):
                with self.assertRaisesRegex(ValueError, '^无法识别工作区版本$'):
                    self.check_workspace(version, 'migrating')
