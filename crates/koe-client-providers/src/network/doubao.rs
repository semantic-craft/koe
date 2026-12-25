//! Seed-ASR 2.0 via the utterance WebSocket API. Only completed recordings enter here.

use std::io::{Read, Write};
use std::time::Duration;

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use futures_util::{FutureExt, SinkExt, StreamExt};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, protocol::WebSocketConfig, Message,
};

use super::{ProviderConfig, ProviderOutput, TranscriptSegment, MAX_RESPONSE_BYTES};

const BAD_FRAME: &str = "豆包语音响应格式无效";
const PACKET_MS: u64 = 200;
const PACKET_BYTES: usize = 32 * PACKET_MS as usize;

pub(super) fn headers(config: &ProviderConfig) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "X-Api-Resource-Id",
        HeaderValue::from_str(&config.model).map_err(|_| "豆包资源无效")?,
    );
    let request_id =
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).map_err(|_| "豆包请求标识无效")?;
    if config.asr_mode == super::AsrTransportMode::DoubaoSeedWebSocket {
        headers.insert("X-Api-Connect-Id", request_id.clone());
    }
    headers.insert("X-Api-Request-Id", request_id);
    let mut secret = |name: &'static str, key: &str| -> Result<(), String> {
        if key.trim().is_empty() {
            return Err("请检查豆包凭据".into());
        }
        let mut value = HeaderValue::from_str(key).map_err(|_| "请检查豆包凭据")?;
        value.set_sensitive(true);
        headers.insert(name, value);
        Ok(())
    };
    if let Some((app, access)) = config.api_key.split_once(':') {
        secret("X-Api-App-Key", app)?;
        secret("X-Api-Access-Key", access)?;
    } else if !config.api_key.is_empty() {
        secret("X-Api-Key", &config.api_key)?;
    }
    Ok(headers)
}

// Version 1, four-byte header, gzip payload. Audio uses no sequence number and
// the final audio frame carries the end-of-input bit (0x02).
fn packet(kind: u8, payload: &[u8]) -> Result<Message, String> {
    let mut frame = vec![
        0x11,
        kind,
        if kind == 0x10 { 0x11 } else { 0x01 },
        0,
        0,
        0,
        0,
        0,
    ];
    let mut gzip = GzEncoder::new(&mut frame, Compression::fast());
    gzip.write_all(payload)
        .and_then(|_| gzip.finish().map(|_| ()))
        .map_err(|_| "豆包语音编码失败")?;
    let len = u32::try_from(frame.len() - 8).map_err(|_| "豆包请求过大")?;
    frame[4..8].copy_from_slice(&len.to_be_bytes());
    Ok(Message::Binary(frame.into()))
}

fn response(frame: &[u8]) -> Result<(bool, Value), String> {
    if frame.len() < 8 || frame[0] >> 4 != 1 || frame[0] & 15 == 0 {
        return Err(BAD_FRAME.into());
    }
    let mut offset = usize::from(frame[0] & 15) * 4;
    let mut word = || {
        let bytes = frame.get(offset..offset + 4).ok_or(BAD_FRAME)?;
        offset += 4;
        Ok::<_, &str>(u32::from_be_bytes(bytes.try_into().map_err(|_| BAD_FRAME)?))
    };
    if frame[1] >> 4 == 15 {
        return Err(format!("豆包识别失败（{}），请检查凭据和资源权限", word()?));
    }
    if frame[1] >> 4 != 9 || frame[2] >> 4 != 1 {
        return Err(BAD_FRAME.into());
    }
    let negative = frame[1] & 1 != 0 && (word()? as i32) < 0;
    let len = word()? as usize;
    let bytes = &frame[offset..];
    if len != bytes.len() || len > MAX_RESPONSE_BYTES {
        return Err(BAD_FRAME.into());
    }
    let mut decoded = Vec::new();
    let payload = match frame[2] & 15 {
        0 => bytes,
        1 => {
            GzDecoder::new(bytes)
                .take(MAX_RESPONSE_BYTES as u64 + 1)
                .read_to_end(&mut decoded)
                .map_err(|_| BAD_FRAME)?;
            if decoded.len() > MAX_RESPONSE_BYTES {
                return Err("豆包响应超过 4 MiB 限制".into());
            }
            &decoded
        }
        _ => return Err(BAD_FRAME.into()),
    };
    let value: Value = serde_json::from_slice(payload).map_err(|_| BAD_FRAME)?;
    if !value.is_object()
        || value.get("code").is_some_and(|code| code != 0)
        || value.get("error").is_some()
    {
        return Err("豆包识别失败，请检查凭据和资源权限".into());
    }
    Ok((negative || frame[1] & 2 != 0, value))
}

