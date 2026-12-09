#!/usr/bin/env python3
"""Koe 的只读 DJI 实机检查。退出码 0 通过，1 发现问题，2 等待补证。"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import sqlite3
import stat
import struct
import subprocess
import urllib.parse
from xml.parsers.expat import ExpatError

APP = Path('/Applications/Koe.app')
WORKSPACE = Path.home() / ('Library/Containers/com.anker.ankerRecorder/Data/'
                           'Library/Application Support/KoeWorkspace')
MARK = {'green': '[✅]', 'yellow': '[🟡 等待物理动作]', 'red': '[❌]'}
ERRORS = (AttributeError, OSError, ValueError, TypeError, KeyError, plistlib.InvalidFileException,
          sqlite3.Error, struct.error, ExpatError, subprocess.TimeoutExpired)


def row(key, title, status, detail, cue='', **evidence):
    return dict(id=key, title=title, status=status, detail=detail, cue=cue, evidence=evidence)


def scorecard(rows):
    status = next(s for s in ('red', 'yellow', 'green') if any(r['status'] == s for r in rows))
    cue = ('按下发射器内录键，确认应用响应和实际录音。' if status == 'green'
           else next(r['cue'] for r in rows if r['status'] == status and r['cue']))
    return dict(status=status, checks=rows, next_action=cue)


def render(report):
    lines = ['Koe · System 1 实机检查  ' + MARK[report['status']]]
    for check in report['checks']:
        lines.append(f"{MARK[check['status']]} {check['title']}  {check['detail']}")
    return '\n'.join(lines + ['下一步　' + report['next_action']])


def command(*args):
    return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=15)


def system_plist(*args):
    result = command(*args)
    if result.returncode:
        raise ValueError('系统查询失败')
    return plistlib.loads(result.stdout)


def running(name):
    result = command('/usr/bin/pgrep', '-x', name)
    if result.returncode not in (0, 1):
        raise ValueError('无法读取进程状态')
    return result.returncode == 0


def binary_file(path):
    # Pin a regular file, including when a removable volume is disappearing.
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    stream = os.fdopen(fd, 'rb')
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        stream.close()
        raise ValueError('文件类型不符')
    return stream


def app_check():
    if not APP.is_dir():
        return row('app', '应用与签名', 'red', '未找到 Koe', '安装签名版 Koe。')
    with binary_file(APP / 'Contents/Info.plist') as stream:
        info = plistlib.load(stream)
    version = info['CFBundleShortVersionString']
    build = info['CFBundleVersion']
    if not all(isinstance(v, str) and re.fullmatch(r'[\w.+-]{1,40}', v) for v in (version, build)):
        raise ValueError('版本信息无效')
    signed = command('/usr/bin/codesign', '--verify', '--deep', '--strict', str(APP)).returncode == 0
    digest = hashlib.sha256()
    with binary_file(APP / 'Contents/MacOS/Koe') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return row('app', '应用与签名', 'green' if signed else 'red',
               f"{version}（{build}） · " + ('签名有效' if signed else '签名校验失败'),
               '重新安装签名版 Koe。', version=version, build=build,
               executable_sha256=digest.hexdigest(), signature_valid=signed)


def nodes(tree):
    for node in tree:
        yield node
        yield from nodes(node.get('IORegistryEntryChildren', []))


def receivers(tree):
    return [n for n in nodes(tree) if n.get('idVendor') == 0x2ca3
            and n.get('idProduct') in (0x4015, 0x4115) and 'bInterfaceNumber' not in n]


def coexistence(devices, koe, responsay):
    confirmed = bool(devices)
    for device in devices:
        interfaces = [n for n in nodes(device.get('IORegistryEntryChildren', []))
                      if n.get('bInterfaceNumber') == 0]
        confirmed &= bool(interfaces)
        for interface in interfaces:
            owners = [n.get('IOUserClientCreator') or '' for n in nodes([interface])
                      if 'IOUserClientCreator' in n or n.get('IOObjectClass', '').endswith('UserClient')]
            if any(re.fullmatch(r'pid \d+, Koe', name) for name in owners):
                return 'red', '发现 Koe 占用了按键'
            confirmed &= bool(owners) and all(re.fullmatch(r'pid \d+, Responsay', name) for name in owners)
    if koe and responsay and confirmed:
        return 'green', '系统显示 Responsay 已接管按键，未见 Koe 占用'
    return 'yellow', '尚未确认 Responsay 独占按键'


def wav_header(path):
    with binary_file(path) as stream:
        size = os.fstat(stream.fileno()).st_size
        magic, length, wave = struct.unpack('<4sI4s', stream.read(12))
        inclusive = length == size
        end = size if inclusive else length + 8
        if magic != b'RIFF' or wave != b'WAVE' or not 12 <= end <= size:
            raise ValueError('录音文件不完整')
        fmt = data = None
        metadata = corrected = False
        while stream.tell() < end:
            kind, length = struct.unpack('<4sI', stream.read(8))
            start = stream.tell()
            if inclusive and metadata and kind == b'data' and start + length == size + 8:
                length -= 8
                corrected = True
            after = start + length + (0 if corrected else length % 2)
            if after > end:
                raise ValueError('录音块越界')
            if kind == b'fmt ':
                if length < 16 or fmt is not None:
                    raise ValueError('格式块无效')
                fmt = struct.unpack('<HHIIHH', stream.read(16))
            elif kind == b'data':
                if data is not None:
                    raise ValueError('录音块重复')
                data = length
            elif kind in (b'bext', b'iXML'):
                metadata = True
            stream.seek(after)
        if not fmt or not data or inclusive != corrected:
            raise ValueError('录音块不完整')
        tag, channels, rate, byte_rate, stride, bits = fmt
        encoding = {(1, 24): 'PCM24', (3, 32): 'Float32'}.get((tag, bits))
        if (not encoding or channels not in (1, 2) or not 8000 <= rate <= 96000
                or stride != channels * bits // 8 or byte_rate != rate * stride or data % stride):
            raise ValueError('录音格式无效')
        return encoding, rate, data / byte_rate


def volume_files(volume):
    files = []
    for folder, dirs, names in os.walk(volume, onerror=raise_error):
        dirs[:] = [d for d in dirs if not d.startswith('.') and not (Path(folder) / d).is_symlink()]
        for name in sorted(names):
            match = re.fullmatch(r'TX0([12])_MIC[^/]*\.wav', name, re.I)
            path = Path(folder) / name
            if match and not path.is_symlink():
                item = {'tx': int(match[1])}
                try:
                    item['format'], item['rate_hz'], item['seconds'] = wav_header(path)
                except (OSError, ValueError, struct.error):
                    item['format'] = 'unreadable'
                files.append(item)
    return files


def raise_error(error):
    raise error


def volume_checks(mount_root=Path('/Volumes')):
    volumes = {}
    for volume in sorted(mount_root.iterdir()):
        if volume.is_symlink() or not re.fullmatch(r'(Mic Tx|NO NAME)( \d+)?', volume.name, re.I):
            continue
        info = system_plist('/usr/sbin/diskutil', 'info', '-plist', str(volume))
        if info.get('MountPoint') == str(volume) and 'FAT32' in info.get('FilesystemName', '').upper():
            files = volume_files(volume)
            if files or info.get('MediaName', '').lower() == 'mic tx':
                volumes[volume.name] = files
    files = [f for group in volumes.values() for f in group]
    formats = Counter(f['format'] for f in files)
    invalid = formats['unreadable']
    names = {'PCM24': '24 位录音', 'Float32': '32 位浮点录音'}
    samples = '、'.join(f'{formats[key]} 段{label}' for key, label in names.items() if formats[key])
    if invalid:
        samples += f' 有 {invalid} 段无法识别'
    if len(files) - invalid:
        sample = next(f for f in files if f['format'] != 'unreadable')
        samples += f"（样本 {sample['rate_hz']} Hz，{sample['seconds']:.1f} 秒）"
    return [
        row('case', '充电仓', 'green' if volumes else 'yellow', f'已识别 {len(volumes)} 个录音盘',
            '将发射器放入充电仓，用数据线连接 Mac。'),
        row('wav', '仓内录音', 'red' if invalid else 'green' if formats['Float32'] else 'yellow',
            samples or '尚无录音样本',
            '检查录音是否已写完。' if invalid else '开启 32 位浮点内录，录一段后回仓。', volumes=volumes)]


def read_object(path):
    with binary_file(path) as stream:
        value = json.load(stream)
    if not isinstance(value, dict):
        raise ValueError('工作区格式无效')
    return value


def has_audio(root, asset):
    if not isinstance(asset, str) or not re.fullmatch(r'[A-Za-z0-9-]+', asset):
        return False
    path = root / 'audio' / (asset + '.wav')
    if path.parent.is_symlink():
        return False
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISREG(info.st_mode) and info.st_size > 0


def sqlite_records(db_path):
    info = db_path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError('文件类型不符')
    for suffix in ('-wal', '-shm', '-journal'):
        side = Path(f'{db_path}{suffix}')
        try:
            if stat.S_ISLNK(side.lstat().st_mode):
                raise ValueError('文件类型不符')
        except FileNotFoundError:
            pass
    uri = f'file:{urllib.parse.quote(str(db_path.resolve()))}?mode=ro'
    conn = sqlite3.connect(uri, uri=True, timeout=5.0)
    try:
        meta_row = conn.execute(
            'SELECT schema_version, migration_state FROM workspace_meta WHERE id = 1'
        ).fetchone()
        if not meta_row or meta_row[0] != 1 or meta_row[1] != 'complete':
            raise ValueError('无法识别工作区版本')
        speakers_by_record = {}
        for rec_id, speaker in conn.execute(
            "SELECT DISTINCT record_id, speaker FROM record_segments WHERE speaker != ''"
        ):
            speakers_by_record.setdefault(rec_id, []).append(speaker)
        records = []
        rows = conn.execute(
            'SELECT id, created_at, origin, mode, all_day_run_id, trashed_at_ms, metadata_json '
            'FROM records'
        )
        for rec_id, created_at, origin, mode, run_id, trashed_at_ms, meta_raw in rows:
            meta = json.loads(meta_raw) if meta_raw else {}
            if not isinstance(meta, dict):
                raise ValueError('工作区格式无效')
            lanes = meta.get('capture_lanes', [])
            if not isinstance(lanes, list):
                raise ValueError('工作区格式无效')
            records.append(dict(
                id=rec_id,
                created_at=created_at,
                origin=origin,
                mode=mode,
                all_day_run_id=run_id,
                trashed_at_ms=trashed_at_ms,
                capture_lanes=lanes,
                segments=[{'speaker': sp} for sp in speakers_by_record.get(rec_id, ())],
            ))
        return records
    finally:
        conn.close()


def workspace_data(root):
    try:
        records = sqlite_records(root / 'workspace.db')
    except FileNotFoundError:
        store = read_object(root / 'product-workspace.json')
        if store.get('version') != 1 or not isinstance(store.get('records'), list):
            raise ValueError('无法识别工作区版本') from None
        records = store['records']
    try:
        prefs = read_object(root / 'dji-preferences.json')
    except FileNotFoundError:
        prefs = {}
    hashes = prefs.get('verifiedLocalSha256', {})
    imported = set(prefs.get('importedTxMeta', {})) | set(prefs.get('localImports', [])) | set(hashes)
    valid_hash_ids = {k for k, v in hashes.items() if re.fullmatch(r'import-[a-f0-9]{64}', k)
                      and isinstance(v, str) and re.fullmatch(r'[a-f0-9]{64}', v)}
    recent, speakers, assets = [], set(), set()
    backup = tail = pairs = labelled = missing = 0
    for record in records:
        if record.get('trashed_at_ms') is not None:
            continue
        key = record['id']
        if record.get('origin') == 'audio' and key in imported:
            mode = record.get('mode') or 'quick_note'
            if record.get('all_day_run_id'):
                mode = 'all_day'
            recent.append(dict(created_at=record['created_at'], mode='quick_note' if mode == 'dictation' else mode))
            if has_audio(root, key):
                assets.add(key)
            else:
                missing += 1
        tracks = {}
        for lane in record.get('capture_lanes', []):
            name = lane['lane']
            if name not in ('dji_backup', 'dji_backup_tx1', 'dji_backup_tx2', 'dji_tx1', 'dji_tx2'):
                continue
            asset = lane.get('asset_id')
            if not asset:
                continue
            if not has_audio(root, asset):
                missing += 1
                continue
            assets.add(asset)
            tracks[name] = asset
            if name in ('dji_backup', 'dji_backup_tx1', 'dji_backup_tx2'):
                backup += 1
                tail += str(lane.get('interruption')).startswith('已补全离桌断连尾段')
        if 'dji_tx1' in tracks and 'dji_tx2' in tracks and tracks['dji_tx1'] != tracks['dji_tx2']:
            pairs += 1
            labels = {s['speaker'] for s in record.get('segments', []) if s.get('speaker')}
            speakers.update(labels)
            labelled += len(labels) >= 2
    recent.sort(key=lambda item: item['created_at'], reverse=True)
    modes = Counter(r['mode'] for r in recent)
    return dict(recent=recent[:5], quick=modes['quick_note'], all_day=modes['all_day'],
                backup=backup, tail=tail, pairs=pairs, speakers=sorted(speakers), labelled=labelled,
                hashes=len(valid_hash_ids), linked_hashes=len(assets & valid_hash_ids), missing=missing)


def workspace_checks(root):
    try:
        data = workspace_data(root)
    except FileNotFoundError:
        return [row('workspace', '本机录音库', 'yellow', '尚未找到工作区记录',
                    '打开 Koe，完成一次回仓导入后再检查。')]
    q, a = data['quick'], data['all_day']
    sample = ('一段至少三分钟的录音' if q else '一段短录音' if a
              else '一段短录音和一段至少三分钟的录音')
    b, t = data['backup'], data['tail']
    p, labels = data['pairs'], data['labelled']
    h, linked = data['hashes'], data['linked_hashes']
    rows = [
        row('imports', '回仓分流', 'green' if q and a else 'yellow', f'随心闪记 {q} 条 · 全天听记 {a} 条',
            f'用发射器录{sample}，再回仓导入。', recent=data['recent'], quick_note=q, all_day=a),
        row('backup', '断线补录', 'green' if t else 'yellow', f'备份轨 {b} 条 · 标有补尾 {t} 条',
            '录音中带发射器走出接收范围，结束后回仓导入。', backups=b, recovered=t),
        row('split', '双人分轨', 'green' if labels else 'yellow', f'双轨记录 {p} 条 · 带两位说话人 {labels} 条',
            '两人各戴一枚发射器同时讲话，回仓导入并完成转写。', pairs=p, speakers=data['speakers']),
        row('cleanup', '清理凭据', 'green' if linked else 'yellow',
            f'已存指纹 {h} 份 · 可关联本机录音 {linked} 份', '在 Koe 完成一次回仓导入。',
            persisted_hashes=h, linked_hashes=linked)]
    if data['missing']:
        rows.append(row('assets', '本机音频', 'red', '记录关联的音频缺失或为空',
                        '在 Koe 中检查录音文件是否仍可播放。'))
    return rows


def collect(root):
    rows = []
    try:
        rows.append(app_check())
    except ERRORS:
        rows.append(row('app', '应用与签名', 'red', '无法核对安装包', '检查 Koe 安装包。'))
    states = {}
    for name in ('Koe', 'Responsay'):
        try:
            states[name] = running(name)
        except ERRORS:
            states[name] = None
    detail = ' · '.join(name + {True: ' 已启动', False: ' 未启动', None: ' 状态不可读'}[state]
                        for name, state in states.items())
    status = 'red' if None in states.values() else 'green' if all(states.values()) else 'yellow'
    rows.append(row('processes', '应用运行', status, detail, '在本机同时打开 Koe 和 Responsay。',
                    **states))
    try:
        tree = system_plist('/usr/sbin/ioreg', '-a', '-r', '-c', 'IOUSBHostDevice', '-l')
        devices = receivers(tree)
        rows.append(row('rx', '接收器', 'green' if devices else 'yellow',
                        '已接入 Mac' if devices else '未连接', '将 DJI 接收器插入 Mac。'))
        status, detail = coexistence(devices, states['Koe'], states['Responsay'])
        rows.append(row('buttons', '按键共用', status, detail,
                        '保持两个应用运行，暂停其他读取麦克风按键的工具后再检查。'))
    except ERRORS:
        rows.append(row('rx', '接收器与按键', 'red', '无法读取 USB 连接信息', '在 Mac 本机终端重新检查。'))
    try:
        rows.extend(volume_checks())
    except ERRORS:
        rows.append(row('case', '充电仓', 'red', '无法读取磁盘信息', '检查终端的移动卷读取权限。'))
    try:
        rows.extend(workspace_checks(root))
    except ERRORS:
        rows.append(row('workspace', '本机录音库', 'red', '工作区无法读取或格式异常',
                        '检查工作区路径和读取权限。'))
    return scorecard(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--workspace', type=Path, default=WORKSPACE, help='指定已有 Koe 工作区')
    parser.add_argument('--json', action='store_true', help='输出机器可读评分卡')
    args = parser.parse_args()
    report = collect(args.workspace.expanduser())
    print(json.dumps(report, ensure_ascii=False) if args.json else render(report))
    return {'green': 0, 'red': 1, 'yellow': 2}[report['status']]


if __name__ == '__main__':
    raise SystemExit(main())
