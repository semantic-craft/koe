"""Low-level read-only macOS/SQLite/USB/mobile host probes for scripts/koe-accept.py."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import sqlite3
import stat
import subprocess
import tempfile
import urllib.parse
from xml.parsers.expat import ExpatError

ERRORS = (
    AttributeError,
    OSError,
    ValueError,
    TypeError,
    KeyError,
    plistlib.InvalidFileException,
    sqlite3.Error,
    ExpatError,
    subprocess.SubprocessError,
)


def run_command(*args, timeout=10):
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
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
        return digest.hexdigest(), os.fstat(stream.fileno()).st_ino


def read_optional_dict(path):
    if not path.exists():
        return {}
    with binary_file(path) as stream:
        val = json.load(stream)
    if not isinstance(val, dict):
        raise ValueError('配置格式无效')
    return val


def nodes(tree):
    for node in tree:
        yield node
        yield from nodes(node.get('IORegistryEntryChildren', []))


def host_running_pids(name, run_cmd=run_command):
    res = run_cmd('/usr/bin/pgrep', '-x', name)
    if res.returncode not in (0, 1):
        raise ValueError('无法读取进程状态')
    return (
        [int(x) for x in res.stdout.decode().splitlines() if x.strip().isdigit()]
        if res.returncode == 0
        else []
    )


def host_pid_binary(pid, run_cmd=run_command):
    path_str, inode, cur_ino, first_pair = '', None, None, None
    try:
        lib = ctypes.CDLL('/usr/lib/libSystem.B.dylib')
        buf = ctypes.create_string_buffer(4096)
        if lib.proc_pidpath(int(pid), buf, 4096) > 0:
            path_str = buf.value.decode('utf-8', errors='replace')
    except OSError:
        pass
    lsof = run_cmd('/usr/sbin/lsof', '-a', '-p', str(pid), '-d', 'txt', '-Fn', '-Fi')
    lines = lsof.stdout.decode('utf-8', errors='replace').splitlines() if lsof.returncode == 0 else ()
    for line in lines:
        if line.startswith('i') and line[1:].isdigit():
            cur_ino = int(line[1:])
        elif line.startswith('n') and cur_ino is not None:
            first_pair = first_pair or (line[1:], cur_ino)
            if path_str and line[1:] == path_str and inode is None:
                inode = cur_ino
    if inode is None and first_pair is not None:
        path_str, inode = path_str or first_pair[0], first_pair[1]
    if not path_str or inode is None:
        raise ValueError('无法定位进程二进制')
    try:
        return Path(path_str), sha256_file(Path(path_str))[0], inode
    except FileNotFoundError:
        return Path(path_str), '', inode


def host_free_bytes(root):
    target = root if root.exists() else (root.parent if root.parent.exists() else Path.home())
    st = os.statvfs(target)
    return int(st.f_bavail) * int(st.f_frsize)


def host_metal_ready():
    return platform.system() == 'Darwin' and platform.machine() == 'arm64'


def host_usb_tree(full=False, run_cmd=run_command):
    fast = run_cmd('/usr/sbin/ioreg', '-r', '-c', 'IOUSBHostDevice', '-k', 'idVendor', '-a')
    if fast.returncode != 0:
        raise ValueError('USB 查询失败')
    tree = plistlib.loads(fast.stdout) if fast.stdout else []
    if not full:
        return tree
    names = sorted(
        {
            n.get('IORegistryEntryName', '')
            for n in nodes(tree)
            if n.get('idVendor') == 0x2CA3
            and n.get('idProduct') in (0x4015, 0x4115)
            and n.get('IORegistryEntryName')
        }
    )
    out = []
    for name in names:
        res = run_cmd('/usr/sbin/ioreg', '-r', '-n', name, '-l', '-a')
        if res.returncode == 0 and res.stdout:
            out.extend(plistlib.loads(res.stdout))
    return out


def host_mobile_devices(run_cmd=run_command):
    found = []
    try:
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / 'ios.json'
            listed = run_cmd('/usr/bin/xcrun', 'devicectl', 'list', 'devices', '-j', str(out), timeout=4)
            if listed.returncode == 0 and out.is_file():
                for dev in json.loads(out.read_text(encoding='utf-8')).get('result', {}).get('devices', []):
                    cp = dev.get('connectionProperties', {})
                    if cp.get('tunnelState') != 'connected' and cp.get('transportType') != 'wired':
                        continue
                    ident = dev.get('identifier', '')
                    app_out = Path(td) / f'app-{len(found)}.json'
                    ver, bld = '', ''
                    if ident:
                        info_res = run_cmd(
                            '/usr/bin/xcrun', 'devicectl', 'device', 'info', 'apps',
                            '--device', ident, '--bundle-id', 'com.semanticcraft.koe.ios',
                            '-j', str(app_out), timeout=4,
                        )
                        if info_res.returncode == 0 and app_out.is_file():
                            apps = json.loads(app_out.read_text(encoding='utf-8')).get('result', {}).get('apps', [])
                            if apps:
                                ver = str(apps[0].get('version', ''))
                                bld = str(apps[0].get('bundleVersion', ''))
                    found.append(dict(platform='iOS', version=ver, build=bld))
    except ERRORS:
        pass
    try:
        adb = run_cmd('adb', 'devices', timeout=3)
        lines = adb.stdout.decode('utf-8', errors='replace').splitlines()[1:] if adb.returncode == 0 else ()
        for parts in (ln.strip().split('\t') for ln in lines):
            if len(parts) == 2 and parts[1] == 'device' and not parts[0].startswith('emulator-'):
                pkg = run_cmd('adb', '-s', parts[0], 'shell', 'dumpsys', 'package', 'com.semanticcraft.koe', timeout=4)
                txt = pkg.stdout.decode('utf-8', errors='replace') if pkg.returncode == 0 else ''
                v_m = re.search(r'versionName=([\w.+-]+)', txt)
                b_m = re.search(r'versionCode=(\d+)', txt)
                found.append(dict(platform='Android', version=v_m[1] if v_m else '', build=b_m[1] if b_m else ''))
    except ERRORS:
        pass
    return found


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


def open_ro_sqlite(db_path):
    wal_path = Path(f'{db_path}-wal')
    base = f'file:{urllib.parse.quote(str(db_path.resolve()))}?mode=ro'
    use_wal = wal_path.is_file() and wal_path.lstat().st_size > 0
    try:
        conn = sqlite3.connect(base if use_wal else base + '&immutable=1', uri=True, timeout=5.0)
        return conn if (use_wal or conn.execute('SELECT 1').fetchone()) else conn
    except sqlite3.OperationalError:
        return sqlite3.connect(base + '&immutable=1', uri=True, timeout=5.0)


def read_fts_optimize_count(conn):
    try:
        row = conn.execute('SELECT optimize_count FROM fts_maintenance_meta WHERE id = 1').fetchone()
        return int(row[0]) if row and row[0] is not None else 0
    except sqlite3.Error:
        return 0


def count_dual_lane_records(conn):
    dual = 0
    for (meta_raw,) in conn.execute("SELECT metadata_json FROM records WHERE trashed_at_ms IS NULL AND origin = 'microphone'"):
        try:
            meta = json.loads(meta_raw) if meta_raw else {}
        except ValueError:
            continue
        lanes = meta.get('capture_lanes') or []
        if any(isinstance(lane, dict) and lane.get('lane') == 'system' for lane in lanes):
            dual += 1
    return dual


def count_daily_rollups(root):
    raw = read_optional_dict(root / 'daily-rollups.json')
    rollups = raw.get('rollups')
    return len(rollups) if isinstance(rollups, dict) else 0


def read_diagnostics(root, since_sec, diag_events, fts_err_events):
    diag_seen, fts_errs, diag_path = set(), 0, root / 'host-diagnostics.jsonl'
    if diag_path.exists():
        with binary_file(diag_path) as stream:
            for raw in stream.read().decode('utf-8', errors='replace').splitlines():
                try:
                    item = json.loads(raw) if raw.strip() else {}
                except ValueError:
                    continue
                if isinstance(item, dict) and int(item.get('timestampEpochMs') or 0) // 1000 >= since_sec:
                    ev = str(item.get('event') or '')
                    if ev in diag_events:
                        diag_seen.add(ev)
                    fts_errs += int(ev.lower() in fts_err_events)
    return diag_seen, fts_errs