pub(super) fn doubao_body(vocabulary: &[String]) -> Value {
    let mut body = json!({"user":{"uid":"koe"},"audio":{"data":""},"request":{
        "model_name":"bigmodel","enable_itn":true,"enable_punc":true,"enable_ddc":true,
        "enable_speaker_info":true,"show_utterances":true
    }});
    if !vocabulary.is_empty() {
        let words: Vec<_> = vocabulary.iter().map(|word| json!({"word":word})).collect();
        body["request"]["corpus"] = json!({"context":json!({"hotwords":words}).to_string()});
    }
    body
}

pub(super) fn doubao_segments(
    value: &Value,
    offset: u64,
    keep_speakers: bool,
) -> Result<Vec<TranscriptSegment>, String> {
    let items = value["result"]["utterances"]
        .as_array()
        .ok_or("豆包响应缺少分句")?;
    let mut segments = Vec::new();
    for item in items {
        let text = item["text"].as_str().ok_or("豆包分句缺少文本")?.trim();
        if text.is_empty() {
            continue;
        }
        let start = item["start_time"].as_u64().ok_or("豆包分句缺少开始时间")?;
        let end = item["end_time"].as_u64().ok_or("豆包分句缺少结束时间")?;
        let speaker_id = &item["additions"];
        let speaker = match speaker_id
            .get("speaker_id")
            .unwrap_or(&speaker_id["speaker"])
        {
            Value::String(id) if keep_speakers && !id.trim().is_empty() => {
                Some(format!("说话人 {id}"))
            }
            Value::Number(id) if keep_speakers => Some(format!("说话人 {id}")),
            _ => None,
        };
        segments.push(TranscriptSegment {
            start_ms: offset.saturating_add(start),
            end_ms: offset.saturating_add(end.max(start)),
            text: text.into(),
            speaker,
        });
    }
    Ok(segments)
}

