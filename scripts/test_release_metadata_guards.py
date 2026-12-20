#!/usr/bin/env python3
"""Cross-platform release metadata, entitlements, icon, and packaging guards (Linux-safe)."""
from __future__ import annotations

import json
from pathlib import Path
import plistlib
import re
import struct
import subprocess
import tomllib
import unittest
import xml.etree.ElementTree as ET


REPO_ROOT = Path(__file__).resolve().parent.parent
PNG_SIGNATURE = b'\x89PNG\r\n\x1a\n'

REQUIRED_MACOS_USAGE_KEYS = (
    'NSBluetoothAlwaysUsageDescription',
    'NSBluetoothPeripheralUsageDescription',
    'NSMicrophoneUsageDescription',
    'NSAudioCaptureUsageDescription',
    'NSSpeechRecognitionUsageDescription',
    'NSRemovableVolumesUsageDescription',
)
REMOVED_MACOS_USAGE_KEYS = (
    'NSLocalNetworkUsageDescription',
    'NSCalendarsUsageDescription',
    'NSCalendarsFullAccessUsageDescription',
    'NSRemindersUsageDescription',
    'NSRemindersFullAccessUsageDescription',
)
IOS_REQUIRED_USAGE_KEYS = (
    'NSMicrophoneUsageDescription',
    'NSBluetoothAlwaysUsageDescription',
    'NSSpeechRecognitionUsageDescription',
)
ANDROID_ICON_DENSITIES = (
    ('mdpi', 108),
    ('hdpi', 162),
    ('xhdpi', 216),
    ('xxhdpi', 324),
    ('xxxhdpi', 432),
)


def _strip_swift_comments(source: str) -> str:
    out: list[str] = []
    i, n, in_str = 0, len(source), False
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ''
        if in_str:
            out.append(ch)
            if ch == '\\' and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
        elif ch == '"':
            in_str = True
            out.append(ch)
            i += 1
        elif ch == '/' and nxt == '/':
            i += 2
            while i < n and source[i] != '\n':
                i += 1
        elif ch == '/' and nxt == '*':
            depth, i = 1, i + 2
            while i < n and depth > 0:
                pair = source[i : i + 2]
                if pair == '/*':
                    depth, i = depth + 1, i + 2
                elif pair == '*/':
                    depth, i = depth - 1, i + 2
                else:
                    if source[i] == '\n':
                        out.append('\n')
                    i += 1
        else:
            out.append(ch)
            i += 1
    return ''.join(out)


def _extract(rel_path: str, pattern: str, flags: int = 0) -> str:
    text = (REPO_ROOT / rel_path).read_text(encoding='utf-8')
    match = re.search(pattern, text, flags)
    if match is None:
        raise AssertionError(f'missing pattern {pattern!r} in {rel_path}')
    return match.group(1)


def _validate_swiftpm_static_link(manifest_text: str, label: str, required_targets: tuple[str, ...]) -> list[str]:
    clean = _strip_swift_comments(manifest_text)
    errs: list[str] = []
    if re.search(r'\.linkedLibrary\s*\(\s*"koe_host_api"\s*\)', clean):
        errs.append(f'{label}: must not use .linkedLibrary("koe_host_api") while cdylib is enabled')
    if not re.search(
        r'\.unsafeFlags\s*\(\s*\[[^\]]*target/debug/libkoe_host_api\.a"[^\]]*\]\s*,\s*\.when\s*\(\s*configuration\s*:\s*\.debug\s*\)\s*\)',
        clean,
    ):
        errs.append(f'{label}: missing debug libkoe_host_api.a archive link setting')
    if not re.search(
        r'\.unsafeFlags\s*\(\s*\[[^\]]*target/release/libkoe_host_api\.a"[^\]]*\]\s*,\s*\.when\s*\(\s*configuration\s*:\s*\.release\s*\)\s*\)',
        clean,
    ):
        errs.append(f'{label}: missing release libkoe_host_api.a archive link setting')
    if re.search(r'"-L[^"]*/target/', clean):
        errs.append(f'{label}: must not pass -L search path into cargo target/')
    target_chunks = re.split(r'\.(?:executableTarget|testTarget|target)\s*\(', clean)[1:]
    target_map: dict[str, str] = {}
    for chunk in target_chunks:
        if nm := re.match(r'\s*name\s*:\s*"([^"]+)"', chunk):
            target_map[nm.group(1)] = chunk
    for target in required_targets:
        chunk = target_map.get(target)
        if chunk is None or not re.search(r'\blinkerSettings\s*:\s*hostApiLinkerSettings\b', chunk):
            errs.append(f'{label}: target {target!r} must attach hostApiLinkerSettings')
    return errs


