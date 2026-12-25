//! Ogg Opus container muxing and non-reflected `0x04C11DB7` CRC-32 calculation
//! for D3200 raw 160-byte Opus frames (`lib/audio/ogg_opus.dart`).
//!
//! # Examples
//!
//! ```
//! use koe_engine::ogg_opus::OggOpus;
//!
//! let mut raw = vec![0u8; 320];
//! raw[0] = 0x78;
//! raw[160] = 0x78;
//! let ogg = OggOpus::mux_raw_frames(&raw);
//! assert!(OggOpus::is_ogg(&ogg));
//! ```

use std::io;

/// Fixed D3200 BLE/Wi-Fi Opus transport slice size in bytes.
pub const FRAME_SIZE: usize = 160;

/// Opus nominal output sample rate (`48_000` Hz).
pub const SAMPLE_RATE: u32 = 48_000;

/// PCM samples per 20 ms Opus frame at 48 kHz (`960`).
pub const SAMPLES_PER_FRAME: u64 = 960;

/// Logical bitstream serial number (`'ARKR'` = `0x4152_4B52`).
pub const OGG_SERIAL: u32 = 0x4152_4B52;

/// Maximum frames bundled into a single OggS data page.
pub const FRAMES_PER_PAGE: usize = 50;

/// OpusHead pre-skip sample count at 48 kHz (`3840` samples = 80 ms).
pub const OPUS_PRE_SKIP_SAMPLES: usize = 3840;

const OGG_CRC_POLY: u32 = 0x04C1_1DB7;
const OGG_PAGE_HEADER_BYTES: usize = 27;
const MAX_OGG_SEGMENTS: usize = 255;
const MAX_OGG_PACKET_BYTES: usize = 4 * 1024 * 1024;

const fn build_ogg_crc_tables() -> [[u32; 256]; 4] {
    let mut tables = [[0u32; 256]; 4];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ OGG_CRC_POLY;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1usize;
    while t < 4 {
        let mut j = 0usize;
        while j < 256 {
            let prev = tables[t - 1][j];
            tables[t][j] = (prev << 8) ^ tables[0][(prev >> 24) as usize];
            j += 1;
        }
        t += 1;
    }
    tables
}

/// Compile-time Slicing-by-4 lookup tables for non-reflected Ogg CRC-32 (`0x04C11DB7`).
const OGG_CRC_TABLES: [[u32; 256]; 4] = build_ogg_crc_tables();

#[inline(always)]
fn ogg_crc_update(mut crc: u32, data: &[u8]) -> u32 {
    let (chunks, rem) = data.as_chunks::<4>();
    for &chunk in chunks {
        let w = u32::from_be_bytes(chunk);
        let c = crc ^ w;
        crc = OGG_CRC_TABLES[3][(c >> 24) as usize]
            ^ OGG_CRC_TABLES[2][((c >> 16) & 0xFF) as usize]
            ^ OGG_CRC_TABLES[1][((c >> 8) & 0xFF) as usize]
            ^ OGG_CRC_TABLES[0][(c & 0xFF) as usize];
    }
    for &byte in rem {
        let idx = ((crc >> 24) ^ u32::from(byte)) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLES[0][idx];
    }
    crc
}

fn invalid_ogg(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_exact_or_eof<R: io::Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(false)
                } else {
                    Err(invalid_ogg("truncated Ogg page header"))
                };
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn read_exact_ogg<R: io::Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<()> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            Err(invalid_ogg("truncated Ogg page"))
        }
        Err(e) => Err(e),
    }
}

/// Object-safe stateful mono Opus packet encoder implemented by the FFI layer (`libopus`).
pub trait OpusStreamEncoder: Send {
    /// Input PCM sample rate in Hz (`8000`, `12000`, `16000`, `24000`, or `48000`).
    fn sample_rate(&self) -> u32;

    /// Mono PCM samples required for each 20 ms frame (`sample_rate / 50`).
    fn frame_samples(&self) -> usize {
        (self.sample_rate() as usize) / 50
    }

    /// Algorithmic encoder lookahead scaled to 48 kHz for RFC 7845 `OpusHead.pre_skip`.
    fn lookahead_samples_48k(&self) -> u16;

    /// Encodes one 20 ms mono PCM16 frame, replacing `out_packet` with the encoded packet bytes.
    fn encode_frame(&mut self, pcm: &[i16], out_packet: &mut Vec<u8>) -> Result<usize, String>;
}

/// Factory function that constructs a boxed [`OpusStreamEncoder`] for `sample_rate`.
pub type OpusEncoderFactory = fn(sample_rate: u32) -> Option<Box<dyn OpusStreamEncoder>>;

/// Summary returned after encoding PCM16 audio into an RFC 7845 Ogg/Opus stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OggOpusEncodeStats {
    /// Total Ogg/Opus container bytes written.
    pub bytes_written: u64,
    /// Number of 20 ms Opus packets emitted.
    pub audio_packets: usize,
    /// Native Opus sample rate used by the encoder (`8000..=48000`).
    pub encoded_sample_rate: u32,
    /// RFC 7845 `OpusHead.pre_skip` at 48 kHz.
    pub pre_skip: u16,
    /// Output duration in milliseconds derived from EOS granule minus `pre_skip`.
    pub duration_ms: u64,
}

/// Validated metadata extracted from a complete RFC 7845 Ogg/Opus stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OggOpusStreamInfo {
    /// RFC 7845 `OpusHead.pre_skip` at 48 kHz.
    pub pre_skip: u16,
    /// Original input sample rate recorded in `OpusHead`.
    pub input_sample_rate: u32,
    /// Channel count recorded in `OpusHead`.
    pub channels: u8,
    /// Granule position recorded on the final EOS page (48 kHz units).
    pub eos_granule: u64,
    /// Total number of audio packets following `OpusTags`.
    pub audio_packets: usize,
}

impl OggOpusStreamInfo {
    /// Container duration in milliseconds (`(eos_granule - pre_skip) / 48`).
    #[must_use]
    pub const fn duration_ms(&self) -> u64 {
        self.eos_granule
            .saturating_sub(self.pre_skip as u64)
            .saturating_mul(1_000)
            / (SAMPLE_RATE as u64)
    }
}

