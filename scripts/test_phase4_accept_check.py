#!/usr/bin/env python3
from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name('phase4-accept-check.py')
SPEC = importlib.util.spec_from_file_location('phase4_accept_check', SCRIPT)
assert SPEC is not None and SPEC.loader is not None
tool = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = tool
SPEC.loader.exec_module(tool)


CLEAN_IDLE_SAMPLE = """\
Analysis of sampling Koe (pid 90667) every 1 millisecond
Call graph:
    740 Thread_14960026   DispatchQueue_1: com.apple.main-thread  (serial)
    + 740 start  (in dyld) + 6652  [0x187444d7c]
    +   740 NSApplicationMain  (in AppKit) + 880  [0x191352cec]
    +     740 __CFRunLoopServiceMachPort  (in CoreFoundation) + 160  [0x18b6ddac8]
    +       740 mach_msg2_trap  (in libsystem_kernel.dylib) + 8  [0x1874d3c20]
    740 Thread_14960046
    + 740 thread_start  (in libsystem_pthread.dylib) + 8  [0x187513cd0]
    +   740 koe_host_api::local_bridge::BridgeServer::start  (in Koe) + 140  [0x1045cccd8]
    +     740 poll  (in libsystem_kernel.dylib) + 8  [0x1874d9999]
Total number in stack (recursive counted multiple, when >=5):
    740 poll_timers
Sort by top of stack, same collapsed (when >= 5):
    740 park_timeout
"""


MANGLED_PARK_TIMEOUT_SAMPLE = """\
Call graph:
    737 Thread_14960026   DispatchQueue_1: com.apple.main-thread  (serial)
    + 737 mach_msg2_trap  (in libsystem_kernel.dylib) + 8  [0x1874d3c20]
    737 Thread_14960046
    + 737 thread_start  (in libsystem_pthread.dylib) + 8  [0x187513cd0]
    +   737 _RNSNvYNCINvNtNtCsi4LIHK2nfKK_3std6thread9lifecycle15spawn_uncheckedNCNvMs0_NtCs6u6y5z4az0y_12koe_host_api12local_bridgeNtB1b_12BridgeServer5starts0_0uE  (in Koe) + 140
    +     731 _RINvNtNtCsi4LIHK2nfKK_3std3sys9backtrace28___rust_begin_short_backtraceNCNvMs0_NtCs6u6y5z4az0y_12koe_host_api12local_bridgeNtB1f_12BridgeServer5starts0_0uEB1h_  (in Koe) + 336
    +     ! 731 _RNvNtNtCsi4LIHK2nfKK_3std6thread9functions12park_timeout  (in Koe) + 160  [0x104e59164]
    +     !   731 semaphore_timedwait_trap  (in libsystem_kernel.dylib) + 8
    +     6 _RNvMs_NtNtNtNtCsi4LIHK2nfKK_3std2os4unix3net8listenerNtB4_12UnixListener6accept  (in Koe) + 4
Total number in stack (recursive counted multiple, when >=5):
    731 _RNvNtNtCsi4LIHK2nfKK_3std6thread9functions12park_timeout
"""


def _make_delta(wkups_per_sec: float = 0.25) -> object:
    before = tool.RusageSample(
        user_time_ticks=0,
        system_time_ticks=0,
        interrupt_wkups=100,
        qos_user_interactive_ticks=0,
        phys_footprint_bytes=40 * 1024 * 1024,
    )
    after = tool.RusageSample(
        user_time_ticks=24_000,
        system_time_ticks=12_000,
        interrupt_wkups=100 + int(round(wkups_per_sec * 100.0)),
        qos_user_interactive_ticks=12_000,
        phys_footprint_bytes=40 * 1024 * 1024,
    )
    return tool.compute_rusage_delta(before, after, elapsed_seconds=100.0, timebase_numer=125, timebase_denom=3)


