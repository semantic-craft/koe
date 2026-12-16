#!/usr/bin/env python3
"""Offline reproducible evaluation harness for AllDayVadSegmenter.

Evaluates:
1. Optional real Soundcore Work `.opus` recordings (read-only via ffmpeg pipe, never mutates input files).
2. Deterministic synthetic acoustic scenarios (quiet study, sparse reading, noisy room,
   ambient step-up during speech, noise drop before soft speech, continuous speech hard-cap).
"""
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
import re
import struct
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parent.parent
SAMPLE_RATE = 16_000


def build_vad_eval(release: bool) -> Path:
    cmd = ["cargo", "build", "-p", "koe-engine", "--example", "vad_eval", "--message-format=json"]
    if release:
        cmd.append("--release")
    proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=True)
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (
            msg.get("reason") == "compiler-artifact"
            and msg.get("target", {}).get("name") == "vad_eval"
            and msg.get("executable")
        ):
            return Path(msg["executable"])
    profile = "release" if release else "debug"
    return REPO_ROOT / "target" / profile / "examples" / "vad_eval"


def run_vad_eval(binary: Path, pcm16_le: bytes) -> dict:
    proc = subprocess.run(
        [str(binary)],
        input=pcm16_le,
        capture_output=True,
        check=True,
    )
    return json.loads(proc.stdout.decode("utf-8"))


def decode_opus_to_pcm16(path: Path) -> bytes:
    proc = subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-i",
            str(path),
            "-f",
            "s16le",
            "-ac",
            "1",
            "-ar",
            str(SAMPLE_RATE),
            "-",
        ],
        capture_output=True,
        check=True,
    )
    return proc.stdout


def lcg_bandlimited_noise(num_samples: int, rms_target: float, seed: int = 12345) -> list[float]:
    """Deterministic 2-pole colored room noise (~1000-1800 Hz ZCR, matching Soundcore Work ambient)."""
    state = seed & 0xFFFFFFFF
    lp1 = 0.0
    lp2 = 0.0
    raw = [0.0] * num_samples
    for i in range(num_samples):
        state = (state * 1_664_525 + 1_013_904_223) & 0xFFFFFFFF
        white = ((state >> 16) / 32_768.0) - 1.0
        lp1 = 0.84 * lp1 + 0.16 * white
        lp2 = 0.84 * lp2 + 0.16 * lp1
        raw[i] = lp2
    sq_mean = sum(x * x for x in raw) / max(1, num_samples)
    scale = rms_target / math.sqrt(max(sq_mean, 1e-12))
    return [x * scale for x in raw]


def speech_burst(num_samples: int, rms_target: float, f0: float = 180.0) -> list[float]:
    """Deterministic harmonic speech-like envelope with syllabic modulation (~4 Hz)."""
    out = [0.0] * num_samples
    for i in range(num_samples):
        t = i / SAMPLE_RATE
        syllable = 0.35 + 0.65 * max(0.0, math.sin(2.0 * math.pi * 3.8 * t))
        carrier = (
            0.55 * math.sin(2.0 * math.pi * f0 * t)
            + 0.30 * math.sin(2.0 * math.pi * (f0 * 2.1) * t)
            + 0.15 * math.sin(2.0 * math.pi * (f0 * 3.4) * t)
        )
        out[i] = syllable * carrier
    sq_mean = sum(x * x for x in out) / max(1, num_samples)
    scale = rms_target / math.sqrt(max(sq_mean, 1e-12))
    return [x * scale for x in out]


def floats_to_pcm16_le(samples: list[float]) -> bytes:
    ints = [max(-32768, min(32767, int(round(x * 32768.0)))) for x in samples]
    return struct.pack(f"<{len(ints)}h", *ints)


def overlay(base: list[float], start_sec: float, burst: list[float]) -> None:
    offset = int(round(start_sec * SAMPLE_RATE))
    for i, val in enumerate(burst):
        idx = offset + i
        if idx < len(base):
            base[idx] += val