fn read_ogg_opus_stream<R: io::Read>(
    reader: &mut R,
    mut on_packet: impl FnMut(&[u8]) -> io::Result<bool>,
) -> io::Result<OggOpusStreamInfo> {
    let mut header = [0u8; OGG_PAGE_HEADER_BYTES];
    let mut seg_table = [0u8; MAX_OGG_SEGMENTS];
    let mut body_buf = Vec::new();
    let mut packet_buf = Vec::new();

    let mut page_index = 0u64;
    let mut stream_serial = 0u32;
    let mut expected_seq = 0u32;
    let mut saw_eos = false;
    let mut packet_in_progress = false;
    let mut header_packets_seen = 0u8;
    let mut audio_packets = 0usize;
    let mut invoke_callback = true;
    let mut pre_skip = 0u16;
    let mut input_sample_rate = 0u32;
    let mut channels = 0u8;
    let mut eos_granule = 0u64;

    while read_exact_or_eof(reader, &mut header)? {
        if saw_eos {
            return Err(invalid_ogg("trailing data after Ogg end-of-stream"));
        }
        if &header[0..4] != b"OggS" {
            return Err(invalid_ogg("invalid Ogg capture pattern"));
        }
        if header[4] != 0 {
            return Err(invalid_ogg("unsupported Ogg stream version"));
        }
        let header_type = header[5];
        if header_type & !0x07 != 0 {
            return Err(invalid_ogg("invalid Ogg header type flags"));
        }
        let continued = (header_type & 0x01) != 0;
        let bos = (header_type & 0x02) != 0;
        let eos = (header_type & 0x04) != 0;

        let granule = u64::from_le_bytes([
            header[6], header[7], header[8], header[9], header[10], header[11], header[12],
            header[13],
        ]);
        let serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
        let sequence = u32::from_le_bytes([header[18], header[19], header[20], header[21]]);
        let expected_crc = u32::from_le_bytes([header[22], header[23], header[24], header[25]]);
        let num_segments = usize::from(header[26]);

        if page_index == 0 {
            if !bos || continued {
                return Err(invalid_ogg("first Ogg page must begin a logical bitstream"));
            }
            stream_serial = serial;
            expected_seq = sequence;
        } else {
            if bos {
                return Err(invalid_ogg("unexpected Ogg beginning-of-stream page"));
            }
            if serial != stream_serial {
                return Err(invalid_ogg("Ogg logical bitstream serial mismatch"));
            }
            if sequence != expected_seq {
                return Err(invalid_ogg("Ogg page sequence discontinuity"));
            }
        }
        if continued != packet_in_progress {
            return Err(invalid_ogg("Ogg packet continuation mismatch"));
        }

        let segments = &mut seg_table[..num_segments];
        read_exact_ogg(reader, segments)?;
        let body_len: usize = segments.iter().map(|&b| usize::from(b)).sum();
        if body_buf.len() < body_len {
            body_buf.resize(body_len, 0);
        }
        let body = &mut body_buf[..body_len];
        read_exact_ogg(reader, body)?;

        let mut crc_header = header;
        crc_header[22..26].fill(0);
        let mut crc = ogg_crc_update(0, &crc_header);
        crc = ogg_crc_update(crc, segments);
        crc = ogg_crc_update(crc, body);
        if crc != expected_crc {
            return Err(invalid_ogg("Ogg page CRC mismatch"));
        }

        let mut cursor = 0usize;
        for &lacing in segments.iter() {
            let seg_len = usize::from(lacing);
            let seg = &body[cursor..cursor + seg_len];
            cursor += seg_len;
            let complete = lacing < 255;

            if !invoke_callback && header_packets_seen >= 2 {
                packet_in_progress = !complete;
                if complete {
                    audio_packets += 1;
                }
                continue;
            }

            let packet: &[u8] = if !packet_in_progress && complete {
                seg
            } else {
                if packet_buf.len().saturating_add(seg_len) > MAX_OGG_PACKET_BYTES {
                    return Err(invalid_ogg("Ogg packet exceeds size limit"));
                }
                packet_buf.extend_from_slice(seg);
                if !complete {
                    packet_in_progress = true;
                    continue;
                }
                packet_in_progress = false;
                &packet_buf
            };

            match header_packets_seen {
                0 => {
                    if packet.len() < 19
                        || &packet[..8] != b"OpusHead"
                        || (packet[8] & 0xF0) != 0
                        || packet[9] == 0
                    {
                        return Err(invalid_ogg("missing or invalid OpusHead packet"));
                    }
                    channels = packet[9];
                    pre_skip = u16::from_le_bytes([packet[10], packet[11]]);
                    input_sample_rate =
                        u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]);
                    header_packets_seen = 1;
                }
                1 => {
                    if packet.len() < 8 || &packet[..8] != b"OpusTags" {
                        return Err(invalid_ogg("missing or invalid OpusTags packet"));
                    }
                    header_packets_seen = 2;
                }
                _ => {
                    audio_packets += 1;
                    if invoke_callback && !on_packet(packet)? {
                        invoke_callback = false;
                    }
                }
            }
            if !packet_buf.is_empty() {
                packet_buf.clear();
            }
        }

        if eos {
            eos_granule = granule;
        }
        saw_eos = eos;
        page_index += 1;
        expected_seq = expected_seq.wrapping_add(1);
    }

    if page_index == 0 {
        return Err(invalid_ogg("empty Ogg stream"));
    }
    if header_packets_seen < 2 {
        return Err(invalid_ogg("incomplete Ogg Opus headers"));
    }
    if packet_in_progress {
        return Err(invalid_ogg("unterminated Ogg packet at EOF"));
    }
    if !saw_eos {
        return Err(invalid_ogg("missing Ogg end-of-stream flag"));
    }
    Ok(OggOpusStreamInfo {
        pre_skip,
        input_sample_rate,
        channels,
        eos_granule,
        audio_packets,
    })
}

/// Validates every Ogg page through EOF and returns RFC 7845 stream metadata.
pub fn inspect_ogg_opus<R: io::Read>(reader: &mut R) -> io::Result<OggOpusStreamInfo> {
    read_ogg_opus_stream(reader, |_| Ok(false))
}

