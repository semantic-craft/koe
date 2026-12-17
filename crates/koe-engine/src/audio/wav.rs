//! PCM16 little-endian RIFF/WAVE header construction and raw 160-byte Opus
//! frame slicing utilities.
//!
//! # Examples
//!
//! ```
//! use koe_engine::ogg_opus::OggOpus;
//! use koe_engine::wav::OpusWave;
//!
//! let hdr = OpusWave::wav_header(960 * 2);
//! assert_eq!(hdr.len(), 44);
//! assert!(OggOpus::is_wav(&hdr));
//! ```

use crate::ogg_opus::{
    read_audio_packets, OggOpus, FRAMES_PER_PAGE, FRAME_SIZE, OGG_SERIAL, OPUS_PRE_SKIP_SAMPLES,
    SAMPLES_PER_FRAME, SAMPLE_RATE,
};
use std::{
    fmt,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    ops::Range,
};

const WAV_HEADER_BYTES: usize = 44;
const MAX_WAV_PCM_BYTES: u32 = u32::MAX - 36;
const WAV_BATCH_FRAMES: usize = 50;

/// The PCM payload and RIFF overhead exceed the 32-bit container size.
#[derive(Debug)]
pub struct WavCapacityExceeded;

impl fmt::Display for WavCapacityExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WAV 音频超出 RIFF 容量")
    }
}

impl std::error::Error for WavCapacityExceeded {}

fn checked_pcm_len(bytes: u64, max_pcm_bytes: u32) -> Option<u32> {
    u32::try_from(bytes)
        .ok()
        .filter(|&len| len <= max_pcm_bytes)
}

/// Standard output sample rate for decoded D3200 WAV files (`48_000` Hz).
pub const WAV_SAMPLE_RATE: u32 = 48_000;

/// Standard output sample rate for live streaming ASR (`16_000` Hz).
pub const ASR_SAMPLE_RATE: u32 = 16_000;

/// Mono channel count (`1`).
pub const WAV_CHANNELS: u16 = 1;

/// Bits per PCM sample (`16`).
pub const WAV_BITS_PER_SAMPLE: u16 = 16;

/// Maximum samples per channel for a single 120 ms Opus packet at 48 kHz (`5760`).
pub const MAX_OPUS_FRAME_SAMPLES_48K: usize = 5760;

/// Safe upper duration bound (`12 hours` = `43,200,000 ms`) for 48 kHz mono PCM16 RIFF WAV
/// containers, remaining safely below the `4 GiB` (`~12.4275 hours`) 32-bit RIFF ceiling.
pub const SAFE_WAV_DURATION_MS: u64 = 12 * 60 * 60 * 1_000;

/// Bounded PCM16 transcription decode window (`15 minutes` = `900,000 ms`, `28.8 MiB` at 16 kHz)
/// used when streaming long `.opus`-only recordings without materializing a full `.wav`.
pub const TRANSCRIPTION_WINDOW_MS: u64 = 15 * 60 * 1_000;

/// Object-safe stateful Opus packet decoder implemented by the FFI layer (`libopus`).
pub trait OpusStreamDecoder: Send {
    /// Target output sample rate in Hz (`8000`, `12000`, `16000`, `24000`, or `48000`).
    fn sample_rate(&self) -> u32;

    /// Decodes a single zero-trimmed Opus packet and appends mono PCM16 LE bytes to `out_pcm16_le`.
    fn decode_trimmed_packet(&mut self, packet: &[u8], out_pcm16_le: &mut Vec<u8>) -> bool;

    /// Resets internal decoder prediction state without reallocating.
    fn reset(&mut self);
}

/// Factory function that constructs a boxed `OpusStreamDecoder` for `sample_rate`.
pub type OpusDecoderFactory = fn(sample_rate: u32) -> Option<Box<dyn OpusStreamDecoder>>;

/// Validated PCM16 WAVE data, retaining the original sample rate and channels.
pub struct PcmWave<'a> {
    /// Interleaved little-endian signed samples.
    pub samples: &'a [u8],
    /// Samples per channel per second.
    pub sample_rate: u32,
    /// One or two interleaved channels.
    pub channels: u16,
}

fn resample_to_16khz_with<F, E>(
    frame_count: usize,
    sample_rate: u32,
    mut sample_at: F,
    mut emit: impl FnMut(i16),
) -> Result<(), E>
where
    F: FnMut(usize) -> Result<f64, E>,
{
    if frame_count == 0 || sample_rate == 0 {
        return Ok(());
    }
    let count = frame_count as u64 * u64::from(ASR_SAMPLE_RATE) / u64::from(sample_rate);
    let max_frame_idx = frame_count - 1;
    for index in 0..count {
        let position = index as f64 * f64::from(sample_rate) / f64::from(ASR_SAMPLE_RATE);
        let left_idx = (position as usize).min(max_frame_idx);
        let right_idx = (left_idx + 1).min(max_frame_idx);
        let weight = position - left_idx as f64;
        let left = sample_at(left_idx)?;
        let sample = if right_idx == left_idx || weight == 0.0 {
            left.round() as i16
        } else {
            let right = sample_at(right_idx)?;
            (left * (1.0 - weight) + right * weight).round() as i16
        };
        emit(sample);
    }
    Ok(())
}

/// Linearly resamples mono PCM16 samples from `sample_rate` Hz directly to 16 kHz without WAV framing.
#[must_use]
pub fn resample_mono_to_16khz(samples: &[i16], sample_rate: u32) -> Vec<i16> {
    if samples.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    if sample_rate == ASR_SAMPLE_RATE {
        return samples.to_vec();
    }
    let count = samples.len() as u64 * u64::from(ASR_SAMPLE_RATE) / u64::from(sample_rate);
    let mut output = Vec::with_capacity(count as usize);
    resample_to_16khz_with(
        samples.len(),
        sample_rate,
        |idx| Ok::<_, std::convert::Infallible>(f64::from(samples[idx])),
        |sample| output.push(sample),
    )
    .unwrap_or_else(|never| match never {});
    output
}

impl PcmWave<'_> {
    /// Duration derived from complete frames, not file size estimates.
    pub fn duration_ms(&self) -> u64 {
        self.samples.len() as u64 * 1000
            / (u64::from(self.channels) * 2 * u64::from(self.sample_rate))
    }

    /// Downmixes and linearly resamples actual PCM samples for the ASR protocol.
    #[must_use]
    pub fn mono_16khz(&self) -> Vec<u8> {
        let frame_bytes = usize::from(self.channels) * 2;
        if frame_bytes == 0 || self.sample_rate == 0 {
            return Vec::new();
        }
        let frame_count = self.samples.len() / frame_bytes;
        if frame_count == 0 {
            return Vec::new();
        }
        if self.channels == 1 && self.sample_rate == ASR_SAMPLE_RATE {
            return self.samples[..frame_count * 2].to_vec();
        }
        let count = frame_count as u64 * u64::from(ASR_SAMPLE_RATE) / u64::from(self.sample_rate);
        let mut output = Vec::with_capacity(count as usize * 2);
        resample_to_16khz_with(
            frame_count,
            self.sample_rate,
            |idx| Ok::<_, std::convert::Infallible>(self.mono_sample_at(idx, frame_bytes)),
            |sample| output.extend_from_slice(&sample.to_le_bytes()),
        )
        .unwrap_or_else(|never| match never {});
        output
    }

    #[inline]
    fn mono_sample_at(&self, frame_index: usize, frame_bytes: usize) -> f64 {
        let offset = frame_index * frame_bytes;
        let left = f64::from(i16::from_le_bytes([
            self.samples[offset],
            self.samples[offset + 1],
        ]));
        if self.channels == 1 {
            left
        } else {
            let right = f64::from(i16::from_le_bytes([
                self.samples[offset + 2],
                self.samples[offset + 3],
            ]));
            (left + right) * 0.5
        }
    }
}

struct PcmWaveLayout {
    data: Range<u64>,
    sample_rate: u32,
    channels: u16,
}

impl PcmWaveLayout {
    fn window(mut self, start_ms: u64, duration_ms: u64) -> (Self, bool) {
        let bytes_per_frame = u64::from(self.channels) * 2;
        let total = (self.data.end - self.data.start) / bytes_per_frame;
        let rate = u64::from(self.sample_rate);
        let start = (start_ms.saturating_mul(rate) / 1000).min(total);
        let frames = duration_ms
            .saturating_mul(rate)
            .div_ceil(1000)
            .min(total - start);
        self.data.start += start * bytes_per_frame;
        self.data.end = self.data.start + frames * bytes_per_frame;
        (self, start + frames < total)
    }
}

