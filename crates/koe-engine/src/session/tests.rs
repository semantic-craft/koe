    use super::*;
    use crate::commands::DeviceCommands;
    use crate::crypto::{AesCtrStreamDecrypt, DeviceCrypto};
    use crate::frame::{ProtocolFrame, RX_MAGIC};
    use crate::ogg_opus::OggOpus;
    use crate::transport::{OPUS_FRAME_BYTES, SLICE_RECORD_BYTES, UNFINISHED_FILE_SIZE};
    use crate::wav::{OpusWave, WAV_SAMPLE_RATE};

    struct DeterministicTestDecoder {
        sample_rate: u32,
        frames_seen: i16,
    }

    impl OpusStreamDecoder for DeterministicTestDecoder {
        fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        fn decode_trimmed_packet(&mut self, packet: &[u8], out_pcm16_le: &mut Vec<u8>) -> bool {
            if packet != REAL_OPUS_20MS_440HZ_PACKET {
                return false;
            }
            self.frames_seen = self.frames_seen.saturating_add(1);
            let samples_20ms = (self.sample_rate as usize) / 50;
            out_pcm16_le.reserve(samples_20ms * 2);
            for i in 0..samples_20ms {
                let sample = self
                    .frames_seen
                    .saturating_mul(10)
                    .saturating_add((i % 64) as i16);
                out_pcm16_le.extend_from_slice(&sample.to_le_bytes());
            }
            true
        }

        fn reset(&mut self) {
            self.frames_seen = 0;
        }
    }

    fn test_decoder_factory(sample_rate: u32) -> Option<Box<dyn OpusStreamDecoder>> {
        if !OpusWave::is_valid_sample_rate(sample_rate) {
            return None;
        }
        Some(Box::new(DeterministicTestDecoder {
            sample_rate,
            frames_seen: 0,
        }))
    }

    fn take_finalized(session: &mut TransportSession, file_id: Option<u32>) -> FinalizedRecording {
        let recording = session
            .take_next_finalized()
            .expect("recording queued for custody");
        assert_eq!(Some(recording.entry.id), file_id);
        recording
    }

    impl FinalizedRecording {
        fn decode_preview_wav(&self, factory: Option<OpusDecoderFactory>) -> Option<Vec<u8>> {
            OpusWave::decode_raw_frames_to_wav(
                &self.raw_opus_frames,
                WAV_SAMPLE_RATE,
                &self.entry.marks_ms,
                factory,
            )
        }
    }

    fn feed_realtime_60_slice_capture(
        session: &mut TransportSession,
        now_epoch_sec: u64,
    ) -> FinalizedRecording {
        let sk_vec = DeviceCrypto::hkdf_sha256(&[0x42u8; 32], &[1, 2, 3], &[1, 2, 3], 32);
        let mut sk = [0u8; 32];
        sk.copy_from_slice(&sk_vec);
        session.set_session_key(sk);

        let mut tel_payload = Vec::new();
        tel_payload.push(1);
        tel_payload.push(8);
        tel_payload.push(1);
        tel_payload.extend_from_slice(b"1.4.8");
        tel_payload.extend_from_slice(b"D3200NATIVE639D0");
        tel_payload.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
        tel_payload.extend_from_slice(&(58u32 * 1024 * 1024).to_le_bytes());
        tel_payload.push(0);
        tel_payload.extend_from_slice(b"2.1.0");
        tel_payload.push(9);
        tel_payload.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
        let tel_rx = TransportSession::build_rx_frame(0x01, 0x01, &tel_payload);
        let _ = session.ingest_ble_chunk(&tel_rx, now_epoch_sec);

        let fk = [0x55u8; 32];
        let fn_iv = [0x66u8; 16];
        let head_rx = build_test_head_frame(&sk, 20_261_107, u32::MAX, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head_rx, now_epoch_sec);

        let seqs: Vec<(u32, u8)> = (0..60u32)
            .map(|seq| (seq, if seq == 15 || seq == 45 { 0x01 } else { 0x00 }))
            .collect();
        let slices_rx = build_test_slice_frame(&fk, &fn_iv, &seqs);
        let _ = session.ingest_ble_chunk(&slices_rx, now_epoch_sec);

        let file_id = session.finalize_active_transfer(now_epoch_sec);
        take_finalized(session, file_id)
    }

    #[test]
    fn realtime_capture_decodes_telemetry_head_and_60_slices() {
        let mut session = TransportSession::new();
        let fin = feed_realtime_60_slice_capture(&mut session, 1_700_000_000);
        assert_eq!(session.connection_phase, ConnectionPhaseTag::Connected);
        assert_eq!(session.telemetry.as_ref().unwrap().battery, Some(90));
        assert_eq!(fin.entry.id, 20_261_107);
        assert_eq!(fin.entry.duration_ms, 1200);
        assert_eq!(fin.entry.marks_ms, vec![300, 900]);
        assert!(fin.ogg_opus_bytes.starts_with(b"OggS"));
        assert_eq!(fin.raw_opus_frames.len(), 60 * OPUS_FRAME_BYTES);
        assert_eq!(
            &fin.raw_opus_frames[..REAL_OPUS_20MS_440HZ_PACKET.len()],
            &REAL_OPUS_20MS_440HZ_PACKET,
        );
    }

    fn take_events(session: &mut TransportSession) -> VecDeque<CaptureEvent> {
        let mut events = VecDeque::new();
        session.drain_capture_events(&mut events);
        events
    }

    fn drain_audio_pcm(session: &mut TransportSession) -> Vec<u8> {
        take_events(session)
            .into_iter()
            .filter_map(|event| match event {
                CaptureEvent::Audio { pcm16, .. } => Some(pcm16),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn session_with_decoder_factory_streams_16khz_pcm_and_finalizes_48khz_wav() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let fin = feed_realtime_60_slice_capture(&mut session, 1_700_000_000);
        assert_eq!(
            fin.decode_preview_wav(Some(test_decoder_factory))
                .unwrap()
                .len(),
            44 + 60 * 960 * 2
        );
        let events: Vec<_> = take_events(&mut session).into_iter().collect();
        assert!(matches!(
            events.first(),
            Some(CaptureEvent::Started { file_id: 20_261_107 })
        ));
        assert!(matches!(
            events.last(),
            Some(CaptureEvent::Finished {
                file_id: 20_261_107,
                saved: true
            })
        ));
        let live_pcm: Vec<u8> = events
            .into_iter()
            .filter_map(|event| match event {
                CaptureEvent::Audio {
                    file_id: 20_261_107,
                    pcm16,
                } => Some(pcm16),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(live_pcm.len(), 60 * 320 * 2);
        assert!(take_events(&mut session).is_empty());
    }

    #[test]
    fn offline_pull_skips_16khz_decode_and_emits_no_audio_events() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x77u8; 32];
        let fk = [0x88u8; 32];
        let fn_iv = [0x99u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(555, 40);
        let head = build_test_head_frame(&sk, 555, 2 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_100);
        let slices = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00), (1, 0x01)]);
        let step = session.ingest_ble_chunk(&slices, 1_700_000_100);
        assert_eq!(step.slices_unpacked_count, 2);
        assert!(drain_audio_pcm(&mut session).is_empty());
        let file_id = session.finalize_active_transfer(1_700_000_101);
        let fin = take_finalized(&mut session, file_id);
        assert!(fin.decode_preview_wav(Some(test_decoder_factory)).is_some());
        let events: Vec<_> = take_events(&mut session).into_iter().collect();
        assert!(!events
            .iter()
            .any(|event| matches!(event, CaptureEvent::Audio { .. })));
    }

    #[test]
    fn is_file_in_flight_reflects_active_suspended_and_failed_states() {
        let mut session = TransportSession::new();
        assert!(!session.is_file_in_flight(101));

        let _ = session.begin_offline_pull(101, 1_000);
        assert!(session.is_file_in_flight(101));
        assert!(!session.is_file_in_flight(202));

        session.on_transport_interrupted();
        assert!(matches!(
            session.runtime_state,
            TransferRuntimeState::Suspended { file_id: 101, .. }
        ));
        assert!(session.is_file_in_flight(101));

        session.active_file_id = None;
        session.runtime_state = TransferRuntimeState::Failed {
            file_id: 101,
            error_code: 0x01,
        };
        session.transfer.phase = TransferPhaseTag::Failed;
        assert!(!session.is_file_in_flight(101));

        session.start_realtime_recording(Some(303), 1_700_000_000_000);
        assert!(session.is_file_in_flight(303));
    }

    fn build_test_head_frame(
        session_key: &[u8; 32],
        file_id: u32,
        file_size: u32,
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
    ) -> Vec<u8> {
        let mut plain_key_mat = Vec::with_capacity(46);
        plain_key_mat.extend_from_slice(b"soundcored3200");
        plain_key_mat.extend_from_slice(file_key);
        let session_nonce = [0x33u8; 16];
        let enc_file_key =
            DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, session_key, &session_nonce).unwrap();
        let mut head_payload = Vec::with_capacity(87);
        head_payload.extend_from_slice(&file_id.to_le_bytes());
        head_payload.extend_from_slice(&file_size.to_le_bytes());
        head_payload.extend_from_slice(file_nonce);
        head_payload.extend_from_slice(&enc_file_key);
        head_payload.extend_from_slice(&session_nonce);
        head_payload.push(0);
        TransportSession::build_rx_frame(0x1A, 0x07, &head_payload)
    }

    fn build_test_slice_frame(
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
        sequences: &[(u32, u8)],
    ) -> Vec<u8> {
        let decryptor = AesCtrStreamDecrypt::new(file_key, file_nonce).unwrap();
        let mut payload = Vec::with_capacity(sequences.len() * SLICE_RECORD_BYTES);
        for &(seq, flags) in sequences {
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(flags);
            let mut chunk = [0u8; OPUS_FRAME_BYTES];
            chunk[..REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
            decryptor.decrypt_contiguous_in_place(&mut chunk, seq);
            payload.extend_from_slice(&chunk);
            payload.push(0x00);
        }
        TransportSession::build_rx_frame(0x1A, 0x08, &payload)
    }

    #[test]
    fn repeated_realtime_capture_decrypts_without_fresh_file_key_wrapping() {
        for repeat_head_kind in 0..3 {
            let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
            let sk = [0x21; 32];
            let fk = [0x22; 32];
            let nonce = [0x23; 16];
            session.set_session_key(sk);
            session.start_realtime_recording(Some(4001), 1_700_000_000_000);
            session.ingest_ble_chunk(
                &build_test_head_frame(&sk, 4001, u32::MAX, &fk, &nonce),
                1_700_000_000,
            );
            let slices = build_test_slice_frame(&fk, &nonce, &[(0, 0), (1, 1)]);
            let _ = session.ingest_ble_chunk(&slices, 1_700_000_001);
            let first_pcm = drain_audio_pcm(&mut session);
            let mut expected_opus = [0; OPUS_FRAME_BYTES];
            expected_opus[..REAL_OPUS_20MS_440HZ_PACKET.len()]
                .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
            assert_eq!(session.opus_buffer, expected_opus.repeat(2));
            assert_eq!(first_pcm.len(), 2 * 320 * 2);
            session.stop_realtime_recording();
            let outcome = session.poll_timers(REALTIME_QUIET_DRAIN_MS, 1_700_000_003);
            let first = take_finalized(&mut session, outcome.finalized_file_id);

            session.start_realtime_recording(Some(4001), 1_700_000_004_000);
            match repeat_head_kind {
                0 => {
                    let invalid_wrapping = build_test_head_frame(
                        &[0x99; 32],
                        4001,
                        u32::MAX,
                        &[0x88; 32],
                        &[0x77; 16],
                    );
                    session.ingest_ble_chunk(&invalid_wrapping, 1_700_000_004);
                }
                1 => {
                    let mut short_head = 4001u32.to_le_bytes().to_vec();
                    short_head.extend_from_slice(&u32::MAX.to_le_bytes());
                    short_head.push(0);
                    session.ingest_ble_chunk(
                        &TransportSession::build_rx_frame(0x1A, 0x07, &short_head),
                        1_700_000_004,
                    );
                }
                _ => {}
            }
            let _ = session.ingest_ble_chunk(&slices, 1_700_000_005);
            let second_pcm = drain_audio_pcm(&mut session);
            assert_eq!(
                session.opus_buffer,
                expected_opus.repeat(2),
                "repeat head kind {repeat_head_kind}"
            );
            assert_eq!(second_pcm, first_pcm);
            session.stop_realtime_recording();
            let outcome = session.poll_timers(REALTIME_QUIET_DRAIN_MS, 1_700_000_007);
            let second = take_finalized(&mut session, outcome.finalized_file_id);
            assert_eq!(second.ogg_opus_bytes, first.ogg_opus_bytes);
            assert_eq!(
                second.decode_preview_wav(Some(test_decoder_factory)),
                first.decode_preview_wav(Some(test_decoder_factory))
            );
        }
    }

    #[test]
    fn encrypted_head_without_valid_context_does_not_publish_ciphertext_as_audio() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x21; 32];
        let fk = [0x22; 32];
        let nonce = [0x23; 16];
        session.set_session_key(sk);
        session.start_realtime_recording(Some(4001), 1_700_000_000_000);
        session.ingest_ble_chunk(
            &build_test_head_frame(&[0x99; 32], 4001, u32::MAX, &fk, &nonce),
            1_700_000_000,
        );
        let slices = build_test_slice_frame(&fk, &nonce, &[(0, 0)]);
        let rejected = session.ingest_ble_chunk(&slices, 1_700_000_001);
        assert_eq!(rejected.slices_unpacked_count, 0);
        assert!(drain_audio_pcm(&mut session).is_empty());
        assert!(session.opus_buffer.is_empty());
        assert_ne!(session.transfer.error_code, 0);
        session.ingest_ble_chunk(
            &build_test_head_frame(&sk, 4001, u32::MAX, &fk, &nonce),
            1_700_000_002,
        );
        let _ = session.ingest_ble_chunk(&slices, 1_700_000_003);
        assert_eq!(drain_audio_pcm(&mut session).len(), 320 * 2);
        assert_eq!(session.transfer.error_code, 0);
        session.stop_realtime_recording();
        assert!(
            session
                .poll_timers(REALTIME_QUIET_DRAIN_MS, 1_700_000_005)
                .finalized_file_id
                .is_some()
        );
    }

    #[test]
    fn repeated_file_decrypt_context_is_isolated_by_file_and_connection() {
        for reset_kind in 0..5 {
            let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
            let sk = [0x21; 32];
            let fk = [0x22; 32];
            let nonce = [0x23; 16];
            session.set_session_key(sk);
            session.ingest_ble_chunk(
                &build_test_head_frame(&sk, 4001, u32::MAX, &fk, &nonce),
                1_700_000_000,
            );
            let slices = build_test_slice_frame(&fk, &nonce, &[(0, 0)]);
            let _ = session.ingest_ble_chunk(&slices, 1_700_000_001);
            let expected_pcm = drain_audio_pcm(&mut session);
            session.stop_realtime_recording();
            session.poll_timers(REALTIME_QUIET_DRAIN_MS, 1_700_000_003);
            session.start_realtime_recording(Some(4001), 1_700_000_004_000);
            let _ = session.ingest_ble_chunk(&slices, 1_700_000_004);
            assert_eq!(drain_audio_pcm(&mut session), expected_pcm);
            session.reset_active_transfer();

            let file_id = match reset_kind {
                0 => 4002,
                1 => {
                    session.on_disconnected();
                    4001
                }
                2 => {
                    session.on_transport_interrupted();
                    4001
                }
                3 => {
                    session.on_gatt_ready([0x31; 32]).unwrap();
                    4001
                }
                _ => {
                    session.set_session_key([0x32; 32]);
                    4001
                }
            };
            session.start_realtime_recording(Some(file_id), 1_700_000_005_000);
            session.ingest_ble_chunk(
                &build_test_head_frame(&[0x99; 32], file_id, u32::MAX, &fk, &nonce),
                1_700_000_005,
            );
            let rejected = session.ingest_ble_chunk(&slices, 1_700_000_006);
            assert_eq!(rejected.slices_unpacked_count, 0, "reset kind {reset_kind}");
            assert!(drain_audio_pcm(&mut session).is_empty());
            assert!(session.opus_buffer.is_empty());
        }
    }

    #[test]
    fn offline_pull_watchdog_retries_with_byte_offset_and_deduplicates_overlapping_slices() {
        let mut session = TransportSession::new();
        let sk = [0x77u8; 32];
        let fk = [0x88u8; 32];
        let fn_iv = [0x99u8; 16];
        session.set_session_key(sk);

        let start_tx = session.begin_offline_pull(555, 80);
        assert_eq!(&start_tx[9..13], &0u32.to_le_bytes());
        assert_eq!(&start_tx[13..17], &555u32.to_le_bytes());

        let head = build_test_head_frame(&sk, 555, 4 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_100);

        let batch1 = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00), (1, 0x01)]);
        let step1 = session.ingest_ble_chunk(&batch1, 1_700_000_100);
        assert_eq!(step1.slices_unpacked_count, 2);
        assert_eq!(session.transfer.received_wire_bytes, 332);

        let w1 = session.poll_timers(4_999, 1_700_000_104);
        assert!(w1.outbound_tx_frames.is_empty());
        assert_eq!(session.transfer.retry_count, 0);

        let w2 = session.poll_timers(1, 1_700_000_105);
        assert_eq!(w2.outbound_tx_frames.len(), 1);
        assert_eq!(session.transfer.retry_count, 1);
        let retry_tx = &w2.outbound_tx_frames[0];
        assert_eq!(&retry_tx[9..13], &332u32.to_le_bytes());
        assert_eq!(&retry_tx[13..17], &555u32.to_le_bytes());

        let _ = session.ingest_ble_chunk(&head, 1_700_000_106);
        assert_eq!(session.received_slice_count(), 2);
        assert_eq!(session.transfer.retry_count, 1);

        let batch2 = build_test_slice_frame(&fk, &fn_iv, &[(1, 0x01), (2, 0x00), (3, 0x01)]);
        let step2 = session.ingest_ble_chunk(&batch2, 1_700_000_106);
        assert_eq!(step2.slices_unpacked_count, 2);
        assert_eq!(session.received_slice_count(), 4);
        assert_eq!(session.transfer.received_wire_bytes, 664);
        assert_eq!(session.transfer.retry_count, 0);

        let done = TransportSession::build_rx_frame(0x1A, 0x0A, &555u32.to_le_bytes());
        let fin_step = session.ingest_ble_chunk(&done, 1_700_000_107);
        let fin = take_finalized(&mut session, fin_step.finalized_file_id);
        assert_eq!(fin.entry.id, 555);
        assert_eq!(fin.entry.marks_ms, vec![20, 60]);
    }

    #[test]
    fn offline_pull_watchdog_fails_after_two_retries() {
        let mut session = TransportSession::new();
        let _ = session.begin_offline_pull(777, 1_000);

        let r1 = session.poll_timers(OFFLINE_WATCHDOG_TIMEOUT_MS, 10);
        assert_eq!(r1.outbound_tx_frames.len(), 1);
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(session.transfer.retry_count, 1);

        let r2 = session.poll_timers(OFFLINE_WATCHDOG_TIMEOUT_MS, 15);
        assert_eq!(r2.outbound_tx_frames.len(), 1);
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(session.transfer.retry_count, 2);

        let r3 = session.poll_timers(OFFLINE_WATCHDOG_TIMEOUT_MS, 20);
        assert!(r3.outbound_tx_frames.is_empty());
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.error_code, TRANSFER_ERR_WATCHDOG_TIMEOUT);
        assert_eq!(session.transfer.retry_count, 2);
    }

    #[test]
    fn realtime_stop_enters_2s_quiet_drain_and_late_slices_extend_deadline() {
        let mut session = TransportSession::new();
        let sk = [0x12u8; 32];
        let fk = [0x34u8; 32];
        let fn_iv = [0x56u8; 16];
        session.set_session_key(sk);

        let head = build_test_head_frame(&sk, 9001, u32::MAX, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_200);
        let slice0 = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00), (1, 0x01)]);
        let _ = session.ingest_ble_chunk(&slice0, 1_700_000_200);

        let stop_out = session.stop_realtime_recording();
        assert_eq!(
            stop_out.outbound_tx_frames,
            vec![DeviceCommands::pause_record()]
        );
        assert!(session.is_realtime_quiet_draining());
        assert!(session.transfer.quiet_draining);

        let t1 = session.poll_timers(1_500, 1_700_000_201);
        assert!(t1.finalized_file_id.is_none());

        let late_slice = build_test_slice_frame(&fk, &fn_iv, &[(2, 0x01)]);
        let _ = session.ingest_ble_chunk(&late_slice, 1_700_000_201);
        assert!(session.is_realtime_quiet_draining());

        let t2 = session.poll_timers(1_500, 1_700_000_203);
        assert!(t2.finalized_file_id.is_none());

        let t3 = session.poll_timers(500, 1_700_000_204);
        let fin = take_finalized(&mut session, t3.finalized_file_id);
        assert_eq!(fin.entry.id, 9001);
        assert_eq!(fin.entry.marks_ms, vec![20, 40]);
        assert!(!session.is_realtime_quiet_draining());
    }

    #[test]
    fn transport_interrupted_suspends_offline_pull_and_resumes_on_reconnect() {
        let mut session = TransportSession::new();
        let sk = [0x44u8; 32];
        let fk = [0x55u8; 32];
        let fn_iv = [0x66u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(321, 100);
        let head = build_test_head_frame(&sk, 321, 5 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_300);
        let first_three = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00), (1, 0x01), (2, 0x00)]);
        let _ = session.ingest_ble_chunk(&first_three, 1_700_000_300);
        assert_eq!(session.received_slice_count(), 3);

        session.on_transport_interrupted();
        assert!(session.is_offline_pull_suspended());
        assert_eq!(session.connection_phase, ConnectionPhaseTag::Disconnected);
        assert_eq!(session.received_slice_count(), 3);

        let idle_poll = session.poll_timers(10_000, 1_700_000_310);
        assert!(idle_poll.outbound_tx_frames.is_empty());
        assert!(session.is_offline_pull_suspended());

        session.set_session_key(sk);
        let mut tel_pkt = Vec::from(RX_MAGIC);
        tel_pkt.extend_from_slice(&[0x01, 0x01, 0x01, 0x00, 0x00, 1, 7, 0]);
        tel_pkt.extend_from_slice(b"1.4.8");
        tel_pkt.extend_from_slice(b"D3200NATIVE639D0");
        tel_pkt.extend_from_slice(&1024u32.to_le_bytes());
        tel_pkt.extend_from_slice(&512u32.to_le_bytes());
        let tel_len = (tel_pkt.len() + 1) as u16;
        tel_pkt[7] = (tel_len & 0xFF) as u8;
        tel_pkt[8] = ((tel_len >> 8) & 0xFF) as u8;
        let csum = ProtocolFrame::checksum(&tel_pkt);
        tel_pkt.push(csum);

        let reconn_out = session.ingest_ble_chunk(&tel_pkt, 1_700_000_311);
        assert_eq!(reconn_out.outbound_tx_frames.len(), 2);
        let resume_tx = &reconn_out.outbound_tx_frames[1];
        assert_eq!(&resume_tx[9..13], &(3u32 * 166).to_le_bytes());
        assert_eq!(&resume_tx[13..17], &321u32.to_le_bytes());
        assert!(!session.is_offline_pull_suspended());
    }

    fn build_test_head_frame_with_err(
        session_key: &[u8; 32],
        file_id: u32,
        file_size: u32,
        file_key: &[u8; 32],
        file_nonce: &[u8; 16],
        error_code: u8,
    ) -> Vec<u8> {
        let mut plain_key_mat = Vec::with_capacity(46);
        plain_key_mat.extend_from_slice(b"soundcored3200");
        plain_key_mat.extend_from_slice(file_key);
        let session_nonce = [0x33u8; 16];
        let enc_file_key =
            DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, session_key, &session_nonce).unwrap();
        let mut head_payload = Vec::with_capacity(87);
        head_payload.extend_from_slice(&file_id.to_le_bytes());
        head_payload.extend_from_slice(&file_size.to_le_bytes());
        head_payload.extend_from_slice(file_nonce);
        head_payload.extend_from_slice(&enc_file_key);
        head_payload.extend_from_slice(&session_nonce);
        head_payload.push(error_code);
        TransportSession::build_rx_frame(0x1A, 0x07, &head_payload)
    }

    fn build_telemetry_frame_with_recording_status(recording_status: u8) -> Vec<u8> {
        let mut payload = Vec::with_capacity(56);
        payload.push(1);
        payload.push(8);
        payload.push(0);
        payload.extend_from_slice(b"1.4.8");
        payload.extend_from_slice(b"D3200NATIVE639D0");
        payload.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
        payload.extend_from_slice(&(58u32 * 1024 * 1024).to_le_bytes());
        payload.push(0);
        payload.extend_from_slice(b"2.1.0");
        payload.push(9);
        payload.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
        payload.extend_from_slice(&[0u8; 5]);
        payload.push(recording_status);
        payload.extend_from_slice(b"1.0.0");
        TransportSession::build_rx_frame(0x01, 0x01, &payload)
    }

    #[test]
    fn telemetry_recording_active_auto_subscribes_latest_catalog_file_on_1b_0e() {
        let mut session = TransportSession::new();
        let tel = build_telemetry_frame_with_recording_status(1);
        let tel_out = session.ingest_ble_chunk(&tel, 1_700_000_700);
        assert!(tel_out.telemetry_updated);
        assert_eq!(
            session.telemetry.as_ref().map(|t| t.recording_status),
            Some(1)
        );
        assert_eq!(
            tel_out.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );

        let mut list_payload = Vec::new();
        list_payload.extend_from_slice(&2u16.to_le_bytes());
        list_payload.extend_from_slice(&1000u32.to_le_bytes());
        list_payload.extend_from_slice(&1010u32.to_le_bytes());
        list_payload.extend_from_slice(&10_000u32.to_le_bytes());
        list_payload.extend_from_slice(&2050u32.to_le_bytes());
        list_payload.extend_from_slice(&0u32.to_le_bytes());
        list_payload.extend_from_slice(&4_000u32.to_le_bytes());
        let list_rx = TransportSession::build_rx_frame(0x1B, 0x0E, &list_payload);

        let cat_out = session.ingest_ble_chunk(&list_rx, 1_700_000_701);
        assert!(cat_out.catalog_updated);
        assert_eq!(
            cat_out.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(2050, 0, 1)]
        );
        assert_eq!(session.active_file_id, Some(2050));
        assert!(session.active_is_realtime);
        assert_eq!(session.transfer.phase, TransferPhaseTag::StreamingRealtime);
    }

    #[test]
    fn record_status_1a_06_starts_realtime_transport_for_5byte_and_4byte_payloads() {
        let mut session = TransportSession::new();
        let mut payload_5b = Vec::with_capacity(5);
        payload_5b.extend_from_slice(&3001u32.to_le_bytes());
        payload_5b.push(1);
        let rx_5b = TransportSession::build_rx_frame(0x1A, 0x06, &payload_5b);

        let out_5b = session.ingest_ble_chunk(&rx_5b, 1_700_000_710);
        assert!(out_5b.transfer_updated);
        assert_eq!(
            out_5b.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(3001, 0, 1)]
        );
        assert_eq!(session.active_file_id, Some(3001));
        assert!(session.active_is_realtime);
        assert_eq!(session.transfer.phase, TransferPhaseTag::StreamingRealtime);

        let mut session_4b = TransportSession::new();
        let rx_4b = TransportSession::build_rx_frame(0x1A, 0x06, &3002u32.to_le_bytes());
        let out_4b = session_4b.ingest_ble_chunk(&rx_4b, 1_700_000_711);
        assert!(out_4b.transfer_updated);
        assert_eq!(
            out_4b.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(3002, 0, 1)]
        );
        assert_eq!(session_4b.active_file_id, Some(3002));
        assert!(session_4b.active_is_realtime);
        assert_eq!(
            session_4b.transfer.phase,
            TransferPhaseTag::StreamingRealtime
        );
    }

    #[test]
    fn realtime_1a_07_head_for_same_file_preserves_buffered_slices_marks_and_live_pcm() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x21u8; 32];
        let fk = [0x22u8; 32];
        let fn_iv = [0x23u8; 16];
        session.set_session_key(sk);

        let head = build_test_head_frame(&sk, 4001, u32::MAX, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_720);
        let slices = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00), (1, 0x01)]);
        let _ = session.ingest_ble_chunk(&slices, 1_700_000_721);
        assert_eq!(session.received_slice_count(), 2);
        assert_eq!(session.marks_ms, vec![20]);
        assert_eq!(drain_audio_pcm(&mut session).len(), 2 * 320 * 2);

        let repeated_head = build_test_head_frame(&sk, 4001, u32::MAX, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&repeated_head, 1_700_000_722);
        assert_eq!(session.received_slice_count(), 2);
        assert_eq!(session.marks_ms, vec![20]);
        assert!(take_events(&mut session).is_empty());
        assert_eq!(session.transfer.received_wire_bytes, 2 * 166);
        let next_slice = build_test_slice_frame(&fk, &fn_iv, &[(2, 0x00)]);
        let _ = session.ingest_ble_chunk(&next_slice, 1_700_000_723);
        assert_eq!(drain_audio_pcm(&mut session).len(), 320 * 2);
    }

    #[test]
    fn realtime_error_head_before_stop_preserves_audio_until_finished() {
        for error_code in [1, 3, 2] {
            assert_realtime_error_head_preserves_capture(error_code, false);
        }
    }

    #[test]
    fn realtime_error_head_during_quiet_drain_preserves_audio_and_deadline() {
        for error_code in [1, 3, 2] {
            assert_realtime_error_head_preserves_capture(error_code, true);
        }
    }

    fn assert_realtime_error_head_preserves_capture(error_code: u8, after_stop: bool) {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x21; 32];
        let fk = [0x22; 32];
        let nonce = [0x23; 16];
        session.set_session_key(sk);
        session.ingest_ble_chunk(
            &build_test_head_frame(&sk, 4001, u32::MAX, &fk, &nonce),
            1_700_000_720,
        );
        session.ingest_ble_chunk(
            &build_test_slice_frame(&fk, &nonce, &[(0, 0), (1, 1)]),
            1_700_000_720,
        );
        take_events(&mut session);
        if after_stop {
            session.stop_realtime_recording();
            assert!(
                session
                    .poll_timers(1_500, 1_700_000_721)
                    .finalized_file_id
                    .is_none()
            );
        }
        session.ingest_ble_chunk(
            &build_test_head_frame_with_err(&sk, 4001, u32::MAX, &fk, &nonce, error_code),
            1_700_000_721,
        );
        assert_eq!(session.transfer.error_code, error_code);
        assert_eq!(session.transfer.phase, TransferPhaseTag::StreamingRealtime);
        assert!(take_events(&mut session).is_empty());
        if !after_stop {
            session.ingest_ble_chunk(
                &build_test_slice_frame(&fk, &nonce, &[(2, 0)]),
                1_700_000_721,
            );
            assert!(matches!(
                take_events(&mut session).back(),
                Some(CaptureEvent::Audio { file_id: 4001, .. })
            ));
            session.stop_realtime_recording();
        }
        let remaining = if after_stop { 500 } else { 2_000 };
        let outcome = session.poll_timers(remaining, 1_700_000_723);
        let finalized = take_finalized(&mut session, outcome.finalized_file_id);
        assert_eq!(finalized.entry.id, 4001);
        assert_eq!(finalized.entry.marks_ms, vec![20]);
        assert_eq!(
            finalized.ogg_opus_bytes,
            OggOpus::mux_raw_frames(&{
                let mut expected = Vec::new();
                for _ in 0..if after_stop { 2 } else { 3 } {
                    let mut packet = [0; OPUS_FRAME_BYTES];
                    packet[..REAL_OPUS_20MS_440HZ_PACKET.len()]
                        .copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
                    expected.extend_from_slice(&packet);
                }
                expected
            })
        );
        assert_eq!(
            Vec::from(take_events(&mut session)),
            vec![CaptureEvent::Finished {
                file_id: 4001,
                saved: true,
            }]
        );
        assert_eq!(session.transfer.phase, TransferPhaseTag::Idle);
    }

    #[test]
    fn start_realtime_recording_queues_81_82_and_subscribes_known_or_pending_file() {
        let mut session = TransportSession::new();
        let out_pending = session.start_realtime_recording(None, 1_700_000_800_000);
        assert!(session.device_recording_active);
        assert!(session.pending_realtime_subscribe);
        assert_eq!(
            out_pending.outbound_tx_frames,
            vec![
                DeviceCommands::start_realtime_record_81(),
                DeviceCommands::start_app_recording(),
                DeviceCommands::list_files_with_end_time(0),
            ]
        );

        let mut session_known = TransportSession::new();
        let out_known = session_known.start_realtime_recording(Some(8801), 1_700_000_800_000);
        assert!(session_known.device_recording_active);
        assert!(!session_known.pending_realtime_subscribe);
        assert_eq!(session_known.active_file_id, Some(8801));
        assert!(session_known.active_is_realtime);
        assert_eq!(
            out_known.outbound_tx_frames,
            vec![
                DeviceCommands::start_realtime_record_81(),
                DeviceCommands::start_app_recording(),
                DeviceCommands::start_transport_audio_file(8801, 0, 1),
            ]
        );
    }

    #[test]
    fn repro_1a_06_stop_while_pending_realtime_subscribe_leaves_session_recording_active() {
        let mut session = TransportSession::new();
        let rx_start = TransportSession::build_rx_frame(0x1A, 0x06, &[0x01]);
        let _ = session.ingest_ble_chunk(&rx_start, 1_700_000_900);
        assert!(session.device_recording_active);
        assert!(session.pending_realtime_subscribe);
        assert!(!session.active_is_realtime);

        let rx_stop = TransportSession::build_rx_frame(0x1A, 0x06, &[0x00]);
        let _ = session.ingest_ble_chunk(&rx_stop, 1_700_000_901);

        assert!(
            !session.device_recording_active,
            "1A/06 stop (state=0) failed to clear device_recording_active because active_is_realtime was false"
        );
        assert!(
            !session.pending_realtime_subscribe,
            "1A/06 stop (state=0) failed to clear pending_realtime_subscribe because active_is_realtime was false"
        );
    }

    #[test]
    fn repro_1a_06_start_during_offline_pull_hijacks_offline_file_id_for_realtime() {
        let mut session = TransportSession::new();
        let _ = session.begin_offline_pull(5001, 10_000);
        assert_eq!(session.active_file_id, Some(5001));
        assert!(!session.active_is_realtime);

        let rx_start = TransportSession::build_rx_frame(0x1A, 0x06, &[0x01]);
        let outcome = session.ingest_ble_chunk(&rx_start, 1_700_000_910);

        assert_ne!(
            outcome.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(5001, 0, 1)],
            "1A/06 start erroneously hijacked active offline file_id 5001 for realtime stream instead of querying catalog"
        );
        assert_eq!(
            outcome.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );
    }

    #[test]
    fn omi_pendant_custody_blocks_hardware_file_deletion_until_disk_fsync_receipt() {
        let mut session = TransportSession::new();
        assert!(!session.has_disk_custody(20_261_109));
        assert!(session.request_reclaim_bean_file(20_261_109).is_err());

        assert!(!session.confirm_disk_custody(CustodyReceipt {
            file_id: 0,
            byte_count: 9818,
            sha256_hex: "a".repeat(64),
            fsynced_at_epoch_sec: 1_775_000_000,
        }));
        assert!(!session.confirm_disk_custody(CustodyReceipt {
            file_id: 20_261_109,
            byte_count: 0,
            sha256_hex: "a".repeat(64),
            fsynced_at_epoch_sec: 1_775_000_000,
        }));
        assert!(!session.confirm_disk_custody(CustodyReceipt {
            file_id: 20_261_109,
            byte_count: 9818,
            sha256_hex: "not-a-sha".to_string(),
            fsynced_at_epoch_sec: 1_775_000_000,
        }));

        let sha =
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string();
        assert!(session.confirm_disk_custody(CustodyReceipt {
            file_id: 20_261_109,
            byte_count: 9818,
            sha256_hex: sha.clone(),
            fsynced_at_epoch_sec: 1_775_000_000,
        }));
        assert!(session.has_disk_custody(20_261_109));
        let receipt = session
            .custody_receipt(20_261_109)
            .expect("verified custody receipt must be retrievable");
        assert_eq!(receipt.file_id(), 20_261_109);
        assert_eq!(receipt.byte_count(), 9818);
        assert_eq!(receipt.sha256_hex(), sha);
        assert_eq!(receipt.receipt().fsynced_at_epoch_sec, 1_775_000_000);
        let delete_cmd = session
            .request_reclaim_bean_file(20_261_109)
            .expect("custody verified must permit 0x1A/0x10 delete command");
        assert_eq!(delete_cmd, DeviceCommands::delete_file(receipt));
    }

    #[test]
    fn realtime_lifecycle_emits_started_finished_preserves_stream_on_head_and_refreshes_catalog_on_stop()
     {
        let mut session = TransportSession::new();
        let sk = [0x51u8; 32];
        let fk = [0x52u8; 32];
        let fn_iv = [0x53u8; 16];
        session.set_session_key(sk);

        let start_rx = TransportSession::build_rx_frame(0x1A, 0x06, &7001u32.to_le_bytes());
        let _ = session.ingest_ble_chunk(&start_rx, 1_700_001_000);
        assert_eq!(
            Vec::from(take_events(&mut session)),
            vec![CaptureEvent::Started { file_id: 7001 }]
        );

        let head_finite = build_test_head_frame(&sk, 7001, 10 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head_finite, 1_700_001_001);
        assert!(session.active_is_realtime);
        assert_eq!(session.transfer.phase, TransferPhaseTag::StreamingRealtime);
        assert!(take_events(&mut session).is_empty());

        let stop_rx = TransportSession::build_rx_frame(0x18, 0x82, &[0x00]);
        let stop_out = session.ingest_ble_chunk(&stop_rx, 1_700_001_002);
        assert!(stop_out.transfer_updated);
        assert_eq!(
            stop_out.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );
        assert!(session.is_realtime_quiet_draining());

        let drain_out = session.poll_timers(REALTIME_QUIET_DRAIN_MS, 1_700_001_004);
        assert!(drain_out.transfer_updated);
        assert_eq!(
            drain_out.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );
        assert_eq!(
            Vec::from(take_events(&mut session)),
            vec![CaptureEvent::Finished {
                file_id: 7001,
                saved: false,
            }]
        );
    }

    #[test]
    fn realtime_transfer_clamps_out_of_range_marks_to_duration() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x71u8; 32];
        let fk = [0x72u8; 32];
        let fn_iv = [0x73u8; 16];
        session.set_session_key(sk);

        let _ = session.start_realtime_recording(Some(9901), 1_775_000_000_000);
        let head = build_test_head_frame(&sk, 9901, UNFINISHED_FILE_SIZE, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_775_000_000);

        let dec = AesCtrStreamDecrypt::new(&fk, &fn_iv).unwrap();
        let mut payload = Vec::with_capacity(3 * SLICE_RECORD_BYTES);
        for i in 0..3u32 {
            let seq = if i == 2 { 50 } else { i };
            payload.extend_from_slice(&seq.to_le_bytes());
            payload.push(if i == 2 { 0x01 } else { 0x00 });
            let mut opus = [0u8; OPUS_FRAME_BYTES];
            opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
            dec.decrypt_contiguous_in_place(&mut opus, seq);
            payload.extend_from_slice(&opus);
            payload.push(0);
        }
        let slices_rx = TransportSession::build_rx_frame(0x1A, 0x08, &payload);
        let outcome = session.ingest_ble_chunk(&slices_rx, 1_775_000_001);
        assert_eq!(outcome.new_marks_ms, vec![1000]);

        let file_id = session.finalize_active_transfer(1_775_000_002);
        let finalized = take_finalized(&mut session, file_id);
        assert_eq!(finalized.entry.duration_ms, 400);
        assert_eq!(finalized.entry.marks_ms, vec![60]);
    }

    fn build_1b0e_page(count: u16, files: &[(u32, u32, Option<u32>)]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for &(fid, dur, et) in files {
            payload.extend_from_slice(&fid.to_le_bytes());
            payload.extend_from_slice(&et.unwrap_or(0).to_le_bytes());
            payload.extend_from_slice(&dur.to_le_bytes());
        }
        TransportSession::build_rx_frame(0x1B, 0x0E, &payload)
    }

    #[test]
    fn multipage_catalog_pagination_selects_new_open_file_on_second_page() {
        let mut session = TransportSession::new();
        let sk = [0x41u8; 32];
        session.set_session_key(sk);

        let initial_files: Vec<(u32, u32, Option<u32>)> = (101..=110)
            .map(|id| {
                if id == 105 {
                    (id, 0, Some(0))
                } else {
                    (id, 2_000, Some(1_700_000_000 + id))
                }
            })
            .collect();

        let initial_page = build_1b0e_page(10, &initial_files);
        let _ = session.ingest_ble_chunk(&initial_page, 1_700_000_100);
        let initial_end = build_1b0e_page(0, &[]);
        let _ = session.ingest_ble_chunk(&initial_end, 1_700_000_100);
        assert_eq!(session.raw_catalog.len(), 10);

        let start_out = session.start_realtime_recording(None, 1_700_000_100_000);
        assert!(
            start_out
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x18 && f[6] == 0x81)
        );
        assert!(
            start_out
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x1B && f[6] == 0x0E)
        );

        let page0_files = initial_files.clone();
        let page0_rx = build_1b0e_page(10, &page0_files);
        let p0_out = session.ingest_ble_chunk(&page0_rx, 1_700_000_101);
        assert!(session.is_catalog_loading());
        assert_eq!(
            session.catalog_load_phase,
            CatalogLoadPhase::Paginating { next_page: 2 }
        );
        assert_eq!(
            p0_out.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(1)]
        );
        assert_eq!(session.active_file_id, None);

        let page1_files = vec![(111, 0, Some(0))];
        let page1_rx = build_1b0e_page(1, &page1_files);
        let p1_out = session.ingest_ble_chunk(&page1_rx, 1_700_000_102);
        assert!(!session.is_catalog_loading());
        assert_eq!(session.active_file_id, Some(111));
        assert_eq!(session.stream_base_slices, 0);
        assert_eq!(
            p1_out.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(111, 0, 1)]
        );
    }

    #[test]
    fn resumed_open_file_computes_slice_offset_and_relative_marks() {
        let mut session = TransportSession::with_decoder_factory(Some(test_decoder_factory));
        let sk = [0x51u8; 32];
        let fk = [0x52u8; 32];
        let fn_iv = [0x53u8; 16];
        session.set_session_key(sk);

        let files = vec![(201, 1_000, Some(0))];
        let initial_page = build_1b0e_page(1, &files);
        let _ = session.ingest_ble_chunk(&initial_page, 1_700_000_200);

        let _ = session.start_realtime_recording(None, 1_700_000_200_000);
        let start_page = build_1b0e_page(1, &files);
        let start_out = session.ingest_ble_chunk(&start_page, 1_700_000_201);

        assert_eq!(session.active_file_id, Some(201));
        assert_eq!(session.stream_base_slices, 0);
        assert_eq!(
            start_out.outbound_tx_frames,
            vec![DeviceCommands::start_transport_audio_file(201, 0, 1)]
        );

        let resume_tx = session
            .enter_or_resume_realtime_stream_at(201, 50, 1_700_000_201)
            .unwrap();
        assert_eq!(session.stream_base_slices, 50);
        let expected_wire_offset = 50 * SLICE_RECORD_BYTES as u32;
        assert_eq!(
            resume_tx,
            DeviceCommands::start_transport_audio_file(201, expected_wire_offset, 1)
        );

        let head = build_test_head_frame(&sk, 201, UNFINISHED_FILE_SIZE, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_202);

        let dec = AesCtrStreamDecrypt::new(&fk, &fn_iv).unwrap();
        let mut slice_payload = Vec::with_capacity(SLICE_RECORD_BYTES);
        let seq = 51u32;
        slice_payload.extend_from_slice(&seq.to_le_bytes());
        slice_payload.push(0x01);
        let mut opus = [0u8; OPUS_FRAME_BYTES];
        opus[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
        dec.decrypt_contiguous_in_place(&mut opus, seq);
        slice_payload.extend_from_slice(&opus);
        slice_payload.push(0);

        let slice_rx = TransportSession::build_rx_frame(0x1A, 0x08, &slice_payload);
        let outcome = session.ingest_ble_chunk(&slice_rx, 1_700_000_203);
        assert_eq!(outcome.new_marks_ms, vec![20]);
        assert_eq!(session.marks_ms, vec![20]);
    }

    #[test]
    fn offline_pull_ignores_truncated_encrypted_heads_and_keeps_short_errors() {
        let mut session = TransportSession::new();
        let _ = session.begin_offline_pull(301, 2000);
        let transfer = session.transfer;
        let mut payload = 301u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&2000u32.to_le_bytes());
        payload.resize(86, 1);

        for len in 20..97 {
            let head = TransportSession::build_rx_frame(0x1a, 7, &payload[..len - 10]);
            assert!(
                !session.ingest_ble_chunk(&head, 1_700_000_300).transfer_updated,
                "truncated header of {len} bytes changed transfer progress"
            );
            assert_eq!(session.transfer, transfer);
        }

        let short_error = TransportSession::build_rx_frame(0x1a, 7, &payload[..9]);
        session.ingest_ble_chunk(&short_error, 1_700_000_300);
        assert_eq!(session.transfer.error_code, 1);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
    }

    #[test]
    fn offline_pull_error_code_clears_active_file_id_and_sets_failed_phase() {
        let mut session = TransportSession::new();
        let sk = [0x61u8; 32];
        let fk = [0x62u8; 32];
        let fn_iv = [0x63u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(301, 2_000);
        assert_eq!(session.active_file_id, Some(301));
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);

        let err_head = build_test_head_frame_with_err(&sk, 301, 2_000, &fk, &fn_iv, 1);

        let outcome = session.ingest_ble_chunk(&err_head, 1_700_000_300);
        assert!(outcome.transfer_updated);
        assert_eq!(session.active_file_id, None);
        assert!(!session.active_is_realtime);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.file_id, 301);
        assert_eq!(session.transfer.error_code, 1);
    }

    #[test]
    fn offline_pull_unfinished_head_aborts_to_idle_without_flipping_to_realtime() {
        let mut session = TransportSession::new();
        let sk = [0x71u8; 32];
        let fk = [0x72u8; 32];
        let fn_iv = [0x73u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(401, 2_000);
        assert_eq!(session.active_file_id, Some(401));
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);

        let head = build_test_head_frame(&sk, 401, UNFINISHED_FILE_SIZE, &fk, &fn_iv);
        let outcome = session.ingest_ble_chunk(&head, 1_700_000_400);

        assert!(outcome.transfer_updated);
        assert_eq!(session.active_file_id, None);
        assert!(!session.active_is_realtime);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Idle);
    }

    fn build_1b0e_page_with_tail(
        count: u16,
        files: &[(u32, u32, Option<u32>)],
        transport_timestamp: Option<u32>,
        transport_duration: Option<u32>,
    ) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for &(fid, dur, et) in files {
            payload.extend_from_slice(&fid.to_le_bytes());
            payload.extend_from_slice(&et.unwrap_or(0).to_le_bytes());
            payload.extend_from_slice(&dur.to_le_bytes());
        }
        if let (Some(ts), Some(dur)) = (transport_timestamp, transport_duration) {
            payload.extend_from_slice(&ts.to_le_bytes());
            payload.extend_from_slice(&dur.to_le_bytes());
        }
        TransportSession::build_rx_frame(0x1B, 0x0E, &payload)
    }

    #[test]
    fn visible_catalog_deduplicates_valid_entries_and_resets_on_switch() {
        let mut session = TransportSession::new();
        session.request_full_catalog_at(100);
        let page: Vec<_> = (1..=10).map(|id| (id, 800, Some(500))).collect();
        let frame = build_1b0e_page_with_tail(10, &page, None, None);
        session.ingest_ble_chunk(&frame, 100);
        let mut duplicate = session.staged_catalog_entries[0].clone();
        session.staged_catalog_entries.push(duplicate.clone());
        duplicate.file_id = 77;
        duplicate.duration_ms = 0;
        session.staged_catalog_entries.push(duplicate);
        assert_eq!(session.iter_visible_catalog().count(), 10);
        session.detach_previous_recorder(false);
        assert_eq!(session.iter_visible_catalog().count(), 0);
    }

    #[test]
    fn catalog_retry_does_not_publish_a_late_tail_as_page_zero() {
        let page: Vec<_> = (1..=10).map(|id| (id, 800, Some(500))).collect();
        let first = build_1b0e_page_with_tail(10, &page, None, None);
        let tail = build_1b0e_page_with_tail(1, &[(11, 800, Some(500))], None, None);
        for late in [
            tail.clone(),
            build_1b0e_page_with_tail(0, &[], None, None),
            build_1b0e_page_with_tail(1, &page[..1], None, None),
        ] {
            let mut session = TransportSession::new();
            session.request_full_catalog_at(100);
            let start = session.ingest_ble_chunk(&first, 100);
            assert!(start.visible_catalog_progressed);
            assert!(!start.catalog_updated);
            assert_eq!(session.iter_visible_catalog().count(), 10);
            assert_eq!(session.iter_catalog().count(), 0);
            assert_eq!(
                start.outbound_tx_frames,
                [DeviceCommands::list_files_with_end_time(1)]
            );
            let retry = session.poll_timers(3_000, 103);
            assert_eq!(
                retry.outbound_tx_frames,
                [DeviceCommands::list_files_with_end_time(0)]
            );
            let stale = session.ingest_ble_chunk(&late, 103);
            assert!(!stale.visible_catalog_progressed);
            assert_eq!(session.iter_visible_catalog().count(), 10);
            assert_eq!(stale.completed_catalog, None);
            assert!(!session.has_complete_catalog());
            assert_eq!(session.iter_catalog().count(), 10);

            let refreshed = session.ingest_ble_chunk(&first, 104);
            assert!(refreshed.visible_catalog_progressed);
            assert_eq!(
                refreshed.outbound_tx_frames,
                [DeviceCommands::list_files_with_end_time(1)]
            );
            let complete = session.ingest_ble_chunk(&tail, 105);
            assert_eq!(complete.completed_catalog, Some((1..=11).collect()));
            assert!(session.has_complete_catalog());
        }
    }

    #[test]
    fn bean_identity_late_duplicate_tail_after_a_retried_catalog_is_not_a_new_listing() {
        let mut session = TransportSession::new();
        let first = build_1b0e_page_with_tail(
            10,
            &(1..=10).map(|id| (id, 800, Some(500))).collect::<Vec<_>>(),
            None,
            None,
        );
        let tail = build_1b0e_page_with_tail(1, &[(11, 800, Some(500))], None, None);
        session.request_full_catalog_at(100);
        session.ingest_ble_chunk(&first, 100);
        session.poll_timers(3_000, 103);
        session.ingest_ble_chunk(&first, 104);
        let listed = session.ingest_ble_chunk(&tail, 105);
        assert_eq!(listed.completed_catalog, Some((1..=11).collect()));
        let duplicate = session.ingest_ble_chunk(&tail, 105);
        assert!(!duplicate.catalog_updated);
        assert_eq!(duplicate.completed_catalog, None);
        assert_eq!(session.iter_catalog().count(), 11);
        session.request_full_catalog_at(106);
        assert_eq!(
            session.ingest_ble_chunk(&tail, 107).completed_catalog,
            Some(vec![11])
        );
    }

    #[test]
    fn catalog_retry_can_confirm_a_changed_single_page_after_a_lost_tail() {
        let mut session = TransportSession::new();
        let page: Vec<_> = (1..=10).map(|id| (id, 800, Some(500))).collect();
        let first = build_1b0e_page_with_tail(10, &page, None, None);
        let fresh = build_1b0e_page_with_tail(1, &[(15, 800, Some(501))], None, None);
        session.request_full_catalog_at(100);
        session.ingest_ble_chunk(&first, 100);
        session.poll_timers(3_000, 103);
        assert_eq!(session.ingest_ble_chunk(&fresh, 104).completed_catalog, None);
        let retry = session.poll_timers(3_000, 107);
        assert_eq!(
            retry.outbound_tx_frames,
            [DeviceCommands::list_files_with_end_time(0)]
        );
        assert_eq!(
            session.ingest_ble_chunk(&fresh, 108).completed_catalog,
            Some(vec![15])
        );
    }

    #[test]
    fn duplicate_page0_and_1882_ack_do_not_abort_multi_page_pagination() {
        let mut session = TransportSession::new();
        let sk = [0x42u8; 32];
        session.set_session_key(sk);

        let page0_files: Vec<(u32, u32, Option<u32>)> = (1001..=1010)
            .map(|id| (id, 60_000, Some(1_700_000_000 + id)))
            .collect();

        let start_out = session.start_realtime_recording(None, 1_700_000_100_000);
        assert!(
            start_out
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x1B && f[6] == 0x0E)
        );
        assert!(session.is_catalog_loading());

        let page0_rx = build_1b0e_page_with_tail(10, &page0_files, Some(1793860020), Some(60_000));
        let p0_out = session.ingest_ble_chunk(&page0_rx, 1_700_000_101);
        assert_eq!(
            p0_out.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(1)]
        );
        assert!(session.is_catalog_loading());

        let ack_rx = TransportSession::build_rx_frame(0x18, 0x82, &[0x01]);
        let _ = session.ingest_ble_chunk(&ack_rx, 1_700_000_102);
        assert!(session.is_catalog_loading());

        let _ = session.ingest_ble_chunk(&page0_rx, 1_700_000_103);
        assert!(session.is_catalog_loading());

        let page1_files = vec![(1794015297, 9_480, Some(0))];
        let page1_rx = build_1b0e_page_with_tail(1, &page1_files, Some(1794015297), Some(9_480));
        let p1_out = session.ingest_ble_chunk(&page1_rx, 1_700_000_104);

        assert!(!session.is_catalog_loading());
        assert!(session.has_complete_catalog());
        assert_eq!(session.raw_catalog.len(), 11);
        assert_eq!(session.active_file_id, Some(1794015297));
        assert!(
            p1_out
                .outbound_tx_frames
                .iter()
                .any(|f| f == &DeviceCommands::start_transport_audio_file(1794015297, 0, 1))
        );
    }

    #[test]
    fn orphan_slice_without_active_file_id_is_ignored_and_never_creates_phantom_file() {
        let mut session = TransportSession::new();
        let sk = [0x42u8; 32];
        session.set_session_key(sk);

        assert_eq!(session.active_file_id, None);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Idle);

        let mut slice_payload = Vec::new();
        slice_payload.extend_from_slice(&0u32.to_le_bytes());
        slice_payload.push(0);
        slice_payload.extend_from_slice(&[0xAA; 160]);
        slice_payload.push(0);
        let slice_rx = TransportSession::build_rx_frame(0x1A, 0x08, &slice_payload);

        let outcome = session.ingest_ble_chunk(&slice_rx, 1_700_000_100);
        assert!(!outcome.transfer_updated);
        assert_eq!(session.active_file_id, None);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Idle);
        assert_eq!(session.transfer.received_wire_bytes, 0);
        assert!(session.opus_buffer.is_empty());
    }

    #[test]
    fn one_byte_1a06_during_catalog_loading_never_emits_empty_tx_frame() {
        let mut session = TransportSession::new();
        assert!(!session.request_full_catalog().is_empty());
        assert!(session.is_catalog_loading());

        let start_rx = TransportSession::build_rx_frame(0x1A, 0x06, &[0x01]);
        let start_out = session.ingest_ble_chunk(&start_rx, 1_700_000_200);
        assert!(
            start_out.outbound_tx_frames.iter().all(|f| !f.is_empty()),
            "1A/06 state=1 during catalog loading emitted empty BLE TX frame: {:?}",
            start_out.outbound_tx_frames
        );

        let stop_rx = TransportSession::build_rx_frame(0x1A, 0x06, &[0x00]);
        let stop_out = session.ingest_ble_chunk(&stop_rx, 1_700_000_201);
        assert!(
            stop_out.outbound_tx_frames.iter().all(|f| !f.is_empty()),
            "1A/06 state=0 during catalog loading emitted empty BLE TX frame: {:?}",
            stop_out.outbound_tx_frames
        );
    }

    #[test]
    fn duplicate_one_byte_1a06_start_does_not_queue_spurious_catalog_refresh() {
        let mut session = TransportSession::new();
        let start_rx = TransportSession::build_rx_frame(0x1A, 0x06, &[0x01]);

        let first = session.ingest_ble_chunk(&start_rx, 1_700_000_300);
        assert_eq!(
            first.outbound_tx_frames,
            vec![DeviceCommands::list_files_with_end_time(0)]
        );
        assert!(session.is_catalog_loading());

        let dup = session.ingest_ble_chunk(&start_rx, 1_700_000_301);
        assert!(dup.outbound_tx_frames.is_empty());

        let empty_page = build_1b0e_page(0, &[]);
        let completed = session.ingest_ble_chunk(&empty_page, 1_700_000_302);
        assert!(
            completed.outbound_tx_frames.is_empty(),
            "duplicate 1A/06 state=1 spuriously queued a second catalog refresh: {:?}",
            completed.outbound_tx_frames
        );
        assert!(!session.is_catalog_loading());
    }

    #[test]
    fn stop_realtime_pause_marks_incomplete_and_resumes_catalog_from_captured_slices() {
        let mut session = TransportSession::new();
        let sk = [0x42u8; 32];
        session.set_session_key(sk);

        let _ = session.start_realtime_recording(None, 1_700_000_000_000);
        let cat = build_1b0e_page(0, &[(960, 0, Some(0))]);
        let _ = session.ingest_ble_chunk(&cat, 1_700_000_000);

        let fk = [0x24u8; 32];
        let nonce = [0x44u8; 16];
        let mut key_material = b"soundcored3200".to_vec();
        key_material.extend_from_slice(&fk);
        let wrapped = DeviceCrypto::aes_ctr_decrypt(&key_material, &sk, &nonce).unwrap();
        let mut head = Vec::new();
        head.extend_from_slice(&960u32.to_le_bytes());
        head.extend_from_slice(&u32::MAX.to_le_bytes());
        head.extend_from_slice(&nonce);
        head.extend_from_slice(&wrapped);
        head.extend_from_slice(&nonce);
        head.push(0);
        let _ = session.ingest_ble_chunk(&TransportSession::build_rx_frame(0x1A, 0x07, &head), 1_700_000_001);

        let stream_enc = AesCtrStreamDecrypt::new(&fk, &nonce).unwrap();
        for seq in 0..3u32 {
            let cipher = stream_enc.decrypt_chunk(&[0x78u8; 160], seq);
            let mut sp = Vec::new();
            sp.extend_from_slice(&seq.to_le_bytes());
            sp.extend_from_slice(&cipher);
            sp.extend_from_slice(&[0u8, 0u8]);
            let _ = session.ingest_ble_chunk(&TransportSession::build_rx_frame(0x1A, 0x08, &sp), 1_700_000_001);
        }

        let _ = session.stop_realtime_recording();
        let _ = session.ingest_ble_chunk(&TransportSession::build_rx_frame(0x18, 0x82, &[0x02]), 1_700_000_002);
        let _ = session.poll_timers(2_000, 1_700_000_004);

        let finalized = session.take_next_finalized().expect("paused segment finalized");
        assert!(!finalized.is_complete, "18/82 [02] must emit is_complete = false");
        assert_eq!(finalized.base_slice_offset, 0);

        let _ = session.start_realtime_recording(None, 1_700_000_005_000);
        let resume_out = session.ingest_ble_chunk(&build_1b0e_page(0, &[(960, 60, Some(0))]), 1_700_000_006);
        assert!(
            resume_out
                .outbound_tx_frames
                .contains(&DeviceCommands::start_transport_audio_file(960, 3 * 166, 1)),
            "resuming paused file 960 must request offset 3 * 166 bytes, got: {:?}",
            resume_out.outbound_tx_frames
        );
    }

    #[derive(Default)]
    struct MockMemoryStaging {
        files: std::sync::Mutex<std::collections::BTreeMap<u32, (Vec<u8>, StagedOfflineMeta)>>,
        checkpoints: std::sync::Mutex<Vec<u32>>,
        fail_next_append: std::sync::atomic::AtomicBool,
    }

    impl OfflinePullStaging for MockMemoryStaging {
        fn load(&self, file_id: u32) -> Result<Option<StagedOfflineMeta>, String> {
            let guard = self.files.lock().unwrap();
            Ok(guard.get(&file_id).map(|(bytes, meta)| {
                let slices = (bytes.len() / OPUS_FRAME_BYTES) as u32;
                StagedOfflineMeta {
                    file_id,
                    expected_wire_bytes: meta.expected_wire_bytes,
                    received_slices: slices,
                    marks_ms: meta
                        .marks_ms
                        .iter()
                        .copied()
                        .filter(|&m| m <= u64::from(slices) * 20)
                        .collect(),
                }
            }))
        }

        fn reconcile_head(
            &self,
            file_id: u32,
            expected_wire_bytes: u32,
        ) -> Result<StagedOfflineMeta, String> {
            let mut guard = self.files.lock().unwrap();
            let entry = guard.entry(file_id).or_insert_with(|| {
                (
                    Vec::new(),
                    StagedOfflineMeta {
                        file_id,
                        expected_wire_bytes: 0,
                        received_slices: 0,
                        marks_ms: Vec::new(),
                    },
                )
            });
            if entry.1.expected_wire_bytes > 0
                && expected_wire_bytes > 0
                && entry.1.expected_wire_bytes != expected_wire_bytes
            {
                entry.0.clear();
                entry.1.marks_ms.clear();
            }
            if expected_wire_bytes > 0 {
                entry.1.expected_wire_bytes = expected_wire_bytes;
            }
            entry.1.received_slices = (entry.0.len() / OPUS_FRAME_BYTES) as u32;
            Ok(entry.1.clone())
        }

        fn append_slices(
            &self,
            file_id: u32,
            expected_wire_bytes: u32,
            raw_opus_frames: &[u8],
            marks_ms: &[u64],
            _marks_changed: bool,
        ) -> Result<u32, String> {
            if self
                .fail_next_append
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err("injected staging append fault".into());
            }
            let mut guard = self.files.lock().unwrap();
            let entry = guard.entry(file_id).or_insert_with(|| {
                (
                    Vec::new(),
                    StagedOfflineMeta {
                        file_id,
                        expected_wire_bytes,
                        received_slices: 0,
                        marks_ms: Vec::new(),
                    },
                )
            });
            if expected_wire_bytes > 0 {
                entry.1.expected_wire_bytes = expected_wire_bytes;
            }
            entry.1.marks_ms = marks_ms.to_vec();
            entry.0.extend_from_slice(raw_opus_frames);
            entry.1.received_slices = (entry.0.len() / OPUS_FRAME_BYTES) as u32;
            Ok(entry.1.received_slices)
        }

        fn flush_checkpoint(
            &self,
            file_id: u32,
            expected_wire_bytes: u32,
            marks_ms: &[u64],
        ) -> Result<(), String> {
            self.checkpoints.lock().unwrap().push(file_id);
            let mut guard = self.files.lock().unwrap();
            if let Some(entry) = guard.get_mut(&file_id) {
                if expected_wire_bytes > 0 {
                    entry.1.expected_wire_bytes = expected_wire_bytes;
                }
                entry.1.marks_ms = marks_ms.to_vec();
                entry.1.received_slices = (entry.0.len() / OPUS_FRAME_BYTES) as u32;
            }
            Ok(())
        }

        fn discard(&self, file_id: u32) -> Result<(), String> {
            self.files.lock().unwrap().remove(&file_id);
            Ok(())
        }
    }

    #[test]
    fn offline_pull_ignores_slices_until_matching_head() {
        let staging = std::sync::Arc::new(MockMemoryStaging::default());
        let mut session = TransportSession::new();
        session.set_offline_staging(Some(staging.clone()));
        session.set_session_key([1; 32]);
        session.begin_offline_pull_at(202, 40, 10);

        let stale = build_test_slice_frame(&[2; 32], &[3; 16], &[(0, 1)]);
        let out = session.ingest_ble_chunk(&stale, 11);
        assert_eq!(out.slices_unpacked_count, 0);
        assert!(!out.transfer_updated);
        assert_eq!(session.transfer.received_wire_bytes, 0);
        assert!(session.marks_ms.is_empty());
        assert!(staging.load(202).unwrap().is_none());

        let head = build_test_head_frame(&[1; 32], 202, 332, &[4; 32], &[5; 16]);
        session.ingest_ble_chunk(&head, 12);
        let first = build_test_slice_frame(&[4; 32], &[5; 16], &[(0, 0)]);
        assert_eq!(session.ingest_ble_chunk(&first, 13).slices_unpacked_count, 1);
        assert_eq!(staging.load(202).unwrap().unwrap().received_slices, 1);
    }

    #[test]
    fn offline_pull_ignores_other_files_success_heads_before_and_after_confirmation() {
        let mut session = TransportSession::new();
        session.set_session_key([1; 32]);
        session.begin_offline_pull_at(202, 40, 10);
        for now in [11, 14] {
            if now == 14 {
                let head = build_test_head_frame(&[1; 32], 202, 332, &[4; 32], &[5; 16]);
                session.ingest_ble_chunk(&head, 12);
                let first = build_test_slice_frame(&[4; 32], &[5; 16], &[(0, 0)]);
                assert_eq!(session.ingest_ble_chunk(&first, 13).slices_unpacked_count, 1);
            }
            let state = session.runtime_state.clone();
            let progress = session.transfer;
            for err in [0, 0xFF] {
                let stale = build_test_head_frame_with_err(
                    &[1; 32], 101, 498, &[2; 32], &[3; 16], err,
                );
                let out = session.ingest_ble_chunk(&stale, now);
                assert!(!out.transfer_updated);
                assert_eq!(session.active_file_id, Some(202));
                assert_eq!(session.transfer, progress);
                assert_eq!(session.runtime_state, state);
            }
        }
    }

    fn staged_partial_pull(staging: std::sync::Arc<MockMemoryStaging>) -> TransportSession {
        let mut session = TransportSession::new();
        session.set_offline_staging(Some(staging));
        session.set_session_key([1; 32]);
        session.begin_offline_pull_at(101, 60, 10);
        let head = build_test_head_frame(&[1; 32], 101, 498, &[2; 32], &[3; 16]);
        session.ingest_ble_chunk(&head, 11);
        let first = build_test_slice_frame(&[2; 32], &[3; 16], &[(0, 0), (1, 1)]);
        assert_eq!(session.ingest_ble_chunk(&first, 12).slices_unpacked_count, 2);
        session
    }

    #[test]
    fn offline_preemption_checkpoints_and_blocks_late_packets_across_link_reset() {
        let staging = std::sync::Arc::new(MockMemoryStaging::default());
        let mut session = staged_partial_pull(staging.clone());
        assert!(session.is_pulling_offline());
        assert_eq!(session.active_offline_file_id(), Some(101));
        assert_eq!(session.clear_suspended_offline_pull(), None);
        assert_eq!(session.suspend_offline_pull_for_preemption(), Some(101));
        assert_eq!(*staging.checkpoints.lock().unwrap(), [101]);
        assert!(session.offline_reconnect_pending());
        assert!(!session.is_pulling_offline());
        assert_eq!(session.active_offline_file_id(), Some(101));
        assert_eq!(session.transfer.received_wire_bytes, 332);
        assert_eq!(session.transfer.retry_count, 1);
        assert!(!session.transfer.quiet_draining);
        assert_eq!(session.suspend_offline_pull_for_preemption(), None);
        assert_eq!(session.resume_offline_pull(), None);

        let tail = build_test_slice_frame(&[2; 32], &[3; 16], &[(2, 1)]);
        let late_head = build_test_head_frame(&[1; 32], 101, 498, &[2; 32], &[3; 16]);
        assert!(!session.ingest_ble_chunk(&late_head, 13).transfer_updated);
        assert!(!session.ingest_ble_chunk(&tail, 14).transfer_updated);
        session.on_transport_interrupted();
        assert!(!session.offline_reconnect_pending());
        assert_eq!(session.ingest_ble_chunk(&tail, 15).slices_unpacked_count, 0);
        assert_eq!(session.runtime_state, TransferRuntimeState::Suspended {
            file_id: 101, expected_wire_bytes: 498, retries_used: 1,
        });
        assert_eq!(staging.load(101).unwrap().unwrap().received_slices, 2);
    }

    #[test]
    fn offline_preemption_requires_an_offline_pull_and_no_realtime_activity() {
        let mut session = TransportSession::new();
        assert_eq!(session.suspend_offline_pull_for_preemption(), None);
        session.begin_offline_pull(101, 60);
        session.device_recording_active = true;
        assert_eq!(session.suspend_offline_pull_for_preemption(), None);
        session.device_recording_active = false;
        session.pending_realtime_subscribe = true;
        assert_eq!(session.suspend_offline_pull_for_preemption(), None);
        session.pending_realtime_subscribe = false;
        session.active_is_realtime = true;
        assert!(!session.is_pulling_offline());
        assert_eq!(session.active_offline_file_id(), None);
        assert_eq!(session.suspend_offline_pull_for_preemption(), None);
        session.active_is_realtime = false;
        assert_eq!(session.suspend_offline_pull_for_preemption(), Some(101));
    }

    #[test]
    fn deferred_resume_preserves_staging_across_priority_download() {
        let staging = std::sync::Arc::new(MockMemoryStaging::default());
        let mut session = staged_partial_pull(staging.clone());
        session.set_defer_auto_resume(true);
        assert_eq!(session.suspend_offline_pull_for_preemption(), Some(101));
        session.on_transport_interrupted();
        session.set_session_key([6; 32]);
        let info = build_telemetry_frame_with_recording_status(0);
        let out = session.ingest_ble_chunk(&info, 20);
        assert!(session.status().handshake_complete);
        assert!(out.outbound_tx_frames.iter().all(|f| f[5..7] != [0x1A, 0x07]));
        assert!(session.is_offline_pull_suspended());
        let before_clear = staging.checkpoints.lock().unwrap().len();
        assert_eq!(session.clear_suspended_offline_pull(), Some(101));
        assert_eq!(staging.checkpoints.lock().unwrap().len(), before_clear + 1);
        assert_eq!(session.runtime_state, TransferRuntimeState::Idle);
        assert_eq!(session.transfer, TransferProgress::default());
        assert_eq!(session.active_offline_file_id(), None);
        assert_eq!(staging.load(101).unwrap().unwrap().received_slices, 2);

        assert_eq!(session.begin_offline_pull_at(202, 20, 21),
            DeviceCommands::start_transport_audio_file(202, 0, 0));
        let head = build_test_head_frame(&[6; 32], 202, 166, &[4; 32], &[5; 16]);
        session.ingest_ble_chunk(&head, 22);
        let data = build_test_slice_frame(&[4; 32], &[5; 16], &[(0, 0)]);
        session.ingest_ble_chunk(&data, 23);
        let done = TransportSession::build_rx_frame(0x1A, 0x0A, &202u32.to_le_bytes());
        assert_eq!(session.ingest_ble_chunk(&done, 24).finalized_file_id, Some(202));
        assert!(take_finalized(&mut session, Some(202)).entry.marks_ms.is_empty());

        assert_eq!(session.begin_offline_pull_at(101, 60, 25),
            DeviceCommands::start_transport_audio_file(101, 332, 0));
        let head = build_test_head_frame(&[6; 32], 101, 498, &[2; 32], &[3; 16]);
        session.ingest_ble_chunk(&head, 26);
        let tail = build_test_slice_frame(&[2; 32], &[3; 16], &[(2, 0)]);
        session.ingest_ble_chunk(&tail, 27);
        let done = TransportSession::build_rx_frame(0x1A, 0x0A, &101u32.to_le_bytes());
        assert_eq!(session.ingest_ble_chunk(&done, 28).finalized_file_id, Some(101));
        let old = take_finalized(&mut session, Some(101));
        assert_eq!(old.slice_range(), SliceRange::new(0, 3));
        assert_eq!(old.entry.marks_ms, [20]);
    }

    #[test]
    fn deferred_resume_waits_for_explicit_choice_after_ecdh_and_binding_auth() {
        let mut session = TransportSession::new();
        let request = session.begin_offline_pull(101, 60);
        session.set_defer_auto_resume(true);
        session.on_transport_interrupted();
        let init = session.on_gatt_ready([1; 32]).unwrap();
        session.ingest_ble_chunk(&build_telemetry_frame_with_recording_status(0), 20);
        let mut reply = DeviceCrypto::p256_public_key(&[2; 32]).unwrap().to_vec();
        let shared = DeviceCrypto::p256_ecdh_shared_secret(&[2; 32], &init[0][9..74]).unwrap();
        reply.extend_from_slice(&shared);
        let ecdh = TransportSession::build_rx_frame(0x2E, 0x01, &reply);
        let out = session.ingest_ble_chunk(&ecdh, 21);
        assert!(out.session_key_established);
        assert!(!out.outbound_tx_frames.contains(&request));
        assert!(session.is_offline_pull_suspended());
        let auth = TransportSession::build_rx_frame(0x0B, 0x8B, &[0]);
        let out = session.ingest_ble_chunk(&auth, 22);
        assert!(out.binding_auth_updated);
        assert!(!out.outbound_tx_frames.contains(&request));
        assert!(session.is_offline_pull_suspended());
        assert_eq!(session.resume_offline_pull(), Some(request));
    }

    #[test]
    fn offline_pull_staging_streams_zero_ram_resumes_at_166n_and_survives_fault_or_disconnect() {
        let staging = std::sync::Arc::new(MockMemoryStaging::default());
        let sk = [0x11u8; 32];
        let fk = [0x22u8; 32];
        let fn_iv = [0x33u8; 16];
        let fid = 1_800_000_777u32;

        let mut s1 = TransportSession::new();
        s1.set_offline_staging(Some(staging.clone()));
        s1.set_session_key(sk);

        let pull0 = s1.begin_offline_pull(fid, 120);
        assert_eq!(pull0, DeviceCommands::start_transport_audio_file(fid, 0, 0));
        let _ = s1.ingest_ble_chunk(
            &build_test_head_frame(&sk, fid, 6 * SLICE_RECORD_BYTES as u32, &fk, &fn_iv),
            1_800_000_800,
        );
        let _ = s1.ingest_ble_chunk(
            &build_test_slice_frame(&fk, &fn_iv, &[(0, 0), (1, 0x01), (2, 0)]),
            1_800_000_800,
        );
        assert_eq!(s1.opus_buffer.len(), 0, "offline staging must keep opus_buffer empty");
        assert_eq!(s1.received_slice_count(), 3);
        assert_eq!(s1.marks_ms, vec![20]);

        staging
            .fail_next_append
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = s1.ingest_ble_chunk(
            &build_test_slice_frame(&fk, &fn_iv, &[(3, 0x01)]),
            1_800_000_801,
        );
        assert!(s1.is_offline_pull_suspended());
        assert_eq!(s1.received_slice_count(), 3);
        assert_eq!(s1.marks_ms, vec![20]);
        s1.on_disconnected();
        assert_eq!(staging.load(fid).unwrap().unwrap().received_slices, 3);

        let mut s2 = TransportSession::new();
        s2.set_offline_staging(Some(staging.clone()));
        s2.set_session_key(sk);
        let pull_resumed = s2.begin_offline_pull(fid, 120);
        assert_eq!(
            pull_resumed,
            DeviceCommands::start_transport_audio_file(fid, 3 * SLICE_RECORD_BYTES as u32, 0)
        );
        let _ = s2.ingest_ble_chunk(
            &build_test_head_frame(&sk, fid, 6 * SLICE_RECORD_BYTES as u32, &fk, &fn_iv),
            1_800_000_810,
        );
        assert_eq!(s2.received_slice_count(), 3);
        assert_eq!(s2.marks_ms, vec![20]);
        let _ = s2.ingest_ble_chunk(
            &build_test_slice_frame(&fk, &fn_iv, &[(3, 0), (4, 0x01), (5, 0)]),
            1_800_000_810,
        );
        let done_out = s2.ingest_ble_chunk(
            &TransportSession::build_rx_frame(0x1A, 0x0A, &fid.to_le_bytes()),
            1_800_000_811,
        );
        assert_eq!(done_out.finalized_file_id, Some(fid));
        let fin = s2.take_next_finalized().unwrap();
        assert!(fin.is_disk_staged());
        assert_eq!(fin.slice_range(), SliceRange::new(0, 6));
        assert_eq!(fin.entry.marks_ms, vec![20, 80]);
    }

    #[test]
    fn sync_time_policy_emits_01_a6_once_per_connection_only_on_firmware_0492() {
        let build_tel = |fw: &[u8; 5]| -> Vec<u8> {
            let mut p = vec![1u8, 8, 0];
            p.extend_from_slice(fw);
            p.extend_from_slice(b"D3200NATIVE639D0");
            p.extend_from_slice(&(64u32 * 1024 * 1024).to_le_bytes());
            p.extend_from_slice(&(58u32 * 1024 * 1024).to_le_bytes());
            p.push(0);
            p.extend_from_slice(b"2.1.0");
            p.push(9);
            p.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x63, 0x9D]);
            TransportSession::build_rx_frame(0x01, 0x01, &p)
        };

        let mut disabled = TransportSession::new();
        disabled.set_session_key([0x55; 32]);
        let out_disabled = disabled.ingest_ble_chunk(&build_tel(b"04.92"), 1_800_000_500);
        assert!(
            !out_disabled
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x01 && f[6] == 0xA6)
        );
        assert_eq!(disabled.last_synced_utc_sec(), None);

        let mut wrong_fw = TransportSession::new();
        wrong_fw.set_sync_time_policy(SyncTimePolicy::VerifiedFirmware0492 {
            tz_offset_hours: 8,
        });
        wrong_fw.set_session_key([0x55; 32]);
        let out_wrong = wrong_fw.ingest_ble_chunk(&build_tel(b"1.4.8"), 1_800_000_500);
        assert!(
            !out_wrong
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x01 && f[6] == 0xA6)
        );
        assert_eq!(wrong_fw.last_synced_utc_sec(), None);

        let mut ok_fw = TransportSession::new();
        ok_fw.set_sync_time_policy(SyncTimePolicy::VerifiedFirmware0492 {
            tz_offset_hours: 8,
        });
        ok_fw.set_session_key([0x55; 32]);
        let expected_sync = DeviceCommands::sync_time(1_800_000_500, 8);
        let out_first = ok_fw.ingest_ble_chunk(&build_tel(b"04.92"), 1_800_000_500);
        assert!(out_first.outbound_tx_frames.contains(&expected_sync));
        assert_eq!(ok_fw.last_synced_utc_sec(), Some(1_800_000_500));

        let ack = TransportSession::build_rx_frame(0x01, 0xA6, &[]);
        let _ = ok_fw.ingest_ble_chunk(&ack, 1_800_000_501);
        assert_eq!(ok_fw.last_synced_utc_sec(), Some(1_800_000_500));

        let out_second = ok_fw.ingest_ble_chunk(&build_tel(b"04.92"), 1_800_000_505);
        assert!(
            !out_second
                .outbound_tx_frames
                .iter()
                .any(|f| f.len() >= 7 && f[5] == 0x01 && f[6] == 0xA6),
            "must emit sync_time at most once per connection"
        );
    }

    #[test]
    fn offline_pull_coarse_poll_after_recent_slice_does_not_trigger_false_watchdog_retry() {
        let mut session = TransportSession::new();
        let sk = [0x77u8; 32];
        let fk = [0x88u8; 32];
        let fn_iv = [0x99u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(555, 60_000);
        let head = build_test_head_frame(&sk, 555, 100 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_100);

        for sec in 0..=5u64 {
            let seq = sec as u32;
            let batch = build_test_slice_frame(&fk, &fn_iv, &[(seq, 0x00)]);
            let step = session.ingest_ble_chunk(&batch, 1_700_000_100 + sec);
            assert_eq!(step.slices_unpacked_count, 1);
        }

        // Zero-elapsed status/MCP probes must not wipe `activity_epoch_sec`.
        let zero_probe = session.poll_timers(0, 1_700_000_105);
        assert!(zero_probe.outbound_tx_frames.is_empty());

        // Coarse host wakeup timer firing 5,042ms after the prior tick must not false-trigger.
        let active_poll = session.poll_timers(5_042, 1_700_000_105);
        assert!(
            active_poll.outbound_tx_frames.is_empty(),
            "coarse poll after fresh slice must not trigger spurious watchdog retry"
        );
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(session.transfer.retry_count, 0);

        // At +4s after the last slice, cumulative wall clamp keeps inactivity below 5,000ms
        // and floors the next timer delay at 250ms (no 1ms spin-loop).
        let before_stall = session.poll_timers(4_001, 1_700_000_109);
        assert!(before_stall.outbound_tx_frames.is_empty());
        assert_eq!(session.transfer.retry_count, 0);
        assert_eq!(session.next_timer_delay_ms(), Some(250));

        // At +5s after the last slice, genuine stall fires watchdog retry #1.
        let stall_poll = session.poll_timers(1_000, 1_700_000_110);
        assert_eq!(stall_poll.outbound_tx_frames.len(), 1);
        assert_eq!(session.transfer.retry_count, 1);

        // Unset epoch (`0`) does not stall synthetic zero-clock callers.
        let mut zero_clock = TransportSession::new();
        zero_clock.set_session_key(sk);
        let _ = zero_clock.begin_offline_pull(558, 60_000);
        let _ = zero_clock.ingest_ble_chunk(&build_test_head_frame(&sk, 558, 10 * 166, &fk, &fn_iv), 0);
        let zero_retry = zero_clock.poll_timers(OFFLINE_WATCHDOG_TIMEOUT_MS, 0);
        assert_eq!(zero_retry.outbound_tx_frames.len(), 1);
        assert_eq!(zero_clock.transfer.retry_count, 1);
    }

    #[test]
    fn offline_busy_head_waits_for_link_reset_and_retries_only_once() {
        let mut session = TransportSession::new();
        session.reconnect_on_busy = true;
        session.connection_phase = ConnectionPhaseTag::Connected;
        session.set_session_key([1; 32]);
        let request = session.begin_offline_pull(556, 4_000);
        let busy = build_test_head_frame_with_err(&[1; 32], 556, 3 * 166, &[2; 32], &[3; 16], 4);
        let rejected = session.ingest_ble_chunk(&busy, 1_700_000_205);
        assert!(rejected.transfer_updated);
        assert!(session.is_offline_pull_suspended());
        assert_eq!(session.transfer.retry_count, 1);

        // A late duplicate or telemetry on the old link must not restart the pull.
        let info = build_telemetry_frame_with_recording_status(0);
        session.ingest_ble_chunk(&busy, 1_700_000_206);
        let stale = session.ingest_ble_chunk(&info, 1_700_000_206);
        assert!(!stale.outbound_tx_frames.contains(&request));
        assert!(session.is_offline_pull_suspended());

        session.on_transport_interrupted();
        session.set_session_key([1; 32]);
        let resumed = session.ingest_ble_chunk(&info, 1_700_000_207);
        assert_eq!(resumed.outbound_tx_frames.iter().filter(|f| **f == request).count(), 1);
        assert!(!session.is_offline_pull_suspended());
        session.ingest_ble_chunk(&busy, 1_700_000_208);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.error_code, 4);
    }

    #[test]
    fn offline_busy_zero_id_response_preserves_staged_offset_and_mark() {
        let mut session = TransportSession::new();
        session.reconnect_on_busy = true;
        session.set_offline_staging(Some(std::sync::Arc::new(MockMemoryStaging::default())));
        session.connection_phase = ConnectionPhaseTag::Connected;
        session.set_session_key([1; 32]);
        let file = 556;
        session.begin_offline_pull(file, 60);
        let head = build_test_head_frame(&[1; 32], file, 3 * 166, &[2; 32], &[3; 16]);
        session.ingest_ble_chunk(&head, 1_700_000_201);
        let first = build_test_slice_frame(&[2; 32], &[3; 16], &[(0, 0), (1, 1)]);
        session.ingest_ble_chunk(&first, 1_700_000_202);
        let request = session.begin_offline_pull(file, 60);
        assert_eq!(request, DeviceCommands::start_transport_audio_file(file, 2 * 166, 0));
        let busy = TransportSession::build_rx_frame(0x1A, 0x07, &[0, 0, 0, 0, 0, 0, 0, 0, 4]);
        session.ingest_ble_chunk(&busy, 1_700_000_203);
        assert!(session.offline_reconnect_pending());
        session.on_transport_interrupted();
        session.set_session_key([1; 32]);
        assert_eq!(session.resume_offline_pull(), Some(request));
        session.ingest_ble_chunk(&head, 1_700_000_204);
        assert_eq!(session.received_slice_count(), 2);
        assert_eq!(session.marks_ms, vec![20]);
        let last = build_test_slice_frame(&[2; 32], &[3; 16], &[(2, 0)]);
        session.ingest_ble_chunk(&last, 1_700_000_205);
        let done = TransportSession::build_rx_frame(0x1A, 0x0A, &file.to_le_bytes());
        assert_eq!(session.ingest_ble_chunk(&done, 1_700_000_206).finalized_file_id, Some(file));
    }

    #[test]
    fn offline_busy_reconnect_requires_idle_device_and_matching_file() {
        for (fid, recording, error) in [(555, false, 4), (556, true, 4), (556, false, 1)] {
            let mut session = TransportSession::new();
            session.reconnect_on_busy = true;
            session.connection_phase = ConnectionPhaseTag::Connected;
            session.set_session_key([1; 32]);
            session.begin_offline_pull(556, 4_000);
            session.device_recording_active = recording;
            let head = build_test_head_frame_with_err(&[1; 32], fid, 3 * 166, &[2; 32], &[3; 16], error);
            session.ingest_ble_chunk(&head, 1_700_000_205);
            assert!(!session.is_offline_pull_suspended());
            assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        }
    }

    #[test]
    fn offline_pull_duplicate_busy_head_for_active_confirmed_file_keeps_transfer_alive() {
        let mut session = TransportSession::new();
        let sk = [0x77u8; 32];
        let fk = [0x88u8; 32];
        let fn_iv = [0x99u8; 16];
        session.set_session_key(sk);

        let _ = session.begin_offline_pull(556, 4_000);
        let ok_head = build_test_head_frame(&sk, 556, 3 * 166, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&ok_head, 1_700_000_200);
        let s0 = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00)]);
        assert_eq!(session.ingest_ble_chunk(&s0, 1_700_000_201).slices_unpacked_count, 1);

        // D3200 returns flag=4 (already transferring) when a duplicate 1A/07 crosses an active stream.
        let busy_head = build_test_head_frame_with_err(&sk, 556, 3 * 166, &fk, &fn_iv, 4);
        let ignored = session.ingest_ble_chunk(&busy_head, 1_700_000_202);
        assert!(!ignored.transfer_updated);
        assert_eq!(session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(session.transfer.error_code, 0);
        assert!(session.status().decrypt_ready);

        let rest = build_test_slice_frame(&fk, &fn_iv, &[(1, 0x00), (2, 0x00)]);
        assert_eq!(session.ingest_ble_chunk(&rest, 1_700_000_203).slices_unpacked_count, 2);
        let done = TransportSession::build_rx_frame(0x1A, 0x0A, &556u32.to_le_bytes());
        let fin_step = session.ingest_ble_chunk(&done, 1_700_000_204);
        let fin = take_finalized(&mut session, fin_step.finalized_file_id);
        assert_eq!(fin.entry.id, 556);

        // Re-pulling a file whose per-file key is still cached must STILL fail fast on initial err=4.
        let _ = session.begin_offline_pull(556, 4_000);
        assert!(session.status().decrypt_ready);
        let rejected = session.ingest_ble_chunk(&busy_head, 1_700_000_208);
        assert!(rejected.transfer_updated);
        assert_eq!(session.transfer.phase, TransferPhaseTag::Failed);
        assert_eq!(session.transfer.error_code, 4);

        // Unencrypted confirmed offline pull also ignores duplicate err=4 head.
        let mut plain_session = TransportSession::new();
        let _ = plain_session.begin_offline_pull(557, 4_000);
        let mut plain_ok_payload = Vec::new();
        plain_ok_payload.extend_from_slice(&557u32.to_le_bytes());
        plain_ok_payload.extend_from_slice(&(2 * 166u32).to_le_bytes());
        let plain_ok = TransportSession::build_rx_frame(0x1A, 0x07, &plain_ok_payload);
        let _ = plain_session.ingest_ble_chunk(&plain_ok, 1_700_000_210);
        let mut plain_err4_payload = plain_ok_payload;
        plain_err4_payload.push(4);
        let plain_err4 = TransportSession::build_rx_frame(0x1A, 0x07, &plain_err4_payload);
        let plain_ignored = plain_session.ingest_ble_chunk(&plain_err4, 1_700_000_211);
        assert!(!plain_ignored.transfer_updated);
        assert_eq!(plain_session.transfer.phase, TransferPhaseTag::PullingOffline);
        assert_eq!(plain_session.transfer.error_code, 0);
    }

    #[test]
    fn realtime_quiet_drain_and_catalog_pagination_resist_coarse_polls_after_recent_activity() {
        let mut session = TransportSession::new();
        let sk = [0x12u8; 32];
        let fk = [0x34u8; 32];
        let fn_iv = [0x56u8; 16];
        session.set_session_key(sk);

        let head = build_test_head_frame(&sk, 9009, u32::MAX, &fk, &fn_iv);
        let _ = session.ingest_ble_chunk(&head, 1_700_000_300);
        let slice0 = build_test_slice_frame(&fk, &fn_iv, &[(0, 0x00)]);
        let _ = session.ingest_ble_chunk(&slice0, 1_700_000_300);
        let _ = session.stop_realtime_recording();

        let late = build_test_slice_frame(&fk, &fn_iv, &[(1, 0x01)]);
        let _ = session.ingest_ble_chunk(&late, 1_700_000_302);

        // Coarse poll straddling a 1s boundary + follow-up 250ms tick in the same second must not
        // finalize early or return a 1ms spin delay.
        let coarse = session.poll_timers(2_500, 1_700_000_303);
        assert!(coarse.finalized_file_id.is_none());
        assert_eq!(session.next_timer_delay_ms(), Some(250));
        let same_sec = session.poll_timers(250, 1_700_000_303);
        assert!(same_sec.finalized_file_id.is_none());
        assert!(session.is_realtime_quiet_draining());
        assert_eq!(session.next_timer_delay_ms(), Some(250));

        let finish = session.poll_timers(250, 1_700_000_304);
        assert_eq!(finish.finalized_file_id, Some(9009));

        // Multi-page catalog pagination resists a coarse 5s poll right after page 0 arrives
        // and never returns a 1ms spin delay when clamped at 2,999ms.
        let _ = session.request_full_catalog_at(1_700_000_400);
        let mut page0_payload = vec![10u8, 0u8];
        for i in 0..10u32 {
            let fid = 1_700_000_000 + i;
            page0_payload.extend_from_slice(&fid.to_le_bytes());
            page0_payload.extend_from_slice(&(fid + 5).to_le_bytes());
            page0_payload.extend_from_slice(&5_000u32.to_le_bytes());
        }
        let page0 = TransportSession::build_rx_frame(0x1B, 0x0E, &page0_payload);
        let page0_out = session.ingest_ble_chunk(&page0, 1_700_000_402);
        assert_eq!(page0_out.outbound_tx_frames.len(), 1);
        assert!(session.is_catalog_loading());

        let coarse_cat = session.poll_timers(5_000, 1_700_000_402);
        assert!(!session.catalog_timed_out);
        assert!(session.is_catalog_loading());
        assert!(coarse_cat.outbound_tx_frames.is_empty());

        let clamped_cat = session.poll_timers(2_500, 1_700_000_404);
        assert!(!session.catalog_timed_out);
        assert!(clamped_cat.outbound_tx_frames.is_empty());
        assert_eq!(session.next_timer_delay_ms(), Some(250));
    }