/// Streams an Ogg Opus bitstream in O(1) memory, validating every page's `"OggS"` magic,
/// version, CRC-32, logical stream continuity, `OpusHead`, and `OpusTags`.
///
/// Invokes `on_packet` for each audio packet after `OpusTags`. If `on_packet` returns
/// `Ok(false)`, no further packets are passed to `on_packet`, while remaining pages continue
/// to be validated through EOF. Returns the total count of audio packets in the stream.
pub fn read_audio_packets<R: io::Read>(
    reader: &mut R,
    on_packet: impl FnMut(&[u8]) -> io::Result<bool>,
) -> io::Result<usize> {
    Ok(read_ogg_opus_stream(reader, on_packet)?.audio_packets)
}

fn is_native_opus_rate(sample_rate: u32) -> bool {
    matches!(sample_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
}

struct OggOpusPageWriter<'a, W: io::Write> {
    writer: &'a mut W,
    page_buf: Vec<u8>,
    page_segs: Vec<u8>,
    page_body: Vec<u8>,
    page_packets: usize,
    seq: u32,
    granule: u64,
    last_flushed_granule: u64,
    bytes_written: u64,
    audio_packets: usize,
}

impl<'a, W: io::Write> OggOpusPageWriter<'a, W> {
    fn new(writer: &'a mut W, pre_skip: u16, input_sample_rate: u32) -> io::Result<Self> {
        let mut muxer = Self {
            writer,
            page_buf: Vec::with_capacity(4096),
            page_segs: Vec::with_capacity(MAX_OGG_SEGMENTS),
            page_body: Vec::with_capacity(8192),
            page_packets: 0,
            seq: 0,
            granule: 0,
            last_flushed_granule: 0,
            bytes_written: 0,
            audio_packets: 0,
        };
        let head = OggOpus::opus_head_with_pre_skip(1, input_sample_rate, pre_skip);
        let tags = OggOpus::koe_opus_tags();
        muxer.write_raw_page(&[&head], 0, true, false)?;
        muxer.write_raw_page(&[&tags], 0, false, false)?;
        Ok(muxer)
    }

    fn write_raw_page(
        &mut self,
        packets: &[&[u8]],
        granule: u64,
        bos: bool,
        eos: bool,
    ) -> io::Result<()> {
        self.page_buf.clear();
        OggOpus::append_page(
            &mut self.page_buf,
            packets,
            OggPageSpec {
                serial: OGG_SERIAL,
                sequence: self.seq,
                granule,
                bos,
                eos,
            },
        );
        self.writer.write_all(&self.page_buf)?;
        self.bytes_written = self.bytes_written.saturating_add(self.page_buf.len() as u64);
        self.seq = self.seq.wrapping_add(1);
        Ok(())
    }

    fn flush_pending(&mut self, granule: u64, eos: bool) -> io::Result<()> {
        if self.page_packets == 0 {
            return Ok(());
        }
        self.page_buf.clear();
        let header_type = if eos { 0x04u8 } else { 0u8 };
        self.page_buf.extend_from_slice(b"OggS");
        self.page_buf.push(0);
        self.page_buf.push(header_type);
        self.page_buf.extend_from_slice(&granule.to_le_bytes());
        self.page_buf.extend_from_slice(&OGG_SERIAL.to_le_bytes());
        self.page_buf.extend_from_slice(&self.seq.to_le_bytes());
        self.page_buf.extend_from_slice(&[0, 0, 0, 0]);
        self.page_buf.push(self.page_segs.len() as u8);
        self.page_buf.extend_from_slice(&self.page_segs);
        self.page_buf.extend_from_slice(&self.page_body);
        let crc = OggOpus::ogg_crc(&self.page_buf).to_le_bytes();
        self.page_buf[22..26].copy_from_slice(&crc);
        self.writer.write_all(&self.page_buf)?;
        self.bytes_written = self.bytes_written.saturating_add(self.page_buf.len() as u64);
        self.seq = self.seq.wrapping_add(1);
        self.last_flushed_granule = granule;
        self.page_segs.clear();
        self.page_body.clear();
        self.page_packets = 0;
        Ok(())
    }

    fn push_packet(&mut self, packet: &[u8]) -> io::Result<()> {
        if packet.is_empty() {
            return Err(invalid_ogg("encoder emitted empty Opus packet"));
        }
        let segs_needed = packet.len() / 255 + 1;
        if segs_needed > MAX_OGG_SEGMENTS {
            return Err(invalid_ogg("Opus packet exceeds single Ogg page segment limit"));
        }
        if self.page_packets >= FRAMES_PER_PAGE
            || self.page_segs.len() + segs_needed > MAX_OGG_SEGMENTS
        {
            let cur_granule = self.granule;
            self.flush_pending(cur_granule, false)?;
        }
        let mut rem = packet.len();
        while rem >= 255 {
            self.page_segs.push(255);
            rem -= 255;
        }
        self.page_segs.push(rem as u8);
        self.page_body.extend_from_slice(packet);
        self.page_packets += 1;
        self.audio_packets += 1;
        self.granule = self.granule.saturating_add(SAMPLES_PER_FRAME);
        Ok(())
    }

    fn finish(mut self, target_eos_granule: u64) -> io::Result<(u64, usize, u64)> {
        if self.audio_packets == 0 {
            return Err(invalid_ogg("cannot finalize empty Ogg Opus stream"));
        }
        let eos_granule = if self.granule > self.last_flushed_granule {
            target_eos_granule
                .min(self.granule)
                .max(self.last_flushed_granule.saturating_add(1))
        } else {
            self.granule
        };
        self.flush_pending(eos_granule, true)?;
        Ok((self.bytes_written, self.audio_packets, eos_granule))
    }
}

struct FramePump<'a, W: io::Write> {
    encoder: Box<dyn OpusStreamEncoder>,
    muxer: OggOpusPageWriter<'a, W>,
    frame_samples: usize,
    frame_buf: Vec<i16>,
    pkt_buf: Vec<u8>,
}

impl<'a, W: io::Write> FramePump<'a, W> {
    fn push_sample(&mut self, sample: i16) -> io::Result<()> {
        self.frame_buf.push(sample);
        if self.frame_buf.len() == self.frame_samples {
            self.encode_current_frame()?;
        }
        Ok(())
    }

