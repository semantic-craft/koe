use std::collections::BTreeMap;

use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, error::CapacityError, http::HeaderValue, protocol::WebSocketConfig,
    Error, Message,
};

use super::{ProviderConfig, ProviderOutput, TranscriptSegment, MAX_RESPONSE_BYTES};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) struct Ready {
    pub socket: Socket,
    pub task_id: String,
    pub received_bytes: usize,
}

pub(super) enum Event {
    Started,
    Final {
        sequence: u64,
        segment: TranscriptSegment,
    },
    Interim(Option<(u64, TranscriptSegment)>),
    Finished,
}

pub(super) async fn connect(config: &ProviderConfig, heartbeat: bool) -> Result<Ready, String> {
    let mut request = config
        .endpoint
        .as_str()
        .into_client_request()
        .map_err(|_| "语音服务地址无效")?;
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", config.api_key))
        .map_err(|_| "语音服务凭据格式无效")?;
    authorization.set_sensitive(true);
    request.headers_mut().insert("Authorization", authorization);
    let wire_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RESPONSE_BYTES))
        .max_frame_size(Some(MAX_RESPONSE_BYTES));
    let (mut socket, _) =
        tokio_tungstenite::connect_async_with_config(request, Some(wire_config), false)
            .await
            .map_err(|error| match error {
                tokio_tungstenite::tungstenite::Error::Http(response) => {
                    format!("语音服务握手返回 HTTP {}", response.status().as_u16())
                }
                _ => "无法建立语音服务连接".into(),
            })?;
    let task_id = uuid::Uuid::new_v4().to_string();
    socket
        .send(Message::Text(
            run_task_payload(config, &task_id, heartbeat)
                .to_string()
                .into(),
        ))
        .await
        .map_err(|_| "语音任务启动发送失败")?;
    let mut received_bytes = 0usize;
    loop {
        let message = socket
            .next()
            .await
            .ok_or("语音服务在启动前断开")?
            .map_err(|error| read_error(error, "语音服务启动响应读取失败"))?;
        charge_received(&mut received_bytes, &message, MAX_RESPONSE_BYTES)?;
        match message {
            Message::Text(text) => match decode_event(&text, &task_id)? {
                Event::Started => break,
                _ => return Err("语音服务未按协议启动任务".into()),
            },
            Message::Ping(_) => socket.flush().await.map_err(|_| "语音服务保活失败")?,
            Message::Pong(_) => {}
            _ => return Err("语音服务在启动前断开或返回无效数据".into()),
        }
    }
    Ok(Ready {
        socket,
        task_id,
        received_bytes,
    })
}

fn run_task_payload(config: &ProviderConfig, task_id: &str, heartbeat: bool) -> Value {
    let mut parameters = json!({"format": "pcm", "sample_rate": 16000});
    if heartbeat {
        parameters["heartbeat"] = Value::Bool(true);
    }
    if let Some(vocab) = super::qwen_vocabulary_object(&config.model, &config.vocabulary) {
        parameters["vocabulary"] = Value::Object(vocab);
    }
    json!({
        "header": {"action": "run-task", "task_id": task_id, "streaming": "duplex"},
        "payload": {
            "task_group": "audio",
            "task": "asr",
            "function": "recognition",
            "model": config.model,
            "parameters": parameters,
            "input": {}
        }
    })
}

pub(super) fn finish_message(task_id: &str) -> Message {
    Message::Text(
        json!({
            "header": {"action": "finish-task", "task_id": task_id, "streaming": "duplex"},
            "payload": {"input": {}}
        })
        .to_string()
        .into(),
    )
}

