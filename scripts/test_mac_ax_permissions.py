#!/usr/bin/env python3
"""Behavioral tests for scripts/mac-ax macOS 27.3 4-state TCC permission evaluation and probe hook."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent
MAC_AX_SCRIPT = REPO_ROOT / 'scripts/mac-ax'
EXPECTED_27_3_PANE = 'System & App Protection Override (系统与App保护覆盖)'
EXPECTED_27_0_PANE = 'Device Control and Data Access (设备控制与数据访问)'
EXPECTED_26_PANE = 'Accessibility (辅助功能)'
EXPECTED_27_3_URL = 'x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility'
EXPECTED_FALLBACK_URL = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility'


@unittest.skipUnless(sys.platform == 'darwin', 'scripts/mac-ax requires macOS Swift and ApplicationServices')
class MacAxPermissionsBehavioralTest(unittest.TestCase):
    _tmpdir: tempfile.TemporaryDirectory[str] | None = None
    _compiled_bin: Path | None = None

    @classmethod
    def setUpClass(cls) -> None:
        super().setUpClass()
        cls._tmpdir = tempfile.TemporaryDirectory(prefix='koe-mac-ax-test-')
        src_copy = Path(cls._tmpdir.name) / 'mac_ax.swift'
        src_copy.write_bytes(MAC_AX_SCRIPT.read_bytes())
        bin_path = Path(cls._tmpdir.name) / 'mac-ax-bin'
        compile_proc = subprocess.run(
            ['/usr/bin/xcrun', 'swiftc', str(src_copy), '-o', str(bin_path)],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        if compile_proc.returncode != 0:
            cls._tmpdir.cleanup()
            cls._tmpdir = None
            raise AssertionError(f'failed to compile scripts/mac-ax:\n{compile_proc.stderr}')
        cls._compiled_bin = bin_path

    @classmethod
    def tearDownClass(cls) -> None:
        if cls._tmpdir is not None:
            cls._tmpdir.cleanup()
            cls._tmpdir = None
        super().tearDownClass()

    def _run_mac_ax(
        self,
        *args: str,
        override: str | None = None,
        use_shebang: bool = False,
    ) -> subprocess.CompletedProcess[str]:
        exe = MAC_AX_SCRIPT if use_shebang else self._compiled_bin
        assert exe is not None
        env = dict(os.environ)
        if override is None:
            env.pop('KOE_MAC_AX_TEST_PERM_OVERRIDE', None)
        else:
            env['KOE_MAC_AX_TEST_PERM_OVERRIDE'] = override
        return subprocess.run(
            [str(exe), *args],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_live_shebang_permissions_and_probe_hook_execute_dlsym_cleanly(self) -> None:
        proc = self._run_mac_ax('permissions', '--json', use_shebang=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout)
        self.assertEqual(payload['schema'], 'macos-perm-probe-v1')
        self.assertEqual(payload['command'], 'permissions')
        self.assertIn(payload['ax_state'], {'granted', 'needs_restart', 'limited', 'denied'})
        for bool_key in (
            'ok',
            'process_trusted',
            'all_apps_trusted',
            'post_event_trusted',
            'screen_recording',
            'input_monitoring',
            'prompted',
        ):
            self.assertIsInstance(payload[bool_key], bool, f'{bool_key} must be bool')
        self.assertEqual(payload['ok'], payload['ax_state'] == 'granted')

        with tempfile.TemporaryDirectory(prefix='koe-probe-live-') as tmp:
            probe_path = Path(tmp) / 'live-probe.json'
            probe_proc = self._run_mac_ax('--macos-perm-probe', str(probe_path))
            self.assertEqual(probe_proc.returncode, 0, probe_proc.stderr)
            self.assertTrue(probe_path.is_file(), 'probe JSON file was not written')
            probe_data = json.loads(probe_path.read_text(encoding='utf-8'))
            self.assertEqual(probe_data['schema'], 'macos-perm-probe-v1')
            self.assertEqual(probe_data['ax_state'], payload['ax_state'])
            self.assertIn('bundle_id', probe_data)

    def test_macos_27_3_four_states_and_remediation_messages(self) -> None:
        # 1. granted
        granted = self._run_mac_ax(
            'permissions',
            override='os=27.3.1,process=1,all_apps=1,post_event=1,screen=1,input=1,bundle_id=dev.koe.term',
        )
        self.assertEqual(granted.returncode, 0, granted.stderr)
        self.assertEqual(granted.stderr.strip(), '')
        g_json = json.loads(granted.stdout)
        self.assertIs(g_json['ok'], True)
        self.assertEqual(g_json['ax_state'], 'granted')
        self.assertEqual(g_json['bundle_id'], 'dev.koe.term')
        self.assertEqual(g_json['pane_name'], EXPECTED_27_3_PANE)
        self.assertEqual(g_json['settings_url'], EXPECTED_27_3_URL)
        self.assertEqual(g_json['fallback_settings_url'], EXPECTED_FALLBACK_URL)
        self.assertIsNone(g_json['remediation'])

        # 2. needs_restart (process=true, all_apps=true, post_event=false)
        needs_restart = self._run_mac_ax(
            'permissions',
            override='os=27.3.1,process=1,all_apps=1,post_event=0,screen=0,input=0,bundle_id=dev.koe.term',
        )
        self.assertEqual(needs_restart.returncode, 0)
        nr_json = json.loads(needs_restart.stdout)
        self.assertIs(nr_json['ok'], False)
        self.assertEqual(nr_json['ax_state'], 'needs_restart')
        nr_msg = nr_json['remediation']
        self.assertIsInstance(nr_msg, str)
        self.assertIn(EXPECTED_27_3_PANE, nr_msg)
        self.assertIn('CGPreflightPostEventAccess()', nr_msg)
        self.assertIn('Do NOT remove', nr_msg)
        self.assertIn('relaunch', nr_msg.lower())
        self.assertIn('macos-perm ensure', nr_msg)
        self.assertNotIn('drag', nr_msg.lower())
        self.assertIn(EXPECTED_27_3_PANE, needs_restart.stderr)

        # 3. limited (process=true, all_apps=false: Choose Apps partial grant)
        limited = self._run_mac_ax(
            'permissions',
            override='os=27.3.1,process=1,all_apps=0,post_event=1,screen=0,input=0,bundle_id=dev.koe.term',
        )
        self.assertEqual(limited.returncode, 0)
        lim_json = json.loads(limited.stdout)
        self.assertIs(lim_json['ok'], False)
        self.assertEqual(lim_json['ax_state'], 'limited')
        lim_msg = lim_json['remediation']
        self.assertIsInstance(lim_msg, str)
        self.assertIn(EXPECTED_27_3_PANE, lim_msg)
        self.assertIn('Choose Apps', lim_msg)
        self.assertIn('选取App', lim_msg)
        self.assertIn('Recently Requested', lim_msg)
        self.assertIn('最近请求', lim_msg)
        self.assertIn('Override System Protections', lim_msg)
        self.assertIn('覆盖系统保护', lim_msg)
        self.assertIn('`-`', lim_msg)
        self.assertIn('macos-perm ensure', lim_msg)
        self.assertNotIn('drag', lim_msg.lower())
        self.assertIn('Choose Apps', limited.stderr)

        # 4. denied (process=false)
        denied = self._run_mac_ax(
            'permissions',
            override='os=27.3.1,process=0,all_apps=1,post_event=1,screen=0,input=0,bundle_id=dev.koe.term',
        )
        self.assertEqual(denied.returncode, 0)
        den_json = json.loads(denied.stdout)
        self.assertIs(den_json['ok'], False)
        self.assertEqual(den_json['ax_state'], 'denied')
        self.assertIs(den_json['process_trusted'], False)
        self.assertIs(den_json['all_apps_trusted'], False)
        den_msg = den_json['remediation']
        self.assertIsInstance(den_msg, str)
        self.assertIn(EXPECTED_27_3_PANE, den_msg)
        self.assertIn('Recently Requested', den_msg)
        self.assertIn('Override System Protections', den_msg)
        self.assertIn('Choose Apps', den_msg)
        self.assertIn('macos-perm ensure', den_msg)
        self.assertNotIn('drag', den_msg.lower())
        self.assertIn(EXPECTED_27_3_PANE, denied.stderr)

    def test_pre_27_3_os_version_panes_and_evaluation(self) -> None:
        # macOS 27.0..27.2 uses Device Control and Data Access, and process=1 grants without 27.3 split
        v27_2_denied = self._run_mac_ax(
            'permissions',
            override='os=27.2.0,process=0,all_apps=0,post_event=0',
        )
        d27_json = json.loads(v27_2_denied.stdout)
        self.assertEqual(d27_json['ax_state'], 'denied')
        self.assertEqual(d27_json['pane_name'], EXPECTED_27_0_PANE)
        self.assertIn(EXPECTED_27_0_PANE, d27_json['remediation'])

        v27_2_granted = self._run_mac_ax(
            'permissions',
            override='os=27.2.0,process=1,all_apps=0,post_event=0',
        )
        g27_json = json.loads(v27_2_granted.stdout)
        self.assertEqual(g27_json['ax_state'], 'granted')
        self.assertIsNone(g27_json['remediation'])

        # macOS <= 26 uses Accessibility (辅助功能)
        v26_denied = self._run_mac_ax(
            'permissions',
            override='os=26.4.0,process=0,all_apps=0,post_event=0',
        )
        d26_json = json.loads(v26_denied.stdout)
        self.assertEqual(d26_json['ax_state'], 'denied')
        self.assertEqual(d26_json['pane_name'], EXPECTED_26_PANE)
        self.assertEqual(d26_json['settings_url'], EXPECTED_FALLBACK_URL)
        self.assertIn(EXPECTED_26_PANE, d26_json['remediation'])

        v26_granted = self._run_mac_ax(
            'permissions',
            override='os=26.4.0,process=1,all_apps=0,post_event=0',
        )
        g26_json = json.loads(v26_granted.stdout)
        self.assertEqual(g26_json['ax_state'], 'granted')

    def test_macos_perm_probe_flag_writes_atomic_v1_json_and_exits_zero(self) -> None:
        with tempfile.TemporaryDirectory(prefix='koe-probe-states-') as tmp:
            for expected_state, override in (
                ('granted', 'os=27.3.1,process=1,all_apps=1,post_event=1,screen=1,input=0,bundle_id=app.probe'),
                ('needs_restart', 'os=27.3.1,process=1,all_apps=1,post_event=0,screen=0,input=1,bundle_id=app.probe'),
                ('limited', 'os=27.3.1,process=1,all_apps=0,post_event=1,screen=0,input=0,bundle_id=app.probe'),
                ('denied', 'os=27.3.1,process=0,all_apps=0,post_event=0,screen=0,input=0,bundle_id='),
            ):
                out_file = Path(tmp) / f'probe-{expected_state}.json'
                proc = self._run_mac_ax('--macos-perm-probe', str(out_file), '--prompt', override=override)
                self.assertEqual(proc.returncode, 0, f'{expected_state} failed: {proc.stderr}')
                data = json.loads(out_file.read_text(encoding='utf-8'))
                self.assertEqual(data['schema'], 'macos-perm-probe-v1')
                self.assertEqual(data['ax_state'], expected_state)
                if expected_state == 'denied':
                    self.assertIsNone(data['bundle_id'])
                else:
                    self.assertEqual(data['bundle_id'], 'app.probe')

            missing_arg = self._run_mac_ax('--macos-perm-probe')
            self.assertEqual(missing_arg.returncode, 2)

            symlink_target = Path(tmp) / 'real.json'
            symlink_target.write_text('{}', encoding='utf-8')
            symlink_path = Path(tmp) / 'link.json'
            symlink_path.symlink_to(symlink_target)
            symlink_proc = self._run_mac_ax(
                '--macos-perm-probe',
                str(symlink_path),
                override='os=27.3.1,process=1,all_apps=1,post_event=1',
            )
            self.assertEqual(symlink_proc.returncode, 1)

    def test_ax_commands_enforce_four_state_gate_and_permissions_check_flag(self) -> None:
        for blocked_state, override, marker in (
            ('denied', 'os=27.3.1,process=0,all_apps=0,post_event=0', 'ax_state=denied'),
            ('limited', 'os=27.3.1,process=1,all_apps=0,post_event=1', 'Choose Apps'),
            ('needs_restart', 'os=27.3.1,process=1,all_apps=1,post_event=0', 'CGPreflightPostEventAccess()'),
        ):
            with self.subTest(state=blocked_state):
                dump_plain = self._run_mac_ax('dump', override=override)
                self.assertEqual(dump_plain.returncode, 1)
                self.assertIn(marker, dump_plain.stderr)
                self.assertIn(EXPECTED_27_3_PANE, dump_plain.stderr)

                dump_json = self._run_mac_ax('dump', '--json', override=override)
                self.assertEqual(dump_json.returncode, 1)
                err_payload = json.loads(dump_json.stderr)
                self.assertIs(err_payload['ok'], False)
                self.assertEqual(err_payload['command'], 'dump')
                self.assertIn(marker, err_payload['error'])

                check_proc = self._run_mac_ax('permissions', '--check', override=override)
                self.assertEqual(check_proc.returncode, 1)

        check_ok = self._run_mac_ax(
            'permissions',
            '--check',
            override='os=27.3.1,process=1,all_apps=1,post_event=1',
        )
        self.assertEqual(check_ok.returncode, 0)


if __name__ == '__main__':
    unittest.main()