    fn encode_slice(&mut self, samples: &[i16]) -> io::Result<()> {
        let mut rest = samples;
        if !self.frame_buf.is_empty() {
            let need = self.frame_samples - self.frame_buf.len();
            let take = need.min(rest.len());
            self.frame_buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.frame_buf.len() == self.frame_samples {
                self.encode_current_frame()?;
            }
        }
        while rest.len() >= self.frame_samples {
            self.encode_raw_frame(&rest[..self.frame_samples])?;
            rest = &rest[self.frame_samples..];
        }
        if !rest.is_empty() {
            self.frame_buf.extend_from_slice(rest);
        }
        Ok(())
    }

    fn encode_current_frame(&mut self) -> io::Result<()> {
        self.encoder
            .encode_frame(&self.frame_buf, &mut self.pkt_buf)
            .map_err(|msg| io::Error::other(format!("Opus 编码失败：{msg}")))?;
        self.frame_buf.clear();
        self.muxer.push_packet(&self.pkt_buf)
    }

    fn encode_raw_frame(&mut self, frame: &[i16]) -> io::Result<()> {
        self.encoder
            .encode_frame(frame, &mut self.pkt_buf)
            .map_err(|msg| io::Error::other(format!("Opus 编码失败：{msg}")))?;
        self.muxer.push_packet(&self.pkt_buf)
    }

    fn flush_tail(
        mut self,
        lookahead_enc: u64,
        pre_skip: u16,
        enc_rate: u32,
        target_eos_granule: u64,
    ) -> io::Result<OggOpusEncodeStats> {
        for _ in 0..lookahead_enc {
            self.push_sample(0)?;
        }
        if !self.frame_buf.is_empty() {
            self.frame_buf.resize(self.frame_samples, 0);
            self.encode_current_frame()?;
        }
        let (bytes_written, audio_packets, eos_granule) = self.muxer.finish(target_eos_granule)?;
        let duration_ms = eos_granule
            .saturating_sub(u64::from(pre_skip))
            .saturating_mul(1_000)
            / u64::from(SAMPLE_RATE);
        Ok(OggOpusEncodeStats {
            bytes_written,
            audio_packets,
            encoded_sample_rate: enc_rate,
            pre_skip,
            duration_ms,
        })
    }
}

fn prepare_frame_pump<'a, W: io::Write>(
    input_sample_rate: u32,
    factory: OpusEncoderFactory,
    writer: &'a mut W,
) -> io::Result<(FramePump<'a, W>, u32, u16, u64)> {
    if !(8_000..=96_000).contains(&input_sample_rate) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PCM 采样率超出支持范围（8–96 kHz）",
        ));
    }
    let enc_rate = if is_native_opus_rate(input_sample_rate) {
        input_sample_rate
    } else {
        SAMPLE_RATE
    };
    let encoder = factory(enc_rate).ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "缺少 Opus 编码器")
    })?;
    let frame_samples = encoder.frame_samples();
    if frame_samples == 0 || frame_samples != (enc_rate as usize) / 50 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Opus 编码器帧长无效",
        ));
    }
    let pre_skip = encoder.lookahead_samples_48k();
    let ratio_48k = u64::from(SAMPLE_RATE / enc_rate);
    let muxer = OggOpusPageWriter::new(writer, pre_skip, input_sample_rate)?;
    let pump = FramePump {
        encoder,
        muxer,
        frame_samples,
        frame_buf: Vec::with_capacity(frame_samples),
        pkt_buf: Vec::with_capacity(512),
    };
    Ok((pump, enc_rate, pre_skip, ratio_48k))
}

/// Encodes mono PCM16 samples at `input_sample_rate` Hz into an RFC 7845 Ogg/Opus byte vector.
/// Non-Opus sample rates (such as `44_100` Hz) are linearly resampled to `48_000` Hz.
pub fn encode_pcm16_to_ogg_opus(
    samples: &[i16],
    input_sample_rate: u32,
    factory: OpusEncoderFactory,
) -> io::Result<Vec<u8>> {
    if samples.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "音频采样为空，无法编码为 Opus",
        ));
    }
    let mut out = Vec::with_capacity((samples.len() / 16).max(256));
    let (mut pump, enc_rate, pre_skip, ratio_48k) =
        prepare_frame_pump(input_sample_rate, factory, &mut out)?;
    let total_enc_samples = if enc_rate == input_sample_rate {
        pump.encode_slice(samples)?;
        samples.len() as u64
    } else {
        let out_count = (samples.len() as u64)
            .saturating_mul(u64::from(enc_rate))
            / u64::from(input_sample_rate);
        if out_count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "重采样后音频为空",
            ));
        }
        let max_idx = samples.len() - 1;
        for out_idx in 0..out_count {
            let pos = (out_idx as f64) * f64::from(input_sample_rate) / f64::from(enc_rate);
            let left_idx = (pos as usize).min(max_idx);
            let right_idx = (left_idx + 1).min(max_idx);
            let frac = pos - left_idx as f64;
            let val = if right_idx == left_idx || frac == 0.0 {
                samples[left_idx]
            } else {
                let left = f64::from(samples[left_idx]);
                let right = f64::from(samples[right_idx]);
                (left * (1.0 - frac) + right * frac)
                    .round()
                    .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
            };
            pump.push_sample(val)?;
        }
        out_count
    };
    let lookahead_enc = u64::from(pre_skip).div_ceil(ratio_48k);
    let target_eos_granule =
        u64::from(pre_skip).saturating_add(total_enc_samples.saturating_mul(ratio_48k));
    let _ = pump.flush_tail(lookahead_enc, pre_skip, enc_rate, target_eos_granule)?;
    Ok(out)
}