fn pcm_wave_layout<E>(
    file_len: u64,
    mut read_at: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    invalid: fn(&'static str) -> E,
) -> Result<PcmWaveLayout, E> {
    let mut header = [0; 12];
    if file_len < header.len() as u64 {
        return Err(invalid("请选择 PCM16 WAV 音频"));
    }
    read_at(0, &mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Err(invalid("请选择 PCM16 WAV 音频"));
    }
    let riff_size = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ])) + 8;
    if riff_size > file_len {
        return Err(invalid("WAV 文件不完整"));
    }
    let mut offset = 12;
    let mut format = None;
    let mut data = None;
    while offset + 8 <= riff_size {
        let mut chunk = [0; 8];
        read_at(offset, &mut chunk)?;
        let length = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let start = offset + 8;
        let end = start + length;
        if end > riff_size {
            return Err(invalid("WAV 数据块不完整"));
        }
        match &chunk[..4] {
            b"fmt " if length >= 16 => {
                let mut fmt = [0; 16];
                read_at(start, &mut fmt)?;
                let encoding = u16::from_le_bytes([fmt[0], fmt[1]]);
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                if encoding != 1
                    || bits != 16
                    || !(1..=2).contains(&channels)
                    || !(8000..=96000).contains(&rate)
                {
                    return Err(invalid("支持 8–96 kHz、单声道或双声道的 PCM16 WAV"));
                }
                format = Some((channels, rate));
            }
            b"data" => data = Some(start..end),
            _ => {}
        }
        offset = end + length % 2;
    }
    let (channels, sample_rate) = format.ok_or_else(|| invalid("WAV 缺少音频格式"))?;
    let data = data.ok_or_else(|| invalid("WAV 缺少音频数据"))?;
    if data.is_empty() || (data.end - data.start) % (u64::from(channels) * 2) != 0 {
        return Err(invalid("WAV 没有完整的音频采样"));
    }
    Ok(PcmWaveLayout {
        data,
        sample_rate,
        channels,
    })
}

/// Parses RIFF chunks and rejects compressed, truncated, or misaligned audio.
pub fn parse_pcm_wave(bytes: &[u8]) -> Result<PcmWave<'_>, &'static str> {
    let layout = pcm_wave_layout(
        bytes.len() as u64,
        |offset, out| {
            let start = offset as usize;
            let source = bytes
                .get(start..start + out.len())
                .ok_or("WAV 文件不完整")?;
            out.copy_from_slice(source);
            Ok(())
        },
        std::convert::identity,
    )?;
    Ok(PcmWave {
        samples: &bytes[layout.data.start as usize..layout.data.end as usize],
        sample_rate: layout.sample_rate,
        channels: layout.channels,
    })
}

/// Validates the RIFF structure and returns its PCM16 duration without reading the samples.
pub fn pcm_wave_duration(reader: &mut (impl Read + Seek), file_len: u64) -> io::Result<u64> {
    let layout = pcm_wave_layout(
        file_len,
        |offset, out| {
            reader.seek(SeekFrom::Start(offset))?;
            reader.read_exact(out)
        },
        |message| io::Error::new(io::ErrorKind::InvalidData, message),
    )?;
    Ok((layout.data.end - layout.data.start) * 1000
        / (u64::from(layout.channels) * 2 * u64::from(layout.sample_rate)))
}

/// Validates the RIFF structure and returns `(sample_rate, frame_count)` for a PCM16 WAV.
pub fn pcm_wave_format_and_frames(
    reader: &mut (impl Read + Seek),
    file_len: u64,
) -> io::Result<(u32, u64)> {
    let layout = pcm_wave_layout(
        file_len,
        |offset, out| {
            reader.seek(SeekFrom::Start(offset))?;
            reader.read_exact(out)
        },
        invalid_wave,
    )?;
    let frame_bytes = u64::from(layout.channels) * 2;
    Ok((
        layout.sample_rate,
        (layout.data.end - layout.data.start) / frame_bytes,
    ))
}

/// Reads a bounded mono `f32` window (`[-1.0, 1.0]`) from a PCM16 WAV starting at `start_ms`,
/// boxcar-downsampled to `target_rate` Hz without loading the full file into memory.
pub fn pcm16_wave_mono_window(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    start_ms: u64,
    max_duration_ms: u64,
    target_rate: u32,
) -> io::Result<Vec<f32>> {
    if max_duration_ms == 0 || target_rate == 0 {
        return Ok(Vec::new());
    }
    let layout = pcm_wave_layout(
        file_len,
        |offset, out| read_wave_at(reader, offset, out),
        invalid_wave,
    )?;
    let (layout, _) = layout.window(start_ms, max_duration_ms);
    let frame_bytes = usize::from(layout.channels) * 2;
    let read_bytes = layout.data.end - layout.data.start;
    let read_frames = read_bytes / frame_bytes as u64;
    if read_frames == 0 {
        return Ok(Vec::new());
    }
    reader.seek(SeekFrom::Start(layout.data.start))?;
    let mut buffered = BufReader::with_capacity(STREAM_BUFFER_BYTES, reader.take(read_bytes));
    let dst_rate = target_rate.min(layout.sample_rate);
    let out_len =
        (read_frames.saturating_mul(u64::from(dst_rate)) / u64::from(layout.sample_rate)) as usize;
    let mut output = Vec::with_capacity(out_len);
    let mut frame = [0u8; 4];
    let mut read_index: u64 = 0;
    for out_idx in 0..out_len {
        let bucket_end = (((out_idx as u64 + 1) * u64::from(layout.sample_rate))
            / u64::from(dst_rate))
        .max(read_index + 1)
        .min(read_frames);
        let mut sum = 0.0f64;
        let mut count = 0u64;
        while read_index < bucket_end {
            buffered.read_exact(&mut frame[..frame_bytes])?;
            let mono = PcmWave {
                samples: &frame[..frame_bytes],
                sample_rate: layout.sample_rate,
                channels: layout.channels,
            }
            .mono_sample_at(0, frame_bytes);
            sum += mono / 32768.0;
            count += 1;
            read_index += 1;
        }
        output.push(if count > 0 {
            (sum / count as f64) as f32
        } else {
            0.0
        });
    }
    Ok(output)
}

const STREAM_BUFFER_BYTES: usize = 64 * 1024;

