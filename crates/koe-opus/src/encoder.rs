//! Safe `OpusStreamEncoder` adapter over `libopus` (`opus_encoder_create`,
//! `opus_encode`, `opus_encoder_ctl`, `opus_encoder_destroy`).

use std::ffi::c_int;

use audiopus_sys::{
    opus_encode, opus_encoder_create, opus_encoder_ctl, opus_encoder_destroy, opus_int32,
    OpusEncoder, OPUS_APPLICATION_VOIP, OPUS_GET_LOOKAHEAD_REQUEST, OPUS_OK, OPUS_RESET_STATE,
    OPUS_SET_BITRATE_REQUEST, OPUS_SET_DTX_REQUEST, OPUS_SET_SIGNAL_REQUEST, OPUS_SET_VBR_REQUEST,
    OPUS_SIGNAL_VOICE,
};
use koe_engine::ogg_opus::OpusStreamEncoder;
use koe_engine::wav::OpusWave;

use crate::{checked_sample_rate_ffi, OpusError};

/// Default mono voice bitrate in bits per second (`32_000` bps).
pub const DEFAULT_VOICE_BITRATE_BPS: u32 = 32_000;

/// Minimum supported mono voice bitrate in bits per second (`24_000` bps).
pub const MIN_VOICE_BITRATE_BPS: u32 = 24_000;

/// Maximum supported mono voice bitrate in bits per second (`64_000` bps).
pub const MAX_VOICE_BITRATE_BPS: u32 = 64_000;

const MAX_OPUS_PACKET_BYTES: usize = 4_000;

fn checked_frame_samples(sample_rate: u32) -> Result<usize, OpusError> {
    let samples = usize::try_from(sample_rate / 50).map_err(|_| OpusError::IntegerOverflow)?;
    if samples == 0 {
        return Err(OpusError::InvalidSampleRate(sample_rate));
    }
    c_int::try_from(samples).map_err(|_| OpusError::IntegerOverflow)?;
    Ok(samples)
}

fn checked_bitrate(bitrate_bps: u32) -> Result<opus_int32, OpusError> {
    if !(MIN_VOICE_BITRATE_BPS..=MAX_VOICE_BITRATE_BPS).contains(&bitrate_bps) {
        return Err(OpusError::InvalidBitrate(bitrate_bps));
    }
    opus_int32::try_from(bitrate_bps).map_err(|_| OpusError::IntegerOverflow)
}

/// Stateful mono `libopus` voice encoder (`OPUS_APPLICATION_VOIP`, `OPUS_SIGNAL_VOICE`,
/// VBR + DTX enabled) implementing [`OpusStreamEncoder`].
///
/// `LibOpusEncoder` is `Send` (uniquely owns its `OpusEncoder*`), but intentionally `!Sync`:
///
/// ```compile_fail
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<koe_opus::LibOpusEncoder>();
/// ```
pub struct LibOpusEncoder {
    raw: *mut OpusEncoder,
    sample_rate: u32,
    frame_samples: usize,
    bitrate_bps: u32,
    lookahead_48k: u16,
    scratch_out: Vec<u8>,
}

// SAFETY: LibOpusEncoder uniquely owns its heap-allocated OpusEncoder* and mutates it only via &mut self.
#[allow(unsafe_code)]
unsafe impl Send for LibOpusEncoder {}

impl LibOpusEncoder {
    /// Allocates a mono voice encoder at `sample_rate` Hz using [`DEFAULT_VOICE_BITRATE_BPS`].
    pub fn try_new(sample_rate: u32) -> Result<Self, OpusError> {
        Self::try_new_with_bitrate(sample_rate, DEFAULT_VOICE_BITRATE_BPS)
    }

