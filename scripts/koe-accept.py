#!/usr/bin/env python3
"""Koe 的只读 System 1 实机验收探针。退出码 0 全绿，1 错误，2 待补动作。"""
import argparse
import ctypes
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import sqlite3
import stat
import subprocess
import tempfile
import urllib.parse
from xml.parsers.expat import ExpatError

APP = Path('/Applications/Koe.app')
WORKSPACE = Path.home() / 'Library/Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspace'
MARK = {'green': '[✅]', 'yellow': '[🟡]', 'red': '[❌]', 'neutral': '[-] '}
DIAG_EVENTS = ('ble_auto_reconnected', 'ble_yield_clean_60s', 'inbox_pack_ingested')
ERRORS = (AttributeError, OSError, ValueError, TypeError, KeyError, plistlib.InvalidFileException,
          sqlite3.Error, ExpatError, subprocess.SubprocessError)

def row(key, title, status, detail, cue='', **evidence):
    return dict(id=key, title=title, status=status, detail=detail, cue=cue, evidence=evidence)
def scorecard(rows):
    status = next((s for s in ('red', 'yellow', 'green') if any(r['status'] == s for r in rows)), 'green')
    cue = '' if status == 'green' else next((r['cue'] for r in rows if r['status'] == status and r['cue']), '')
    return dict(status=status, checks=rows, next_action=cue)
def exit_code(report):
    return {'green': 0, 'red': 1, 'yellow': 2}[report['status']]

def render(report):
    head = ['Koe · System 1 实机验收  ' + MARK[report['status']]]
    body = [f"{MARK[c['status']]} {c['title']}  {c['detail']}" for c in report['checks']]
    return '\n'.join(head + body + (['下一步：' + report['next_action']] if report['next_action'] else []))
def command(*args, timeout=10):
    return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