fn invalid_wave(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_wave_at(reader: &mut (impl Read + Seek), offset: u64, out: &mut [u8]) -> io::Result<()> {
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(out)
}

/// Resamples a managed PCM16 WAV without allocating its original PCM payload.
pub fn pcm16_wave_to_mono_16khz(
    reader: &mut (impl Read + Seek),
    file_len: u64,
) -> io::Result<Vec<u8>> {
    pcm16_wave_asr_window(reader, file_len, 0, u64::MAX).map(|(pcm, _)| pcm)
}

/// Reads a bounded transcription window using the same resampler as whole-file recognition.
pub fn pcm16_wave_asr_window(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    start_ms: u64,
    duration_ms: u64,
) -> io::Result<(Vec<u8>, bool)> {
    let layout = pcm_wave_layout(
        file_len,
        |offset, out| read_wave_at(reader, offset, out),
        invalid_wave,
    )?;
    let (layout, more) = layout.window(start_ms, duration_ms);
    let frame_bytes = usize::from(layout.channels) * 2;
    let read_bytes = layout.data.end - layout.data.start;
    let frame_count = (read_bytes / frame_bytes as u64) as usize;
    reader.seek(SeekFrom::Start(layout.data.start))?;
    let mut buffered = BufReader::with_capacity(STREAM_BUFFER_BYTES, reader.take(read_bytes));
    let mut frame = [0; 4];
    let mut next = 0;
    let (mut previous, mut current) = (0.0, 0.0);
    let count = frame_count as u64 * u64::from(ASR_SAMPLE_RATE) / u64::from(layout.sample_rate);
    let mut output = Vec::new();
    let capacity = usize::try_from(count * 2).map_err(io::Error::other)?;
    output
        .try_reserve_exact(capacity)
        .map_err(io::Error::other)?;
    resample_to_16khz_with(
        frame_count,
        layout.sample_rate,
        |index| -> io::Result<f64> {
            while next <= index {
                buffered.read_exact(&mut frame[..frame_bytes])?;
                previous = current;
                current = PcmWave {
                    samples: &frame[..frame_bytes],
                    sample_rate: layout.sample_rate,
                    channels: layout.channels,
                }
                .mono_sample_at(0, frame_bytes);
                next += 1;
            }
            // Linear interpolation can revisit only the two most recent frames.
            Ok(if index + 1 == next { current } else { previous })
        },
        |sample| output.extend_from_slice(&sample.to_le_bytes()),
    )?;
    Ok((output, more))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportEncoding {
    Pcm16,
    Pcm24,
    Float32,
}

impl ImportEncoding {
    fn sample_bytes(self) -> usize {
        match self {
            Self::Pcm16 => 2,
            Self::Pcm24 => 3,
            Self::Float32 => 4,
        }
    }
}

/// Checked layout and normalization peak for a seekable import source.
pub struct ImportedWave {
    layout: PcmWaveLayout,
    encoding: ImportEncoding,
    extensible: bool,
    peak_abs: f64,
}

fn import_format(fmt: &[u8], chunk_len: u64) -> io::Result<(ImportEncoding, bool, u32, u16)> {
    let word = |at| u16::from_le_bytes([fmt[at], fmt[at + 1]]);
    let mut format = word(0);
    let channels = word(2);
    let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    let bits = word(14);
    let extensible = format == 0xfffe;
    if extensible {
        let guid_tail = [0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
        if chunk_len < 40
            || word(16) < 22
            || u64::from(word(16)) + 18 > chunk_len
            || word(18) != bits
            || fmt[26..28] != [0, 0]
            || fmt[28..40] != guid_tail
        {
            return Err(invalid_wave(
                "不支持的 WAVE_FORMAT_EXTENSIBLE 格式或 SubFormat GUID",
            ));
        }
        format = word(24);
    }
    let encoding = match (format, bits) {
        (1, 16) => ImportEncoding::Pcm16,
        (1, 24) => ImportEncoding::Pcm24,
        (3, 32) => ImportEncoding::Float32,
        _ => return Err(invalid_wave("支持 PCM16、PCM24 和 IEEE Float32 WAV")),
    };
    if !(1..=2).contains(&channels) || !(8_000..=96_000).contains(&rate) {
        return Err(invalid_wave("支持 8–96 kHz、单声道或双声道的 WAV"));
    }
    let align = channels * bits / 8;
    let byte_rate = u32::from_le_bytes([fmt[8], fmt[9], fmt[10], fmt[11]]);
    if word(12) != align || byte_rate != rate * u32::from(align) {
        return Err(invalid_wave("WAV 音频格式对齐无效"));
    }
    Ok((encoding, extensible, rate, channels))
}

impl ImportedWave {
    /// Checks chunks and frame alignment and scans Float32 peaks in bounded blocks.
    pub fn inspect(reader: &mut (impl Read + Seek), file_len: u64) -> io::Result<Self> {
        let mut header = [0; 12];
        read_wave_at(reader, 0, &mut header)?;
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
            return Err(invalid_wave("请选择 WAV 音频"));
        }
        let riff_len = u64::from(u32::from_le_bytes([
            header[4], header[5], header[6], header[7],
        ]));
        // DJI Mic Mini 2S Broadcast WAV firmware writes header-inclusive chunk sizes (+8)
        // in both RIFF and the final data chunk (preceded by BWF bext/iXML metadata).
        let header_inclusive = riff_len == file_len && file_len >= 12;
        let end = if header_inclusive {
            file_len
        } else {
            riff_len + 8
        };
        if end < 12 || end > file_len {
            return Err(invalid_wave("WAV 文件不完整"));
        }
        let mut offset = 12;
        let (mut format, mut data) = (None, None);
        let mut saw_bwf_metadata = false;
        let mut clamped_header_inclusive_data = false;
        while offset < end {
            if end - offset < 8 {
                return Err(invalid_wave("WAV 数据块不完整"));
            }
            let mut chunk = [0; 8];
            read_wave_at(reader, offset, &mut chunk)?;
            let len = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
            let start = offset + 8;
            let (chunk_len, pad) = if header_inclusive
                && saw_bwf_metadata
                && &chunk[..4] == b"data"
                && start.checked_add(len) == Some(file_len + 8)
            {
                clamped_header_inclusive_data = true;
                (file_len - start, 0)
            } else {
                (len, len % 2)
            };
            offset = start
                .checked_add(chunk_len)
                .and_then(|pos| pos.checked_add(pad))
                .ok_or_else(|| invalid_wave("WAV 数据块不完整"))?;
            if offset > end {
                return Err(invalid_wave("WAV 数据块不完整"));
            }
            match &chunk[..4] {
                b"fmt " if chunk_len >= 16 && format.is_none() => {
                    let mut fmt = [0; 40];
                    read_wave_at(reader, start, &mut fmt[..chunk_len.min(40) as usize])?;
                    format = Some(import_format(&fmt, chunk_len)?);
                }
                b"bext" | b"iXML" => saw_bwf_metadata = true,
                b"data" if data.is_none() => data = Some(start..start + chunk_len),
                b"fmt " | b"data" => return Err(invalid_wave("WAV 音频块无效或重复")),
                _ => {}
            }
        }
        if header_inclusive && !clamped_header_inclusive_data {
            return Err(invalid_wave("WAV 文件不完整"));
        }
        let (encoding, extensible, sample_rate, channels) =
            format.ok_or_else(|| invalid_wave("WAV 缺少音频格式"))?;
        let data = data.ok_or_else(|| invalid_wave("WAV 缺少音频数据"))?;
        if data.is_empty()
            || (data.end - data.start) % (encoding.sample_bytes() * usize::from(channels)) as u64
                != 0
        {
            return Err(invalid_wave("WAV 没有完整的音频采样"));
        }
        let mut wave = Self {
            layout: PcmWaveLayout {
                data,
                sample_rate,
                channels,
            },
            encoding,
            extensible,
            peak_abs: 0.0,
        };
        if encoding == ImportEncoding::Float32 {
            wave.peak_abs = wave.scan_peak(reader)?;
        }
        Ok(wave)
    }

    /// Whether the original bytes can be kept as a standard PCM16 WAV.
    pub fn is_pcm16(&self) -> bool {
        self.encoding == ImportEncoding::Pcm16 && !self.extensible
    }

    /// Sample rate in Hz from the validated source WAV format chunk.
    pub fn sample_rate(&self) -> u32 {
        self.layout.sample_rate
    }

    /// Duration computed from the actual number of complete source frames.
    pub fn duration_ms(&self) -> u64 {
        self.sample_count() * 1000
            / (u64::from(self.layout.sample_rate) * u64::from(self.layout.channels))
    }

    fn sample_count(&self) -> u64 {
        (self.layout.data.end - self.layout.data.start) / self.encoding.sample_bytes() as u64
    }

    fn for_blocks(
        &self,
        reader: &mut (impl Read + Seek),
        mut consume: impl FnMut(&mut [u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        reader.seek(SeekFrom::Start(self.layout.data.start))?;
        let mut remaining = self.layout.data.end - self.layout.data.start;
        let mut buffer = [0; STREAM_BUFFER_BYTES];
        let block = buffer.len() / self.encoding.sample_bytes() * self.encoding.sample_bytes();
        while remaining > 0 {
            let n = remaining.min(block as u64) as usize;
            reader.read_exact(&mut buffer[..n])?;
            consume(&mut buffer[..n])?;
            remaining -= n as u64;
        }
        Ok(())
    }

    fn scan_peak(&self, reader: &mut (impl Read + Seek)) -> io::Result<f64> {
        let mut peak = 0.0f64;
        self.for_blocks(reader, |bytes| {
            for sample in bytes.as_chunks::<4>().0 {
                let value = f32::from_le_bytes(*sample);
                if value.is_finite() {
                    peak = peak.max(f64::from(value).abs());
                }
            }
            Ok(())
        })?;
        Ok(peak)
    }

    /// Streams canonical PCM16, preserving the source sample rate and channels.
    pub fn write_pcm16(
        &self,
        reader: &mut (impl Read + Seek),
        writer: &mut impl Write,
    ) -> io::Result<()> {
        let len = checked_pcm_len(self.sample_count() * 2, MAX_WAV_PCM_BYTES)
            .ok_or_else(|| io::Error::other(WavCapacityExceeded))?;
        writer.write_all(&OpusWave::pcm16_header(
            len,
            self.layout.sample_rate,
            self.layout.channels,
        ))?;
        let scale = if self.peak_abs > 1.0 {
            0.98 / self.peak_abs
        } else {
            1.0
        };
        self.for_blocks(reader, |bytes| {
            let width = self.encoding.sample_bytes();
            let samples = bytes.len() / width;
            for index in 0..samples {
                let offset = index * width;
                let sample = match self.encoding {
                    ImportEncoding::Pcm16 => i16::from_le_bytes([bytes[offset], bytes[offset + 1]]),
                    ImportEncoding::Pcm24 => {
                        let value = i32::from_le_bytes([
                            0,
                            bytes[offset],
                            bytes[offset + 1],
                            bytes[offset + 2],
                        ]) >> 8;
                        (f64::from(value) / 256.0).round() as i16
                    }
                    ImportEncoding::Float32 => {
                        let value = f32::from_le_bytes([
                            bytes[offset],
                            bytes[offset + 1],
                            bytes[offset + 2],
                            bytes[offset + 3],
                        ]);
                        let value = if value.is_nan() {
                            0.0
                        } else if value.is_infinite() {
                            value.signum()
                        } else {
                            value
                        };
                        (f64::from(value) * scale * 32767.0).round() as i16
                    }
                };
                bytes[index * 2..index * 2 + 2].copy_from_slice(&sample.to_le_bytes());
            }
            writer.write_all(&bytes[..samples * 2])
        })
    }
}

fn raw_frame_decoder(
    raw_opus: &[u8],
    sample_rate: u32,
    factory: Option<OpusDecoderFactory>,
) -> Option<Box<dyn OpusStreamDecoder>> {
    if raw_opus.is_empty() || !OpusWave::is_valid_sample_rate(sample_rate) {
        return None;
    }
    factory?(sample_rate)
}

fn decode_packet_into(
    decoder: &mut dyn OpusStreamDecoder,
    packet: &[u8],
    out_pcm16_le: &mut Vec<u8>,
) -> bool {
    if packet.is_empty() || (packet.len() == 1 && packet[0] == 0) {
        return false;
    }
    decoder.decode_trimmed_packet(packet, out_pcm16_le)
}

fn decode_frames_into(
    decoder: &mut dyn OpusStreamDecoder,
    raw_opus: &[u8],
    pcm: &mut Vec<u8>,
) -> bool {
    let mut decoded = false;
    for frame in raw_opus.chunks(FRAME_SIZE) {
        decoded |= OpusWave::decode_frame_into(decoder, frame, pcm);
    }
    decoded
}

fn estimated_pcm_bytes(raw_opus: &[u8], sample_rate: u32) -> usize {
    raw_opus.len().div_ceil(FRAME_SIZE) * (sample_rate as usize / 50) * 2
}

fn mark_samples(sample_rate: u32, marks_ms: &[u64]) -> Vec<usize> {
    let mut samples: Vec<_> = marks_ms
        .iter()
        .map(|&ms| (ms as usize).saturating_mul(sample_rate as usize) / 1000)
        .collect();
    samples.sort_unstable();
    samples
}

fn read_until_full_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

struct OggPageSpec<'a> {
    packets: &'a [&'a [u8]],
    sequence: u32,
    granule: u64,
    bos: bool,
    eos: bool,
}

impl<'a> OggPageSpec<'a> {
    const fn header(packets: &'a [&'a [u8]], sequence: u32, bos: bool) -> Self {
        Self {
            packets,
            sequence,
            granule: 0,
            bos,
            eos: false,
        }
    }
    const fn audio(packets: &'a [&'a [u8]], sequence: u32, granule: u64, eos: bool) -> Self {
        Self {
            packets,
            sequence,
            granule,
            bos: false,
            eos,
        }
    }
}