    /// Allocates a mono voice encoder at `sample_rate` Hz and `bitrate_bps` (`24_000..=64_000`).
    pub fn try_new_with_bitrate(sample_rate: u32, bitrate_bps: u32) -> Result<Self, OpusError> {
        if !OpusWave::is_valid_sample_rate(sample_rate) {
            return Err(OpusError::InvalidSampleRate(sample_rate));
        }
        let fs = checked_sample_rate_ffi(sample_rate)?;
        let frame_samples = checked_frame_samples(sample_rate)?;
        let bitrate_ffi = checked_bitrate(bitrate_bps)?;
        let mut err: c_int = 0;
        // SAFETY: fs was validated against OpusWave::is_valid_sample_rate, channels is 1, application is OPUS_APPLICATION_VOIP, and err is a valid stack out-pointer.
        #[allow(unsafe_code)]
        let raw = unsafe { opus_encoder_create(fs, 1, OPUS_APPLICATION_VOIP, &mut err) };
        if raw.is_null() || err != OPUS_OK {
            return Err(OpusError::EncoderInitFailed(err));
        }
        let mut encoder = Self {
            raw,
            sample_rate,
            frame_samples,
            bitrate_bps,
            lookahead_48k: 0,
            scratch_out: vec![0u8; MAX_OPUS_PACKET_BYTES],
        };
        encoder.set_ctl(OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE)?;
        encoder.set_ctl(OPUS_SET_BITRATE_REQUEST, bitrate_ffi)?;
        encoder.set_ctl(OPUS_SET_VBR_REQUEST, 1)?;
        encoder.set_ctl(OPUS_SET_DTX_REQUEST, 1)?;
        encoder.lookahead_48k = encoder.lookahead_samples()?;
        Ok(encoder)
    }

    /// Allocates a mono voice encoder at `sample_rate` Hz using [`DEFAULT_VOICE_BITRATE_BPS`].
    #[must_use]
    pub fn new(sample_rate: u32) -> Option<Self> {
        Self::try_new(sample_rate).ok()
    }

    /// Configured input PCM sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Number of mono PCM16 samples required per 20 ms frame (`sample_rate / 50`).
    #[must_use]
    pub const fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// Configured target voice bitrate in bits per second.
    #[must_use]
    pub const fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    fn set_ctl(&mut self, request: c_int, value: opus_int32) -> Result<(), OpusError> {
        // SAFETY: self.raw is a valid uniquely owned OpusEncoder*, and every setter CTL invoked here expects a single opus_int32 argument.
        #[allow(unsafe_code)]
        let code = unsafe { opus_encoder_ctl(self.raw, request, value) };
        if code != OPUS_OK {
            return Err(OpusError::EncoderCtlFailed(code));
        }
        Ok(())
    }

    /// Queries `OPUS_GET_LOOKAHEAD` and scales the delay to 48 kHz for RFC 7845 `OpusHead.pre_skip`.
    pub fn lookahead_samples(&self) -> Result<u16, OpusError> {
        let mut lookahead: opus_int32 = 0;
        // SAFETY: self.raw is a valid initialized OpusEncoder*, and OPUS_GET_LOOKAHEAD_REQUEST writes one opus_int32 into the valid stack pointer.
        #[allow(unsafe_code)]
        let code = unsafe {
            opus_encoder_ctl(
                self.raw,
                OPUS_GET_LOOKAHEAD_REQUEST,
                &mut lookahead as *mut opus_int32,
            )
        };
        if code != OPUS_OK {
            return Err(OpusError::EncoderCtlFailed(code));
        }
        let at_fs = u32::try_from(lookahead).map_err(|_| OpusError::IntegerOverflow)?;
        let scaled_48k = at_fs
            .checked_mul(48_000 / self.sample_rate)
            .ok_or(OpusError::IntegerOverflow)?;
        u16::try_from(scaled_48k).map_err(|_| OpusError::IntegerOverflow)
    }