def binary_file(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    stream = os.fdopen(fd, 'rb')
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        stream.close()
        raise ValueError('文件类型不符')
    return stream
def sha256_file(path):
    digest = hashlib.sha256()
    with binary_file(path) as stream:
        inode = os.fstat(stream.fileno()).st_ino
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest(), inode
def host_running_pids(name):
    res = command('/usr/bin/pgrep', '-x', name)
    if res.returncode not in (0, 1):
        raise ValueError('无法读取进程状态')
    return [int(x) for x in res.stdout.decode().splitlines() if x.strip().isdigit()] if res.returncode == 0 else []

def host_pid_binary(pid):
    path_str, inode, cur_ino, first_pair = '', None, None, None
    try:
        lib, buf = ctypes.CDLL('/usr/lib/libSystem.B.dylib'), ctypes.create_string_buffer(4096)
        path_str = buf.value.decode('utf-8', errors='replace') if lib.proc_pidpath(int(pid), buf, 4096) > 0 else ''
    except OSError:
        pass
    lsof = command('/usr/sbin/lsof', '-a', '-p', str(pid), '-d', 'txt', '-Fn', '-Fi')
    for line in (lsof.stdout.decode('utf-8', errors='replace').splitlines() if lsof.returncode == 0 else ()):
        if line.startswith('i') and line[1:].isdigit():
            cur_ino = int(line[1:])
        elif line.startswith('n') and cur_ino is not None:
            first_pair = first_pair or (line[1:], cur_ino)
            inode = cur_ino if (path_str and line[1:] == path_str and inode is None) else inode
    if inode is None and first_pair is not None:
        path_str, inode = path_str or first_pair[0], first_pair[1]
    if not path_str or inode is None:
        raise ValueError('无法定位进程二进制')
    try:
        digest, _ = sha256_file(Path(path_str))
    except FileNotFoundError:
        digest = ''
    return Path(path_str), digest, inode

def nodes(tree):
    for node in tree:
        yield node
        yield from nodes(node.get('IORegistryEntryChildren', []))
def read_optional_dict(path):
    if not path.exists():
        return {}
    with binary_file(path) as stream:
        val = json.load(stream)
    if not isinstance(val, dict):
        raise ValueError('配置格式无效')
    return val

def host_usb_tree(full=False):
    fast = command('/usr/sbin/ioreg', '-r', '-c', 'IOUSBHostDevice', '-k', 'idVendor', '-a')
    if fast.returncode != 0:
        raise ValueError('USB 查询失败')
    tree = plistlib.loads(fast.stdout) if fast.stdout else []
    if not full:
        return tree
    names = sorted({n.get('IORegistryEntryName', '') for n in nodes(tree)
                    if n.get('idVendor') == 0x2CA3 and n.get('idProduct') in (0x4015, 0x4115) and n.get('IORegistryEntryName')})
    detailed = []
    for name in names:
        res = command('/usr/sbin/ioreg', '-r', '-n', name, '-l', '-a')
        detailed.extend(plistlib.loads(res.stdout) if (res.returncode == 0 and res.stdout) else ())
    return detailed

def host_mobile_devices():
    found = []
    try:
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / 'ios.json'
            if command('/usr/bin/xcrun', 'devicectl', 'list', 'devices', '-j', str(out), timeout=4).returncode == 0 and out.is_file():
                for dev in json.loads(out.read_text(encoding='utf-8')).get('result', {}).get('devices', []):
                    cp = dev.get('connectionProperties', {})
                    if cp.get('tunnelState') != 'connected' and cp.get('transportType') != 'wired':
                        continue
                    ident, app_out, ver, bld = dev.get('identifier', ''), Path(td) / f'app-{len(found)}.json', '', ''
                    if ident and command('/usr/bin/xcrun', 'devicectl', 'device', 'info', 'apps', '--device', ident,
                                         '--bundle-id', 'com.semanticcraft.koe.ios', '-j', str(app_out), timeout=4).returncode == 0 and app_out.is_file():
                        apps = json.loads(app_out.read_text(encoding='utf-8')).get('result', {}).get('apps', [])
                        ver, bld = (str(apps[0].get('version', '')), str(apps[0].get('bundleVersion', ''))) if apps else ('', '')
                    found.append(dict(platform='iOS', version=ver, build=bld))
    except ERRORS:
        pass
    try:
        adb = command('adb', 'devices', timeout=3)
        for line in (adb.stdout.decode('utf-8', errors='replace').splitlines()[1:] if adb.returncode == 0 else ()):
            parts = line.strip().split('\t')
            if len(parts) == 2 and parts[1] == 'device' and not parts[0].startswith('emulator-'):
                pkg = command('adb', '-s', parts[0], 'shell', 'dumpsys', 'package', 'com.semanticcraft.koe', timeout=4)
                txt = pkg.stdout.decode('utf-8', errors='replace') if pkg.returncode == 0 else ''
                v_m, b_m = re.search(r'versionName=([\w.+-]+)', txt), re.search(r'versionCode=(\d+)', txt)
                found.append(dict(platform='Android', version=v_m[1] if v_m else '', build=b_m[1] if b_m else ''))
    except ERRORS:
        pass
    return found

@dataclass
class ProbeEnv:
    codesign_ok: object = lambda p: command('/usr/bin/codesign', '--verify', '--deep', '--strict', str(p)).returncode == 0
    running_pids: object = host_running_pids
    pid_binary: object = host_pid_binary
    usb_tree: object = host_usb_tree
    mount_root: Path = Path('/Volumes')
    mobile_devices: object = host_mobile_devices

def app_pid_check(app, env):
    if not app.is_dir():
        return row('app_pid', '签名与进程', 'red', '未找到 Koe.app', '运行 install-macos.sh 安装签名版。'), 0, ''
    with binary_file(app / 'Contents/Info.plist') as stream:
        info = plistlib.load(stream)
    version, build = info['CFBundleShortVersionString'], info['CFBundleVersion']
    if not all(isinstance(v, str) and re.fullmatch(r'[\w.+-]{1,40}', v) for v in (version, build)):
        raise ValueError('版本信息无效')
    exec_path = app / 'Contents/MacOS/Koe'
    installed_sec, (disk_sha, disk_ino) = int(exec_path.lstat().st_mtime), sha256_file(exec_path)
    if not env.codesign_ok(app):
        return row('app_pid', '签名与进程', 'red', f'{version}（{build}） · 签名校验失败', '重新安装签名版 Koe。', version=version, build=build, signature_valid=False, pid_match=False), installed_sec, build
    pids = env.running_pids('Koe')
    if not pids:
        return row('app_pid', '签名与进程', 'yellow', f'{version}（{build}） · 签名有效 · Koe 未启动', '打开已安装的 Koe 应用。', version=version, build=build, signature_valid=True, pid_match=False), installed_sec, build
    matched = all(env.pid_binary(pid)[1:] == (disk_sha, disk_ino) for pid in pids)
    status, detail, cue = ('green', f'{version}（{build}） · 签名有效 · 进程哈希一致', '') if matched else ('red', f'{version}（{build}） · 运行进程与磁盘二进制不一致', '重启 Koe 或重跑 install-macos.sh。')
    return row('app_pid', '签名与进程', status, detail, cue, version=version, build=build, executable_sha256=disk_sha, signature_valid=True, pid_match=matched), installed_sec, build
def audio_mtime(root, rec_id):
    audio_dir = root / 'audio'
    if not isinstance(rec_id, str) or not re.fullmatch(r'[A-Za-z0-9_-]+', rec_id) or audio_dir.is_symlink():
        return None
    for ext in ('.opus', '.wav'):
        cand = audio_dir / (rec_id + ext)
        st = cand.lstat() if (cand.exists() or cand.is_symlink()) else None
        if st is not None and stat.S_ISREG(st.st_mode) and st.st_size > 0:
            return int(st.st_mtime)
    return None

def workspace_checks(root, since_sec):
    db_path = root / 'workspace.db'
    if not db_path.exists():
        return [row('bean_routing', '录音豆与分流', 'yellow', '尚未找到工作区数据库', '打开 Koe 并拉取一次录音豆。'),
                row('marks_minutes', '重点与纪要', 'yellow', '尚无当前构建录音记录', '录一段录音豆并双击机身标记重点。'),
                row('retention_diagnostics', '收件箱与轻诊断', 'yellow', '工作区尚未初始化', '打开 Koe 初始化本机工作区。')]
    if not stat.S_ISREG(db_path.lstat().st_mode) or any(Path(f'{db_path}{s}').is_symlink() for s in ('-wal', '-shm', '-journal')):
        raise ValueError('数据库类型不符')
    retention, inbox = read_optional_dict(root / 'retention-settings.json'), read_optional_dict(root / 'inbox-bridge.json')
    evicted_ids = {int(x) for x in retention.get('evictedBeanFileIds', []) if isinstance(x, int)}
    raw_days, inbox_synced_sec = retention.get('configuredRetentionDays'), int(inbox.get('lastSyncedAtEpochSec') or 0)
    ret_days = raw_days if isinstance(raw_days, int) and not isinstance(raw_days, bool) else 30
    ingested_ids = set((inbox.get('ingestedKeys') or {}).values()) if isinstance(inbox.get('ingestedKeys'), dict) else set()
    wal_path, base_uri = Path(f'{db_path}-wal'), f'file:{urllib.parse.quote(str(db_path.resolve()))}?mode=ro'
    use_wal = wal_path.is_file() and wal_path.lstat().st_size > 0
    try:
        conn = sqlite3.connect(base_uri if use_wal else base_uri + '&immutable=1', uri=True, timeout=5.0)
        if not use_wal:
            conn.execute('SELECT 1').fetchone()
    except sqlite3.OperationalError:
        conn = sqlite3.connect(base_uri + '&immutable=1', uri=True, timeout=5.0)
    try:
        if conn.execute('SELECT schema_version, migration_state FROM workspace_meta WHERE id = 1').fetchone() != (1, 'complete'):
            raise ValueError('无法识别工作区版本')
        bean_total = quick = all_day = marked = minutes = marked_minutes = missing_audio = 0
        sql = ('SELECT r.id, r.created_at, r.mode, r.all_day_run_id, r.file_id, r.segment_count, r.metadata_json, '
               '(m.record_id IS NOT NULL) FROM records r LEFT JOIN record_minutes m ON m.record_id = r.id '
               "WHERE r.trashed_at_ms IS NULL AND r.origin = 'bean'")
        for rec_id, created_at, mode, run_id, file_id, seg_count, meta_raw, has_min in conn.execute(sql):
            a_mtime = audio_mtime(root, rec_id)
            if max(int(created_at), a_mtime or 0, inbox_synced_sec if rec_id in ingested_ids else 0) < since_sec:
                continue
            if a_mtime is None and file_id not in evicted_ids and rec_id not in ingested_ids:
                missing_audio += 1
                continue
            meta = json.loads(meta_raw) if meta_raw else {}
            bean_total, all_day = bean_total + 1, all_day + bool(run_id or mode == 'all_day')
            quick += bool(not run_id and (mode or 'quick_note') in ('quick_note', 'dictation'))
            has_mark, valid_min = bool(meta.get('bookmarks') or meta.get('highlighted_segments')), bool(has_min and int(seg_count) > 0)
            marked, minutes, marked_minutes = marked + has_mark, minutes + valid_min, marked_minutes + (has_mark and valid_min)
    finally:
        conn.close()
    diag_seen, diag_path = set(), root / 'host-diagnostics.jsonl'
    if diag_path.exists():
        with binary_file(diag_path) as stream:
            for raw in stream.read().decode('utf-8', errors='replace').splitlines():
                try:
                    item = json.loads(raw) if raw.strip() else {}
                except ValueError:
                    continue
                if isinstance(item, dict) and item.get('event') in DIAG_EVENTS and int(item.get('timestampEpochMs') or 0) // 1000 >= since_sec:
                    diag_seen.add(item['event'])
    r_bean = (row('bean_routing', '录音豆与分流', 'red', f'发现 {missing_audio} 条当前构建录音缺失音频', '在 Koe 检查录音豆音频文件是否可播。', bean=bean_total, missing=missing_audio) if missing_audio else
              row('bean_routing', '录音豆与分流', 'green' if (quick and all_day) else 'yellow', f'当前构建 {bean_total} 条（闪记 {quick} · 全天 {all_day}）', '用录音豆录一段短闪记与一段三分钟长录音。', bean=bean_total, quick_note=quick, all_day=all_day))
    r_mark = row('marks_minutes', '重点与纪要', 'green' if marked_minutes else 'yellow', f'双击重点 {marked} 条 · 有据纪要 {minutes} 条',
                 '录一段录音豆并双击机身标记重点。' if not marked else '为带重点标记的录音生成一次有据纪要。', marked=marked, minutes=minutes, marked_with_minutes=marked_minutes)
    ingested_cnt, last_err = int(inbox.get('ingestedCount') or 0), inbox.get('lastError')
    r_diag = (row('retention_diagnostics', '收件箱与轻诊断', 'red', f'收件箱错误：{str(last_err)[:24]}', '检查收件箱同步目录权限与错误提示。') if last_err else
              row('retention_diagnostics', '收件箱与轻诊断', 'green' if (diag_seen or (ingested_cnt > 0 and inbox_synced_sec >= since_sec)) else 'yellow',
                  f'保留 {ret_days} 天 · 收件箱 {ingested_cnt} 包 · 轻诊断 {len(diag_seen)}/3', '完成一次录音豆自动回连或手机收件箱同步。', retention_days=ret_days, inbox_ingested=ingested_cnt, markers=sorted(diag_seen)))
    return [r_bean, r_mark, r_diag]
def dji_check(env, koe_running):
    rxs = [n for n in nodes(env.usb_tree(False)) if n.get('idVendor') == 0x2CA3 and n.get('idProduct') in (0x4015, 0x4115)]
    case_vols = [v.name for v in sorted(env.mount_root.iterdir())
                 if not v.is_symlink() and re.fullmatch(r'(Mic Tx|NO NAME)( \d+)?', v.name, re.I)] if env.mount_root.is_dir() else []
    if not rxs and not case_vols:
        return row('dji', 'DJI 备选兼容', 'neutral', '未接入（插上 RX 或充电仓时自动校验）')
    if not rxs:
        return row('dji', 'DJI 备选兼容', 'green', f'充电仓已挂载（{len(case_vols)} 个卷）', volumes=case_vols)
    full_rxs = [n for n in nodes(env.usb_tree(True)) if n.get('idVendor') == 0x2CA3 and n.get('idProduct') in (0x4015, 0x4115) and 'bInterfaceNumber' not in n]
    confirmed = bool(full_rxs)
    for dev in full_rxs:
        if0s = [n for n in nodes(dev.get('IORegistryEntryChildren', [])) if n.get('bInterfaceNumber') == 0]
        confirmed &= bool(if0s)
        for iface in if0s:
            owners = [n.get('IOUserClientCreator') or '' for n in nodes([iface]) if 'IOUserClientCreator' in n]
            if any(re.fullmatch(r'pid \d+, Koe', name) for name in owners):
                return row('dji', 'DJI 备选兼容', 'red', '发现 Koe 误占 DJI IF0 按键', '释放 Koe 对 DJI 按键接口的占用。')
            confirmed &= any(re.fullmatch(r'pid \d+, Responsay', name) for name in owners)
    if koe_running and bool(env.running_pids('Responsay')) and confirmed:
        return row('dji', 'DJI 备选兼容', 'green', 'RX 已接入 · Responsay 接管按键零冲突')
    return row('dji', 'DJI 备选兼容', 'yellow', 'RX 已接入 · 待确认 Responsay 按键接管', '打开 Responsay 确认接收器按键接管。')

def mobile_check(env, mac_build):
    devices = env.mobile_devices()
    if not devices:
        return row('mobile', '移动端构建', 'neutral', '未连接手机（连线或局域网在线时只读核验）')
    ok = all(d.get('build') and (not mac_build or d['build'] == mac_build) for d in devices)
    summary = ' · '.join(f"{d['platform']} {d.get('version') or '?'}({d.get('build') or '未装'})" for d in devices)
    return row('mobile', '移动端构建', 'green' if ok else 'yellow', summary, '' if ok else '升级已连接手机上的 Koe 构建。', devices=devices)
def collect(root, app=APP, env=None):
    active_env, rows, since_sec, mac_build = env or ProbeEnv(), [], 0, ''
    try:
        app_row, since_sec, mac_build = app_pid_check(app, active_env)
        rows.append(app_row)
    except ERRORS:
        rows.append(row('app_pid', '签名与进程', 'red', '无法核对安装包与进程', '检查 Koe 安装包权限。'))
    for fn, fallback in (
        (lambda: workspace_checks(root, since_sec), [row('bean_routing', '录音豆与分流', 'red', '只读打开工作区失败', '检查工作区路径和读取权限。')]),
        (lambda: [dji_check(active_env, rows[0]['evidence'].get('pid_match', False))], [row('dji', 'DJI 备选兼容', 'red', '无法读取 USB 状态', '在本机终端重试检查。')]),
        (lambda: [mobile_check(active_env, mac_build)], [row('mobile', '移动端构建', 'neutral', '移动端只读探测不可用')]),
    ):
        try:
            rows.extend(fn())
        except ERRORS:
            rows.extend(fallback)
    return scorecard(rows)
def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--workspace', type=Path, default=WORKSPACE, help='指定 Koe 工作区目录')
    parser.add_argument('--app', type=Path, default=APP, help='指定 Koe.app 路径')
    parser.add_argument('--json', action='store_true', help='输出机器可读评分卡')
    args = parser.parse_args(argv)
    report = collect(args.workspace.expanduser(), app=args.app.expanduser())
    print(json.dumps(report, ensure_ascii=False) if args.json else render(report))
    return exit_code(report)
if __name__ == '__main__':
    raise SystemExit(main())