pub(super) async fn transcribe(
    config: &ProviderConfig,
    pcm16: &[u8],
) -> Result<ProviderOutput, String> {
    let Ready {
        socket,
        task_id,
        mut received_bytes,
    } = connect(config, false).await?;
    let wire_limit = pcm16.len().max(16 * 1024 * 1024).saturating_mul(2);
    let (sink, mut source) = socket.split();
    let sink = tokio::sync::Mutex::new(sink);
    let finished_sending = std::sync::atomic::AtomicBool::new(false);
    let upload = async {
        let mut pacing = tokio::time::interval(std::time::Duration::from_millis(50));
        pacing.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        for chunk in pcm16.chunks(3_200) {
            pacing.tick().await;
            sink.lock()
                .await
                .send(Message::Binary(chunk.to_vec().into()))
                .await
                .map_err(|_| "音频发送中断，结果未知；未自动重试".to_string())?;
        }
        finished_sending.store(true, std::sync::atomic::Ordering::Release);
        sink.lock()
            .await
            .send(finish_message(&task_id))
            .await
            .map_err(|_| "语音任务收尾发送失败".to_string())?;
        Ok::<(), String>(())
    };
    let receive = async {
        let mut segments = BTreeMap::new();
        let mut retained_bytes = 0usize;
        loop {
            let message = source
                .next()
                .await
                .ok_or("语音服务提前断开，结果未完成")?
                .map_err(|error| read_error(error, "语音结果读取中断"))?;
            charge_received(&mut received_bytes, &message, wire_limit)?;
            match message {
                Message::Text(text) => match decode_event(&text, &task_id)? {
                    Event::Final { sequence, segment } => {
                        // Only finals still retained in the transcript spend the batch budget.
                        if let Some((old_bytes, _)) =
                            segments.insert(sequence, (text.len(), segment))
                        {
                            retained_bytes -= old_bytes;
                        }
                        retained_bytes += text.len();
                        if retained_bytes > MAX_RESPONSE_BYTES {
                            return Err("语音响应超过 4 MiB 限制".into());
                        }
                    }
                    Event::Interim(_) => {}
                    Event::Finished => {
                        if !finished_sending.load(std::sync::atomic::Ordering::Acquire) {
                            return Err("语音服务在音频发送完成前结束任务".into());
                        }
                        return Ok::<_, String>(
                            segments.into_values().map(|(_, segment)| segment).collect(),
                        );
                    }
                    _ => return Err("语音服务返回未知任务事件".into()),
                },
                // Tungstenite already queued the matching Pong on read.
                Message::Ping(_) => sink
                    .lock()
                    .await
                    .flush()
                    .await
                    .map_err(|_| "语音服务保活失败")?,
                Message::Pong(_) => {}
                _ => return Err("语音服务提前断开或返回无效数据".into()),
            }
        }
    };
    let (_, segments) = tokio::try_join!(upload, receive)?;
    // A slow close handshake must not turn a completed transcript into a timeout.
    let _ = sink.into_inner().close().now_or_never();
    Ok(ProviderOutput::Transcript { segments })
}

fn charge_received(total: &mut usize, message: &Message, limit: usize) -> Result<(), String> {
    // Include a minimum frame-header charge so empty control frames cannot bypass the budget.
    *total = total.saturating_add(message.len().saturating_add(2));
    if *total > limit {
        return Err("语音响应累计接收字节超过限制".into());
    }
    Ok(())
}

pub(super) fn read_error(error: Error, fallback: &str) -> String {
    match error {
        Error::Capacity(CapacityError::MessageTooLong { .. }) => "语音响应超过 4 MiB 限制".into(),
        _ => fallback.into(),
    }
}

pub(super) fn decode_event(text: &str, task_id: &str) -> Result<Event, String> {
    if text.len() > MAX_RESPONSE_BYTES {
        return Err("语音响应超过 4 MiB 限制".into());
    }
    let value: Value = serde_json::from_str(text).map_err(|_| "语音服务返回无效 JSON")?;
    if value.pointer("/header/task_id").and_then(Value::as_str) != Some(task_id) {
        return Err("语音服务返回了其他任务的结果".into());
    }
    match value.pointer("/header/event").and_then(Value::as_str) {
        Some("task-started") => Ok(Event::Started),
        Some("task-finished") => Ok(Event::Finished),
        Some("task-failed") => Err(task_failure(&value)),
        Some("result-generated") => parse_sentence(&value),
        _ => Err("语音服务返回未知任务事件".into()),
    }
}

fn task_failure(value: &Value) -> String {
    let code = value
        .pointer("/header/error_code")
        .and_then(Value::as_str)
        .unwrap_or("Unknown");
    let safe_code: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect();
    format!("语音任务失败（{safe_code}）；未自动重试")
}