    /// Encodes one 20 ms mono PCM16 frame, replacing `out` with the encoded packet bytes.
    pub fn encode_frame(&mut self, pcm: &[i16], out: &mut Vec<u8>) -> Result<usize, OpusError> {
        if pcm.len() != self.frame_samples {
            return Err(OpusError::InvalidFrameSize {
                expected: self.frame_samples,
                actual: pcm.len(),
            });
        }
        let frame_size =
            c_int::try_from(self.frame_samples).map_err(|_| OpusError::IntegerOverflow)?;
        let max_data_bytes = opus_int32::try_from(self.scratch_out.len())
            .map_err(|_| OpusError::IntegerOverflow)?;
        // SAFETY: self.raw is a valid initialized OpusEncoder*, pcm holds frame_size mono samples, and scratch_out has capacity max_data_bytes.
        #[allow(unsafe_code)]
        let encoded = unsafe {
            opus_encode(
                self.raw,
                pcm.as_ptr(),
                frame_size,
                self.scratch_out.as_mut_ptr(),
                max_data_bytes,
            )
        };
        if encoded <= 0 {
            return Err(OpusError::EncodeFailed(encoded));
        }
        let len = usize::try_from(encoded).map_err(|_| OpusError::IntegerOverflow)?;
        if len > self.scratch_out.len() {
            return Err(OpusError::InvalidEncodedPacketLength {
                encoded: len,
                capacity: self.scratch_out.len(),
            });
        }
        out.clear();
        out.extend_from_slice(&self.scratch_out[..len]);
        Ok(len)
    }

    /// Resets internal encoder state without reallocating.
    pub fn reset(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: self.raw is a valid uniquely owned OpusEncoder* initialized by opus_encoder_create.
            #[allow(unsafe_code)]
            unsafe {
                let _ = opus_encoder_ctl(self.raw, OPUS_RESET_STATE);
            }
        }
    }
}

