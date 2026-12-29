//! PCM16 peak envelopes and quiet bucket ranges.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// Default number of buckets in a waveform preview.
pub const DEFAULT_WAVEFORM_BUCKETS: usize = 120;
/// Maximum number of buckets in a waveform preview.
pub const MAX_WAVEFORM_BUCKETS: usize = 256;
/// Largest WAV payload scanned in full.
pub const FULL_SCAN_MAX_PCM_BYTES: u64 = 4 * 1024 * 1024;
/// Target number of frames sampled per bucket in large WAV files.
pub const STRIDED_WINDOW_FRAMES: usize = 256;
/// Inclusive upper bound for a quiet bucket on the quantized scale.
pub const SILENCE_PEAK_THRESHOLD: u8 = 8;
const MAX_STRIDED_READ_BYTES: usize = 64 * 1024 - 1;

/// A peak envelope with quiet runs indexed by bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveformSummary {
    /// Square-root scaled absolute peaks from 0 to 255.
    pub peaks: Vec<u8>,
    /// Half-open ranges of at least two consecutive quiet buckets.
    pub silence_spans: Vec<(u16, u16)>,
}

fn summarize(peaks: Vec<u8>) -> WaveformSummary {
    let mut silence_spans = Vec::new();
    let mut start = 0;
    // A final loud sentinel closes a quiet run at the end of the recording.
    for (end, peak) in peaks.iter().copied().chain([u8::MAX]).enumerate() {
        if peak > SILENCE_PEAK_THRESHOLD {
            if end - start >= 2 {
                silence_spans.push((start as u16, end as u16));
            }
            start = end + 1;
        }
    }
    WaveformSummary {
        peaks,
        silence_spans,
    }
}

fn buckets(frames: usize, requested: usize) -> impl ExactSizeIterator<Item = Range<usize>> {
    let count = requested.min(MAX_WAVEFORM_BUCKETS).min(frames);
    // Widen before multiplying so even a very large in-memory slice is safe.
    let boundary = move |i: usize| (i as u128 * frames as u128 / count as u128) as usize;
    (0..count).map(move |i| boundary(i)..boundary(i + 1))
}

fn peak(bytes: &[u8]) -> u8 {
    // The maximum over interleaved samples equals the maximum of per-frame channel peaks.
    let amplitude = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| i16::from_le_bytes(pair).unsigned_abs())
        .max()
        .unwrap_or(0);
    // floor(256 * sqrt(amplitude / 32768)), saturating the i16::MIN endpoint.
    (2 * u32::from(amplitude)).isqrt().min(255) as u8
}

/// Extracts a waveform from complete interleaved PCM16 little-endian frames.
///
/// Zero channels or buckets produce an empty summary. The output is limited to
/// the smaller of the complete frame count and [`MAX_WAVEFORM_BUCKETS`].
#[must_use]
pub fn extract_pcm16_waveform(
    pcm16_le: &[u8],
    channels: u16,
    bucket_count: usize,
) -> WaveformSummary {
    let width = usize::from(channels) * 2;
    let frames = pcm16_le.len().checked_div(width).unwrap_or(0);
    let peaks = buckets(frames, bucket_count)
        .map(|range| peak(&pcm16_le[range.start * width..range.end * width]))
        .collect();
    summarize(peaks)
}