class ReleaseMetadataGuardsTest(unittest.TestCase):
    def test_cross_platform_version_build_and_macos_info_plist_lockstep(self) -> None:
        ws_toml = tomllib.loads((REPO_ROOT / 'Cargo.toml').read_text(encoding='utf-8'))
        expected_version = ws_toml['workspace']['package']['version']
        engine_toml = tomllib.loads((REPO_ROOT / 'crates/koe-engine/Cargo.toml').read_text(encoding='utf-8'))
        engine_pkg_ver = engine_toml['package']['version']
        engine_version = expected_version if engine_pkg_ver == {'workspace': True} else engine_pkg_ver
        self.assertEqual(engine_version, expected_version)

        expected_build = _extract('crates/koe-engine/src/version.rs', r'KOE_APP_BUILD:\s*&str\s*=\s*"([^"]+)"')
        android_models = (
            'platforms/android/gradle-app/app/src/main/java/com/semanticcraft/koe/core/HostDeviceAndCaptureModels.kt'
        )
        swift_snap = 'platforms/apple-shared/Sources/KoeAppleCore/AppUpdateSnapshot.swift'

        self.assertEqual(_extract('platforms/ios/project.yml', r'MARKETING_VERSION:\s*"([^"]+)"'), expected_version)
        self.assertEqual(_extract('platforms/ios/project.yml', r'CURRENT_PROJECT_VERSION:\s*"([^"]+)"'), expected_build)
        self.assertEqual(
            _extract('platforms/android/gradle-app/app/build.gradle.kts', r'versionName\s*=\s*"([^"]+)"'),
            expected_version,
        )
        self.assertEqual(
            _extract('platforms/android/gradle-app/app/build.gradle.kts', r'versionCode\s*=\s*(\d+)'),
            expected_build,
        )
        self.assertEqual(_extract(android_models, r'DEFAULT_VERSION\s*=\s*"([^"]+)"'), expected_version)
        self.assertEqual(_extract(android_models, r'DEFAULT_BUILD\s*=\s*"([^"]+)"'), expected_build)
        self.assertEqual(_extract(swift_snap, r'defaultVersion\s*=\s*"([^"]+)"'), expected_version)
        self.assertEqual(_extract(swift_snap, r'defaultBuild\s*=\s*"([^"]+)"'), expected_build)
        _extract('platforms/ios/project.yml', r'(ASSETCATALOG_COMPILER_APPICON_NAME:\s*AppIcon\b)')

        proc = subprocess.run(
            ['bash', str(REPO_ROOT / 'scripts/install-macos.sh'), '--dump-info-plist'],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        plist = plistlib.loads(proc.stdout.encode('utf-8'))
        self.assertEqual(plist.get('CFBundleShortVersionString'), expected_version)
        self.assertEqual(plist.get('CFBundleVersion'), expected_build)
        self.assertEqual(plist.get('CFBundleIconFile'), 'AppIcon')
        self.assertEqual(plist.get('CFBundleIconName'), 'AppIcon')
        self.assertNotIn('CFBundleIcons', plist)
        for key in REQUIRED_MACOS_USAGE_KEYS:
            val = plist.get(key)
            self.assertTrue(isinstance(val, str) and val.strip(), f'missing macOS Info.plist key {key}')
        for key in REMOVED_MACOS_USAGE_KEYS:
            self.assertNotIn(key, plist, f'unused privacy key must not be present: {key}')

        icon_dir = REPO_ROOT / 'assets/artwork/AppIcon.icon'
        icon_data = json.loads((icon_dir / 'icon.json').read_text(encoding='utf-8'))
        layers = [
            layer['image-name']
            for group in icon_data.get('groups', [])
            for layer in group.get('layers', [])
            if 'image-name' in layer
        ]
        self.assertTrue(layers, 'AppIcon.icon/icon.json must declare layer assets')
        for image_name in layers:
            self.assertTrue((icon_dir / 'Assets' / image_name).is_file(), f'missing Icon Composer asset: {image_name}')

    def test_ios_info_plist_and_app_icon_contract(self) -> None:
        info_plist = REPO_ROOT / 'platforms/ios/App/Info.plist'
        self.assertTrue(info_plist.is_file(), f'missing {info_plist}')
        plist = plistlib.loads(info_plist.read_bytes())
        self.assertEqual(plist.get('CFBundleDisplayName'), 'Koe')
        self.assertIn('UILaunchScreen', plist)
        for key in IOS_REQUIRED_USAGE_KEYS:
            val = plist.get(key)
            self.assertTrue(isinstance(val, str) and val.strip(), f'iOS Info.plist {key} must be non-empty string')
        bg_modes = plist.get('UIBackgroundModes', [])
        self.assertIn('bluetooth-central', bg_modes)
        self.assertIn('audio', bg_modes)
        self.assertIs(
            plist.get('ITSAppUsesNonExemptEncryption'),
            False,
            'platforms/ios/App/Info.plist must declare ITSAppUsesNonExemptEncryption=false',
        )

        ios_assets = REPO_ROOT / 'platforms/ios/App/Assets.xcassets'
        ios_iconset = ios_assets / 'AppIcon.appiconset'
        self.assertTrue((ios_assets / 'Contents.json').is_file(), 'missing Assets.xcassets/Contents.json')
        ios_contents = json.loads((ios_iconset / 'Contents.json').read_text(encoding='utf-8'))
        entries = {entry.get('filename'): entry for entry in ios_contents.get('images', [])}
        for filename, luminosity in (('AppIcon.png', None), ('AppIcon-Dark.png', 'dark'), ('AppIcon-Tinted.png', 'tinted')):
            png_path = ios_iconset / filename
            self.assertTrue(png_path.is_file(), f'missing iOS AppIcon asset: {png_path}')
            raw = png_path.read_bytes()
            self.assertGreaterEqual(len(raw), 26, f'iOS {filename} truncated')
            self.assertEqual(raw[:8], PNG_SIGNATURE, f'invalid PNG signature: {png_path}')
            entry = entries.get(filename)
            self.assertIsNotNone(entry, f'missing Contents.json entry for {filename}')
            assert entry is not None
            self.assertEqual(entry.get('idiom'), 'universal')
            self.assertEqual(entry.get('platform'), 'ios')
            self.assertEqual(entry.get('size'), '1024x1024')
            if luminosity is None:
                self.assertNotIn('appearances', entry)
            else:
                self.assertEqual(entry.get('appearances'), [{'appearance': 'luminosity', 'value': luminosity}])

    def test_android_launcher_icon_metadata_and_png_headers(self) -> None:
        android_res = REPO_ROOT / 'platforms/android/gradle-app/app/src/main/res'
        android_ns = '{http://schemas.android.com/apk/res/android}'
        for obsolete in ('ic_launcher_foreground.xml', 'ic_launcher_background.xml'):
            self.assertFalse((android_res / 'drawable' / obsolete).exists(), f'obsolete placeholder exists: {obsolete}')

        colors_root = ET.parse(android_res / 'values/colors.xml').getroot()
        colors = {el.attrib.get('name'): (el.text or '').strip().upper() for el in colors_root.findall('color')}
        self.assertEqual(colors.get('ic_launcher_background'), '#1A1B1F')

        for launcher_name in ('ic_launcher.xml', 'ic_launcher_round.xml'):
            root = ET.parse(android_res / 'mipmap-anydpi' / launcher_name).getroot()
            self.assertEqual(root.tag, 'adaptive-icon')
            for tag, expected_ref in (
                ('background', '@color/ic_launcher_background'),
                ('foreground', '@mipmap/ic_launcher_foreground'),
                ('monochrome', '@mipmap/ic_launcher_monochrome'),
            ):
                node = root.find(tag)
                self.assertIsNotNone(node, f'missing <{tag}> in {launcher_name}')
                assert node is not None
                self.assertEqual(node.attrib.get(f'{android_ns}drawable'), expected_ref)

        for density, expected_px in ANDROID_ICON_DENSITIES:
            for layer in ('ic_launcher_foreground.png', 'ic_launcher_monochrome.png'):
                png_path = android_res / f'mipmap-{density}' / layer
                with self.subTest(density=density, layer=layer):
                    self.assertTrue(png_path.is_file(), f'missing Android icon asset: {png_path}')
                    header = png_path.read_bytes()[:26]
                    self.assertEqual(len(header), 26, f'truncated PNG header: {png_path}')
                    self.assertEqual(header[:8], PNG_SIGNATURE, f'invalid PNG signature: {png_path}')
                    width, height, bit_depth, color_type = struct.unpack('>IIBB', header[16:26])
                    self.assertEqual((width, height), (expected_px, expected_px))
                    self.assertEqual(bit_depth, 8)
                    self.assertEqual(color_type, 6, f'adaptive icon layer must be RGBA: {png_path}')

    def test_macos_release_entitlements_dji_usb_and_read_only_volumes(self) -> None:
        entitlement_file = REPO_ROOT / 'platforms/macos/Release.entitlements'
        entitlements = plistlib.loads(entitlement_file.read_bytes())
        prefix = 'com.apple.security.temporary-exception.files.absolute-path.'
        self.assertIs(entitlements.get('com.apple.security.app-sandbox'), True)
        self.assertIs(entitlements.get('com.apple.security.device.usb'), True)
        self.assertEqual(entitlements.get(prefix + 'read-only'), ['/Volumes/'])
        writable = [Path(p) for p in entitlements.get(prefix + 'read-write', [])]
        self.assertFalse(any(p.is_relative_to('/Volumes') or Path('/Volumes').is_relative_to(p) for p in writable))

    def test_swiftpm_manifests_link_static_host_api_archive(self) -> None:
        checks = (
            (REPO_ROOT / 'platforms/macos/Package.swift', ('Koe', 'KoeMacHostTests')),
            (REPO_ROOT / 'platforms/apple-shared/Package.swift', ('KoeAppleCoreTests', 'KoeMacUITests')),
        )
        errs: list[str] = []
        for path, targets in checks:
            errs.extend(_validate_swiftpm_static_link(path.read_text(encoding='utf-8'), str(path.relative_to(REPO_ROOT)), targets))
        self.assertEqual(errs, [], '\n'.join(errs))

    def test_mobile_and_lib_scripts_have_no_hardcoded_users_paths(self) -> None:
        scripts = sorted((REPO_ROOT / 'platforms/android').glob('*.sh'))
        scripts += sorted((REPO_ROOT / 'platforms/android/tests/jni').glob('*.sh'))
        scripts += sorted((REPO_ROOT / 'platforms/ios').glob('*.sh'))
        scripts += sorted((REPO_ROOT / 'scripts/lib').glob('*.sh'))
        self.assertGreaterEqual(len(scripts), 4)
        pattern = re.compile(r'/Users/')
        for script in scripts:
            self.assertIsNone(
                pattern.search(script.read_text(encoding='utf-8')),
                f'hardcoded /Users/ path found in {script.relative_to(REPO_ROOT)}',
            )


if __name__ == '__main__':
    unittest.main()