def build_synthetic_scenarios() -> list[tuple[str, bytes]]:
    scenarios: list[tuple[str, bytes]] = []

    # 1. Quiet study ambient only (RMS 0.0055, ZCR in speech band) for 240s.
    quiet = lcg_bandlimited_noise(240 * SAMPLE_RATE, 0.0055, seed=101)
    scenarios.append(("synth_quiet_study_240s", floats_to_pcm16_le(quiet)))

    # 2. Sparse reading in study (RMS 0.0055) with 6 bursts across 360s.
    sparse = lcg_bandlimited_noise(360 * SAMPLE_RATE, 0.0055, seed=202)
    for start_s, dur_s, rms in [
        (15, 10, 0.055),
        (70, 12, 0.045),
        (115, 8, 0.060),
        (185, 14, 0.050),
        (250, 10, 0.040),
        (315, 9, 0.055),
    ]:
        overlay(sparse, start_s, speech_burst(dur_s * SAMPLE_RATE, rms))
    scenarios.append(("synth_sparse_reading_360s", floats_to_pcm16_le(sparse)))

    # 3. Noisy cafe/street (RMS 0.020) with speech bursts (RMS 0.095) across 260s.
    noisy = lcg_bandlimited_noise(260 * SAMPLE_RATE, 0.020, seed=303)
    for start_s, dur_s in [(10, 15), (65, 20), (118, 12), (175, 18), (225, 10)]:
        overlay(noisy, start_s, speech_burst(dur_s * SAMPLE_RATE, 0.095, f0=210.0))
    scenarios.append(("synth_noisy_cafe_260s", floats_to_pcm16_le(noisy)))

    # 4. Ambient step-up while speaking: quiet (0.001) -> speech -> sudden AC/street noise (0.008) with no speech.
    step_up = lcg_bandlimited_noise(10 * SAMPLE_RATE, 0.001, seed=404)
    step_mid = lcg_bandlimited_noise(20 * SAMPLE_RATE, 0.008, seed=405)
    overlay(step_mid, 0, speech_burst(10 * SAMPLE_RATE, 0.060))
    step_tail = lcg_bandlimited_noise(150 * SAMPLE_RATE, 0.008, seed=406)
    scenarios.append(("synth_ambient_step_up_180s", floats_to_pcm16_le(step_up + step_mid + step_tail)))

    # 5. Loud noise (0.025) for 20s -> drops to quiet (0.003) -> soft speech (0.014) at 40s and 125s.
    drop_head = lcg_bandlimited_noise(20 * SAMPLE_RATE, 0.025, seed=505)
    drop_body = lcg_bandlimited_noise(150 * SAMPLE_RATE, 0.003, seed=506)
    overlay(drop_body, 20, speech_burst(8 * SAMPLE_RATE, 0.014))
    overlay(drop_body, 105, speech_burst(8 * SAMPLE_RATE, 0.014))
    scenarios.append(("synth_noise_drop_soft_speech_170s", floats_to_pcm16_le(drop_head + drop_body)))

    # 6. Continuous speech for 320s: must hit 300s hard cap once.
    cont = lcg_bandlimited_noise(320 * SAMPLE_RATE, 0.005, seed=606)
    overlay(cont, 0, speech_burst(320 * SAMPLE_RATE, 0.070))
    scenarios.append(("synth_continuous_speech_320s", floats_to_pcm16_le(cont)))

    return scenarios


def opus_sort_key(path: Path) -> tuple[int, str]:
    match = re.search(r"-(\d+)-[0-9a-f]+\.opus$", path.name)
    return (int(match.group(1)) if match else 10**9, path.name)


def format_cuts(cuts: list[dict]) -> str:
    if not cuts:
        return "-"
    return ", ".join(f"{c['at_ms']/1000:.1f}s({c['seg_ms']/1000:.1f}s,{c['reason']})" for c in cuts)


def print_row(name: str, res: dict) -> None:
    first_s = "-" if res["first_speech_ms"] is None else f"{res['first_speech_ms']/1000:.2f}s"
    print(
        f"{name:<34} "
        f"{res['duration_ms']/1000:6.1f}s  "
        f"{res['hp_rms_p50']:7.4f}  "
        f"{res['hp_rms_p90']:7.4f}  "
        f"{res['floor_final']:7.4f}  "
        f"{res['speech_pct']:5.1f}%  "
        f"{first_s:>7}  "
        f"{res['max_speech_streak_ms']/1000:6.1f}s  "
        f"{res['squeeze_reduction_pct']:5.1f}%  "
        f"{format_cuts(res['cuts'])}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Evaluate AllDayVadSegmenter on real and synthetic audio.")
    parser.add_argument("--audio-dir", type=Path, default=None, help="Directory containing bean-*.opus files (read-only).")
    parser.add_argument("--glob", default="bean-1797326384-*.opus", help="Glob pattern for real .opus files.")
    parser.add_argument("--json-out", type=Path, default=None, help="Optional path to save full JSON metrics.")
    parser.add_argument("--debug", action="store_true", help="Build debug instead of release vad_eval.")
    args = parser.parse_args()

    binary = build_vad_eval(release=not args.debug)
    report: dict[str, dict] = {}

    header = (
        f"{'Scenario':<34} {'Dur':>7}  {'hp_p50':>7}  {'hp_p90':>7}  {'floor':>7}  "
        f"{'Speech':>6}  {'1stSp':>7}  {'MaxStk':>7}  {'Sqz%':>6}  Cuts"
    )
    print(header)
    print("-" * len(header))

    if args.audio_dir and args.audio_dir.is_dir():
        opus_files = sorted(args.audio_dir.glob(args.glob), key=opus_sort_key)
        concat_pcm = bytearray()
        for path in opus_files:
            pcm = decode_opus_to_pcm16(path)
            concat_pcm.extend(pcm)
            res = run_vad_eval(binary, pcm)
            label = re.sub(r"-[0-9a-f]+\.opus$", "", path.name)
            report[label] = res
            print_row(label, res)
        if concat_pcm:
            res = run_vad_eval(binary, bytes(concat_pcm))
            concat_label = f"real_concat_{len(opus_files)}_stream"
            report[concat_label] = res
            print("-" * len(header))
            print_row(concat_label, res)
        print("-" * len(header))

    for name, pcm in build_synthetic_scenarios():
        res = run_vad_eval(binary, pcm)
        report[name] = res
        print_row(name, res)

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