struct WaveData {
    offset: u64,
    len: u64,
    frame_bytes: usize,
    header_bytes: usize,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn wave_data(reader: &mut (impl Read + Seek)) -> io::Result<WaveData> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut riff = [0; 12];
    reader.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
        return Err(invalid("Expected RIFF/WAVE"));
    }
    let size = u32::from_le_bytes([riff[4], riff[5], riff[6], riff[7]]);
    let end = file_len.min(8 + u64::from(size));
    let mut offset = 12;
    let mut header_bytes = riff.len();
    let mut frame_bytes = None;
    let mut data = None;
    while offset + 8 <= end {
        if header_bytes + 8 > MAX_STRIDED_READ_BYTES {
            return Err(invalid("Too many WAV chunk headers for waveform sampling"));
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut chunk = [0; 8];
        reader.read_exact(&mut chunk)?;
        header_bytes += chunk.len();
        let len = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let start = offset + 8;
        match &chunk[..4] {
            b"fmt " => {
                if len < 16 || start + len > end || frame_bytes.is_some() {
                    return Err(invalid("Invalid WAV format chunk"));
                }
                if header_bytes + 16 > MAX_STRIDED_READ_BYTES {
                    return Err(invalid("Too many WAV chunk headers for waveform sampling"));
                }
                let mut fmt = [0; 16];
                reader.read_exact(&mut fmt)?;
                header_bytes += fmt.len();
                let encoding = u16::from_le_bytes([fmt[0], fmt[1]]);
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                if encoding != 1 || bits != 16 || !(1..=2).contains(&channels) {
                    return Err(invalid("Expected mono or stereo PCM16"));
                }
                frame_bytes = Some(usize::from(channels) * 2);
            }
            b"data" => data = Some((start, len.min(end - start))),
            _ => {}
        }
        if let (Some(frame_bytes), Some((offset, len))) = (frame_bytes, data) {
            return Ok(WaveData {
                offset,
                len,
                frame_bytes,
                header_bytes,
            });
        }
        offset = start + len + len % 2;
    }
    Err(invalid("Missing WAV format or data chunk"))
}

