#![allow(clippy::unwrap_used)]

use koe_engine::wav::{parse_pcm_wave, pcm16_wave_to_mono_16khz, ImportedWave, OpusWave};
use std::io::Cursor;

#[test]
fn stream_inspects_and_converts_pcm24_stereo_with_odd_metadata() {
    let mut bytes = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0x\0fmt \x10\0\0\0".to_vec();
    bytes.extend([1, 0, 2, 0]);
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend(288_000u32.to_le_bytes());
    bytes.extend([6, 0, 24, 0]);
    bytes.extend(b"data");
    bytes.extend(288_000u32.to_le_bytes());
    bytes.extend([0, 0, 0x40, 0, 0, 0xc0].repeat(48_000));
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    let mut reader = Cursor::new(&bytes);
    let wave = ImportedWave::inspect(&mut reader, bytes.len() as u64).unwrap();
    assert_eq!(wave.duration_ms(), 1000);
    assert!(!wave.is_pcm16());
    let mut output = Vec::new();
    wave.write_pcm16(&mut reader, &mut output).unwrap();
    let pcm = parse_pcm_wave(&output).unwrap();
    assert_eq!(pcm.channels, 2);
    assert_eq!(pcm.sample_rate, 48_000);
    assert_eq!(pcm.samples, [0, 0x40, 0, 0xc0].repeat(48_000));

    for (offset, value) in [(30, 2), (44, 8), (46, 0xff)] {
        // Mutate encoding, bits or the data chunk name.
        let mut invalid = bytes.clone();
        invalid[offset] = value;
        assert!(ImportedWave::inspect(&mut Cursor::new(&invalid), invalid.len() as u64).is_err());
    }
    assert!(ImportedWave::inspect(
        &mut Cursor::new(&bytes[..bytes.len() - 1]),
        bytes.len() as u64 - 1
    )
    .is_err());
}

#[test]
fn stream_resamples_like_existing_pcm_wave_including_upsampling() {
    for rate in [8_000, 16_000, 44_100, 48_000, 96_000] {
        let samples: Vec<u8> = (0..80_003i32)
            .flat_map(|i| (i.wrapping_mul(7919) as i16).to_le_bytes())
            .collect();
        let mut wave = OpusWave::wav_header_with_rate(samples.len() as u32, rate).to_vec();
        wave.extend(samples);
        let expected = parse_pcm_wave(&wave).unwrap().mono_16khz();
        let actual = pcm16_wave_to_mono_16khz(&mut Cursor::new(&wave), wave.len() as u64).unwrap();
        assert_eq!(actual, expected);
    }
}

fn dji_header_inclusive_bwf(bits: u16, encoding: u16, payload: &[u8]) -> Vec<u8> {
    let sample_rate = 48_000u32;
    let channels = 1u16;
    let align = channels * bits / 8;
    let byte_rate = sample_rate * u32::from(align);
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
    bytes.extend(encoding.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(sample_rate.to_le_bytes());
    bytes.extend(byte_rate.to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    for (tag, len) in [
        (*b"bext", 602usize),
        (*b"iXML", 998),
        (*b"cue ", 28),
        (*b"PAD ", 31_072),
    ] {
        bytes.extend(tag);
        bytes.extend((len as u32).to_le_bytes());
        bytes.resize(bytes.len() + len, 0);
    }
    assert_eq!(bytes.len(), 32_768);
    bytes.extend(b"data");
    // DJI Mic Mini 2S firmware writes header-inclusive lengths (+8) into both RIFF and data.
    bytes.extend(((payload.len() + 8) as u32).to_le_bytes());
    bytes.extend(payload);
    let total_len = bytes.len() as u32;
    bytes[4..8].copy_from_slice(&total_len.to_le_bytes());
    bytes
}

#[test]
fn accepts_dji_header_inclusive_pcm24_and_float32_bwf_without_loosening_truncation() {
    let pcm24_payload = [0x00, 0x00, 0x40, 0x00, 0x00, 0xc0].repeat(24_000);
    let dji_pcm24 = dji_header_inclusive_bwf(24, 1, &pcm24_payload);
    let mut reader = Cursor::new(&dji_pcm24);
    let wave = ImportedWave::inspect(&mut reader, dji_pcm24.len() as u64).unwrap();
    assert_eq!(wave.duration_ms(), 1_000);
    let mut out = Vec::new();
    wave.write_pcm16(&mut reader, &mut out).unwrap();
    let pcm = parse_pcm_wave(&out).unwrap();
    assert_eq!(pcm.sample_rate, 48_000);
    assert_eq!(pcm.channels, 1);
    assert_eq!(pcm.samples, [0x00, 0x40, 0x00, 0xc0].repeat(24_000));

    let float32_payload: Vec<u8> = [0.5f32, -0.5f32]
        .iter()
        .cycle()
        .take(48_000)
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let dji_f32 = dji_header_inclusive_bwf(32, 3, &float32_payload);
    let mut reader = Cursor::new(&dji_f32);
    let wave = ImportedWave::inspect(&mut reader, dji_f32.len() as u64).unwrap();
    assert_eq!(wave.duration_ms(), 1_000);

    // Real truncation on DJI BWF or mismatched data length must still be rejected.
    assert!(ImportedWave::inspect(
        &mut Cursor::new(&dji_pcm24[..dji_pcm24.len() - 1]),
        dji_pcm24.len() as u64 - 1
    )
    .is_err());

    let mut bad_data = dji_pcm24.clone();
    let extra = (pcm24_payload.len() + 16) as u32;
    bad_data[32_772..32_776].copy_from_slice(&extra.to_le_bytes());
    assert!(ImportedWave::inspect(&mut Cursor::new(&bad_data), bad_data.len() as u64).is_err());

    let mut normal_riff_bad_data = dji_pcm24.clone();
    let standard_riff = (normal_riff_bad_data.len() - 8) as u32;
    normal_riff_bad_data[4..8].copy_from_slice(&standard_riff.to_le_bytes());
    assert!(ImportedWave::inspect(
        &mut Cursor::new(&normal_riff_bad_data),
        normal_riff_bad_data.len() as u64
    )
    .is_err());

    // A plain PCM16 WAV truncated by exactly 8 bytes must remain rejected.
    let mut plain = OpusWave::wav_header(64).to_vec();
    plain.extend(vec![0u8; 64]);
    let truncated_by_8 = &plain[..plain.len() - 8];
    assert!(ImportedWave::inspect(
        &mut Cursor::new(truncated_by_8),
        truncated_by_8.len() as u64
    )
    .is_err());
}
