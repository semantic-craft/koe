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

const fn build_ogg_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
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
        table[i] = crc;
        i += 1;
    }
    table
}

/// Compile-time 256-entry lookup table for non-reflected Ogg CRC-32 (`0x04C11DB7`).
const OGG_CRC_TABLE: [u32; 256] = build_ogg_crc_table();

fn ogg_crc_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let idx = ((crc >> 24) ^ u32::from(byte)) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[idx];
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

/// Streams an Ogg Opus bitstream in O(1) memory, validating every page's `"OggS"` magic,
/// version, CRC-32, logical stream continuity, `OpusHead`, and `OpusTags`.
///
/// Invokes `on_packet` for each audio packet after `OpusTags`. If `on_packet` returns
/// `Ok(false)`, no further packets are passed to `on_packet`, while remaining pages continue
/// to be validated through EOF. Returns the total count of audio packets in the stream.
pub fn read_audio_packets<R: io::Read>(
    reader: &mut R,
    mut on_packet: impl FnMut(&[u8]) -> io::Result<bool>,
) -> io::Result<usize> {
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
    Ok(audio_packets)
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
    #[must_use]
    pub fn ogg_crc(data: &[u8]) -> u32 {
        ogg_crc_update(0, data)
    }

    /// Muxes concatenated 160-byte Opus frames into a complete Ogg Opus byte buffer
    /// using pre-sized single-buffer allocation and table-driven CRC-32.
    #[must_use]
    pub fn mux_raw_frames(raw: &[u8]) -> Vec<u8> {
        if raw.is_empty() {
            return Vec::new();
        }
        let num_frames = if raw.len() >= FRAME_SIZE {
            raw.len().div_ceil(FRAME_SIZE)
        } else {
            1
        };
        let num_audio_pages = num_frames.div_ceil(FRAMES_PER_PAGE);
        let estimated_cap = 128 + num_audio_pages * 80 + raw.len();
        let mut out = Vec::with_capacity(estimated_cap);

        let head = Self::opus_head(1, SAMPLE_RATE);
        let tags = Self::opus_tags();
        let mut seq = 0u32;

        Self::append_page(
            &mut out,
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
            &mut out,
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
                &mut out,
                &[trimmed],
                OggPageSpec {
                    serial: OGG_SERIAL,
                    sequence: seq,
                    granule,
                    bos: false,
                    eos: true,
                },
            );
            return out;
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
                &mut out,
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
        out
    }

    fn opus_head(channels: u8, sample_rate: u32) -> [u8; 19] {
        let skip = (OPUS_PRE_SKIP_SAMPLES as u16).to_le_bytes();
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
                // Ensure last non-zero byte matches trimmed frame expectation.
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
}