/// Extracts a waveform from a seekable PCM16 RIFF/WAVE stream.
///
/// Only complete frames in the available data are used. Above [`FULL_SCAN_MAX_PCM_BYTES`],
/// each bucket samples a centered window of up to [`STRIDED_WINDOW_FRAMES`] frames;
/// windows shrink uniformly when needed to keep reads below 64 KiB including headers,
/// and `silence_spans` is left empty (fail-closed) because sparse sampling cannot prove
/// full-bucket silence.
pub fn extract_wav_waveform<R: Read + Seek>(
    reader: &mut R,
    bucket_count: usize,
) -> io::Result<WaveformSummary> {
    let data = wave_data(reader)?;
    let width = data.frame_bytes;
    let ranges = buckets(data.len as usize / width, bucket_count);
    let count = ranges.len();
    let mut peaks = Vec::with_capacity(count);
    if count == 0 {
        return Ok(summarize(peaks));
    }
    let mut buffer = [0; 8192];
    if data.len <= FULL_SCAN_MAX_PCM_BYTES {
        reader.seek(SeekFrom::Start(data.offset))?;
        for range in ranges {
            let mut remaining = range.len() * width;
            let mut level = 0;
            while remaining > 0 {
                let n = remaining.min(buffer.len());
                reader.read_exact(&mut buffer[..n])?;
                level = level.max(peak(&buffer[..n]));
                remaining -= n;
            }
            peaks.push(level);
        }
        Ok(summarize(peaks))
    } else {
        let budget = MAX_STRIDED_READ_BYTES.saturating_sub(data.header_bytes);
        let frames = STRIDED_WINDOW_FRAMES.min(budget / (count * width));
        if frames == 0 {
            return Err(invalid("Too many WAV chunk headers for waveform sampling"));
        }
        let window = &mut buffer[..frames * width];
        for range in ranges {
            let start = range.start + (range.len() - frames) / 2;
            reader.seek(SeekFrom::Start(data.offset + (start * width) as u64))?;
            reader.read_exact(window)?;
            peaks.push(peak(window));
        }
        Ok(WaveformSummary {
            peaks,
            silence_spans: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav::OpusWave;
    use std::io::Cursor;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn empty_inputs_and_partial_frames_never_add_padding() -> io::Result<()> {
        let empty = crate::WaveformSummary {
            peaks: vec![],
            silence_spans: vec![],
        };
        for (bytes, channels, count) in [(0, 1, 4), (4, 0, 4), (4, 1, 0), (1, 1, 2), (3, 2, 2)] {
            assert_eq!(extract_pcm16_waveform(&[1; 4][..bytes], channels, count), empty);
        }
        let mut wav = OpusWave::wav_header(0).to_vec();
        assert_eq!(extract_wav_waveform(&mut Cursor::new(&wav), 10)?, empty);
        wav = OpusWave::wav_header(2).to_vec();
        wav.extend(pcm(&[i16::MAX]));
        assert_eq!(extract_wav_waveform(&mut Cursor::new(wav), 0)?, empty);
        let mut short = pcm(&[i16::MIN, 0]);
        short.push(255);
        let summary = crate::waveform::extract_pcm16_waveform(&short, 1, usize::MAX);
        assert_eq!(summary.peaks, [255, 0]);
        assert!(summary.silence_spans.is_empty());
        Ok(())
    }

    #[test]
    fn bursts_and_speech_use_the_loudest_channel_without_phase_cancellation() {
        let mono = pcm(&[0, 0, 0, 0, 0, i16::MIN, 8192, -4096, 0, 0]);
        let stereo = pcm(&[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, i16::MIN, 8192, -8192, -4096, 0, 0, 0, 0, 0,
        ]);
        let summary = extract_pcm16_waveform(&mono, 1, 5);
        assert_eq!(summary.peaks, [0, 0, 255, 128, 0]);
        assert_eq!(summary.silence_spans, [(0, 2)]);
        assert_eq!(extract_pcm16_waveform(&stereo, 2, 5), summary);
    }

    #[test]
    fn threshold_is_inclusive_and_only_adjacent_quiet_buckets_merge() {
        let bytes = pcm(&[32, 0, -32, 41, 0, i16::MAX, 32, 0]);
        let summary = extract_pcm16_waveform(&bytes, 1, 8);
        assert_eq!(summary.peaks, [8, 0, 8, 9, 0, 255, 8, 0]);
        assert_eq!(summary.silence_spans, [(0, 3), (6, 8)]);
        let capped = extract_pcm16_waveform(&[0; 1024], 1, usize::MAX);
        assert_eq!(capped.peaks.len(), 256);
        assert_eq!(capped.silence_spans, [(0, 256)]);
    }

    fn stereo_header(bytes: u32) -> [u8; 44] {
        let mut header = OpusWave::wav_header(bytes);
        header[22..24].copy_from_slice(&2u16.to_le_bytes());
        header[28..32].copy_from_slice(&192_000u32.to_le_bytes());
        header[32..34].copy_from_slice(&4u16.to_le_bytes());
        header
    }

    #[test]
    fn wav_skips_padded_metadata_and_ignores_bytes_after_data() -> io::Result<()> {
        let samples = pcm(&[0, 0, 0, i16::MAX, 0, 0, 8192, 0, 0, 0]);
        let header = stereo_header(samples.len() as u32);
        let mut wav = header[..12].to_vec();
        wav.extend_from_slice(b"bext\x03\0\0\0abc\0");
        wav.extend_from_slice(&header[12..36]);
        wav.extend_from_slice(b"JUNK\x01\0\0\0x\0LIST\x04\0\0\0INFO");
        wav.extend_from_slice(&header[36..]);
        wav.extend_from_slice(&samples);
        wav.extend_from_slice(b"JUNK\x02\0\0\0\xff\x7f");
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        let summary = extract_wav_waveform(&mut Cursor::new(wav), 3)?;
        assert_eq!(summary.peaks, [0, 255, 128]);
        assert_eq!(summary, extract_pcm16_waveform(&samples, 2, 3));
        Ok(())
    }

    #[test]
    fn truncated_payload_uses_only_available_complete_frames() -> io::Result<()> {
        let mut wav = OpusWave::wav_header(1_000_000_000).to_vec();
        wav.extend(pcm(&[0, 0, i16::MIN]));
        wav.push(255);
        let summary = extract_wav_waveform(&mut Cursor::new(wav), 120)?;
        assert_eq!(summary.peaks, [0, 0, 255]);
        assert_eq!(summary.silence_spans, [(0, 2)]);
        Ok(())
    }

    #[test]
    fn rejects_incomplete_headers_and_unsupported_formats() {
        let header = OpusWave::wav_header(4);
        for len in 0..header.len() {
            assert!(extract_wav_waveform(&mut Cursor::new(&header[..len]), 1).is_err());
        }
        for (offset, value) in [
            (0, 0), (4, 8), (8, 0), (12, 0), (16, 14), (20, 3), (22, 0), (22, 3),
            (34, 24), (36, 0),
        ] {
            let mut bad = header;
            bad[offset] = value;
            assert!(extract_wav_waveform(&mut Cursor::new(bad), 1).is_err(), "{offset}");
        }
    }

    // A virtual silent file with one full-scale negative sample at a byte offset.
    struct SparseWav {
        header: Cursor<[u8; 44]>,
        end: u64,
        spike: u64,
        bytes_read: usize,
        seeks: usize,
        windows: Vec<(u64, usize)>,
    }

    impl SparseWav {
        fn new(header: [u8; 44], bytes: u32, spike: u64) -> Self {
            Self {
                header: Cursor::new(header),
                end: 44 + u64::from(bytes),
                spike: 44 + spike,
                bytes_read: 0,
                seeks: 0,
                windows: vec![],
            }
        }
    }

    impl Seek for SparseWav {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            if let SeekFrom::End(delta) = pos {
                self.header.set_position(self.end);
                self.header.seek(SeekFrom::Current(delta))
            } else {
                self.header.seek(pos)
            }
        }
    }

    impl Read for SparseWav {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let offset = self.header.position();
            if offset < 44 {
                let count = self.header.read(buf)?;
                self.bytes_read += count;
                return Ok(count);
            }
            let count = buf.len().min(self.end.saturating_sub(offset) as usize);
            self.bytes_read += count;
            if self.end > FULL_SCAN_MAX_PCM_BYTES + 44 {
                assert!(self.bytes_read < 64 * 1024);
                self.windows.push((offset, count));
            }
            buf[..count].fill(0);
            if (offset..offset + count as u64).contains(&(self.spike + 1)) {
                buf[(self.spike + 1 - offset) as usize] = 0x80;
            }
            self.header.set_position(offset + count as u64);
            Ok(count)
        }
    }

    #[test]
    fn full_scan_includes_the_last_sample_at_the_size_limit() -> io::Result<()> {
        let bytes = FULL_SCAN_MAX_PCM_BYTES as u32;
        let mut wav = SparseWav::new(OpusWave::wav_header(bytes), bytes, u64::from(bytes) - 2);
        let summary = extract_wav_waveform(&mut wav, 17)?;
        assert_eq!(summary.peaks[16], 255);
        assert_eq!(summary.silence_spans, [(0, 16)]);
        assert_eq!(wav.bytes_read, 44 + bytes as usize);
        assert!(wav.seeks < 10);
        Ok(())
    }

    #[test]
    fn twelve_hour_windows_are_centered_and_repeatable() -> io::Result<()> {
        let frames = 12 * 3600 * 48_000u64 + 37;
        let bytes = (frames * 2) as u32;
        let buckets = DEFAULT_WAVEFORM_BUCKETS as u64;
        let expected: Vec<_> = (0..buckets)
            .map(|i| {
                let first = i * frames / buckets;
                let end = (i + 1) * frames / buckets;
                (44 + 2 * ((first + end - 256) / 2), 512)
            })
            .collect();
        let mut wav = SparseWav::new(OpusWave::wav_header(bytes), bytes, expected[93].0 - 44 + 510);
        let mut peaks = vec![0; DEFAULT_WAVEFORM_BUCKETS];
        peaks[93] = 255;
        for _ in 0..2 {
            wav.windows.clear();
            wav.bytes_read = 0;
            wav.seeks = 0;
            let summary = extract_wav_waveform(&mut wav, DEFAULT_WAVEFORM_BUCKETS)?;
            assert_eq!(summary.peaks, peaks);
            assert!(summary.silence_spans.is_empty());
            assert_eq!(wav.windows, expected);
            assert!(wav.seeks <= DEFAULT_WAVEFORM_BUCKETS + 6);
        }
        Ok(())
    }

    #[test]
    fn large_stereo_keeps_every_bucket_within_the_read_budget() -> io::Result<()> {
        let bytes = FULL_SCAN_MAX_PCM_BYTES as u32 + 4;
        let mut wav = SparseWav::new(stereo_header(bytes), bytes, 8192 + 2);
        let summary = extract_wav_waveform(&mut wav, usize::MAX)?;
        assert_eq!(summary.peaks.len(), 256);
        assert_eq!(summary.peaks[0], 255);
        assert!(summary.silence_spans.is_empty());
        assert_eq!(wav.windows.len(), 256);
        assert!(wav.windows.iter().all(|(pos, n)| pos % 4 == 0 && n % 4 == 0));
        Ok(())
    }

    #[test]
    fn excessive_ancillary_chunks_abort_before_exceeding_read_budget() {
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        for _ in 0..9_000 {
            wav.extend_from_slice(b"JUNK\0\0\0\0");
        }
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        assert!(extract_wav_waveform(&mut Cursor::new(wav), DEFAULT_WAVEFORM_BUCKETS).is_err());
    }
}
