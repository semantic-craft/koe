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