/// Streams little-endian PCM16 audio (`1` or `2` channels, `total_frames` frames at
/// `input_sample_rate` Hz) from `reader` into an RFC 7845 Ogg/Opus container on `writer`
/// in O(1) memory, downmixing stereo cleanly to mono and resampling non-Opus rates to `48_000` Hz.
pub fn encode_pcm16_reader_to_ogg_opus<R: io::Read, W: io::Write>(
    reader: &mut R,
    input_sample_rate: u32,
    channels: u16,
    total_frames: u64,
    factory: OpusEncoderFactory,
    writer: &mut W,
) -> io::Result<OggOpusEncodeStats> {
    if !(1..=2).contains(&channels) || total_frames == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "仅支持非空单声道或双声道 PCM16 音频",
        ));
    }
    let (mut pump, enc_rate, pre_skip, ratio_48k) =
        prepare_frame_pump(input_sample_rate, factory, writer)?;
    let frame_bytes = usize::from(channels) * 2;
    let total_enc_samples = if enc_rate == input_sample_rate {
        let mut raw_buf = vec![0u8; pump.frame_samples * frame_bytes];
        let mut remaining = total_frames;
        while remaining > 0 {
            let chunk_frames = remaining.min(pump.frame_samples as u64) as usize;
            let slice = &mut raw_buf[..chunk_frames * frame_bytes];
            reader.read_exact(slice)?;
            if channels == 1 {
                for pair in slice.as_chunks::<2>().0 {
                    pump.push_sample(i16::from_le_bytes(*pair))?;
                }
            } else {
                for quad in slice.as_chunks::<4>().0 {
                    let left = i32::from(i16::from_le_bytes([quad[0], quad[1]]));
                    let right = i32::from(i16::from_le_bytes([quad[2], quad[3]]));
                    pump.push_sample(((left + right) / 2) as i16)?;
                }
            }
            remaining -= chunk_frames as u64;
        }
        total_frames
    } else {
        let out_count = total_frames.saturating_mul(u64::from(enc_rate))
            / u64::from(input_sample_rate);
        if out_count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "重采样后音频为空",
            ));
        }
        let max_in_idx = total_frames - 1;
        let mut raw = [0u8; 4];
        let mut next_in = 0u64;
        let mut prev_val = 0.0f64;
        let mut cur_val = 0.0f64;
        let read_mono = |reader: &mut R, raw: &mut [u8; 4]| -> io::Result<f64> {
            reader.read_exact(&mut raw[..frame_bytes])?;
            let left = f64::from(i16::from_le_bytes([raw[0], raw[1]]));
            if channels == 1 {
                Ok(left)
            } else {
                let right = f64::from(i16::from_le_bytes([raw[2], raw[3]]));
                Ok((left + right) * 0.5)
            }
        };
        for out_idx in 0..out_count {
            let pos = (out_idx as f64) * f64::from(input_sample_rate) / f64::from(enc_rate);
            let left_idx = (pos as u64).min(max_in_idx);
            let right_idx = (left_idx + 1).min(max_in_idx);
            let frac = pos - left_idx as f64;
            while next_in <= right_idx {
                prev_val = cur_val;
                cur_val = read_mono(reader, &mut raw)?;
                next_in += 1;
            }
            let sample = if right_idx == left_idx || frac == 0.0 {
                let val = if left_idx + 1 == next_in { cur_val } else { prev_val };
                val.round()
            } else {
                let left = if left_idx + 1 == next_in { cur_val } else { prev_val };
                (left * (1.0 - frac) + cur_val * frac).round()
            };
            pump.push_sample(sample.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16)?;
        }
        out_count
    };
    let lookahead_enc = u64::from(pre_skip).div_ceil(ratio_48k);
    let target_eos_granule =
        u64::from(pre_skip).saturating_add(total_enc_samples.saturating_mul(ratio_48k));
    pump.flush_tail(lookahead_enc, pre_skip, enc_rate, target_eos_granule)
}

/// Stateless Ogg Opus container muxer and header recognizer.
#[derive(Debug, Clone, Copy)]
pub struct OggOpus;

impl OggOpus {
    /// Returns `true` if `bytes` begins with the 4-byte `"OggS"` capture pattern.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::ogg_opus::OggOpus;
    ///
    /// assert!(OggOpus::is_ogg(b"OggS\x00\x02"));
    /// assert!(!OggOpus::is_ogg(b"RIFF"));
    /// ```
    #[must_use]
    pub fn is_ogg(bytes: &[u8]) -> bool {
        bytes.len() >= 4 && &bytes[0..4] == b"OggS"
    }

    /// Returns `true` if `bytes` has a valid 12-byte `"RIFF....WAVE"` header.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::ogg_opus::OggOpus;
    ///
    /// assert!(OggOpus::is_wav(b"RIFF\x24\x00\x00\x00WAVE"));
    /// assert!(!OggOpus::is_wav(b"OggS"));
    /// ```
    #[must_use]
    pub fn is_wav(bytes: &[u8]) -> bool {
        bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
    }

    /// Strips trailing `0x00` padding bytes from a fixed 160-byte transport frame,
    /// always preserving at least 1 byte so empty packets are never emitted.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::ogg_opus::OggOpus;
    ///
    /// assert_eq!(OggOpus::trim_trailing_zeros(&[0x78, 0x12, 0x00, 0x00]), &[0x78, 0x12]);
    /// assert_eq!(OggOpus::trim_trailing_zeros(&[0x00, 0x00]), &[0x00]);
    /// ```
    #[must_use]
    pub fn trim_trailing_zeros(frame: &[u8]) -> &[u8] {
        let mut n = frame.len();
        while n > 1 && frame[n - 1] == 0 {
            n -= 1;
        }
        &frame[..n]
    }

    /// Computes the non-reflected Ogg CRC-32 (`0x04C11DB7`) using the compile-time
    /// 256-entry lookup table.
    ///
    /// # Examples
    ///
    /// ```
    /// use koe_engine::ogg_opus::OggOpus;
    ///
    /// assert_eq!(OggOpus::ogg_crc(b"OggS"), 0x5FB0_A94F);
    /// assert_eq!(OggOpus::ogg_crc(b""), 0);
    /// ```
    #[inline]
    #[must_use]
    pub fn ogg_crc(data: &[u8]) -> u32 {
        ogg_crc_update(0, data)
    }

    /// Muxes concatenated 160-byte Opus frames into a complete Ogg Opus byte buffer
    /// using pre-sized single-buffer allocation and table-driven CRC-32.
    #[inline]
    #[must_use]
    pub fn mux_raw_frames(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Self::mux_raw_frames_into(raw, &mut out);
        out
    }