class Phase4AcceptCheckTest(unittest.TestCase):
    def test_compute_rusage_delta_math_and_invalid_guards(self):
        before = tool.RusageSample(
            user_time_ticks=1_000_000,
            system_time_ticks=500_000,
            interrupt_wkups=1_000,
            qos_user_interactive_ticks=200_000,
            phys_footprint_bytes=42 * 1024 * 1024,
        )
        # 24_000_000 ticks at 125/3 ns/tick = 1.0s CPU time.
        after = tool.RusageSample(
            user_time_ticks=1_000_000 + 18_000_000,
            system_time_ticks=500_000 + 6_000_000,
            interrupt_wkups=1_008,
            qos_user_interactive_ticks=200_000 + 240_000,
            phys_footprint_bytes=48 * 1024 * 1024,
        )
        delta = tool.compute_rusage_delta(
            before, after, elapsed_seconds=8.0, timebase_numer=125, timebase_denom=3
        )
        self.assertAlmostEqual(delta.interrupt_wkups_per_sec, 1.0, places=6)
        self.assertAlmostEqual(delta.reduction_pct, (40.76 - 1.0) / 40.76 * 100.0, places=4)
        self.assertAlmostEqual(delta.cpu_percent, 12.5, places=4)
        self.assertAlmostEqual(delta.qos_ui_ms, 10.0, places=4)
        self.assertAlmostEqual(delta.phys_footprint_mb, 48.0, places=4)

        zero = tool.compute_rusage_delta(
            before, before, elapsed_seconds=5.0, timebase_numer=125, timebase_denom=3
        )
        self.assertEqual(zero.interrupt_wkups, 0)
        self.assertEqual(zero.interrupt_wkups_per_sec, 0.0)
        self.assertAlmostEqual(zero.reduction_pct, 100.0, places=4)
        self.assertEqual(zero.cpu_percent, 0.0)
        self.assertEqual(zero.qos_ui_ms, 0.0)

        for bad_dt in (0.0, -1.5, float('nan'), float('inf')):
            with self.assertRaises(ValueError):
                tool.compute_rusage_delta(before, after, bad_dt, 125, 3)

        with self.assertRaises(ValueError):
            tool.compute_rusage_delta(before, after, 8.0, 0, 3)
        with self.assertRaises(ValueError):
            tool.compute_rusage_delta(before, after, 8.0, 125, 0)

    def test_analyze_idle_sample_clean_bridge_poll_ignores_post_graph_sections(self):
        audit = tool.analyze_idle_sample(CLEAN_IDLE_SAMPLE)
        self.assertEqual(audit.total_threads, 2)
        self.assertEqual(audit.bridge_park_timeout_samples, 0)
        self.assertEqual(audit.bridge_poll_samples, 740)
        self.assertEqual(audit.custody_stat_samples, 0)
        self.assertEqual(audit.poll_timers_samples, 0)
        self.assertEqual(audit.ax_ipc_samples, 0)

        passed, detail = tool.evaluate_idle_check(_make_delta(0.25), audit)
        self.assertTrue(passed, detail)
        self.assertIn('40.76/s -> 0.25/s', detail)
        self.assertIn('park_timeout=0', detail)
        self.assertIn('pollTimers=0', detail)

    def test_analyze_idle_sample_red_to_green_regressions_and_ax_ipc_info(self):
        park_audit = tool.analyze_idle_sample(MANGLED_PARK_TIMEOUT_SAMPLE)
        self.assertEqual(park_audit.bridge_park_timeout_samples, 731)
        self.assertEqual(park_audit.custody_stat_samples, 0)
        self.assertEqual(park_audit.poll_timers_samples, 0)
        passed_park, _ = tool.evaluate_idle_check(_make_delta(0.2), park_audit)
        self.assertFalse(passed_park)

        unrelated_park = """\
Call graph:
    700 Thread_1
    + 700 std::thread::park_timeout
    700 Thread_2
    + 700 BridgeServer::start
    +   700 __poll
"""
        unrelated_audit = tool.analyze_idle_sample(unrelated_park)
        self.assertEqual(unrelated_audit.bridge_park_timeout_samples, 0)
        self.assertEqual(unrelated_audit.bridge_poll_samples, 700)

        custody_sample = """\
Call graph:
    740 Thread_1   DispatchQueue_1: com.apple.main-thread
    + 14 koe_runtime::device::custody::maybe_start_auto_offline_pull
    +   14 koe_runtime::device::custody::has_saved_audio
"""
        custody_audit = tool.analyze_idle_sample(custody_sample)
        self.assertEqual(custody_audit.custody_stat_samples, 14)
        passed_custody, _ = tool.evaluate_idle_check(_make_delta(0.2), custody_audit)
        self.assertFalse(passed_custody)

        poll_timers_sample = """\
Call graph:
    740 Thread_1   DispatchQueue_1: com.apple.main-thread
    + 3 KoeAppDelegate.tick()
    +   3 HostSessionStore.pollTimers(elapsedMs:nowEpochSec:)
"""
        poll_audit = tool.analyze_idle_sample(poll_timers_sample)
        self.assertEqual(poll_audit.poll_timers_samples, 3)
        passed_poll, _ = tool.evaluate_idle_check(_make_delta(0.2), poll_audit)
        self.assertFalse(passed_poll)

        ax_ipc_sample = """\
Call graph:
    740 Thread_1   DispatchQueue_1: com.apple.main-thread
    + 720 mach_msg2_trap
    + 20 _AXXMIGCopyAttributeValue  (in AppKit) + 120
    740 Thread_2
    + 740 BridgeServer::start
    +   740 poll$NOCANCEL  (in libsystem_kernel.dylib) + 8
"""
        ax_audit = tool.analyze_idle_sample(ax_ipc_sample)
        self.assertEqual(ax_audit.ax_ipc_samples, 20)
        self.assertEqual(ax_audit.bridge_park_timeout_samples, 0)
        self.assertEqual(ax_audit.bridge_poll_samples, 740)
        passed_ax, ax_detail = tool.evaluate_idle_check(_make_delta(0.4), ax_audit)
        self.assertTrue(passed_ax, ax_detail)
        self.assertIn('外部 AX IPC=20', ax_detail)

        empty_audit = tool.analyze_idle_sample('')
        passed_empty, empty_detail = tool.evaluate_idle_check(_make_delta(0.0), empty_audit)
        self.assertFalse(passed_empty)
        self.assertIn('sample 堆栈为空', empty_detail)

    def test_evaluate_idle_check_threshold_boundaries(self):
        clean_audit = tool.analyze_idle_sample(CLEAN_IDLE_SAMPLE)
        self.assertTrue(tool.evaluate_idle_check(_make_delta(0.0), clean_audit)[0])
        self.assertTrue(tool.evaluate_idle_check(_make_delta(0.4), clean_audit)[0])
        self.assertTrue(tool.evaluate_idle_check(_make_delta(2.5), clean_audit)[0])
        self.assertFalse(tool.evaluate_idle_check(_make_delta(2.51), clean_audit)[0])
        self.assertFalse(tool.evaluate_idle_check(_make_delta(40.76), clean_audit)[0])

    def test_parsers_for_cargo_swift_and_storage_live_report(self):
        cargo_out = '\n'.join(
            [
                'test session_tests::wakeup_callback_fires_from_background_provider_without_polling ... ok',
                'test local_bridge_tests::local_bridge_shutdown_wakes_poll_within_50ms ... ok',
                'test session_tests::next_timer_delay_ms_tracks_idle_undo_trash_dji_cooldown_ble_poll_and_trashed_expiry ... ok',
            ]
        )
        passed, missing = tool.parse_cargo_test_passed(cargo_out, tool.RUST_EVENT_TESTS)
        self.assertEqual(len(passed), 3)
        self.assertEqual(missing, [])

        partial_passed, partial_missing = tool.parse_cargo_test_passed(
            'test local_bridge_tests::local_bridge_shutdown_wakes_poll_within_50ms ... ok\n',
            tool.RUST_EVENT_TESTS,
        )
        self.assertEqual(len(partial_passed), 1)
        self.assertEqual(len(partial_missing), 2)

        self.assertEqual(
            tool.parse_swift_test_count('✔ Test run with 6 tests in 1 suite passed after 0.014 seconds.'),
            6,
        )
        self.assertEqual(
            tool.parse_swift_test_count('✔ Test run with 1 test in 1 suite passed after 0.002 seconds.'),
            1,
        )
        self.assertEqual(
            tool.parse_swift_test_count('✔ Test run with 0 tests in 0 suites passed after 0.001 seconds.'),
            0,
        )
        self.assertEqual(
            tool.parse_swift_test_count('Executed 4 tests, with 0 failures (0 unexpected) in 0.01s'),
            4,
        )

        healthy_wait_report = {
            'status': 'WAIT',
            'checks': [
                {
                    'id': 'migration',
                    'status': 'PASS',
                    'detail': 'ok',
                    'evidence': {'db_records': 100, 'db_segments': 1369, 'revision': 2013},
                },
                {'id': 'append_speed', 'status': 'WAIT', 'detail': 'no perf'},
                {'id': 'rollback_ready', 'status': 'PASS', 'detail': '.bak ok'},
            ],
        }
        st_ok, st_detail = tool.evaluate_storage_live_report(healthy_wait_report)
        self.assertTrue(st_ok, st_detail)
        self.assertIn('100 条 / 1369 段 / rev 2013', st_detail)

        failing_report = {
            'status': 'FAIL',
            'checks': [
                {'id': 'migration', 'status': 'PASS', 'detail': 'ok'},
                {'id': 'rollback_ready', 'status': 'FAIL', 'detail': '0644'},
            ],
        }
        self.assertFalse(tool.evaluate_storage_live_report(failing_report)[0])

        unmigrated_report = {
            'status': 'WAIT',
            'checks': [{'id': 'migration', 'status': 'WAIT', 'detail': 'legacy json'}],
        }
        self.assertFalse(tool.evaluate_storage_live_report(unmigrated_report)[0])

    def test_scorecard_rendering_json_skip_and_exit_codes(self):
        row1 = (tool.scorecard_row('idle_mach_sample', '空载唤醒与桥阻塞（Mach 内核实测）', 'PASS', 'PID 1 · ok'), 1)
        row2 = tool.scorecard_row('rust_event_gates', '事件推送即时唤醒与零自旋门禁', 'PASS', '3/3 ok')
        row3 = tool.scorecard_row('swift_decode_queue', 'Swift 后台队列解码（@MainActor 零阻塞）', 'PASS', '10 ok')
        row4 = tool.scorecard_row('dto_jni_contracts', '100% 入站快照 DTO 与 JNI 静态契约门禁', 'PASS', '37 ok')
        row5 = tool.scorecard_row('signed_structure_storage', '签名安装、结构零债与 Helios 真实库健康', 'PASS', 'all ok')

        with (
            patch.object(tool, 'run_row1_idle_mach', return_value=row1),
            patch.object(tool, 'run_row2_rust_gates', return_value=row2),
            patch.object(tool, 'run_row3_swift_decode_queue', return_value=row3),
            patch.object(tool, 'run_row4_contracts', return_value=row4),
            patch.object(tool, 'run_row5_signed_structure_storage', return_value=row5),
        ):
            out = io.StringIO()
            with redirect_stdout(out):
                code = tool.main(['--live', '--idle-seconds', '1'])
            self.assertEqual(code, 0)
            rendered = out.getvalue()
            self.assertEqual(len(rendered.strip().splitlines()), 6)
            self.assertEqual(rendered.count('[PASS]'), 6)

            out_json = io.StringIO()
            with redirect_stdout(out_json):
                code_json = tool.main(['--live', '--idle-seconds', '1', '--json'])
            self.assertEqual(code_json, 0)
            payload = json.loads(out_json.getvalue())
            self.assertEqual(payload['status'], 'PASS')
            self.assertEqual(len(payload['checks']), 5)
            self.assertEqual(payload['pid'], 1)

        row1_fail = (
            tool.scorecard_row('idle_mach_sample', '空载唤醒与桥阻塞（Mach 内核实测）', 'FAIL', '40.76/s'),
            1,
        )
        with (
            patch.object(tool, 'run_row1_idle_mach', return_value=row1_fail),
            patch.object(tool, 'run_row2_rust_gates', return_value=row2),
            patch.object(tool, 'run_row3_swift_decode_queue', return_value=row3),
            patch.object(tool, 'run_row4_contracts', return_value=row4),
            patch.object(tool, 'run_row5_signed_structure_storage', return_value=row5),
        ):
            out_fail = io.StringIO()
            with redirect_stdout(out_fail):
                code_fail = tool.main(['--live', '--json'])
            self.assertEqual(code_fail, 1)
            self.assertEqual(json.loads(out_fail.getvalue())['status'], 'FAIL')

        with (
            patch.object(tool, 'run_row1_idle_mach', return_value=row1),
            patch.object(tool, 'run_row2_rust_gates', return_value=row2),
            patch.object(tool, 'run_row4_contracts', return_value=row4),
            patch.object(tool, 'run_row5_signed_structure_storage', return_value=row5),
        ):
            out_skip = io.StringIO()
            with redirect_stdout(out_skip):
                code_skip = tool.main(['--live', '--skip-swift-tests', '--json'])
            self.assertEqual(code_skip, 0)
            skip_payload = json.loads(out_skip.getvalue())
            self.assertEqual(skip_payload['status'], 'PASS')
            self.assertEqual(skip_payload['checks'][2]['status'], 'SKIP')

        err = io.StringIO()
        with redirect_stderr(err):
            bad_code = tool.main(['--idle-seconds', '0'])
        self.assertEqual(bad_code, 1)
        self.assertIn('[FAIL]', err.getvalue())

        bad_json_out = io.StringIO()
        with redirect_stdout(bad_json_out):
            bad_pid_code = tool.main(['--pid', '-3', '--json'])
        self.assertEqual(bad_pid_code, 1)
        self.assertEqual(json.loads(bad_json_out.getvalue())['status'], 'FAIL')


if __name__ == '__main__':
    unittest.main()