fn parse_sentence(value: &Value) -> Result<Event, String> {
    let sentence = value
        .pointer("/payload/output/sentence")
        .ok_or("语音结果缺少句子")?;
    if sentence.get("heartbeat").and_then(Value::as_bool) == Some(true) {
        return Ok(Event::Interim(None));
    }
    if sentence.get("sentence_end").and_then(Value::as_bool) != Some(true) {
        let Some(id) = sentence.get("sentence_id").and_then(Value::as_u64) else {
            return Ok(Event::Interim(None));
        };
        let start_ms = sentence
            .get("begin_time")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let end_ms = sentence
            .get("end_time")
            .and_then(Value::as_u64)
            .unwrap_or(start_ms)
            .max(start_ms);
        let Some(text) = sentence.get("text").and_then(Value::as_str) else {
            return Ok(Event::Interim(None));
        };
        if text.len() > 64 * 1024 {
            return Err("语音结果单句超过 64 KiB 限制".into());
        }
        if text.trim().is_empty() {
            return Ok(Event::Interim(None));
        }
        return Ok(Event::Interim(Some((
            id,
            TranscriptSegment {
                start_ms,
                end_ms,
                text: text.to_owned(),
                speaker: None,
            },
        ))));
    }
    let id = sentence
        .get("sentence_id")
        .and_then(Value::as_u64)
        .ok_or("语音结果缺少句子标识")?;
    let start_ms = sentence
        .get("begin_time")
        .and_then(Value::as_u64)
        .ok_or("语音结果缺少起始时间")?;
    let end_ms = sentence
        .get("end_time")
        .and_then(Value::as_u64)
        .ok_or("语音结果缺少结束时间")?;
    let text = sentence
        .get("text")
        .and_then(Value::as_str)
        .ok_or("语音结果缺少文本")?;
    if end_ms < start_ms {
        return Err("语音结果的时间顺序无效".into());
    }
    if text.len() > 64 * 1024 {
        return Err("语音结果单句超过 64 KiB 限制".into());
    }
    if text.trim().is_empty() {
        return Ok(Event::Interim(None));
    }
    Ok(Event::Final {
        sequence: id,
        segment: TranscriptSegment {
            start_ms,
            end_ms,
            text: text.to_owned(),
            speaker: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::network::{ProviderLane, ProviderPool, ProviderRequest, ProviderTask};

    fn synthetic_speech_and_silence_pcm16(
        cycles: u64,
        speech_ms: u64,
        pause_ms: u64,
    ) -> (Vec<u8>, Vec<(u64, u64)>) {
        let speech_samples = (speech_ms as usize) * 16;
        let mut speech = Vec::with_capacity(speech_samples * 2);
        for i in 0..speech_samples {
            let t = i as f64 / 16_000.0;
            let sample = (9_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
            speech.extend_from_slice(&sample.to_le_bytes());
        }
        let silence = vec![0u8; (pause_ms as usize) * 32];
        let mut pcm = Vec::with_capacity(((cycles * (speech_ms + pause_ms)) as usize) * 32);
        let mut spans = Vec::with_capacity(cycles as usize);
        for i in 0..cycles {
            let orig_start = i * (speech_ms + pause_ms);
            spans.push((orig_start, orig_start + speech_ms));
            pcm.extend_from_slice(&speech);
            pcm.extend_from_slice(&silence);
        }
        (pcm, spans)
    }

    fn write_temp_wav(pcm16: &[u8]) -> (std::path::PathBuf, Vec<u8>) {
        let path = std::env::temp_dir().join(format!("koe-wss-squeeze-{}.wav", uuid::Uuid::new_v4()));
        let mut wav = Vec::with_capacity(44 + pcm16.len());
        wav.extend_from_slice(&koe_engine::wav::OpusWave::wav_header_with_rate(
            pcm16.len() as u32,
            16_000,
        ));
        wav.extend_from_slice(pcm16);
        std::fs::write(&path, &wav).expect("write temp wav");
        (path, wav)
    }

    fn wait_pool(pool: &mut ProviderPool) -> crate::network::ProviderEvent {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(event) = pool.poll().pop() {
                return event;
            }
            assert!(Instant::now() < deadline, "provider pool result timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn run_task_payload_omits_vocabulary_when_empty_or_invalid() {
        let empty = ProviderConfig::new(
            "wss://dashscope.aliyuncs.com/api-ws/v1/inference".into(),
            "qwen-audio-3.1-asr-flash-streaming".into(),
            "key".into(),
        )
        .with_vocabulary(&["   ".into(), "bad\nline".into()]);
        let payload = run_task_payload(&empty, "task-1", true);
        assert_eq!(payload["payload"]["parameters"]["heartbeat"], json!(true));
        assert!(payload["payload"]["parameters"].get("vocabulary").is_none());
    }

    #[test]
    fn run_task_payload_enforces_dashscope_hotword_limits_and_model_gate() {
        let valid_cjk_15 = "语音识别模型词表测试十五字极限".to_owned();
        assert_eq!(valid_cjk_15.chars().count(), 15);
        let invalid_cjk_16 = "十六个中文字符超出了千问热词长度".to_owned();
        assert_eq!(invalid_cjk_16.chars().count(), 16);
        let valid_mixed_15 = "测试 Qwen Audio 3".to_owned();
        assert_eq!(valid_mixed_15.chars().count(), 15);
        let invalid_mixed_16 = "测试 Qwen Audio 31".to_owned();
        assert_eq!(invalid_mixed_16.chars().count(), 16);
        let valid_ascii_7 = "one two three four five six seven".to_owned();
        let invalid_ascii_8 = "one two three four five six seven eight".to_owned();

        let mixed_vocab = vec![
            valid_cjk_15.clone(),
            invalid_cjk_16.clone(),
            valid_mixed_15.clone(),
            invalid_mixed_16.clone(),
            valid_ascii_7.clone(),
            invalid_ascii_8.clone(),
        ];

        for model in [
            "qwen-audio-3.1-asr-flash-streaming",
            "qwen-audio-3.1-asr-flash-message",
            "fun-asr",
        ] {
            let cfg = ProviderConfig::new(
                "wss://dashscope.aliyuncs.com/api-ws/v1/inference".into(),
                model.into(),
                "key".into(),
            )
            .with_vocabulary(&mixed_vocab);
            let payload = run_task_payload(&cfg, "task-2", true);
            let vocab = payload["payload"]["parameters"]["vocabulary"]
                .as_object()
                .unwrap_or_else(|| panic!("expected parameters.vocabulary for {model}"));
            assert_eq!(vocab.len(), 3, "unexpected vocab for {model}: {vocab:?}");
            assert_eq!(vocab.get(&valid_cjk_15), Some(&json!(4)));
            assert_eq!(vocab.get(&valid_mixed_15), Some(&json!(4)));
            assert_eq!(vocab.get(&valid_ascii_7), Some(&json!(4)));
            assert!(!vocab.contains_key(&invalid_cjk_16));
            assert!(!vocab.contains_key(&invalid_mixed_16));
            assert!(!vocab.contains_key(&invalid_ascii_8));
        }

        let only_invalid = ProviderConfig::new(
            "wss://dashscope.aliyuncs.com/api-ws/v1/inference".into(),
            "qwen-audio-3.1-asr-flash-streaming".into(),
            "key".into(),
        )
        .with_vocabulary(&[invalid_cjk_16, invalid_ascii_8]);
        let omitted = run_task_payload(&only_invalid, "task-3", false);
        assert!(omitted["payload"]["parameters"].get("vocabulary").is_none());

        for unsupported in [
            "paraformer-realtime-v2",
            "fun-asr-realtime",
            "fun-asr-flash",
            "qwen3-asr-flash",
        ] {
            let cfg = ProviderConfig::new(
                "wss://dashscope.aliyuncs.com/api-ws/v1/inference".into(),
                unsupported.into(),
                "key".into(),
            )
            .with_vocabulary(&mixed_vocab);
            let payload = run_task_payload(&cfg, "task-4", true);
            assert!(
                payload["payload"]["parameters"].get("vocabulary").is_none(),
                "model {unsupported} must omit parameters.vocabulary"
            );
        }
    }

    #[test]
    fn batch_wss_injects_vocabulary_squeezes_audio_and_remaps_zero_drift() {
        // Two 10s cycles (3.5s speech + 6.5s silence each = 35% speech, 20s total) keeps
        // paced loopback WSS execution under 3s while proving >= 55% reduction and 0 ms drift.
        let speech_ms = 3_500u64;
        let pause_ms = 6_500u64;
        let (pcm16, expected_spans) = synthetic_speech_and_silence_pcm16(2, speech_ms, pause_ms);
        let orig_bytes = pcm16.len();
        let (wav_path, orig_wav_bytes) = write_temp_wav(&pcm16);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("ws://{}", listener.local_addr().expect("addr"));

        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt");
            rt.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
                let (stream, _) = listener.accept().await.expect("accept");
                let mut ws = tokio_tungstenite::accept_async(stream).await.expect("ws");
                let run_text = ws
                    .next()
                    .await
                    .expect("run frame")
                    .expect("ws ok")
                    .into_text()
                    .expect("text");
                let run: Value = serde_json::from_str(&run_text).expect("json");
                let task_id = run["header"]["task_id"]
                    .as_str()
                    .expect("task_id")
                    .to_owned();
                let vocab = run["payload"]["parameters"]["vocabulary"]
                    .as_object()
                    .expect("parameters.vocabulary object");
                assert_eq!(vocab.get("Koe"), Some(&json!(4)));
                assert_eq!(vocab.get("Soundcore"), Some(&json!(4)));
                assert_eq!(vocab.len(), 2);

                ws.send(Message::Text(
                    json!({"header":{"event":"task-started","task_id":task_id},"payload":{}})
                        .to_string()
                        .into(),
                ))
                .await
                .expect("send started");

                let mut wire_bytes = 0usize;
                loop {
                    match ws.next().await.expect("frame").expect("ok") {
                        Message::Binary(audio) => wire_bytes += audio.len(),
                        Message::Text(text) => {
                            let msg: Value = serde_json::from_str(&text).expect("finish json");
                            assert_eq!(msg["header"]["action"], "finish-task");
                            break;
                        }
                        other => panic!("unexpected frame: {other:?}"),
                    }
                }

                for i in 0..2u64 {
                    let sq_start = i * (speech_ms + 500);
                    let sq_end = sq_start + speech_ms;
                    ws.send(Message::Text(
                        json!({
                            "header": {"event": "result-generated", "task_id": task_id},
                            "payload": {"output": {"sentence": {
                                "sentence_id": i + 1,
                                "sentence_end": true,
                                "begin_time": sq_start,
                                "end_time": sq_end,
                                "text": format!("utterance-{i}")
                            }}}
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .expect("send sentence");
                }
                ws.send(Message::Text(
                    json!({"header":{"event":"task-finished","task_id":task_id},"payload":{}})
                        .to_string()
                        .into(),
                ))
                .await
                .expect("send finished");
                let _ = ws.close(None).await;
                wire_bytes
            })
        });

        let raw_vocab = vec![
            "  Koe  ".to_owned(),
            String::new(),
            "Koe".to_owned(),
            "Soundcore".to_owned(),
            "bad\ncontrol".to_owned(),
        ];
        let mut pool = ProviderPool::new().expect("pool");
        pool.submit(
            ProviderLane::Audio,
            ProviderRequest {
                operation_id: 901,
                record_id: "rec-wss-squeeze".into(),
                config: ProviderConfig::new(
                    endpoint,
                    "qwen-audio-3.1-asr-flash-streaming".into(),
                    "unit-key".into(),
                )
                .with_vocabulary(&raw_vocab),
                task: ProviderTask::TranscribePcm16 { pcm16 },
                timeout: Duration::from_secs(15),
            },
        )
        .expect("submit");

        let event = wait_pool(&mut pool);
        let wire_bytes = server.join().expect("server");
        let reduction = 1.0 - (wire_bytes as f64 / orig_bytes as f64);
        assert!(
            reduction >= 0.55,
            "expected >= 55% WSS payload reduction, got {:.2}% (wire={wire_bytes}, orig={orig_bytes})",
            reduction * 100.0
        );

        let ProviderOutput::Transcript { segments } = event.result.expect("transcript ok") else {
            panic!("expected transcript output");
        };
        assert_eq!(segments.len(), 2);
        for (idx, (seg, &(expected_start, expected_end))) in
            segments.iter().zip(expected_spans.iter()).enumerate()
        {
            assert_eq!(
                seg.start_ms, expected_start,
                "utterance {idx} start drifted from original timeline"
            );
            assert_eq!(
                seg.end_ms, expected_end,
                "utterance {idx} end drifted from original timeline"
            );
        }

        let after_wav_bytes = std::fs::read(&wav_path).expect("read wav after");
        assert_eq!(after_wav_bytes, orig_wav_bytes, "on-disk WAV must stay untouched");
        let _ = std::fs::remove_file(wav_path);
    }
}