    /// Muxes concatenated 160-byte Opus frames into `out`, reusing its capacity.
    #[inline]
    pub fn mux_raw_frames_into(raw: &[u8], out: &mut Vec<u8>) {
        out.clear();
        if raw.is_empty() {
            return;
        }
        let num_frames = if raw.len() >= FRAME_SIZE {
            raw.len().div_ceil(FRAME_SIZE)
        } else {
            1
        };
        let num_audio_pages = num_frames.div_ceil(FRAMES_PER_PAGE);
        let estimated_cap = 128 + num_audio_pages * 80 + raw.len();
        out.reserve(estimated_cap);

        let head = Self::opus_head(1, SAMPLE_RATE);
        let tags = Self::opus_tags();
        let mut seq = 0u32;

        Self::append_page(
            out,
            &[&head],
            OggPageSpec {
                serial: OGG_SERIAL,
                sequence: seq,
                granule: 0,
                bos: true,
                eos: false,
            },
        );
        seq += 1;
        Self::append_page(
            out,
            &[&tags],
            OggPageSpec {
                serial: OGG_SERIAL,
                sequence: seq,
                granule: 0,
                bos: false,
                eos: false,
            },
        );
        seq += 1;

        let mut granule = 0u64;
        if raw.len() < FRAME_SIZE {
            let trimmed = Self::trim_trailing_zeros(raw);
            granule += SAMPLES_PER_FRAME;
            Self::append_page(
                out,
                &[trimmed],
                OggPageSpec {
                    serial: OGG_SERIAL,
                    sequence: seq,
                    granule,
                    bos: false,
                    eos: true,
                },
            );
            return;
        }

        let mut offset = 0usize;
        let mut packets: [&[u8]; FRAMES_PER_PAGE] = [&[]; FRAMES_PER_PAGE];
        while offset < raw.len() {
            let mut count = 0usize;
            while count < FRAMES_PER_PAGE && offset < raw.len() {
                let end = (offset + FRAME_SIZE).min(raw.len());
                packets[count] = Self::trim_trailing_zeros(&raw[offset..end]);
                offset = end;
                count += 1;
            }
            granule += SAMPLES_PER_FRAME * (count as u64);
            let eos = offset >= raw.len();
            Self::append_page(
                out,
                &packets[..count],
                OggPageSpec {
                    serial: OGG_SERIAL,
                    sequence: seq,
                    granule,
                    bos: false,
                    eos,
                },
            );
            seq += 1;
        }
    }

    fn opus_head(channels: u8, sample_rate: u32) -> [u8; 19] {
        Self::opus_head_with_pre_skip(channels, sample_rate, OPUS_PRE_SKIP_SAMPLES as u16)
    }

    fn opus_head_with_pre_skip(channels: u8, sample_rate: u32, pre_skip: u16) -> [u8; 19] {
        let skip = pre_skip.to_le_bytes();
        let sr = sample_rate.to_le_bytes();
        [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, channels, skip[0], skip[1], sr[0],
            sr[1], sr[2], sr[3], 0, 0, 0,
        ]
    }

    fn opus_tags() -> [u8; 29] {
        [
            b'O', b'p', b'u', b's', b'T', b'a', b'g', b's', 13, 0, 0, 0, b'A', b'n', b'k', b'e',
            b'r', b'R', b'e', b'c', b'o', b'r', b'd', b'e', b'r', 0, 0, 0, 0,
        ]
    }

    fn koe_opus_tags() -> [u8; 19] {
        [
            b'O', b'p', b'u', b's', b'T', b'a', b'g', b's', 3, 0, 0, 0, b'K', b'o', b'e', 0, 0, 0,
            0,
        ]
    }

    fn append_page(out: &mut Vec<u8>, packets: &[&[u8]], spec: OggPageSpec) {
        let page_start = out.len();
        let mut header_type = 0u8;
        if spec.bos {
            header_type |= 0x02;
        }
        if spec.eos {
            header_type |= 0x04;
        }

        let mut num_segs = 0usize;
        for pkt in packets {
            num_segs += pkt.len() / 255 + 1;
        }

        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(header_type);
        out.extend_from_slice(&spec.granule.to_le_bytes());
        out.extend_from_slice(&spec.serial.to_le_bytes());
        out.extend_from_slice(&spec.sequence.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.push(num_segs as u8);

        for pkt in packets {
            let mut rem = pkt.len();
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }
        for pkt in packets {
            out.extend_from_slice(pkt);
        }

        let crc = Self::ogg_crc(&out[page_start..]);
        let crc_bytes = crc.to_le_bytes();
        out[page_start + 22..page_start + 26].copy_from_slice(&crc_bytes);
    }
}

#[derive(Debug, Clone, Copy)]
struct OggPageSpec {
    serial: u32,
    sequence: u32,
    granule: u64,
    bos: bool,
    eos: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prng::SplitMix64;

    fn ogg_crc_bitwise(data: &[u8]) -> u32 {
        let mut crc: u32 = 0;
        for &byte in data {
            crc ^= u32::from(byte) << 24;
            for _ in 0..8 {
                if (crc & 0x8000_0000) != 0 {
                    crc = (crc << 1) ^ OGG_CRC_POLY;
                } else {
                    crc <<= 1;
                }
            }
        }
        crc
    }

    #[test]
    fn fast_table_crc_matches_bitwise_crc() {
        let mut rng = SplitMix64::new(2026);
        for len in [0, 1, 19, 29, 160, 1024, 8192] {
            let data = rng.next_bytes(len);
            assert_eq!(OggOpus::ogg_crc(&data), ogg_crc_bitwise(&data));
        }
    }