impl Drop for LibOpusEncoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: self.raw is non-null, uniquely owned by self, and nulled immediately after destroy.
            #[allow(unsafe_code)]
            unsafe {
                opus_encoder_destroy(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

impl OpusStreamEncoder for LibOpusEncoder {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    fn lookahead_samples_48k(&self) -> u16 {
        self.lookahead_48k
    }

    fn encode_frame(&mut self, pcm: &[i16], out_packet: &mut Vec<u8>) -> Result<usize, String> {
        LibOpusEncoder::encode_frame(self, pcm, out_packet).map_err(|e| e.to_string())
    }
}

/// Constructs a boxed [`LibOpusEncoder`] for `sample_rate` using [`DEFAULT_VOICE_BITRATE_BPS`].
pub fn create_libopus_encoder(sample_rate: u32) -> Option<Box<dyn OpusStreamEncoder>> {
    LibOpusEncoder::new(sample_rate).map(|enc| -> Box<dyn OpusStreamEncoder> { Box::new(enc) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{create_libopus_decoder, LibOpusDecoder};
    use koe_engine::ogg_opus::{encode_pcm16_to_ogg_opus, inspect_ogg_opus};
    use koe_engine::wav::OpusWave;
    use std::io::Cursor;

    fn assert_send<T: Send>() {}

    fn synthetic_voice_signal(sample_rate: u32, seconds: usize) -> Vec<i16> {
        let total = (sample_rate as usize) * seconds;
        let mut pcm = Vec::with_capacity(total);
        let dt = 1.0 / f64::from(sample_rate);
        let mut phase = 0.0_f64;
        for i in 0..total {
            let t = (i as f64) * dt;
            let cycle_pos = t % 2.0;
            let sample = if cycle_pos < 0.7 {
                let env = (std::f64::consts::PI * cycle_pos / 0.7).sin();
                let f0 = 180.0 + 35.0 * (2.0 * std::f64::consts::PI * 1.5 * t).sin();
                phase += 2.0 * std::f64::consts::PI * f0 * dt;
                let sig =
                    0.55 * phase.sin() + 0.30 * (2.0 * phase).sin() + 0.15 * (3.0 * phase).sin();
                (sig * env * 14_000.0).round() as i16
            } else {
                phase = 0.0;
                0i16
            };
            pcm.push(sample);
        }
        pcm
    }

    fn best_normalized_correlation(reference: &[i16], decoded: &[i16], approx_lag: usize) -> f64 {
        let min_lag = approx_lag.saturating_sub(64);
        let max_lag = (approx_lag + 64).min(decoded.len().saturating_sub(1));
        let mut best = f64::NEG_INFINITY;
        for lag in min_lag..=max_lag {
            let len = reference.len().min(decoded.len().saturating_sub(lag));
            if len == 0 {
                continue;
            }
            let (mut num, mut ref_e, mut dec_e) = (0.0f64, 0.0f64, 0.0f64);
            for i in 0..len {
                let a = f64::from(reference[i]);
                let b = f64::from(decoded[i + lag]);
                num += a * b;
                ref_e += a * a;
                dec_e += b * b;
            }
            if ref_e > 0.0 && dec_e > 0.0 {
                best = best.max(num / (ref_e.sqrt() * dec_e.sqrt()));
            }
        }
        best
    }

    fn frame_rms_correlation(reference: &[i16], decoded: &[i16], lag: usize, frame_len: usize) -> f64 {
        let shifted = decoded.get(lag..).unwrap_or(&[]);
        let frames = reference.len().min(shifted.len()) / frame_len;
        if frames == 0 {
            return 0.0;
        }
        let mut ref_rms = Vec::with_capacity(frames);
        let mut dec_rms = Vec::with_capacity(frames);
        for f in 0..frames {
            let r = &reference[f * frame_len..(f + 1) * frame_len];
            let d = &shifted[f * frame_len..(f + 1) * frame_len];
            let r_e = (r.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>()
                / frame_len as f64)
                .sqrt();
            let d_e = (d.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>()
                / frame_len as f64)
                .sqrt();
            ref_rms.push(r_e);
            dec_rms.push(d_e);
        }
        let num: f64 = ref_rms.iter().zip(&dec_rms).map(|(a, b)| a * b).sum();
        let den_r = ref_rms.iter().map(|a| a * a).sum::<f64>().sqrt();
        let den_d = dec_rms.iter().map(|b| b * b).sum::<f64>().sqrt();
        if den_r == 0.0 || den_d == 0.0 {
            0.0
        } else {
            num / (den_r * den_d)
        }
    }

    #[test]
    fn constructs_valid_rates_and_bitrates_and_rejects_invalid_inputs() {
        assert_send::<LibOpusEncoder>();
        assert_send::<Box<dyn OpusStreamEncoder>>();

        for rate in [8_000u32, 12_000, 16_000, 24_000, 48_000] {
            let enc = LibOpusEncoder::try_new(rate).expect("valid Opus rate");
            assert_eq!(enc.sample_rate(), rate);
            assert_eq!(enc.frame_samples(), (rate as usize) / 50);
            assert_eq!(enc.bitrate_bps(), DEFAULT_VOICE_BITRATE_BPS);
            let lookahead = enc.lookahead_samples().expect("lookahead query");
            assert!(
                (100..=1_000).contains(&lookahead),
                "unexpected 48k lookahead {lookahead} for {rate} Hz"
            );
            assert!(create_libopus_encoder(rate).is_some());
        }

        for bitrate in [MIN_VOICE_BITRATE_BPS, 32_000, 48_000, MAX_VOICE_BITRATE_BPS] {
            let enc = LibOpusEncoder::try_new_with_bitrate(48_000, bitrate).expect("valid bitrate");
            assert_eq!(enc.bitrate_bps(), bitrate);
        }

        for invalid_rate in [0u32, 44_100, 32_000, 96_000, u32::MAX] {
            assert_eq!(
                LibOpusEncoder::try_new(invalid_rate).err(),
                Some(OpusError::InvalidSampleRate(invalid_rate))
            );
            assert!(create_libopus_encoder(invalid_rate).is_none());
        }
        for invalid_bitrate in [0u32, 8_000, 23_999, 64_001, 128_000] {
            assert_eq!(
                LibOpusEncoder::try_new_with_bitrate(48_000, invalid_bitrate).err(),
                Some(OpusError::InvalidBitrate(invalid_bitrate))
            );
        }

        let mut enc = LibOpusEncoder::try_new(48_000).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            enc.encode_frame(&[0i16; 100], &mut out),
            Err(OpusError::InvalidFrameSize {
                expected: 960,
                actual: 100,
            })
        );
    }

    #[test]
    fn roundtrip_voice_with_dtx_preserves_duration_and_waveform_correlation_across_rates() {
        for rate in [16_000u32, 24_000, 48_000] {
            let pcm = synthetic_voice_signal(rate, 4);
            let mut enc = LibOpusEncoder::try_new(rate).expect("encoder");
            let mut dec = LibOpusDecoder::try_new(rate).expect("decoder");
            let frame_len = enc.frame_samples();
            let lookahead_48k = enc.lookahead_samples().expect("lookahead");
            let lookahead_at_fs = (usize::from(lookahead_48k)) / (48_000 / (rate as usize));

            let mut pkt = Vec::new();
            let mut decoded_bytes = Vec::new();
            let mut dtx_packets = 0usize;
            let mut total_pkt_bytes = 0usize;

            for frame in pcm.chunks_exact(frame_len) {
                let n = enc.encode_frame(frame, &mut pkt).expect("encode frame");
                assert_eq!(n, pkt.len());
                total_pkt_bytes += n;
                if n <= 2 {
                    dtx_packets += 1;
                }
                let decoded_n = dec
                    .try_decode_trimmed_packet(&pkt, &mut decoded_bytes)
                    .expect("decode frame");
                assert_eq!(decoded_n, frame_len);
            }
            let silence = vec![0i16; frame_len];
            enc.encode_frame(&silence, &mut pkt).expect("flush frame");
            dec.try_decode_trimmed_packet(&pkt, &mut decoded_bytes)
                .expect("decode flush");

            assert!(
                dtx_packets > 0,
                "DTX must emit compact silence packets at {rate} Hz"
            );
            let raw_pcm_bytes = pcm.len() * 2;
            let ratio = (raw_pcm_bytes as f64) / (total_pkt_bytes as f64);
            assert!(
                ratio > 8.0,
                "expected high VBR+DTX compression at {rate} Hz, got {ratio:.1}x"
            );

            let decoded: Vec<i16> = decoded_bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect();
            let corr = best_normalized_correlation(&pcm, &decoded, lookahead_at_fs);
            assert!(
                corr > 0.65,
                "expected positive waveform correlation at {rate} Hz, got {corr:.3}"
            );
            let env_corr = frame_rms_correlation(&pcm, &decoded, lookahead_at_fs, frame_len);
            assert!(
                env_corr > 0.92,
                "expected >0.92 speech-envelope correlation at {rate} Hz, got {env_corr:.4}"
            );
        }
    }

    #[test]
    fn ogg_opus_roundtrip_matches_duration_and_decodes_cleanly_including_resampled_44k1() {
        for rate in [16_000u32, 24_000, 44_100, 48_000] {
            let pcm = synthetic_voice_signal(rate, 4);
            let expected_ms = (pcm.len() as u64) * 1_000 / u64::from(rate);
            let ogg = encode_pcm16_to_ogg_opus(&pcm, rate, create_libopus_encoder)
                .expect("encode ogg opus");
            let info = inspect_ogg_opus(&mut Cursor::new(&ogg)).expect("inspect ogg opus");
            assert_eq!(info.channels, 1);
            assert_eq!(info.input_sample_rate, rate);
            assert!(info.pre_skip > 0);
            assert!(
                info.duration_ms().abs_diff(expected_ms) <= 1,
                "rate={rate}: container duration {} ms vs expected {expected_ms} ms",
                info.duration_ms()
            );
            assert!(
                OpusWave::verify_ogg_opus_decodable(
                    &mut Cursor::new(&ogg),
                    48_000,
                    Some(create_libopus_decoder),
                )
                .expect("verify decodable")
            );
            let decoded_pcm = OpusWave::decode_ogg_opus_to_pcm16(
                &mut Cursor::new(&ogg),
                16_000,
                Some(create_libopus_decoder),
            )
            .expect("decode to 16 kHz PCM");
            let decoded_ms = (decoded_pcm.len() as u64 / 2) * 1_000 / 16_000;
            assert!(
                decoded_ms.abs_diff(expected_ms) <= 50,
                "rate={rate}: decoded {decoded_ms} ms vs expected {expected_ms} ms"
            );
        }
    }
}
