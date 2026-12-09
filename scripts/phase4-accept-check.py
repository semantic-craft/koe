#!/usr/bin/env python3
"""Koe Phase 4（事件驱动零空转、后台解码与强类型契约）零摩擦一键验收工具。"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
from dataclasses import asdict, dataclass
import json
import math
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from xml.parsers.expat import ExpatError

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_APP = Path('/Applications/Koe.app')
DEFAULT_IDLE_SECONDS = 8.0
DEFAULT_SAMPLE_SECONDS = 2
BASELINE_INTERRUPT_WKUPS_PER_SEC = 40.76
MAX_IDLE_INTERRUPT_WKUPS_PER_SEC = 2.5
RUSAGE_INFO_V4 = 4

STATUS_MARK = {'PASS': '[PASS]', 'FAIL': '[FAIL]', 'SKIP': '[SKIP]'}
UNSET_SECRET_VARS = (
    'DASHSCOPE_API_KEY',
    'DEEPSEEK_API_KEY',
    'ARK_API_KEY',
    'DOUBAO_API_KEY',
    'DOUBAO_TTS_API_KEY',
)
RUST_EVENT_TESTS = (
    'wakeup_callback_fires_from_background_provider_without_polling',
    'local_bridge_shutdown_wakes_poll_within_50ms',
    'next_timer_delay_ms_tracks_idle_undo_trash_dji_cooldown_ble_poll_and_trashed_expiry',
)
SWIFT_DECODE_FILTERS = (
    'HostSnapshotDecodeQueueTests',
    'HostWakeupSchedulerTests',
)
CONTRACT_SCRIPTS = (
    'scripts/test_host_contracts.py',
    'scripts/test_snapshot_and_jni_contracts.py',
    'scripts/test_android_native_scripts.py',
)
OPERATIONAL_ERRORS = (
    OSError,
    ValueError,
    KeyError,
    TypeError,
    RuntimeError,
    subprocess.SubprocessError,
    ExpatError,
)

THREAD_HEADER_RE = re.compile(r'^\s*(\d+)\s+(Thread_\S+.*)$')
FRAME_LINE_RE = re.compile(r'^([ +!:|]*?)(\d+)\s+(\S.*)$')
BRIDGE_START_RE = re.compile(r'BridgeServer(?:::start|5start)')
POLL_SYSCALL_RE = re.compile(r'(?:^|[\s:])(?:__)?poll(?:$|\s|\(|\$)')
CARGO_TEST_OK_RE = re.compile(r'^test\s+(\S+)\s+\.\.\.\s+ok\s*$', re.MULTILINE)
SWIFT_TESTING_PASS_RE = re.compile(r'Test run with (\d+) tests?(?: in \d+ suites?)? passed')
XCTEST_PASS_RE = re.compile(r'Executed (\d+) tests?, with 0 failures')
UNITTEST_RAN_RE = re.compile(r'^Ran (\d+) tests? in ', re.MULTILINE)
UI_VIOLATIONS_RE = re.compile(r'violations=(\d+)')


class MachTimebaseInfo(ctypes.Structure):
    _fields_ = [
        ('numer', ctypes.c_uint32),
        ('denom', ctypes.c_uint32),
    ]


class RusageInfoV4(ctypes.Structure):
    _fields_ = [
        ('ri_uuid', ctypes.c_uint8 * 16),
        ('ri_user_time', ctypes.c_uint64),
        ('ri_system_time', ctypes.c_uint64),
        ('ri_pkg_idle_wkups', ctypes.c_uint64),
        ('ri_interrupt_wkups', ctypes.c_uint64),
        ('ri_pageins', ctypes.c_uint64),
        ('ri_wired_size', ctypes.c_uint64),
        ('ri_resident_size', ctypes.c_uint64),
        ('ri_phys_footprint', ctypes.c_uint64),
        ('ri_proc_start_abstime', ctypes.c_uint64),
        ('ri_proc_exit_abstime', ctypes.c_uint64),
        ('ri_child_user_time', ctypes.c_uint64),
        ('ri_child_system_time', ctypes.c_uint64),
        ('ri_child_pkg_idle_wkups', ctypes.c_uint64),
        ('ri_child_interrupt_wkups', ctypes.c_uint64),
        ('ri_child_pageins', ctypes.c_uint64),
        ('ri_child_elapsed_abstime', ctypes.c_uint64),
        ('ri_diskio_bytesread', ctypes.c_uint64),
        ('ri_diskio_byteswritten', ctypes.c_uint64),
        ('ri_cpu_time_qos_default', ctypes.c_uint64),
        ('ri_cpu_time_qos_maintenance', ctypes.c_uint64),
        ('ri_cpu_time_qos_background', ctypes.c_uint64),
        ('ri_cpu_time_qos_utility', ctypes.c_uint64),
        ('ri_cpu_time_qos_legacy', ctypes.c_uint64),
        ('ri_cpu_time_qos_user_initiated', ctypes.c_uint64),
        ('ri_cpu_time_qos_user_interactive', ctypes.c_uint64),
        ('ri_billed_system_time', ctypes.c_uint64),
        ('ri_serviced_system_time', ctypes.c_uint64),
        ('ri_logical_writes', ctypes.c_uint64),
        ('ri_lifetime_max_phys_footprint', ctypes.c_uint64),
        ('ri_instructions', ctypes.c_uint64),
        ('ri_cycles', ctypes.c_uint64),
        ('ri_billed_energy', ctypes.c_uint64),
        ('ri_serviced_energy', ctypes.c_uint64),
        ('ri_interval_max_phys_footprint', ctypes.c_uint64),
        ('ri_runnable_time', ctypes.c_uint64),
    ]


@dataclass(frozen=True)
class RusageSample:
    user_time_ticks: int
    system_time_ticks: int
    interrupt_wkups: int
    qos_user_interactive_ticks: int
    phys_footprint_bytes: int


@dataclass(frozen=True)
class RusageDelta:
    elapsed_seconds: float
    interrupt_wkups: int
    interrupt_wkups_per_sec: float
    reduction_pct: float
    cpu_percent: float
    qos_ui_ms: float
    phys_footprint_mb: float


@dataclass(frozen=True)
class IdleSampleAudit:
    bridge_park_timeout_samples: int
    custody_stat_samples: int
    poll_timers_samples: int
    ax_ipc_samples: int
    bridge_poll_samples: int
    total_threads: int


@dataclass(frozen=True)
class _FrameState:
    depth: int
    in_bridge: bool
    counted_bridge_park: bool
    counted_bridge_poll: bool
    counted_custody: bool
    counted_poll_timers: bool
    counted_ax_ipc: bool


def compute_rusage_delta(
    before: RusageSample,
    after: RusageSample,
    elapsed_seconds: float,
    timebase_numer: int,
    timebase_denom: int,
    baseline_wkups_per_sec: float = BASELINE_INTERRUPT_WKUPS_PER_SEC,
) -> RusageDelta:
    if not math.isfinite(elapsed_seconds) or elapsed_seconds <= 0:
        raise ValueError(f'采样时长必须大于 0：{elapsed_seconds!r}')
    if timebase_numer <= 0 or timebase_denom <= 0:
        raise ValueError(f'Mach timebase 参数无效：{timebase_numer}/{timebase_denom}')

    scale_ns = timebase_numer / timebase_denom
    delta_user_ns = max(0, after.user_time_ticks - before.user_time_ticks) * scale_ns
    delta_sys_ns = max(0, after.system_time_ticks - before.system_time_ticks) * scale_ns
    delta_qos_ui_ns = (
        max(0, after.qos_user_interactive_ticks - before.qos_user_interactive_ticks) * scale_ns
    )
    delta_wkups = max(0, after.interrupt_wkups - before.interrupt_wkups)
    wkups_per_sec = delta_wkups / elapsed_seconds
    reduction_pct = (
        ((baseline_wkups_per_sec - wkups_per_sec) / baseline_wkups_per_sec) * 100.0
        if baseline_wkups_per_sec > 0
        else 0.0
    )
    cpu_percent = ((delta_user_ns + delta_sys_ns) / (elapsed_seconds * 1e9)) * 100.0
    return RusageDelta(
        elapsed_seconds=elapsed_seconds,
        interrupt_wkups=delta_wkups,
        interrupt_wkups_per_sec=wkups_per_sec,
        reduction_pct=reduction_pct,
        cpu_percent=cpu_percent,
        qos_ui_ms=delta_qos_ui_ns / 1e6,
        phys_footprint_mb=after.phys_footprint_bytes / (1024.0 * 1024.0),
    )


def analyze_idle_sample(sample_text: str) -> IdleSampleAudit:
    lines = sample_text.splitlines()
    has_call_graph = any(line.strip() == 'Call graph:' for line in lines)
    in_graph = not has_call_graph

    bridge_park_timeout_samples = 0
    custody_stat_samples = 0
    poll_timers_samples = 0
    ax_ipc_samples = 0
    bridge_poll_samples = 0
    total_threads = 0
    stack: list[_FrameState] = []

    for line in lines:
        stripped = line.strip()
        if not in_graph:
            if stripped == 'Call graph:':
                in_graph = True
            continue
        if (
            stripped.startswith('Total number in stack')
            or stripped.startswith('Sort by top of stack')
            or stripped.startswith('Binary Images:')
        ):
            break
        if not stripped:
            continue

        if THREAD_HEADER_RE.match(line):
            total_threads += 1
            stack.clear()
            continue

        match = FRAME_LINE_RE.match(line)
        if not match:
            continue

        prefix, count_str, symbol = match.groups()
        depth = len(prefix)
        count = int(count_str)
        while stack and stack[-1].depth >= depth:
            stack.pop()

        parent = stack[-1] if stack else None
        in_bridge = (parent.in_bridge if parent else False) or bool(BRIDGE_START_RE.search(symbol))
        counted_bridge_park = parent.counted_bridge_park if parent else False
        counted_bridge_poll = parent.counted_bridge_poll if parent else False
        counted_custody = parent.counted_custody if parent else False
        counted_poll_timers = parent.counted_poll_timers if parent else False
        counted_ax_ipc = parent.counted_ax_ipc if parent else False

        if in_bridge and 'park_timeout' in symbol and not counted_bridge_park:
            bridge_park_timeout_samples += count
            counted_bridge_park = True

        if in_bridge and POLL_SYSCALL_RE.search(symbol) and not counted_bridge_poll:
            bridge_poll_samples += count
            counted_bridge_poll = True

        if (
            ('maybe_start_auto_offline_pull' in symbol or 'has_saved_audio' in symbol)
            and not counted_custody
        ):
            custody_stat_samples += count
            counted_custody = True

        if ('pollTimers' in symbol or 'poll_timers' in symbol) and not counted_poll_timers:
            poll_timers_samples += count
            counted_poll_timers = True

        if '_AXXMIGCopyAttributeValue' in symbol and not counted_ax_ipc:
            ax_ipc_samples += count
            counted_ax_ipc = True

        stack.append(
            _FrameState(
                depth=depth,
                in_bridge=in_bridge,
                counted_bridge_park=counted_bridge_park,
                counted_bridge_poll=counted_bridge_poll,
                counted_custody=counted_custody,
                counted_poll_timers=counted_poll_timers,
                counted_ax_ipc=counted_ax_ipc,
            )
        )

    return IdleSampleAudit(
        bridge_park_timeout_samples=bridge_park_timeout_samples,
        custody_stat_samples=custody_stat_samples,
        poll_timers_samples=poll_timers_samples,
        ax_ipc_samples=ax_ipc_samples,
        bridge_poll_samples=bridge_poll_samples,
        total_threads=total_threads,
    )


def evaluate_idle_check(
    delta: RusageDelta,
    sample_audit: IdleSampleAudit,
    max_wkups_per_sec: float = MAX_IDLE_INTERRUPT_WKUPS_PER_SEC,
) -> tuple[bool, str]:
    passed = (
        delta.interrupt_wkups_per_sec <= max_wkups_per_sec
        and sample_audit.total_threads > 0
        and sample_audit.bridge_park_timeout_samples == 0
        and sample_audit.custody_stat_samples == 0
        and sample_audit.poll_timers_samples == 0
    )
    parts = [
        (
            f'唤醒 {BASELINE_INTERRUPT_WKUPS_PER_SEC:.2f}/s -> '
            f'{delta.interrupt_wkups_per_sec:.2f}/s'
            f'（降幅 {delta.reduction_pct:.1f}%，阈值 <= {max_wkups_per_sec:.1f}/s）'
        ),
        f'CPU {delta.cpu_percent:.2f}%',
        f'QoS UI {delta.qos_ui_ms:.2f} ms',
        (
            f'park_timeout={sample_audit.bridge_park_timeout_samples} '
            f'custody_stat={sample_audit.custody_stat_samples} '
            f'pollTimers={sample_audit.poll_timers_samples}'
        ),
    ]
    if sample_audit.total_threads == 0:
        parts.append('sample 堆栈为空')
    if sample_audit.ax_ipc_samples > 0:
        parts.append(f'外部 AX IPC={sample_audit.ax_ipc_samples}（仅提示）')
    return passed, ' · '.join(parts)


def parse_cargo_test_passed(
    output: str, expected_tests: tuple[str, ...]
) -> tuple[list[str], list[str]]:
    found_names = {match.rsplit('::', 1)[-1] for match in CARGO_TEST_OK_RE.findall(output)}
    passed = [name for name in expected_tests if name in found_names]
    missing = [name for name in expected_tests if name not in found_names]
    return passed, missing


def parse_swift_test_count(output: str) -> int:
    swift_testing_total = sum(int(num) for num in SWIFT_TESTING_PASS_RE.findall(output))
    xctest_counts = [int(num) for num in XCTEST_PASS_RE.findall(output)]
    xctest_total = max(xctest_counts) if xctest_counts else 0
    return swift_testing_total + xctest_total


def parse_unittest_count(output: str) -> int:
    return sum(int(num) for num in UNITTEST_RAN_RE.findall(output))


def evaluate_storage_live_report(report: object) -> tuple[bool, str]:
    if not isinstance(report, dict):
        return False, 'storage-accept-check 返回非 JSON 对象'
    checks = report.get('checks')
    if not isinstance(checks, list):
        return False, 'storage-accept-check 缺少 checks 列表'
    by_id: dict[str, dict] = {}
    failed_ids: list[str] = []
    for item in checks:
        if not isinstance(item, dict):
            continue
        cid = item.get('id')
        if isinstance(cid, str):
            by_id[cid] = item
            if item.get('status') == 'FAIL':
                failed_ids.append(cid)
    if failed_ids:
        return False, f'实机库存在失败项：{", ".join(failed_ids)}'
    migration = by_id.get('migration')
    if not isinstance(migration, dict) or migration.get('status') != 'PASS':
        status = migration.get('status') if isinstance(migration, dict) else 'MISSING'
        detail = migration.get('detail') if isinstance(migration, dict) else ''
        return False, f'实机库未就绪（{status}）：{detail}'
    ev = migration.get('evidence')
    if isinstance(ev, dict) and {'db_records', 'db_segments', 'revision'} <= ev.keys():
        return (
            True,
            f'实机库 {ev["db_records"]} 条 / {ev["db_segments"]} 段 / rev {ev["revision"]} · integrity ok',
        )
    return True, f'实机库 {migration.get("detail", "ok")}'


def scorecard_row(row_id: str, title: str, status: str, detail: str, **evidence: object) -> dict:
    return {
        'id': row_id,
        'title': title,
        'status': status,
        'detail': detail,
        'evidence': evidence,
    }


def overall_status(rows: list[dict]) -> str:
    if not rows:
        return 'FAIL'
    statuses = [row.get('status') for row in rows]
    if any(status == 'FAIL' for status in statuses):
        return 'FAIL'
    if all(status in ('PASS', 'SKIP') for status in statuses) and 'PASS' in statuses:
        return 'PASS'
    return 'FAIL'


def render_scorecard(report: dict) -> str:
    mode = report.get('mode', 'live')
    status = report.get('status', 'FAIL')
    elapsed = report.get('elapsed_seconds')
    timing = f'  总耗时 {elapsed:.1f}s' if isinstance(elapsed, (int, float)) else ''
    lines = [f'Koe · Phase 4 零摩擦验收 ({mode})  {STATUS_MARK[status]}{timing}']
    for check in report.get('checks', []):
        lines.append(f'{STATUS_MARK[check["status"]]} {check["title"]}  {check["detail"]}')
    return '\n'.join(lines)


def _clean_env() -> dict[str, str]:
    env = dict(os.environ)
    env.setdefault('MACOSX_DEPLOYMENT_TARGET', '14.0')
    for key in UNSET_SECRET_VARS:
        env.pop(key, None)
    return env


def _tail_snippet(stdout: str, stderr: str, limit: int = 220) -> str:
    combined = '\n'.join(part.strip() for part in (stderr, stdout) if part.strip())
    if not combined:
        return '无输出'
    last_lines = [line.strip() for line in combined.splitlines() if line.strip()][-3:]
    text = ' | '.join(last_lines)
    return text if len(text) <= limit else f'{text[:limit]}…'


def find_koe_pid(app_path: Path) -> int | None:
    app_expanded = app_path.expanduser()
    raw_exec = str(app_expanded / 'Contents/MacOS/Koe')
    resolved_exec = str(app_expanded.resolve() / 'Contents/MacOS/Koe')
    result = subprocess.run(
        ['/bin/ps', '-axo', 'pid=,comm='],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(f'无法列举系统进程：{result.stderr.strip()}')
    for line in result.stdout.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) != 2:
            continue
        pid_str, comm = parts
        if comm in (raw_exec, resolved_exec):
            return int(pid_str)
        try:
            if os.path.realpath(comm) == resolved_exec:
                return int(pid_str)
        except OSError:
            continue
    return None


def _mach_timebase() -> tuple[int, int]:
    libsystem = ctypes.CDLL('/usr/lib/libSystem.B.dylib')
    libsystem.mach_timebase_info.argtypes = [ctypes.POINTER(MachTimebaseInfo)]
    libsystem.mach_timebase_info.restype = ctypes.c_int
    info = MachTimebaseInfo()
    rc = libsystem.mach_timebase_info(ctypes.byref(info))
    if rc != 0 or info.numer == 0 or info.denom == 0:
        raise RuntimeError(f'mach_timebase_info 调用失败：rc={rc}')
    return int(info.numer), int(info.denom)


def _read_rusage_sample(libproc: ctypes.CDLL, pid: int) -> RusageSample:
    buf = RusageInfoV4()
    ctypes.set_errno(0)
    rc = libproc.proc_pid_rusage(pid, RUSAGE_INFO_V4, ctypes.byref(buf))
    if rc != 0:
        err = ctypes.get_errno()
        reason = os.strerror(err) if err else f'rc={rc}'
        raise OSError(err, f'proc_pid_rusage(pid={pid}) 失败：{reason}')
    return RusageSample(
        user_time_ticks=int(buf.ri_user_time),
        system_time_ticks=int(buf.ri_system_time),
        interrupt_wkups=int(buf.ri_interrupt_wkups),
        qos_user_interactive_ticks=int(buf.ri_cpu_time_qos_user_interactive),
        phys_footprint_bytes=int(buf.ri_phys_footprint),
    )


def measure_idle_rusage(pid: int, idle_seconds: float) -> RusageDelta:
    numer, denom = _mach_timebase()
    libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
    libproc.proc_pid_rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    libproc.proc_pid_rusage.restype = ctypes.c_int
    before = _read_rusage_sample(libproc, pid)
    t0 = time.monotonic()
    time.sleep(idle_seconds)
    after = _read_rusage_sample(libproc, pid)
    elapsed = time.monotonic() - t0
    return compute_rusage_delta(before, after, elapsed, numer, denom)


def capture_process_sample(pid: int, sample_seconds: int = DEFAULT_SAMPLE_SECONDS) -> str:
    with tempfile.NamedTemporaryFile(
        prefix='koe-phase4-sample-', suffix='.txt', delete=False
    ) as handle:
        out_path = Path(handle.name)
    try:
        res = subprocess.run(
            ['/usr/bin/sample', str(pid), str(sample_seconds), '-f', str(out_path)],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=max(15, sample_seconds + 15),
            check=False,
        )
        text = out_path.read_text(encoding='utf-8', errors='replace') if out_path.exists() else ''
        if not text.strip():
            text = res.stdout
        if res.returncode != 0 and not text.strip():
            raise RuntimeError(
                f'/usr/bin/sample 失败（rc={res.returncode}）：{_tail_snippet(res.stdout, res.stderr)}'
            )
        return text
    finally:
        out_path.unlink(missing_ok=True)


def run_row1_idle_mach(app_path: Path, explicit_pid: int | None, idle_seconds: float) -> tuple[dict, int | None]:
    title = '空载唤醒与桥阻塞（Mach 内核实测）'
    try:
        pid = explicit_pid if explicit_pid is not None else find_koe_pid(app_path)
    except OPERATIONAL_ERRORS as exc:
        return scorecard_row('idle_mach_sample', title, 'FAIL', f'查找 Koe 进程失败：{exc}'), None
    if pid is None:
        return (
            scorecard_row(
                'idle_mach_sample',
                title,
                'FAIL',
                f'未检测到运行中的 {app_path} 进程（请先启动 Koe 或传 --pid <PID>）',
            ),
            None,
        )
    try:
        # Measure Mach rusage before /usr/bin/sample so sampling pauses do not perturb wakeups.
        delta = measure_idle_rusage(pid, idle_seconds)
        sample_text = capture_process_sample(pid, DEFAULT_SAMPLE_SECONDS)
        audit = analyze_idle_sample(sample_text)
        passed, detail = evaluate_idle_check(delta, audit)
    except OPERATIONAL_ERRORS as exc:
        return (
            scorecard_row('idle_mach_sample', title, 'FAIL', f'PID {pid} 采样失败：{exc}', pid=pid),
            pid,
        )
    return (
        scorecard_row(
            'idle_mach_sample',
            title,
            'PASS' if passed else 'FAIL',
            f'PID {pid} · {detail}',
            pid=pid,
            delta=asdict(delta),
            sample_audit=asdict(audit),
        ),
        pid,
    )


def run_row2_rust_gates() -> dict:
    title = '事件推送即时唤醒与零自旋门禁'
    cmd = ['cargo', 'test', '-p', 'koe-host-api', '--', *RUST_EVENT_TESTS]
    t0 = time.monotonic()
    try:
        res = subprocess.run(
            cmd,
            cwd=REPO_ROOT,
            env=_clean_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=180,
            check=False,
        )
    except OPERATIONAL_ERRORS as exc:
        return scorecard_row('rust_event_gates', title, 'FAIL', f'cargo test 执行失败：{exc}')
    elapsed = time.monotonic() - t0
    combined = f'{res.stdout}\n{res.stderr}'
    passed_tests, missing_tests = parse_cargo_test_passed(combined, RUST_EVENT_TESTS)
    if res.returncode == 0 and not missing_tests:
        return scorecard_row(
            'rust_event_gates',
            title,
            'PASS',
            (
                f'{len(passed_tests)}/{len(RUST_EVENT_TESTS)} 项核心门禁通过（{elapsed:.1f}s）：'
                'wakeup<50ms / bridge-poll / next_timer_delay=-1'
            ),
            elapsed_seconds=round(elapsed, 2),
            passed_tests=passed_tests,
        )
    reason = (
        f'缺少预期用例：{", ".join(missing_tests)}'
        if res.returncode == 0
        else f'rc={res.returncode} · {_tail_snippet(res.stdout, res.stderr)}'
    )
    return scorecard_row(
        'rust_event_gates',
        title,
        'FAIL',
        f'{len(passed_tests)}/{len(RUST_EVENT_TESTS)} 通过（{elapsed:.1f}s）· {reason}',
        elapsed_seconds=round(elapsed, 2),
        passed_tests=passed_tests,
        missing_tests=missing_tests,
    )


def run_row3_swift_decode_queue(skip_swift_tests: bool) -> dict:
    title = 'Swift 后台队列解码（@MainActor 零阻塞）'
    if skip_swift_tests:
        return scorecard_row(
            'swift_decode_queue',
            title,
            'SKIP',
            '已通过 --skip-swift-tests 跳过',
            skipped=True,
        )
    t0 = time.monotonic()
    counts: dict[str, int] = {}
    env = _clean_env()
    for suite_filter in SWIFT_DECODE_FILTERS:
        cmd = [
            'swift',
            'test',
            '--package-path',
            str(REPO_ROOT / 'platforms/apple-shared'),
            '--filter',
            suite_filter,
        ]
        try:
            res = subprocess.run(
                cmd,
                cwd=REPO_ROOT,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=180,
                check=False,
            )
        except OPERATIONAL_ERRORS as exc:
            return scorecard_row(
                'swift_decode_queue', title, 'FAIL', f'{suite_filter} 执行失败：{exc}'
            )
        combined = f'{res.stdout}\n{res.stderr}'
        executed = parse_swift_test_count(combined)
        counts[suite_filter] = executed
        if res.returncode != 0 or executed == 0:
            elapsed = time.monotonic() - t0
            reason = (
                f'{suite_filter} 未匹配到用例（0 项）'
                if res.returncode == 0
                else f'{suite_filter} 失败（rc={res.returncode}）：{_tail_snippet(res.stdout, res.stderr)}'
            )
            return scorecard_row(
                'swift_decode_queue',
                title,
                'FAIL',
                f'{reason}（{elapsed:.1f}s）',
                elapsed_seconds=round(elapsed, 2),
                counts=counts,
            )
    elapsed = time.monotonic() - t0
    summary = ' + '.join(f'{name} ({counts[name]} 项)' for name in SWIFT_DECODE_FILTERS)
    return scorecard_row(
        'swift_decode_queue',
        title,
        'PASS',
        f'{summary} 全部通过（{elapsed:.1f}s）',
        elapsed_seconds=round(elapsed, 2),
        counts=counts,
    )


def _run_python_contract(script_rel: str, env: dict[str, str]) -> tuple[str, bool, int, str]:
    script_path = REPO_ROOT / script_rel
    try:
        res = subprocess.run(
            [sys.executable, str(script_path)],
            cwd=REPO_ROOT,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
    except OPERATIONAL_ERRORS as exc:
        return script_rel, False, 0, str(exc)
    combined = f'{res.stdout}\n{res.stderr}'
    count = parse_unittest_count(combined)
    if res.returncode != 0 or count == 0:
        reason = (
            '0 项用例执行'
            if res.returncode == 0
            else f'rc={res.returncode}: {_tail_snippet(res.stdout, res.stderr)}'
        )
        return script_rel, False, count, reason
    return script_rel, True, count, 'ok'


def run_row4_contracts() -> dict:
    title = '100% 入站快照 DTO 与 JNI 静态契约门禁'
    env = _clean_env()
    t0 = time.monotonic()
    with ThreadPoolExecutor(max_workers=len(CONTRACT_SCRIPTS)) as pool:
        results = list(pool.map(lambda s: _run_python_contract(s, env), CONTRACT_SCRIPTS))
    elapsed = time.monotonic() - t0
    total_cases = sum(count for _, _, count, _ in results)
    failed = [(name, reason) for name, ok, _, reason in results if not ok]
    per_script = {name: {'ok': ok, 'cases': count} for name, ok, count, _ in results}
    if not failed:
        return scorecard_row(
            'dto_jni_contracts',
            title,
            'PASS',
            f'{len(results)}/{len(results)} 契约套件通过（{total_cases} 项用例，{elapsed:.1f}s）',
            elapsed_seconds=round(elapsed, 2),
            total_cases=total_cases,
            suites=per_script,
        )
    fail_text = '; '.join(f'{Path(name).name}: {reason}' for name, reason in failed)
    return scorecard_row(
        'dto_jni_contracts',
        title,
        'FAIL',
        f'{len(results) - len(failed)}/{len(results)} 通过（{elapsed:.1f}s）· {fail_text}',
        elapsed_seconds=round(elapsed, 2),
        total_cases=total_cases,
        suites=per_script,
    )


def _read_app_version(app_path: Path) -> tuple[str, str]:
    plist_path = app_path / 'Contents/Info.plist'
    try:
        info = plist_path.lstat()
        if not stat.S_ISREG(info.st_mode):
            return '?', '?'
        data = plistlib.loads(plist_path.read_bytes())
        return str(data.get('CFBundleShortVersionString', '?')), str(data.get('CFBundleVersion', '?'))
    except (OSError, ValueError, TypeError, AttributeError, ExpatError):
        return '?', '?'


def _resolve_deslop_please() -> Path | None:
    found = shutil.which('deslop-please')
    if found:
        return Path(found)
    fallback = Path.home() / '.cargo/bin/deslop-please'
    if fallback.is_file() and os.access(fallback, os.X_OK):
        return fallback
    return None


def run_row5_signed_structure_storage(app_path: Path) -> dict:
    title = '签名安装、结构零债与 Helios 真实库健康'
    env = _clean_env()
    app_expanded = app_path.expanduser()
    failures: list[str] = []
    notes: list[str] = []
    evidence: dict[str, object] = {}

    if not app_expanded.is_dir():
        failures.append(f'未找到 {app_expanded}')
        evidence['codesign_ok'] = False
    else:
        version, build = _read_app_version(app_expanded)
        try:
            cs = subprocess.run(
                ['/usr/bin/codesign', '--verify', '--deep', '--strict', str(app_expanded)],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            cs_ok = cs.returncode == 0
            evidence['codesign_ok'] = cs_ok
            evidence['app_version'] = f'{version} ({build})'
            if cs_ok:
                notes.append(f'Koe.app {version}（{build}）签名有效')
            else:
                failures.append(f'codesign 失败：{_tail_snippet(cs.stdout, cs.stderr)}')
        except OPERATIONAL_ERRORS as exc:
            evidence['codesign_ok'] = False
            failures.append(f'codesign 异常：{exc}')

    try:
        ui = subprocess.run(
            [sys.executable, str(REPO_ROOT / 'scripts/verify-ui-principles.py'), '--mode', 'all'],
            cwd=REPO_ROOT,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        ui_ok = ui.returncode == 0
        evidence['ui_principles_ok'] = ui_ok
        if ui_ok:
            m = UI_VIOLATIONS_RE.search(ui.stdout)
            violations = m.group(1) if m else '0'
            notes.append(f'UI 门禁 {violations} 违规')
        else:
            failures.append(f'UI 门禁失败：{_tail_snippet(ui.stdout, ui.stderr)}')
    except OPERATIONAL_ERRORS as exc:
        evidence['ui_principles_ok'] = False
        failures.append(f'UI 门禁异常：{exc}')

    deslop_bin = _resolve_deslop_please()
    allow_file = REPO_ROOT / '.deslop-please.allow'
    if deslop_bin is None or not allow_file.is_file():
        evidence['deslop_ok'] = False
        failures.append('缺少 deslop-please 或 .deslop-please.allow')
    else:
        try:
            dp = subprocess.run(
                [str(deslop_bin), '--lang', 'rust', '--allow', str(allow_file)],
                cwd=REPO_ROOT,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            dp_ok = dp.returncode == 0
            evidence['deslop_ok'] = dp_ok
            if dp_ok:
                notes.append('deslop-please ok')
            else:
                failures.append(f'deslop-please 失败：{_tail_snippet(dp.stdout, dp.stderr)}')
        except OPERATIONAL_ERRORS as exc:
            evidence['deslop_ok'] = False
            failures.append(f'deslop-please 异常：{exc}')

    try:
        st = subprocess.run(
            [
                sys.executable,
                str(REPO_ROOT / 'scripts/storage-accept-check.py'),
                '--live',
                '--app',
                str(app_expanded),
                '--json',
            ],
            cwd=REPO_ROOT,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        # Without --perf-json, storage-accept-check exits 2 (WAIT) when the live SQLite DB is healthy.
        if st.returncode not in (0, 2):
            evidence['storage_ok'] = False
            failures.append(f'storage-accept-check 失败（rc={st.returncode}）：{_tail_snippet(st.stdout, st.stderr)}')
        else:
            st_report = json.loads(st.stdout)
            st_ok, st_detail = evaluate_storage_live_report(st_report)
            evidence['storage_ok'] = st_ok
            evidence['storage_status'] = st_report.get('status') if isinstance(st_report, dict) else None
            if st_ok:
                notes.append(st_detail)
            else:
                failures.append(st_detail)
    except OPERATIONAL_ERRORS as exc:
        evidence['storage_ok'] = False
        failures.append(f'storage-accept-check 异常：{exc}')

    if not failures:
        return scorecard_row(
            'signed_structure_storage',
            title,
            'PASS',
            ' · '.join(notes),
            **evidence,
        )
    detail = ' · '.join([*failures, *notes])
    return scorecard_row('signed_structure_storage', title, 'FAIL', detail, **evidence)


def run_live_acceptance(
    app_path: Path,
    explicit_pid: int | None,
    idle_seconds: float,
    skip_swift_tests: bool,
) -> dict:
    if not math.isfinite(idle_seconds) or idle_seconds <= 0:
        raise ValueError(f'--idle-seconds 必须为大于 0 的有限数值：{idle_seconds!r}')
    if explicit_pid is not None and explicit_pid <= 0:
        raise ValueError(f'--pid 必须为正整数：{explicit_pid!r}')

    t0 = time.monotonic()
    row1, detected_pid = run_row1_idle_mach(app_path, explicit_pid, idle_seconds)
    row2 = run_row2_rust_gates()
    row3 = run_row3_swift_decode_queue(skip_swift_tests)
    row4 = run_row4_contracts()
    row5 = run_row5_signed_structure_storage(app_path)
    rows = [row1, row2, row3, row4, row5]
    elapsed = time.monotonic() - t0
    return {
        'mode': 'live',
        'status': overall_status(rows),
        'elapsed_seconds': round(elapsed, 2),
        'app': str(app_path.expanduser()),
        'pid': detected_pid,
        'idle_seconds': idle_seconds,
        'checks': rows,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        '--live',
        action='store_true',
        default=True,
        help='对本机 Helios 环境执行 5 项 Phase 4 一键验收（默认模式）',
    )
    parser.add_argument('--pid', type=int, default=None, help='显式指定 Koe PID（默认自动定位）')
    parser.add_argument('--app', type=Path, default=DEFAULT_APP, help='已安装 Koe.app 路径')
    parser.add_argument(
        '--idle-seconds',
        type=float,
        default=DEFAULT_IDLE_SECONDS,
        help=f'Mach 空载采样时长（秒，必须 > 0，默认 {DEFAULT_IDLE_SECONDS}）',
    )
    parser.add_argument(
        '--skip-swift-tests',
        action='store_true',
        help='跳过 Swift 后台解码测试（仅核验 Mach、Rust 与契约门禁）',
    )
    parser.add_argument('--json', action='store_true', help='输出机器可读 JSON 评分卡')
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        report = run_live_acceptance(
            app_path=args.app,
            explicit_pid=args.pid,
            idle_seconds=args.idle_seconds,
            skip_swift_tests=args.skip_swift_tests,
        )
    except OPERATIONAL_ERRORS as exc:
        if args.json:
            print(json.dumps({'status': 'FAIL', 'error': str(exc)}, ensure_ascii=False))
        else:
            print(f'[FAIL] {exc}', file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print(render_scorecard(report))
    return 0 if report['status'] == 'PASS' else 1


if __name__ == '__main__':
    raise SystemExit(main())