pub(super) async fn transcribe(
    config: &ProviderConfig,
    pcm: &[u8],
) -> Result<ProviderOutput, String> {
    let mut req = config
        .endpoint
        .as_str()
        .into_client_request()
        .map_err(|_| "豆包地址无效")?;
    req.headers_mut().extend(headers(config)?);
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_RESPONSE_BYTES))
        .max_frame_size(Some(MAX_RESPONSE_BYTES));
    let (mut ws, _) = tokio_tungstenite::connect_async_with_config(req, Some(limits), false)
        .await
        .map_err(|_| "豆包连接失败，请检查网络和 Seed-ASR 2.0 资源权限")?;
    let mut init = doubao_body(&config.vocabulary);
    init["audio"] = json!({"format":"pcm","codec":"raw","rate":16000,"bits":16,"channel":1});
    // Each response replaces earlier hypotheses. Only the final package is durable.
    init["request"]["result_type"] = json!("full");
    ws.send(packet(0x10, init.to_string().as_bytes())?)
        .await
        .map_err(|_| "豆包初始化失败")?;
    let mut pacing = tokio::time::interval(Duration::from_millis(PACKET_MS));
    pacing.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ready = false;
    let mut cursor = 0;
    loop {
        tokio::select! {
            _ = pacing.tick(), if ready && cursor < pcm.len() => {
                let end = (cursor + PACKET_BYTES).min(pcm.len());
                let kind = if end == pcm.len() { 0x22 } else { 0x20 };
                ws.send(packet(kind, &pcm[cursor..end])?).await.map_err(|_| "豆包音频发送中断")?;
                cursor = end;
            }
            msg = ws.next() => match msg {
                Some(Ok(Message::Binary(frame))) => {
                    let (done, body) = response(&frame)?;
                    if !done {
                        ready = true;
                        continue;
                    }
                    if cursor != pcm.len() {
                        return Err("豆包在音频发送完成前结束任务".into());
                    }
                    let segments = doubao_segments(&body, 0, true)?;
                    let _ = ws.close(None).now_or_never();
                    return Ok(ProviderOutput::Transcript { segments });
                }
                Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(|_| "豆包保活失败")?,
                Some(Ok(Message::Pong(_))) => {}
                _ => return Err("豆包连接中断，未收到完整转写".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{execute, validate, AsrTransportMode, ProviderRequest, ProviderTask};
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    fn reply(sequence: i32, value: Value) -> Message {
        let data = value.to_string();
        let mut frame = vec![0x11, 0x91, 0x10, 0];
        frame.extend(sequence.to_be_bytes());
        frame.extend((data.len() as u32).to_be_bytes());
        frame.extend(data.as_bytes());
        Message::Binary(frame.into())
    }

    fn unpack(message: Message, kind: u8) -> Vec<u8> {
        let data = message.into_data();
        assert_eq!(
            data[..4],
            [0x11, kind, if kind == 0x10 { 0x11 } else { 1 }, 0]
        );
        assert_eq!(data[4..8], ((data.len() - 8) as u32).to_be_bytes());
        let mut raw = Vec::new();
        GzDecoder::new(&data[8..]).read_to_end(&mut raw).unwrap();
        raw
    }

    #[expect(
        clippy::result_large_err,
        reason = "Tungstenite fixes the handshake callback error type"
    )]
    #[tokio::test(flavor = "current_thread")]
    async fn seed_waits_for_ack_and_final_preserving_audio_and_speaker() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/asr", listener.local_addr().unwrap());
        let config =
            ProviderConfig::new(endpoint, "volc.seedasr.sauc.duration".into(), "test".into())
                .with_asr_mode(AsrTransportMode::DoubaoSeedWebSocket)
                .with_vocabulary(&["Koe".into()]);
        assert_eq!(config.asr_source(), "doubao");
        let mut pcm16 = vec![0; PACKET_BYTES * 2 + 16];
        pcm16[0] = 1;
        *pcm16.last_mut().unwrap() = 2;
        let req = ProviderRequest {
            operation_id: 1,
            record_id: "seed".into(),
            config,
            task: ProviderTask::TranscribePcm16 {
                pcm16: pcm16.clone(),
            },
            timeout: Duration::from_secs(5),
        };
        validate(&req).unwrap();
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws =
                tokio_tungstenite::accept_hdr_async(socket, |req: &Request, resp: Response| {
                    assert_eq!(
                        req.headers()["X-Api-Resource-Id"],
                        "volc.seedasr.sauc.duration"
                    );
                    assert_eq!(req.headers()["X-Api-Key"], "test");
                    assert_eq!(
                        req.headers()["X-Api-Connect-Id"],
                        req.headers()["X-Api-Request-Id"]
                    );
                    assert!(!req.headers().contains_key("X-Api-Sequence"));
                    Ok(resp)
                })
                .await
                .unwrap();
            let init = unpack(ws.next().await.unwrap().unwrap(), 0x10);
            let init: Value = serde_json::from_slice(&init).unwrap();
            assert_eq!(init["request"]["result_type"], "full");
            assert_eq!(init["request"]["enable_speaker_info"], true);
            assert!(init["request"]["corpus"]["context"]
                .as_str()
                .unwrap()
                .contains("Koe"));
            assert_eq!(init["audio"]["format"], "pcm");
            assert!(tokio::time::timeout(Duration::from_millis(10), ws.next())
                .await
                .is_err());
            ws.send(reply(1, json!({"result":{}}))).await.unwrap();
            let mut received = unpack(ws.next().await.unwrap().unwrap(), 0x20);
            ws.send(reply(2, json!({"result":{"utterances":[{"text":"草稿"}]}})))
                .await
                .unwrap();
            received.extend(unpack(ws.next().await.unwrap().unwrap(), 0x20));
            received.extend(unpack(ws.next().await.unwrap().unwrap(), 0x22));
            assert_eq!(received, pcm16);
            let final_result = json!({"result":{"utterances":[{"start_time":20,"end_time":300,"text":"完整录音","additions":{"speaker_id":"0"}}]}});
            ws.send(reply(-3, final_result)).await.unwrap();
        };
        let client = async {
            let ProviderOutput::Transcript { segments } =
                execute(req.config, req.task).await.unwrap()
            else {
                panic!()
            };
            assert_eq!(segments.len(), 1);
            assert_eq!(segments[0].text, "完整录音");
            assert_eq!(segments[0].speaker.as_deref(), Some("说话人 0"));
            assert_eq!((segments[0].start_ms, segments[0].end_ms), (20, 300));
        };
        tokio::time::timeout(req.timeout, async {
            tokio::join!(client, server);
        })
        .await
        .unwrap();
    }

    #[test]
    fn seed_bounds_gzip_and_rejects_truncated_and_error_frames() {
        let mut frame = packet(0x10, br#"{"result":{}}"#)
            .unwrap()
            .into_data()
            .to_vec();
        frame[1] = 0x92;
        assert!(response(&frame).unwrap().0);
        frame.pop();
        assert!(response(&frame).is_err());
        let mut too_large = packet(0x10, &vec![b' '; MAX_RESPONSE_BYTES + 1])
            .unwrap()
            .into_data()
            .to_vec();
        too_large[1] = 0x92;
        assert!(response(&too_large).unwrap_err().contains("4 MiB"));
        assert!(response(&[0x11, 0xf0, 0, 0, 0, 0, 0, 1]).is_err());
        assert!(response(&reply(-1, json!({"code":400})).into_data()).is_err());
    }
}
