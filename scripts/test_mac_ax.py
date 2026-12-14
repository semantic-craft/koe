#!/usr/bin/env python3
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
MAC_AX_SCRIPT = REPO_ROOT / 'scripts' / 'mac-ax'


def find_unused_pid() -> int:
    for candidate in range(999_999, 990_000, -1):
        try:
            os.kill(candidate, 0)
        except ProcessLookupError:
            return candidate
        except PermissionError:
            continue
    raise RuntimeError('unable to find an unused PID in range 990001..999999')


class MacAxStaticContractTests(unittest.TestCase):
    def test_script_is_executable_and_within_line_budget(self) -> None:
        self.assertTrue(MAC_AX_SCRIPT.is_file(), f'missing {MAC_AX_SCRIPT}')
        mode = MAC_AX_SCRIPT.stat().st_mode
        self.assertTrue(mode & stat.S_IXUSR, 'scripts/mac-ax must be user-executable')
        self.assertTrue(os.access(MAC_AX_SCRIPT, os.X_OK), 'scripts/mac-ax must be executable')

        text = MAC_AX_SCRIPT.read_text(encoding='utf-8')
        lines = text.splitlines()
        self.assertGreater(len(lines), 0)
        self.assertEqual(lines[0], '#!/usr/bin/env swift')
        self.assertLess(len(lines), 2000, f'scripts/mac-ax exceeded 2000 lines: {len(lines)}')

    def test_removes_obsolete_env_and_pins_koe_discovery_and_ax_apis(self) -> None:
        text = MAC_AX_SCRIPT.read_text(encoding='utf-8')
        self.assertNotIn('KOE_ACCESSIBILITY_TREE', text)
        self.assertIn('com.anker.ankerRecorder', text)
        self.assertIn('/Applications/Koe.app', text)
        self.assertIn('kAXIdentifierAttribute', text)
        self.assertIn('AXUIElementIsAttributeSettable', text)
        self.assertIn('CGWindowListCopyWindowInfo', text)
        self.assertIn('/usr/sbin/screencapture', text)