    #[test]
    fn muxed_pages_match_bitwise_crc_oracle_and_sequence_headers() {
        let mut rng = SplitMix64::new(77);
        let raw = rng.next_bytes(160 * 65);
        let muxed = OggOpus::mux_raw_frames(&raw);
        assert!(OggOpus::is_ogg(&muxed));

        let mut pos = 0usize;
        let mut expected_seq = 0u32;
        let mut saw_bos = false;
        let mut saw_eos = false;
        while pos < muxed.len() {
            assert_eq!(&muxed[pos..pos + 4], b"OggS");
            let header_type = muxed[pos + 5];
            let seq = u32::from_le_bytes([
                muxed[pos + 18],
                muxed[pos + 19],
                muxed[pos + 20],
                muxed[pos + 21],
            ]);
            let stored_crc = u32::from_le_bytes([
                muxed[pos + 22],
                muxed[pos + 23],
                muxed[pos + 24],
                muxed[pos + 25],
            ]);
            let seg_count = usize::from(muxed[pos + 26]);
            let body_len: usize = muxed[pos + 27..pos + 27 + seg_count]
                .iter()
                .map(|&b| usize::from(b))
                .sum();
            let page_end = pos + 27 + seg_count + body_len;

            let mut page_copy = muxed[pos..page_end].to_vec();
            page_copy[22..26].fill(0);
            assert_eq!(stored_crc, ogg_crc_bitwise(&page_copy));
            assert_eq!(seq, expected_seq);
            if expected_seq == 0 {
                assert_ne!(header_type & 0x02, 0);
                saw_bos = true;
            }
            if page_end == muxed.len() {
                assert_ne!(header_type & 0x04, 0);
                saw_eos = true;
            }

            expected_seq += 1;
            pos = page_end;
        }
        assert!(saw_bos && saw_eos);
        assert_eq!(expected_seq, 4);
    }

    fn build_custom_ogg_page(
        packets_and_complete: &[(&[u8], bool)],
        serial: u32,
        sequence: u32,
        granule: u64,
        continued: bool,
        bos: bool,
        eos: bool,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut header_type = 0u8;
        if continued {
            header_type |= 0x01;
        }
        if bos {
            header_type |= 0x02;
        }
        if eos {
            header_type |= 0x04;
        }
        let mut segs = Vec::new();
        for &(chunk, complete) in packets_and_complete {
            let mut rem = chunk.len();
            while rem >= 255 {
                segs.push(255u8);
                rem -= 255;
            }
            if complete {
                segs.push(rem as u8);
            } else {
                assert_eq!(rem, 0, "incomplete cross-page chunk must be a multiple of 255");
            }
        }
        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(header_type);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&sequence.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.push(segs.len() as u8);
        out.extend_from_slice(&segs);
        for &(chunk, _) in packets_and_complete {
            out.extend_from_slice(chunk);
        }
        let crc = OggOpus::ogg_crc(&out);
        out[22..26].copy_from_slice(&crc.to_le_bytes());
        out
    }