fn write_ogg_page<W: Write>(
    writer: &mut W,
    out: &mut Vec<u8>,
    page: OggPageSpec<'_>,
    total_written: &mut u64,
) -> io::Result<()> {
    out.clear();
    let mut header_type = 0u8;
    if page.bos {
        header_type |= 0x02;
    }
    if page.eos {
        header_type |= 0x04;
    }
    let mut num_segs = 0usize;
    for pkt in page.packets {
        num_segs += pkt.len() / 255 + 1;
    }
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(header_type);
    out.extend_from_slice(&page.granule.to_le_bytes());
    out.extend_from_slice(&OGG_SERIAL.to_le_bytes());
    out.extend_from_slice(&page.sequence.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.push(num_segs as u8);
    for pkt in page.packets {
        let mut rem = pkt.len();
        while rem >= 255 {
            out.push(255);
            rem -= 255;
        }
        out.push(rem as u8);
    }
    for pkt in page.packets {
        out.extend_from_slice(pkt);
    }
    let crc = OggOpus::ogg_crc(out).to_le_bytes();
    out[22..26].copy_from_slice(&crc);
    writer.write_all(out)?;
    *total_written += out.len() as u64;
    Ok(())
}

fn mix_mark_chimes(pcm: &mut [u8], sample_rate: u32, marks: &[usize], sample_offset: usize) {
    let pairs = pcm.as_chunks_mut::<2>().0;
    let half_window = (sample_rate as usize / 20).max(1);
    let end = sample_offset + pairs.len();
    let first = marks.partition_point(|&mark| mark.saturating_add(half_window) <= sample_offset);
    let mut next_sample = sample_offset;

    for &mark in &marks[first..] {
        let start = mark.saturating_sub(half_window - 1).max(next_sample);
        if start >= end {
            break;
        }
        let stop = mark.saturating_add(half_window).min(end);
        for i in start..stop {
            let pair = &mut pairs[i - sample_offset];
            let phase = 2.0 * core::f64::consts::PI * 880.0 * (i as f64) / f64::from(sample_rate);
            let chime = (phase.sin() * 3000.0) as i16;
            *pair = i16::from_le_bytes(*pair)
                .saturating_add(chime)
                .to_le_bytes();
        }
        // Overlapping marks mix the tone only once, with phase based on the full recording.
        next_sample = stop;
    }
}

/// Stateless WAV header builder and raw Opus frame chunker.
#[derive(Debug, Clone, Copy)]
pub struct OpusWave;

impl OpusWave {
    /// Returns `true` if `sample_rate` is one of the 5 sample rates supported by `libopus`
    /// (`8000`, `12000`, `16000`, `24000`, or `48000` Hz).
    #[must_use]
    pub const fn is_valid_sample_rate(sample_rate: u32) -> bool {
        matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
    }

    /// Builds a 44-byte RIFF/WAVE header for `pcm_length` bytes of 48 kHz mono PCM16 LE audio.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::frame::read_u32_le;
    /// use koe_engine::wav::OpusWave;
    ///
    /// let hdr = OpusWave::wav_header(3840);
    /// assert_eq!(&hdr[0..4], b"RIFF");
    /// assert_eq!(read_u32_le(&hdr, 4), 36 + 3840);
    /// assert_eq!(&hdr[8..12], b"WAVE");
    /// assert_eq!(read_u32_le(&hdr, 40), 3840);
    /// ```
    #[must_use]
    pub const fn wav_header(pcm_length: u32) -> [u8; 44] {
        Self::wav_header_with_rate(pcm_length, WAV_SAMPLE_RATE)
    }

    /// Builds a 44-byte RIFF/WAVE header for `pcm_length` bytes of mono PCM16 LE audio
    /// at `sample_rate` Hz.
    #[must_use]
    pub const fn wav_header_with_rate(pcm_length: u32, sample_rate: u32) -> [u8; 44] {
        Self::pcm16_header(pcm_length, sample_rate, WAV_CHANNELS)
    }

    const fn pcm16_header(pcm_length: u32, sample_rate: u32, channels: u16) -> [u8; 44] {
        let byte_rate: u32 = sample_rate * (channels as u32) * (WAV_BITS_PER_SAMPLE as u32) / 8;
        let block_align: u16 = channels * WAV_BITS_PER_SAMPLE / 8;
        let riff_size = 36u32.wrapping_add(pcm_length);

        let r = riff_size.to_le_bytes();
        let sr = sample_rate.to_le_bytes();
        let br = byte_rate.to_le_bytes();
        let ch = channels.to_le_bytes();
        let ba = block_align.to_le_bytes();
        let bps = WAV_BITS_PER_SAMPLE.to_le_bytes();
        let dl = pcm_length.to_le_bytes();

        [
            b'R', b'I', b'F', b'F', r[0], r[1], r[2], r[3], b'W', b'A', b'V', b'E', b'f', b'm',
            b't', b' ', 16, 0, 0, 0, 1, 0, ch[0], ch[1], sr[0], sr[1], sr[2], sr[3], br[0], br[1],
            br[2], br[3], ba[0], ba[1], bps[0], bps[1], b'd', b'a', b't', b'a', dl[0], dl[1],
            dl[2], dl[3],
        ]
    }

    /// Splits a contiguous buffer into complete 160-byte slices and an optional trailing tail.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::wav::OpusWave;
    ///
    /// let raw = vec![0x78u8; 350];
    /// let (complete, tail) = OpusWave::split_frames(&raw);
    /// assert_eq!(complete.len(), 320);
    /// assert_eq!(tail.len(), 30);
    /// ```
    #[must_use]
    pub fn split_frames(data: &[u8]) -> (&[u8], &[u8]) {
        let complete_len = (data.len() / FRAME_SIZE) * FRAME_SIZE;
        (&data[..complete_len], &data[complete_len..])
    }

    /// Decodes a single raw 160-byte (or shorter) Opus slice by stripping trailing zero
    /// padding via `OggOpus::trim_trailing_zeros` and feeding the trimmed packet to `decoder`.
    pub fn decode_frame_into(
        decoder: &mut dyn OpusStreamDecoder,
        raw_frame: &[u8],
        out_pcm16_le: &mut Vec<u8>,
    ) -> bool {
        if raw_frame.is_empty() {
            return false;
        }
        decode_packet_into(
            decoder,
            OggOpus::trim_trailing_zeros(raw_frame),
            out_pcm16_le,
        )
    }

    /// Splits `raw_opus` into 160-byte D3200 frames (plus any non-empty tail), trims
    /// trailing `0x00` padding on each frame, and decodes all frames into contiguous
    /// mono PCM16 LE bytes at `sample_rate`.
    #[must_use]
    pub fn decode_raw_frames_to_pcm16(
        raw_opus: &[u8],
        sample_rate: u32,
        factory: Option<OpusDecoderFactory>,
    ) -> Option<Vec<u8>> {
        let mut decoder = raw_frame_decoder(raw_opus, sample_rate, factory)?;
        let mut pcm = Vec::with_capacity(estimated_pcm_bytes(raw_opus, sample_rate));
        (decode_frames_into(decoder.as_mut(), raw_opus, &mut pcm) && !pcm.is_empty()).then_some(pcm)
    }

    /// Checks whether the raw Opus stream yields PCM without retaining the decoded audio.
    #[must_use]
    pub fn has_decodable_raw_frame(
        raw_opus: &[u8],
        sample_rate: u32,
        factory: Option<OpusDecoderFactory>,
    ) -> bool {
        let Some(mut decoder) = raw_frame_decoder(raw_opus, sample_rate, factory) else {
            return false;
        };
        let mut pcm = Vec::new();
        raw_opus.chunks(FRAME_SIZE).any(|frame| {
            Self::decode_frame_into(decoder.as_mut(), frame, &mut pcm) && !pcm.is_empty()
        })
    }

    /// Additively mixes an 880 Hz chime (peak amplitude `3000.0`) using saturating `i16`
    /// arithmetic within 50 ms of each mark in `mark_positions_ms`.
    pub fn overlay_mark_chimes_in_place(
        pcm_le_bytes: &mut [u8],
        sample_rate: u32,
        mark_positions_ms: &[u64],
    ) {
        if pcm_le_bytes.len() < 2 || sample_rate == 0 || mark_positions_ms.is_empty() {
            return;
        }
        mix_mark_chimes(
            pcm_le_bytes,
            sample_rate,
            &mark_samples(sample_rate, mark_positions_ms),
            0,
        );
    }

    /// Decodes concatenated 160-byte Opus frames into a complete 44-byte RIFF/WAVE
    /// header followed by mono PCM16 LE samples at `sample_rate`, overlaying 880 Hz
    /// mark chimes when `mark_positions_ms` is non-empty.
    #[must_use]
    pub fn decode_raw_frames_to_wav(
        raw_opus: &[u8],
        sample_rate: u32,
        mark_positions_ms: &[u64],
        factory: Option<OpusDecoderFactory>,
    ) -> Option<Vec<u8>> {
        Self::decode_raw_frames_to_wav_with_limit(
            raw_opus,
            sample_rate,
            mark_positions_ms,
            factory,
            MAX_WAV_PCM_BYTES,
        )
    }

    fn decode_raw_frames_to_wav_with_limit(
        raw_opus: &[u8],
        sample_rate: u32,
        mark_positions_ms: &[u64],
        factory: Option<OpusDecoderFactory>,
        max_pcm_bytes: u32,
    ) -> Option<Vec<u8>> {
        let mut decoder = raw_frame_decoder(raw_opus, sample_rate, factory)?;
        let mut wav = vec![0; WAV_HEADER_BYTES];
        wav.try_reserve_exact(
            estimated_pcm_bytes(raw_opus, sample_rate).min(max_pcm_bytes as usize),
        )
        .ok()?;
        let mut decoded = false;
        let mut pcm_len = 0;
        for frame in raw_opus.chunks(FRAME_SIZE) {
            decoded |= Self::decode_frame_into(decoder.as_mut(), frame, &mut wav);
            pcm_len = checked_pcm_len((wav.len() - WAV_HEADER_BYTES) as u64, max_pcm_bytes)?;
        }
        if !decoded || pcm_len == 0 {
            return None;
        }
        let (header, pcm) = wav.split_at_mut(WAV_HEADER_BYTES);
        Self::overlay_mark_chimes_in_place(pcm, sample_rate, mark_positions_ms);
        header.copy_from_slice(&Self::wav_header_with_rate(pcm_len, sample_rate));
        Some(wav)
    }

    /// Writes a marked PCM16 WAV to a fresh output, reusing one batch buffer.
    /// Returns `Ok(false)` without writing when no frames decode. An overflow
    /// carries [`WavCapacityExceeded`] as the I/O error's inner error. Discard the
    /// partially written output after any error.
    pub fn decode_raw_frames_to_wav_writer<W: Write + Seek>(
        raw_opus: &[u8],
        sample_rate: u32,
        mark_positions_ms: &[u64],
        factory: Option<OpusDecoderFactory>,
        writer: &mut W,
    ) -> io::Result<bool> {
        let Some(mut decoder) = raw_frame_decoder(raw_opus, sample_rate, factory) else {
            return Ok(false);
        };
        const RAW_BATCH_BYTES: usize = WAV_BATCH_FRAMES * FRAME_SIZE;
        let mut pcm = Vec::with_capacity(estimated_pcm_bytes(
            &raw_opus[..raw_opus.len().min(RAW_BATCH_BYTES)],
            sample_rate,
        ));
        let marks = mark_samples(sample_rate, mark_positions_ms);
        let mut written = 0;
        for frames in raw_opus.chunks(RAW_BATCH_BYTES) {
            pcm.clear();
            if !decode_frames_into(decoder.as_mut(), frames, &mut pcm) || pcm.is_empty() {
                continue;
            }
            let next = checked_pcm_len(u64::from(written) + pcm.len() as u64, MAX_WAV_PCM_BYTES)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, WavCapacityExceeded))?;
            if written == 0 {
                writer.write_all(&[0; WAV_HEADER_BYTES])?;
            }
            mix_mark_chimes(&mut pcm, sample_rate, &marks, written as usize / 2);
            writer.write_all(&pcm)?;
            written = next;
        }
        if written == 0 {
            return Ok(false);
        }
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&Self::wav_header_with_rate(written, sample_rate))?;
        Ok(true)
    }

    /// Streams an Ogg Opus bitstream from `reader` and decodes all packets into contiguous
    /// mono PCM16 LE bytes at `sample_rate`.
    pub fn decode_ogg_opus_to_pcm16<R: Read>(
        reader: &mut R,
        sample_rate: u32,
        factory: Option<OpusDecoderFactory>,
    ) -> io::Result<Vec<u8>> {
        if !Self::is_valid_sample_rate(sample_rate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "无效的 Opus 采样率",
            ));
        }
        let Some(mut decoder) = factory.and_then(|f| f(sample_rate)) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "缺少 Opus 解码器",
            ));
        };
        let mut pcm = Vec::new();
        read_audio_packets(reader, |packet| {
            decode_packet_into(decoder.as_mut(), packet, &mut pcm);
            Ok(true)
        })?;
        if pcm.is_empty() {
            return Err(invalid_wave("Ogg Opus 未解码出有效音频"));
        }
        Ok(pcm)
    }

    /// Streams raw concatenated 160-byte D3200 Opus frames from `raw_reader` into a valid
    /// Ogg Opus container on `writer` in O(1) memory, producing byte-for-byte identical output
    /// to [`OggOpus::mux_raw_frames`] and returning the total number of Ogg bytes written.
    pub fn mux_raw_reader_to_ogg_writer<R: Read, W: Write>(
        raw_reader: &mut R,
        writer: &mut W,
    ) -> io::Result<u64> {
        const PAGE_RAW_CAP: usize = FRAMES_PER_PAGE * FRAME_SIZE;
        let mut cur_buf = [0u8; PAGE_RAW_CAP];
        let mut cur_len = read_until_full_or_eof(raw_reader, &mut cur_buf)?;
        if cur_len == 0 {
            return Ok(0);
        }

        let skip = (OPUS_PRE_SKIP_SAMPLES as u16).to_le_bytes();
        let sr = SAMPLE_RATE.to_le_bytes();
        let head: [u8; 19] = [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, skip[0], skip[1], sr[0], sr[1],
            sr[2], sr[3], 0, 0, 0,
        ];
        let tags: [u8; 29] = [
            b'O', b'p', b'u', b's', b'T', b'a', b'g', b's', 13, 0, 0, 0, b'A', b'n', b'k', b'e',
            b'r', b'R', b'e', b'c', b'o', b'r', b'd', b'e', b'r', 0, 0, 0, 0,
        ];

        let mut page_out = Vec::with_capacity(64 + FRAMES_PER_PAGE * (1 + FRAME_SIZE));
        let mut total_written = 0u64;
        let mut seq = 0u32;

        write_ogg_page(
            writer,
            &mut page_out,
            OggPageSpec::header(&[&head], seq, true),
            &mut total_written,
        )?;
        seq += 1;
        write_ogg_page(
            writer,
            &mut page_out,
            OggPageSpec::header(&[&tags], seq, false),
            &mut total_written,
        )?;
        seq += 1;

        let mut granule = 0u64;
        loop {
            let mut lookahead = [0u8; 1];
            let has_more = if cur_len == PAGE_RAW_CAP {
                read_until_full_or_eof(raw_reader, &mut lookahead)? == 1
            } else {
                false
            };

            let mut packets: [&[u8]; FRAMES_PER_PAGE] = [&[]; FRAMES_PER_PAGE];
            let mut count = 0usize;
            if cur_len < FRAME_SIZE {
                packets[0] = OggOpus::trim_trailing_zeros(&cur_buf[..cur_len]);
                count = 1;
            } else {
                let mut offset = 0usize;
                while count < FRAMES_PER_PAGE && offset < cur_len {
                    let end = (offset + FRAME_SIZE).min(cur_len);
                    packets[count] = OggOpus::trim_trailing_zeros(&cur_buf[offset..end]);
                    offset = end;
                    count += 1;
                }
            }
            granule += SAMPLES_PER_FRAME * (count as u64);
            let eos = !has_more;
            write_ogg_page(
                writer,
                &mut page_out,
                OggPageSpec::audio(&packets[..count], seq, granule, eos),
                &mut total_written,
            )?;
            seq += 1;

            if !has_more {
                break;
            }
            cur_buf[0] = lookahead[0];
            cur_len = 1 + read_until_full_or_eof(raw_reader, &mut cur_buf[1..])?;
        }
        Ok(total_written)
    }

    /// Streams the half-open slice range `[start_slice, end_slice)` (`160` bytes/slice) from
    /// a seekable raw D3200 Opus stream into an Ogg Opus container on `writer` in O(1) memory.
    pub fn mux_raw_slice_range_to_ogg_writer<R: Read + Seek, W: Write>(
        raw_reader: &mut R,
        start_slice: u32,
        end_slice: u32,
        writer: &mut W,
    ) -> io::Result<u64> {
        let slice_count = end_slice.saturating_sub(start_slice);
        if slice_count == 0 {
            return Ok(0);
        }
        let byte_start = u64::from(start_slice) * (FRAME_SIZE as u64);
        let byte_len = u64::from(slice_count) * (FRAME_SIZE as u64);
        raw_reader.seek(SeekFrom::Start(byte_start))?;
        let mut limited = raw_reader.take(byte_len);
        Self::mux_raw_reader_to_ogg_writer(&mut limited, writer)
    }

    /// Streams raw 160-byte D3200 Opus frames from `raw_reader` into a marked PCM16 WAV on `writer`,
    /// reusing one 50-frame batch buffer without reading the raw stream into memory.
    ///
    /// Returns `Ok(false)` without writing when no frames decode. Carries [`WavCapacityExceeded`]
    /// on 32-bit RIFF overflow.
    pub fn decode_raw_reader_to_wav_writer<R: Read, W: Write + Seek>(
        raw_reader: &mut R,
        sample_rate: u32,
        mark_positions_ms: &[u64],
        factory: Option<OpusDecoderFactory>,
        writer: &mut W,
    ) -> io::Result<bool> {
        if !Self::is_valid_sample_rate(sample_rate) {
            return Ok(false);
        }
        let Some(mut decoder) = factory.and_then(|f| f(sample_rate)) else {
            return Ok(false);
        };
        const RAW_BATCH_BYTES: usize = WAV_BATCH_FRAMES * FRAME_SIZE;
        let mut raw_batch = [0u8; RAW_BATCH_BYTES];
        let mut pcm = Vec::with_capacity(WAV_BATCH_FRAMES * (sample_rate as usize / 50) * 2);
        let marks = mark_samples(sample_rate, mark_positions_ms);
        let mut written = 0u32;
        loop {
            let n = read_until_full_or_eof(raw_reader, &mut raw_batch)?;
            if n == 0 {
                break;
            }
            pcm.clear();
            if !decode_frames_into(decoder.as_mut(), &raw_batch[..n], &mut pcm) || pcm.is_empty() {
                continue;
            }
            let next = checked_pcm_len(u64::from(written) + pcm.len() as u64, MAX_WAV_PCM_BYTES)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, WavCapacityExceeded))?;
            if written == 0 {
                writer.write_all(&[0; WAV_HEADER_BYTES])?;
            }
            mix_mark_chimes(&mut pcm, sample_rate, &marks, written as usize / 2);
            writer.write_all(&pcm)?;
            written = next;
        }
        if written == 0 {
            return Ok(false);
        }
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&Self::wav_header_with_rate(written, sample_rate))?;
        Ok(true)
    }

    /// Decodes a bounded time window `[start_ms, start_ms + max_duration_ms)` from an Ogg Opus
    /// stream into mono PCM16 LE bytes at `sample_rate`, warming up the decoder across up to
    /// 2 preceding 20 ms packets (`40 ms` pre-roll) while retaining only O(window) PCM memory.
    ///
    /// Returns `(pcm16_bytes, has_more)` where `has_more` is `true` when additional packets
    /// remain at or beyond `start_ms + max_duration_ms`.
    pub fn decode_ogg_opus_window_to_pcm16<R: Read>(
        reader: &mut R,
        sample_rate: u32,
        start_ms: u64,
        max_duration_ms: u64,
        factory: Option<OpusDecoderFactory>,
    ) -> io::Result<(Vec<u8>, bool)> {
        if !Self::is_valid_sample_rate(sample_rate) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "无效的 Opus 采样率",
            ));
        }
        let Some(mut decoder) = factory.and_then(|f| f(sample_rate)) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "缺少 Opus 解码器",
            ));
        };
        if max_duration_ms == 0 {
            return Ok((Vec::new(), false));
        }
        let start_pkt = usize::try_from(start_ms / 20).unwrap_or(usize::MAX);
        let window_pkts = usize::try_from(max_duration_ms.div_ceil(20)).unwrap_or(usize::MAX);
        let end_pkt = start_pkt.saturating_add(window_pkts);
        let preroll_start = start_pkt.saturating_sub(2);

        let mut window_pcm = Vec::new();
        let mut preroll_pcm = Vec::with_capacity((sample_rate as usize / 50) * 2);
        let mut pkt_idx = 0usize;

        let total_packets = read_audio_packets(reader, |packet| {
            let cur = pkt_idx;
            pkt_idx += 1;
            if cur < preroll_start {
                return Ok(true);
            }
            if cur < start_pkt {
                preroll_pcm.clear();
                decode_packet_into(decoder.as_mut(), packet, &mut preroll_pcm);
                return Ok(true);
            }
            if cur < end_pkt {
                decode_packet_into(decoder.as_mut(), packet, &mut window_pcm);
                return Ok(cur + 1 < end_pkt);
            }
            Ok(false)
        })?;

        if start_pkt >= total_packets {
            return Ok((Vec::new(), false));
        }
        if window_pcm.is_empty() {
            return Err(invalid_wave("Ogg Opus 未解码出有效音频"));
        }
        Ok((window_pcm, total_packets > end_pkt))
    }

    /// Streams an Ogg Opus bitstream into a marked PCM16 WAV using one reused batch buffer.
    /// Returns `Ok(false)` without writing when no packets decode. An overflow carries
    /// [`WavCapacityExceeded`] as the I/O error's inner error. Discard partial output on error.
    pub fn decode_ogg_opus_to_wav_writer<R: Read, W: Write + Seek>(
        reader: &mut R,
        sample_rate: u32,
        mark_positions_ms: &[u64],
        factory: Option<OpusDecoderFactory>,
        writer: &mut W,
    ) -> io::Result<bool> {
        if !Self::is_valid_sample_rate(sample_rate) {
            return Ok(false);
        }
        let Some(mut decoder) = factory.and_then(|f| f(sample_rate)) else {
            return Ok(false);
        };
        let batch_cap = WAV_BATCH_FRAMES * (sample_rate as usize / 50) * 2;
        let mut pcm = Vec::with_capacity(batch_cap);
        let marks = mark_samples(sample_rate, mark_positions_ms);
        let mut written = 0u32;
        let mut batch_packets = 0usize;

        let flush = |pcm: &mut Vec<u8>, written: &mut u32, writer: &mut W| -> io::Result<()> {
            if pcm.is_empty() {
                return Ok(());
            }
            let next = checked_pcm_len(u64::from(*written) + pcm.len() as u64, MAX_WAV_PCM_BYTES)
                .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, WavCapacityExceeded)
            })?;
            if *written == 0 {
                writer.write_all(&[0; WAV_HEADER_BYTES])?;
            }
            mix_mark_chimes(pcm, sample_rate, &marks, *written as usize / 2);
            writer.write_all(pcm)?;
            *written = next;
            pcm.clear();
            Ok(())
        };

        read_audio_packets(reader, |packet| {
            decode_packet_into(decoder.as_mut(), packet, &mut pcm);
            batch_packets += 1;
            if batch_packets >= WAV_BATCH_FRAMES || pcm.len() >= batch_cap {
                flush(&mut pcm, &mut written, writer)?;
                batch_packets = 0;
            }
            Ok(true)
        })?;
        flush(&mut pcm, &mut written, writer)?;
        if written == 0 {
            return Ok(false);
        }
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&Self::wav_header_with_rate(written, sample_rate))?;
        Ok(true)
    }

    /// Validates every OggS page magic, sequence, and CRC-32 through EOF along with
    /// `OpusHead`/`OpusTags`, checks every packet is non-empty/non-zero, and decodes
    /// all packets up to 2,500 (50 s) plus periodic 1-in-128 samples and the final packet.
    pub fn verify_ogg_opus_decodable<R: Read>(
        reader: &mut R,
        sample_rate: u32,
        factory: Option<OpusDecoderFactory>,
    ) -> io::Result<bool> {
        const FULL_DECODE_PACKETS: usize = 2_500;
        const SAMPLE_STRIDE: usize = 128;
        if !Self::is_valid_sample_rate(sample_rate) {
            return Ok(false);
        }
        let Some(mut decoder) = factory.and_then(|f| f(sample_rate)) else {
            return Ok(false);
        };
        let mut pcm = Vec::new();
        let mut packet_count = 0usize;
        let mut all_valid = true;
        let mut last_packet: Vec<u8> = Vec::new();
        let mut last_was_decoded = false;
        match read_audio_packets(reader, |packet| {
            let trimmed = OggOpus::trim_trailing_zeros(packet);
            if trimmed.is_empty() || (trimmed.len() == 1 && trimmed[0] == 0) {
                all_valid = false;
                return Ok(false);
            }
            let should_decode =
                packet_count < FULL_DECODE_PACKETS || packet_count.is_multiple_of(SAMPLE_STRIDE);
            if should_decode {
                pcm.clear();
                if !decoder.decode_trimmed_packet(trimmed, &mut pcm) || pcm.is_empty() {
                    all_valid = false;
                    return Ok(false);
                }
                last_was_decoded = true;
            } else {
                last_packet.clear();
                last_packet.extend_from_slice(trimmed);
                last_was_decoded = false;
            }
            packet_count += 1;
            Ok(true)
        }) {
            Ok(_) => {
                if !all_valid || packet_count == 0 {
                    return Ok(false);
                }
                if !last_was_decoded && !last_packet.is_empty() {
                    pcm.clear();
                    if !decoder.decode_trimmed_packet(&last_packet, &mut pcm) || pcm.is_empty() {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Synthesizes a 48 kHz mono PCM16 RIFF/WAVE preview file of `duration_ms`
    /// with a 440 Hz carrier tone and 880 Hz chime within 50 ms of each mark in `mark_positions_ms`.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::ogg_opus::OggOpus;
    /// use koe_engine::wav::OpusWave;
    ///
    /// let wav = OpusWave::build_audible_preview_wav(400, &[300]);
    /// assert!(OggOpus::is_wav(&wav));
    /// assert!(wav.len() > 44);
    /// ```
    #[must_use]
    pub fn build_audible_preview_wav(duration_ms: u64, mark_positions_ms: &[u64]) -> Vec<u8> {
        let clamped_ms = duration_ms.clamp(100, 60_000);
        let sample_rate = WAV_SAMPLE_RATE as usize;
        let total_samples = ((clamped_ms as usize) * sample_rate / 1000).max(1600);
        let pcm_byte_len = (total_samples * 2) as u32;
        let hdr = Self::wav_header(pcm_byte_len);
        let mut out = Vec::with_capacity(44 + pcm_byte_len as usize);
        out.extend_from_slice(&hdr);

        let mark_samples: Vec<usize> = mark_positions_ms
            .iter()
            .map(|&ms| (ms as usize).saturating_mul(sample_rate) / 1000)
            .collect();
        let half_window = sample_rate / 20;

        for i in 0..total_samples {
            let near_mark = mark_samples.iter().any(|&m| i.abs_diff(m) < half_window);
            let freq = if near_mark { 880.0 } else { 440.0 };
            let amp = if near_mark { 6000.0 } else { 1800.0 };
            let phase = 2.0 * core::f64::consts::PI * freq * (i as f64) / (sample_rate as f64);
            let sample = (phase.sin() * amp) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{read_u16_le, read_u32_le};

    struct MockStepDecoder {
        sample_rate: u32,
        step: i16,
    }

    impl OpusStreamDecoder for MockStepDecoder {
        fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        fn decode_trimmed_packet(&mut self, packet: &[u8], out_pcm16_le: &mut Vec<u8>) -> bool {
            if packet.is_empty() || packet[0] != 0x78 {
                return false;
            }
            self.step = self.step.saturating_add(1);
            let samples = (self.sample_rate as usize) / 50;
            out_pcm16_le.reserve(samples * 2);
            for i in 0..samples {
                let val = self.step.saturating_mul(100).saturating_add(i as i16);
                out_pcm16_le.extend_from_slice(&val.to_le_bytes());
            }
            true
        }

        fn reset(&mut self) {
            self.step = 0;
        }
    }

    fn mock_decoder_factory(sample_rate: u32) -> Option<Box<dyn OpusStreamDecoder>> {
        if !OpusWave::is_valid_sample_rate(sample_rate) {
            return None;
        }
        Some(Box::new(MockStepDecoder {
            sample_rate,
            step: 0,
        }))
    }

    #[test]
    fn in_memory_wav_rejects_pcm_beyond_the_riff_limit() {
        let mut raw = [0; 3 * FRAME_SIZE];
        for frame in raw.chunks_mut(FRAME_SIZE) {
            frame[0] = 0x78;
        }
        let factory = Some(mock_decoder_factory as OpusDecoderFactory);
        let decode = |raw| {
            OpusWave::decode_raw_frames_to_wav_with_limit(raw, WAV_SAMPLE_RATE, &[], factory, 3840)
        };
        assert_eq!(decode(&raw[..2 * FRAME_SIZE]).unwrap().len(), 44 + 3840);
        assert!(decode(&raw).is_none());
    }

    #[test]
    fn wav_header_matches_pcm16_48khz_mono_layout() {
        let pcm_len = 172_800u32;
        let hdr = OpusWave::wav_header(pcm_len);
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(read_u32_le(&hdr, 4), 36 + pcm_len);
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[12..16], b"fmt ");
        assert_eq!(read_u32_le(&hdr, 16), 16);
        assert_eq!(read_u16_le(&hdr, 20), 1);
        assert_eq!(read_u16_le(&hdr, 22), 1);
        assert_eq!(read_u32_le(&hdr, 24), 48_000);
        assert_eq!(read_u32_le(&hdr, 28), 96_000);
        assert_eq!(read_u16_le(&hdr, 32), 2);
        assert_eq!(read_u16_le(&hdr, 34), 16);
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(read_u32_le(&hdr, 40), pcm_len);
    }

    #[test]
    fn decode_raw_frames_trims_zeros_and_preserves_state_across_slices() {
        let mut raw = vec![0u8; 320];
        raw[0] = 0x78;
        raw[1] = 0x81;
        raw[160] = 0x78;
        raw[161] = 0x82;

        let pcm16 =
            OpusWave::decode_raw_frames_to_pcm16(&raw, ASR_SAMPLE_RATE, Some(mock_decoder_factory))
                .expect("two valid 160-byte frames must decode at 16 kHz");
        assert_eq!(pcm16.len(), 2 * 320 * 2);
        let first_frame_sample0 = i16::from_le_bytes([pcm16[0], pcm16[1]]);
        let second_frame_sample0 = i16::from_le_bytes([pcm16[640], pcm16[641]]);
        assert_eq!(first_frame_sample0, 100);
        assert_eq!(second_frame_sample0, 200);
    }

    #[test]
    fn overlay_mark_chimes_mixes_in_place_without_clipping() {
        let mut pcm = vec![0u8; 16_000 * 2];
        OpusWave::overlay_mark_chimes_in_place(&mut pcm, 16_000, &[500]);
        let near_mark = i16::from_le_bytes([pcm[8001 * 2], pcm[8001 * 2 + 1]]);
        let far_from_mark = i16::from_le_bytes([pcm[100 * 2], pcm[100 * 2 + 1]]);
        assert_ne!(near_mark, 0);
        assert_eq!(far_from_mark, 0);
    }

    #[test]
    fn parse_pcm_wave_rejects_truncated_chunks_without_panicking() {
        let valid = OpusWave::wav_header_with_rate(4, 16_000);
        let mut full = valid.to_vec();
        full.extend_from_slice(&[1, 0, 2, 0]);
        assert!(parse_pcm_wave(&full).is_ok());
        assert!(parse_pcm_wave(&full[..12]).is_err());
        assert!(parse_pcm_wave(&full[..20]).is_err());
        assert!(parse_pcm_wave(&full[..35]).is_err());
        assert!(parse_pcm_wave(&full[..44]).is_err());
    }

    #[test]
    fn mono_16khz_streams_stereo_48khz_44100hz_and_edge_cases_accurately() {
        let mut stereo_48k = Vec::new();
        let frames_48k: [(i16, i16); 6] = [
            (1000, 3000),
            (9999, -9999),
            (500, 500),
            (-4000, -2000),
            (i16::MAX, i16::MAX),
            (i16::MIN, i16::MIN),
        ];
        for (l, r) in frames_48k {
            stereo_48k.extend_from_slice(&l.to_le_bytes());
            stereo_48k.extend_from_slice(&r.to_le_bytes());
        }
        let wave_48k = PcmWave {
            samples: &stereo_48k,
            sample_rate: 48_000,
            channels: 2,
        };
        let out_48k = wave_48k.mono_16khz();
        assert_eq!(out_48k.len(), 4);
        assert_eq!(i16::from_le_bytes([out_48k[0], out_48k[1]]), 2000);
        assert_eq!(i16::from_le_bytes([out_48k[2], out_48k[3]]), -3000);

        let mut stereo_441 = Vec::new();
        let mut ref_mono_441 = Vec::new();
        for i in 0..441usize {
            let l = ((i as f64 * 0.17).sin() * 20_000.0) as i16;
            let r = ((i as f64 * 0.17).cos() * 12_000.0) as i16;
            stereo_441.extend_from_slice(&l.to_le_bytes());
            stereo_441.extend_from_slice(&r.to_le_bytes());
            ref_mono_441.push((f64::from(l) + f64::from(r)) / 2.0);
        }
        let wave_441 = PcmWave {
            samples: &stereo_441,
            sample_rate: 44_100,
            channels: 2,
        };
        let out_441 = wave_441.mono_16khz();
        let expected_count = (441u64 * 16_000 / 44_100) as usize;
        assert_eq!(out_441.len(), expected_count * 2);
        for index in 0..expected_count {
            let pos = index as f64 * 44_100.0 / 16_000.0;
            let left = pos as usize;
            let right = (left + 1).min(ref_mono_441.len() - 1);
            let weight = pos - left as f64;
            let expected =
                (ref_mono_441[left] * (1.0 - weight) + ref_mono_441[right] * weight).round() as i16;
            let actual = i16::from_le_bytes([out_441[index * 2], out_441[index * 2 + 1]]);
            assert_eq!(
                actual, expected,
                "mismatch at 44.1 kHz output sample {index}"
            );
        }

        let mono_16k_raw: Vec<u8> = [i16::MIN, -1234, 0, 5678, i16::MAX]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let wave_16k = PcmWave {
            samples: &mono_16k_raw,
            sample_rate: 16_000,
            channels: 1,
        };
        assert_eq!(wave_16k.mono_16khz(), mono_16k_raw);

        let mono_8k_raw: Vec<u8> = [0i16, 1000, 2000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let out_8k = PcmWave {
            samples: &mono_8k_raw,
            sample_rate: 8_000,
            channels: 1,
        }
        .mono_16khz();
        let samples_8k: Vec<i16> = out_8k
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        assert_eq!(samples_8k, vec![0, 500, 1000, 1500, 2000, 2000]);

        assert!(PcmWave {
            samples: &[],
            sample_rate: 48_000,
            channels: 2,
        }
        .mono_16khz()
        .is_empty());
    }

    #[test]
    fn opus_stream_decoder_trait_requires_only_send_not_sync() {
        struct NonSyncDecoder(core::cell::Cell<u32>);

        impl OpusStreamDecoder for NonSyncDecoder {
            fn sample_rate(&self) -> u32 {
                self.0.get()
            }

            fn decode_trimmed_packet(
                &mut self,
                _packet: &[u8],
                _out_pcm16_le: &mut Vec<u8>,
            ) -> bool {
                false
            }

            fn reset(&mut self) {}
        }

        let dec: Box<dyn OpusStreamDecoder> =
            Box::new(NonSyncDecoder(core::cell::Cell::new(16_000)));
        assert_eq!(dec.sample_rate(), 16_000);
    }

    #[test]
    fn resample_mono_to_16khz_matches_wav_parse_pipeline_bit_for_bit() {
        for rate in [8_000u32, 16_000, 24_000, 44_100, 48_000, 96_000] {
            let samples: Vec<i16> = (0..960usize)
                .map(|i| {
                    if i == 0 {
                        i16::MIN
                    } else if i == 1 {
                        i16::MAX
                    } else {
                        ((i as f64 * 0.23).sin() * 25_000.0) as i16
                    }
                })
                .collect();
            let direct_bytes: Vec<u8> = resample_mono_to_16khz(&samples, rate)
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect();

            let mut wav = OpusWave::wav_header_with_rate((samples.len() * 2) as u32, rate).to_vec();
            wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
            let via_wav = parse_pcm_wave(&wav).unwrap().mono_16khz();
            assert_eq!(direct_bytes, via_wav, "mismatch at sample_rate={rate}");
        }
        assert!(resample_mono_to_16khz(&[], 48_000).is_empty());
        assert!(resample_mono_to_16khz(&[100, 200], 0).is_empty());
    }

    #[test]
    fn decode_ogg_opus_matches_raw_frame_decoders_and_verifies_stream_integrity() {
        let mut raw = vec![0u8; 65 * FRAME_SIZE];
        for idx in 0..65 {
            let start = idx * FRAME_SIZE;
            raw[start] = 0x78;
            raw[start + 1] = (idx as u8).wrapping_add(1);
        }
        let ogg = OggOpus::mux_raw_frames(&raw);
        let factory = Some(mock_decoder_factory as OpusDecoderFactory);

        let expected_pcm =
            OpusWave::decode_raw_frames_to_pcm16(&raw, ASR_SAMPLE_RATE, factory).expect("raw pcm");
        let streamed_pcm = OpusWave::decode_ogg_opus_to_pcm16(
            &mut io::Cursor::new(&ogg),
            ASR_SAMPLE_RATE,
            factory,
        )
        .expect("ogg pcm");
        assert_eq!(streamed_pcm, expected_pcm);

        let marks = [40u64, 1020];
        let expected_wav =
            OpusWave::decode_raw_frames_to_wav(&raw, WAV_SAMPLE_RATE, &marks, factory)
                .expect("raw wav");
        let mut streamed_wav = io::Cursor::new(Vec::new());
        assert!(OpusWave::decode_ogg_opus_to_wav_writer(
            &mut io::Cursor::new(&ogg),
            WAV_SAMPLE_RATE,
            &marks,
            factory,
            &mut streamed_wav,
        )
        .expect("ogg wav writer"));
        assert_eq!(streamed_wav.into_inner(), expected_wav);

        assert!(OpusWave::verify_ogg_opus_decodable(
            &mut io::Cursor::new(&ogg),
            WAV_SAMPLE_RATE,
            factory,
        )
        .expect("valid stream verifies"));

        let mut corrupted = ogg.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x80;
        assert!(!OpusWave::verify_ogg_opus_decodable(
            &mut io::Cursor::new(&corrupted),
            WAV_SAMPLE_RATE,
            factory,
        )
        .expect("corrupted stream fails verification cleanly"));

        let all_zero_ogg = OggOpus::mux_raw_frames(&vec![0u8; 3 * FRAME_SIZE]);
        assert!(!OpusWave::verify_ogg_opus_decodable(
            &mut io::Cursor::new(&all_zero_ogg),
            WAV_SAMPLE_RATE,
            factory,
        )
        .expect("undecodable frames fail verification"));
        let mut empty_out = io::Cursor::new(Vec::new());
        assert!(!OpusWave::decode_ogg_opus_to_wav_writer(
            &mut io::Cursor::new(&all_zero_ogg),
            WAV_SAMPLE_RATE,
            &[],
            factory,
            &mut empty_out,
        )
        .expect("undecodable ogg writes nothing"));
        assert!(empty_out.into_inner().is_empty());
    }

    struct TrickleReader<'a> {
        data: &'a [u8],
        pos: usize,
        max_chunk: usize,
    }

    impl Read for TrickleReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - self.pos)
                .min(buf.len())
                .min(self.max_chunk.max(1));
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn mux_raw_reader_to_ogg_writer_matches_mux_raw_frames_byte_for_byte() {
        use crate::prng::SplitMix64;

        let mut rng = SplitMix64::new(2026_1213);
        for raw_len in [
            0usize,
            1,
            37,
            FRAME_SIZE - 1,
            FRAME_SIZE,
            FRAME_SIZE + 1,
            FRAMES_PER_PAGE * FRAME_SIZE - 1,
            FRAMES_PER_PAGE * FRAME_SIZE,
            FRAMES_PER_PAGE * FRAME_SIZE + 1,
            125 * FRAME_SIZE,
            125 * FRAME_SIZE + 73,
        ] {
            let mut raw = rng.next_bytes(raw_len);
            for chunk in raw.chunks_mut(FRAME_SIZE) {
                let tail_zeros = chunk.len().min(17);
                let keep = chunk.len() - tail_zeros / 2;
                chunk[keep..].fill(0);
            }
            let expected = OggOpus::mux_raw_frames(&raw);

            let mut streamed = Vec::new();
            let mut trickle = TrickleReader {
                data: &raw,
                pos: 0,
                max_chunk: 7,
            };
            let written = OpusWave::mux_raw_reader_to_ogg_writer(&mut trickle, &mut streamed)
                .expect("streaming ogg mux must succeed");
            assert_eq!(written, expected.len() as u64, "len={raw_len}");
            assert_eq!(streamed, expected, "byte mismatch for len={raw_len}");
        }

        let mut sliced_raw = vec![0u8; 80 * FRAME_SIZE];
        for i in 0..80usize {
            let start = i * FRAME_SIZE;
            sliced_raw[start] = 0x78;
            sliced_raw[start + 1] = (i as u8).wrapping_add(1);
        }
        let mut range_out = Vec::new();
        let range_written = OpusWave::mux_raw_slice_range_to_ogg_writer(
            &mut io::Cursor::new(&sliced_raw),
            12,
            67,
            &mut range_out,
        )
        .expect("slice range ogg mux");
        let expected_range = OggOpus::mux_raw_frames(&sliced_raw[12 * FRAME_SIZE..67 * FRAME_SIZE]);
        assert_eq!(range_written, expected_range.len() as u64);
        assert_eq!(range_out, expected_range);
    }

    #[test]
    fn decode_ogg_opus_window_to_pcm16_warms_up_preroll_and_guards_riff_ceiling() {
        const {
            assert!(SAFE_WAV_DURATION_MS < 44_739_242);
        }
        let safe_48k_bytes = (SAFE_WAV_DURATION_MS / 1_000) * u64::from(WAV_SAMPLE_RATE) * 2;
        assert!(
            u32::try_from(safe_48k_bytes).is_ok() && safe_48k_bytes <= u64::from(MAX_WAV_PCM_BYTES)
        );
        let thirteen_hours_48k_bytes = 13 * 3600 * u64::from(WAV_SAMPLE_RATE) * 2;
        assert!(checked_pcm_len(thirteen_hours_48k_bytes, MAX_WAV_PCM_BYTES).is_none());

        let total_frames = 12usize;
        let mut raw = vec![0u8; total_frames * FRAME_SIZE];
        for idx in 0..total_frames {
            let start = idx * FRAME_SIZE;
            raw[start] = 0x78;
            raw[start + 1] = (idx as u8) + 1;
        }
        let ogg = OggOpus::mux_raw_frames(&raw);
        let factory = Some(mock_decoder_factory as OpusDecoderFactory);

        let decode_win = |start_ms: u64| {
            OpusWave::decode_ogg_opus_window_to_pcm16(&mut io::Cursor::new(&ogg), ASR_SAMPLE_RATE, start_ms, 100, factory).unwrap()
        };
        let (win0, more0) = decode_win(0);
        assert!(more0 && win0.len() == 5 * 320 * 2 && i16::from_le_bytes([win0[0], win0[1]]) == 100);
        let (win1, more1) = decode_win(100);
        assert!(more1 && win1.len() == 5 * 320 * 2 && i16::from_le_bytes([win1[0], win1[1]]) == 300);
        let (win2, more2) = decode_win(200);
        assert!(!more2 && win2.len() == 2 * 320 * 2);
        let (past_eof, more_eof) = decode_win(500);
        assert!(past_eof.is_empty() && !more_eof);

        let marks = [40u64, 180];
        let expected_wav = OpusWave::decode_raw_frames_to_wav(&raw, WAV_SAMPLE_RATE, &marks, factory).unwrap();
        let mut streamed_raw_wav = io::Cursor::new(Vec::new());
        let mut trickle = TrickleReader { data: &raw, pos: 0, max_chunk: 53 };
        assert!(OpusWave::decode_raw_reader_to_wav_writer(&mut trickle, WAV_SAMPLE_RATE, &marks, factory, &mut streamed_raw_wav).unwrap());
        assert_eq!(streamed_raw_wav.into_inner(), expected_wav);
    }
}