@unittest.skipUnless(sys.platform == 'darwin', 'macOS-only Swift compilation and execution tests')
class MacAxBinaryBehaviorTests(unittest.TestCase):
    tmp_dir: tempfile.TemporaryDirectory[str]
    binary: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp_dir = tempfile.TemporaryDirectory(prefix='test-mac-ax-')
        build_dir = Path(cls.tmp_dir.name)
        source_copy = build_dir / 'main.swift'
        shutil.copyfile(MAC_AX_SCRIPT, source_copy)
        cls.binary = build_dir / 'mac-ax'
        compile_res = subprocess.run(
            ['swiftc', '-warnings-as-errors', '-o', str(cls.binary), str(source_copy)],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        if compile_res.returncode != 0:
            cls.tmp_dir.cleanup()
            raise AssertionError(
                f'swiftc -warnings-as-errors failed (exit {compile_res.returncode}):\n'
                f'{compile_res.stderr}'
            )

    @classmethod
    def tearDownClass(cls) -> None:
        cls.tmp_dir.cleanup()

    def run_ax(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(self.binary), *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )

    def assert_json_error(
        self,
        res: subprocess.CompletedProcess[str],
        *,
        expected_code: int | None = None,
        expected_command: str | None = None,
    ) -> dict[str, object]:
        if expected_code is None:
            self.assertNotEqual(res.returncode, 0, f'expected failure, stdout={res.stdout!r}')
        else:
            self.assertEqual(
                res.returncode,
                expected_code,
                f'expected exit {expected_code}, got {res.returncode}; stderr={res.stderr!r}',
            )
        self.assertEqual(res.stdout.strip(), '', f'JSON error must not write to stdout: {res.stdout!r}')
        payload = json.loads(res.stderr)
        self.assertIsInstance(payload, dict)
        self.assertIs(payload.get('ok'), False)
        self.assertIsInstance(payload.get('error'), str)
        self.assertTrue(payload['error'], payload)
        if expected_command is not None:
            self.assertEqual(payload.get('command'), expected_command)
        return payload

    def test_help_exits_zero_and_documents_full_cli_surface(self) -> None:
        for argv in (('--help',), ('-h',), ('dump', '--help')):
            res = self.run_ax(*argv)
            self.assertEqual(res.returncode, 0, f'{argv} failed: {res.stderr}')
            for token in (
                'dump',
                'press',
                'type',
                'wait',
                'screenshot',
                '--json',
                '--id',
                '--label',
                '--role',
                '--scope',
                '--activate',
                '--submit',
                '--clear',
                '--timeout',
                '--interval',
                '--max-depth',
                '--pid',
                '--bundle-id',
                '--window-title',
                'com.anker.ankerRecorder',
            ):
                self.assertIn(token, res.stdout, f'missing {token!r} in help for {argv}')
            self.assertNotIn('KOE_ACCESSIBILITY_TREE', res.stdout)

    def test_shebang_script_runs_help_directly(self) -> None:
        res = subprocess.run(
            [str(MAC_AX_SCRIPT), '--help'],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn('screenshot', res.stdout)

    def test_missing_and_unknown_command_fail_plain_and_json(self) -> None:
        self.assertNotEqual(self.run_ax().returncode, 0)
        self.assert_json_error(self.run_ax('--json'))

        plain = self.run_ax('nonexistent-subcommand')
        self.assertNotEqual(plain.returncode, 0)
        self.assertIn('unknown command', plain.stderr.lower())

        for argv in (('nonexistent-subcommand', '--json'), ('--json', 'nonexistent-subcommand')):
            payload = self.assert_json_error(self.run_ax(*argv))
            self.assertIn('unknown command', str(payload['error']).lower())

    def test_missing_required_arguments_fail_plain_and_json(self) -> None:
        cases = (
            ('press',),
            ('type',),
            ('type', 'OnlyLabel'),
            ('type', '--id', 'koe.ask.input'),
            ('wait',),
            ('screenshot',),
            ('dump', '--id'),
            ('dump', '--label'),
            ('dump', '--role'),
            ('dump', '--scope'),
            ('dump', '--pid'),
            ('dump', '--bundle-id'),
            ('dump', '--max-depth'),
            ('wait', '--id', 'koe.root', '--timeout'),
            ('wait', '--id', 'koe.root', '--interval'),
            ('screenshot', '/tmp/koe-test.png', '--window-title'),
        )
        for argv in cases:
            plain = self.run_ax(*argv)
            self.assertNotEqual(plain.returncode, 0, f'expected failure for {argv}')
            self.assert_json_error(self.run_ax(*argv, '--json'))

        self.assert_json_error(self.run_ax('dump', '--id', '--json'))

    def test_invalid_flag_values_and_scope_mismatch_rejected(self) -> None:
        cases = (
            ('dump', '--scope', 'invalid'),
            ('dump', '--pid', 'not-a-pid'),
            ('dump', '--pid', '0'),
            ('dump', '--pid', '-42'),
            ('dump', '--max-depth', '-1'),
            ('dump', '--max-depth', 'deep'),
            ('dump', 'not-a-pid'),
            ('dump', '1234', '--pid', '1234'),
            ('dump', '--unknown-flag'),
            ('dump', '--submit'),
            ('dump', '--timeout', '1'),
            ('wait', '--id', 'koe.root', '--timeout', 'abc'),
            ('wait', '--id', 'koe.root', '--timeout', '0'),
            ('wait', '--id', 'koe.root', '--timeout', '-1'),
            ('wait', '--id', 'koe.root', '--timeout', 'nan'),
            ('wait', '--id', 'koe.root', '--interval', '0'),
            ('wait', '--id', 'koe.root', 'unexpected-positional'),
            ('screenshot', '/tmp/out.png', '--scope', 'window'),
            ('screenshot', '/tmp/a.png', '/tmp/b.png'),
        )
        for argv in cases:
            self.assert_json_error(self.run_ax(*argv, '--json'))

    def test_nonexistent_bundle_id_exits_one_without_fallback(self) -> None:
        bundle_id = 'com.example.nonexistent.koe.test'
        plain = self.run_ax('dump', '--bundle-id', bundle_id)
        self.assertEqual(plain.returncode, 1, plain.stderr)
        self.assertIn(bundle_id, plain.stderr)

        payload = self.assert_json_error(
            self.run_ax('dump', '--bundle-id', bundle_id, '--json'),
            expected_code=1,
            expected_command='dump',
        )
        self.assertIn(bundle_id, str(payload['error']))

    def test_nonexistent_pid_fails_cleanly_without_crashing(self) -> None:
        dead_pid = str(find_unused_pid())
        plain = self.run_ax('dump', '--pid', dead_pid)
        self.assertEqual(plain.returncode, 1, plain.stderr)
        self.assertIn(dead_pid, plain.stderr)

        payload_flag = self.assert_json_error(
            self.run_ax('dump', '--pid', dead_pid, '--json'),
            expected_code=1,
            expected_command='dump',
        )
        self.assertIn(dead_pid, str(payload_flag['error']))

        payload_pos = self.assert_json_error(
            self.run_ax('dump', dead_pid, '--json'),
            expected_code=1,
            expected_command='dump',
        )
        self.assertIn(dead_pid, str(payload_pos['error']))

    def test_screenshot_rejects_symlink_and_invalid_output_paths(self) -> None:
        with tempfile.TemporaryDirectory(prefix='mac-ax-shot-') as tmp:
            root = Path(tmp)
            real_target = root / 'real.png'
            real_target.write_bytes(b'original')

            symlink_target = root / 'link.png'
            symlink_target.symlink_to(real_target)
            payload = self.assert_json_error(
                self.run_ax('screenshot', str(symlink_target), '--json'),
                expected_command='screenshot',
            )
            self.assertIn('symlink', str(payload['error']).lower())
            self.assertEqual(real_target.read_bytes(), b'original')

            dangling_link = root / 'dangling.png'
            dangling_link.symlink_to(root / 'missing-target.png')
            payload_dangling = self.assert_json_error(
                self.run_ax('screenshot', str(dangling_link), '--json'),
                expected_command='screenshot',
            )
            self.assertIn('symlink', str(payload_dangling['error']).lower())

            real_dir = root / 'real_dir'
            real_dir.mkdir()
            real_sub = real_dir / 'sub'
            real_sub.mkdir()
            link_dir = root / 'link_dir'
            link_dir.symlink_to(real_dir)

            for bad_path in (
                str(link_dir / 'out.png'),
                str(link_dir / 'sub' / 'out.png'),
                f'{link_dir}/./out.png',
                f'{link_dir}/../real_dir/out.png',
            ):
                payload_bad = self.assert_json_error(
                    self.run_ax(
                        'screenshot',
                        bad_path,
                        '--bundle-id',
                        'com.example.nonexistent.koe.test',
                        '--json',
                    ),
                    expected_code=1,
                    expected_command='screenshot',
                )
                err_lower = str(payload_bad['error']).lower()
                self.assertTrue(
                    'symlink' in err_lower or '..' in err_lower,
                    f'expected symlink/traversal error for {bad_path}: {payload_bad}',
                )
            self.assertFalse((real_dir / 'out.png').exists())
            self.assertFalse((real_sub / 'out.png').exists())

            payload_tmp_target = self.assert_json_error(
                self.run_ax('screenshot', '/tmp', '--json'),
                expected_code=1,
                expected_command='screenshot',
            )
            self.assertIn('symlink', str(payload_tmp_target['error']).lower())

            tmp_valid = f'/tmp/mac-ax-test-never-created-{os.getpid()}.png'
            payload_tmp_ok = self.assert_json_error(
                self.run_ax(
                    'screenshot',
                    tmp_valid,
                    '--bundle-id',
                    'com.example.nonexistent.koe.test',
                    '--json',
                ),
                expected_code=1,
                expected_command='screenshot',
            )
            self.assertIn('com.example.nonexistent.koe.test', str(payload_tmp_ok['error']))
            self.assertFalse(Path(tmp_valid).exists())

            self.assert_json_error(
                self.run_ax('screenshot', str(root / 'missing_parent' / 'out.png'), '--json'),
                expected_code=1,
                expected_command='screenshot',
            )
            self.assert_json_error(
                self.run_ax('screenshot', str(root), '--json'),
                expected_code=1,
                expected_command='screenshot',
            )

            valid_out = root / 'never-created.png'
            self.assert_json_error(
                self.run_ax(
                    'screenshot',
                    str(valid_out),
                    '--bundle-id',
                    'com.example.nonexistent.koe.test',
                    '--json',
                ),
                expected_code=1,
                expected_command='screenshot',
            )
            self.assertFalse(valid_out.exists())

            no_win_payload = self.assert_json_error(
                self.run_ax('screenshot', str(valid_out), '--pid', str(os.getpid()), '--json'),
                expected_code=1,
                expected_command='screenshot',
            )
            self.assertIn('window', str(no_win_payload['error']).lower())
            self.assertFalse(valid_out.exists())

    def test_valid_cli_forms_pass_parsing_and_reach_target_resolution(self) -> None:
        missing = 'com.example.nonexistent.koe.test'
        with tempfile.TemporaryDirectory(prefix='mac-ax-parse-') as tmp:
            out_path = str(Path(tmp) / 'shot.png')
            cases = (
                ('dump', '--scope', 'window', '--id', 'koe.root', '--role', 'AXWindow', '--max-depth', '12', '--activate'),
                ('dump', '--scope', 'sheet', '--label', '设置'),
                ('dump', '--scope', 'menubar'),
                ('dump', '--scope', 'all'),
                ('press', '记录'),
                ('press', '--id', 'koe.sidebar.nav.records', '--role', 'AXButton'),
                ('press', '--label', '记录', '--scope', 'window'),
                ('type', '搜索', 'hello', '--submit', '--clear'),
                ('type', '--id', 'koe.ask.input', '', '--clear'),
                ('type', '--id', 'koe.ask.input', '--bundle-id', missing, '--json', '--', '-dash-value'),
                ('wait', '--id', 'koe.records.list', '--timeout', '1.5', '--interval', '0.05', '--scope', 'sheet'),
                ('wait', '--label', 'Koe', '--role', 'AXWindow'),
                ('screenshot', out_path, '--window-title', 'Koe'),
            )
            for argv in cases:
                if '--bundle-id' in argv:
                    res = self.run_ax(*argv)
                else:
                    res = self.run_ax(*argv, '--bundle-id', missing, '--json')
                payload = self.assert_json_error(
                    res,
                    expected_code=1,
                    expected_command=argv[0],
                )
                self.assertIn(missing, str(payload['error']), f'unexpected error for {argv}: {payload}')


if __name__ == '__main__':
    unittest.main()