    #[test]
    fn read_audio_packets_roundtrips_mux_raw_frames_across_page_counts() {
        let mut rng = SplitMix64::new(9001);
        for frame_count in [1usize, 50, 125] {
            let mut raw = vec![0u8; frame_count * FRAME_SIZE];
            let mut expected = Vec::with_capacity(frame_count);
            for idx in 0..frame_count {
                let payload_len = 1 + (idx * 17) % (FRAME_SIZE - 1);
                let payload = rng.next_bytes(payload_len);
                let start = idx * FRAME_SIZE;
                raw[start..start + payload_len].copy_from_slice(&payload);
                if raw[start + payload_len - 1] == 0 {
                    raw[start + payload_len - 1] = 0x7F;
                }
                expected.push(OggOpus::trim_trailing_zeros(&raw[start..start + FRAME_SIZE]).to_vec());
            }
            let ogg = OggOpus::mux_raw_frames(&raw);
            let mut cursor = io::Cursor::new(&ogg);
            let mut got = Vec::new();
            let count = read_audio_packets(&mut cursor, |pkt| {
                got.push(pkt.to_vec());
                Ok(true)
            })
            .expect("valid muxed Ogg Opus must demux");
            assert_eq!(count, frame_count);
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn read_audio_packets_reassembles_multi_segment_and_cross_page_packets() {
        let head = OggOpus::opus_head(1, SAMPLE_RATE);
        let tags = OggOpus::opus_tags();
        let mut rng = SplitMix64::new(42);
        let exact_255 = rng.next_bytes(255);
        let multi_seg = rng.next_bytes(610);
        let cross_page = rng.next_bytes(700);
        let trailing = rng.next_bytes(40);

        let mut stream = Vec::new();
        stream.extend(build_custom_ogg_page(&[(&head, true)], OGG_SERIAL, 0, 0, false, true, false));
        stream.extend(build_custom_ogg_page(&[(&tags, true)], OGG_SERIAL, 1, 0, false, false, false));
        stream.extend(build_custom_ogg_page(
            &[(&exact_255, true), (&multi_seg, true), (&cross_page[..510], false)],
            OGG_SERIAL,
            2,
            960 * 2,
            false,
            false,
            false,
        ));
        stream.extend(build_custom_ogg_page(
            &[(&cross_page[510..], true), (&trailing, true)],
            OGG_SERIAL,
            3,
            960 * 4,
            true,
            false,
            true,
        ));

        let mut packets = Vec::new();
        let count = read_audio_packets(&mut io::Cursor::new(&stream), |pkt| {
            packets.push(pkt.to_vec());
            Ok(true)
        })
        .expect("multi-segment and cross-page stream must demux");
        assert_eq!(count, 4);
        assert_eq!(packets, vec![exact_255, multi_seg, cross_page, trailing]);
    }

    #[test]
    fn read_audio_packets_validates_trailing_crc_even_after_callback_stops() {
        let mut rng = SplitMix64::new(123);
        let raw = rng.next_bytes(FRAME_SIZE * 125);
        let ogg = OggOpus::mux_raw_frames(&raw);

        let mut seen = 0usize;
        let total = read_audio_packets(&mut io::Cursor::new(&ogg), |_| {
            seen += 1;
            Ok(false)
        })
        .expect("early stop still succeeds on valid stream");
        assert_eq!(seen, 1);
        assert_eq!(total, 125);

        let mut corrupted_tail = ogg.clone();
        let last = corrupted_tail.len() - 1;
        corrupted_tail[last] ^= 0x01;
        let err = read_audio_packets(&mut io::Cursor::new(&corrupted_tail), |_| Ok(false))
            .expect_err("corrupted trailing page CRC must still be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_audio_packets_rejects_corrupt_truncated_and_invalid_headers() {
        let mut raw = vec![0u8; FRAME_SIZE * 3];
        raw[0] = 0x78;
        raw[FRAME_SIZE] = 0x78;
        raw[FRAME_SIZE * 2] = 0x78;
        let valid = OggOpus::mux_raw_frames(&raw);

        let mut bad_crc = valid.clone();
        bad_crc[22] ^= 0xFF;
        assert_eq!(
            read_audio_packets(&mut io::Cursor::new(&bad_crc), |_| Ok(true))
                .expect_err("bad CRC")
                .kind(),
            io::ErrorKind::InvalidData
        );

        for cut in [0, 3, 26, 28, valid.len() - 1] {
            assert_eq!(
                read_audio_packets(&mut io::Cursor::new(&valid[..cut]), |_| Ok(true))
                    .expect_err("truncated stream")
                    .kind(),
                io::ErrorKind::InvalidData,
                "cut={cut}"
            );
        }

        let bad_head = b"NotOpusHead123456789";
        let tags = OggOpus::opus_tags();
        let mut invalid_head_stream = Vec::new();
        invalid_head_stream.extend(build_custom_ogg_page(
            &[(bad_head, true)],
            OGG_SERIAL,
            0,
            0,
            false,
            true,
            false,
        ));
        invalid_head_stream.extend(build_custom_ogg_page(
            &[(&tags, true)],
            OGG_SERIAL,
            1,
            0,
            false,
            false,
            true,
        ));
        assert_eq!(
            read_audio_packets(&mut io::Cursor::new(&invalid_head_stream), |_| Ok(true))
                .expect_err("invalid OpusHead")
                .kind(),
            io::ErrorKind::InvalidData
        );

        let head = OggOpus::opus_head(1, SAMPLE_RATE);
        let mut invalid_tags_stream = Vec::new();
        invalid_tags_stream.extend(build_custom_ogg_page(
            &[(&head, true)],
            OGG_SERIAL,
            0,
            0,
            false,
            true,
            false,
        ));
        invalid_tags_stream.extend(build_custom_ogg_page(
            &[(b"BadTags!", true)],
            OGG_SERIAL,
            1,
            0,
            false,
            false,
            true,
        ));
        assert_eq!(
            read_audio_packets(&mut io::Cursor::new(&invalid_tags_stream), |_| Ok(true))
                .expect_err("invalid OpusTags")
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    struct MockOggEncoder {
        sample_rate: u32,
        packet_len: usize,
        pre_skip: u16,
        seq: u8,
    }

    impl OpusStreamEncoder for MockOggEncoder {
        fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        fn lookahead_samples_48k(&self) -> u16 {
            self.pre_skip
        }

        fn encode_frame(&mut self, pcm: &[i16], out_packet: &mut Vec<u8>) -> Result<usize, String> {
            assert_eq!(pcm.len(), self.frame_samples());
            self.seq = self.seq.wrapping_add(1);
            out_packet.clear();
            out_packet.resize(self.packet_len, self.seq.max(1));
            out_packet[0] = 0x78;
            Ok(out_packet.len())
        }
    }

    fn mock_small_encoder_factory(sample_rate: u32) -> Option<Box<dyn OpusStreamEncoder>> {
        if !is_native_opus_rate(sample_rate) {
            return None;
        }
        Some(Box::new(MockOggEncoder {
            sample_rate,
            packet_len: 48,
            pre_skip: 312,
            seq: 0,
        }))
    }

    fn mock_large_packet_encoder_factory(sample_rate: u32) -> Option<Box<dyn OpusStreamEncoder>> {
        if !is_native_opus_rate(sample_rate) {
            return None;
        }
        Some(Box::new(MockOggEncoder {
            sample_rate,
            packet_len: 600,
            pre_skip: 312,
            seq: 0,
        }))
    }

    #[test]
    fn encode_pcm16_to_ogg_opus_handles_native_and_resampled_rates_and_multi_segment_pages() {
        for (rate, samples_len) in [(16_000u32, 16_000usize), (44_100, 44_100), (48_000, 48_000)] {
            let pcm: Vec<i16> = (0..samples_len)
                .map(|i| ((i as f64 * 0.1).sin() * 8_000.0) as i16)
                .collect();
            let ogg = encode_pcm16_to_ogg_opus(&pcm, rate, mock_small_encoder_factory)
                .expect("encode pcm16 to ogg");
            let info = inspect_ogg_opus(&mut io::Cursor::new(&ogg)).expect("valid ogg opus");
            assert_eq!(info.channels, 1);
            assert_eq!(info.input_sample_rate, rate);
            assert_eq!(info.pre_skip, 312);
            assert!(
                info.duration_ms().abs_diff(1_000) <= 1,
                "rate={rate}: duration_ms={}",
                info.duration_ms()
            );
        }

        let pcm = vec![1234i16; 48_000 * 3];
        let ogg = encode_pcm16_to_ogg_opus(&pcm, 48_000, mock_large_packet_encoder_factory)
            .expect("multi-segment packets must flush cleanly before 255 lacing limit");
        let info = inspect_ogg_opus(&mut io::Cursor::new(&ogg)).expect("valid multi-segment ogg");
        assert_eq!(info.duration_ms(), 3_000);
    }

    #[test]
    fn encode_pcm16_reader_supports_stereo_and_resampled_streams() {
        for (rate, channels) in [(48_000u32, 1u16), (48_000, 2), (44_100, 2)] {
            let frames = u64::from(rate) * 2;
            let mut raw = Vec::with_capacity((frames as usize) * usize::from(channels) * 2);
            for i in 0..frames {
                let sample = ((i % 200) as i16).saturating_mul(50);
                for _ in 0..channels {
                    raw.extend_from_slice(&sample.to_le_bytes());
                }
            }
            let mut out = Vec::new();
            let stats = encode_pcm16_reader_to_ogg_opus(
                &mut io::Cursor::new(&raw),
                rate,
                channels,
                frames,
                mock_small_encoder_factory,
                &mut out,
            )
            .expect("stream encode");
            assert_eq!(stats.bytes_written, out.len() as u64);
            assert!(stats.duration_ms.abs_diff(2_000) <= 1);
            let info = inspect_ogg_opus(&mut io::Cursor::new(&out)).expect("inspect streamed ogg");
            assert_eq!(info.duration_ms(), stats.duration_ms);
            assert_eq!(info.audio_packets, stats.audio_packets);
        }

        let mut empty_out = Vec::new();
        assert!(encode_pcm16_reader_to_ogg_opus(
            &mut io::Cursor::new(&[] as &[u8]),
            48_000,
            1,
            0,
            mock_small_encoder_factory,
            &mut empty_out,
        )
        .is_err());
    }
}
