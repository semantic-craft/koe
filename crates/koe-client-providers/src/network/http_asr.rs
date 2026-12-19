use std::time::Duration;

use koe_engine::wav::OpusWave;
use serde_json::{Value, json};

#[cfg(test)]
use crate::http_client::validate_remote_http_url;
use crate::http_client::validate_remote_http_url_parsed;

use super::{ProviderConfig, ProviderOutput, TranscriptSegment, MAX_RESPONSE_BYTES};

const SAMPLE_RATE: usize = 16_000;
const BYTES_PER_SEC: usize = SAMPLE_RATE * 2;
const DEEPSEEK_DIRECT_MAX_BYTES: usize = 120 * BYTES_PER_SEC;
const DEEPSEEK_CHUNK_MAX_BYTES: usize = 110 * BYTES_PER_SEC;
const DEEPSEEK_SEARCH_MIN_BYTES: usize = 80 * BYTES_PER_SEC;
const DEEPSEEK_MAX_WAV_BYTES: usize = 8 * 1024 * 1024;
const QWEN_FLASH_MAX_BYTES: usize = 300 * BYTES_PER_SEC;
const FRAME_BYTES: usize = (SAMPLE_RATE / 50) * 2;
const SILENCE_WINDOW_FRAMES: usize = 10;

// Preserve the direct-upload and silence-cut policy while finding only the next boundary.
fn deepseek_chunk_end(pcm: &[u8], offset: usize) -> usize {
    let direct_limit = DEEPSEEK_DIRECT_MAX_BYTES.min(DEEPSEEK_MAX_WAV_BYTES - 44);
    let chunk_limit = DEEPSEEK_CHUNK_MAX_BYTES.min(DEEPSEEK_MAX_WAV_BYTES - 44);
    if pcm.len() <= direct_limit || pcm.len() - offset <= chunk_limit {
        return pcm.len();
    }
    find_quietest_cut(
        pcm,
        offset + DEEPSEEK_SEARCH_MIN_BYTES.min(chunk_limit),
        offset + chunk_limit,
    )
}

fn pcm_byte_ms(offset: usize) -> u64 {
    offset as u64 * 1000 / BYTES_PER_SEC as u64
}

fn find_quietest_cut(pcm: &[u8], search_start: usize, search_end: usize) -> usize {
    let start_frame = search_start / FRAME_BYTES;
    let end_frame = search_end / FRAME_BYTES;
    if end_frame <= start_frame + SILENCE_WINDOW_FRAMES {
        return (search_end / 2) * 2;
    }
    let frame_count = end_frame - start_frame;
    let mut energies = Vec::with_capacity(frame_count);
    for idx in 0..frame_count {
        let f_start = (start_frame + idx) * FRAME_BYTES;
        let f_end = (f_start + FRAME_BYTES).min(pcm.len());
        let mut energy: u64 = 0;
        for pair in pcm[f_start..f_end].as_chunks::<2>().0 {
            let sample = i64::from(i16::from_le_bytes(*pair));
            energy = energy.saturating_add((sample * sample) as u64);
        }
        energies.push(energy);
    }

    let mut best_window_start = frame_count - SILENCE_WINDOW_FRAMES;
    let mut best_sum = u128::MAX;
    let mut window_sum: u128 = energies[..SILENCE_WINDOW_FRAMES]
        .iter()
        .map(|&e| u128::from(e))
        .sum();
    if window_sum < best_sum {
        best_sum = window_sum;
        best_window_start = 0;
    }
    for i in SILENCE_WINDOW_FRAMES..frame_count {
        window_sum = window_sum
            .saturating_add(u128::from(energies[i]))
            .saturating_sub(u128::from(energies[i - SILENCE_WINDOW_FRAMES]));
        let win_start = i + 1 - SILENCE_WINDOW_FRAMES;
        if window_sum <= best_sum {
            best_sum = window_sum;
            best_window_start = win_start;
        }
    }

    let cut_frame = start_frame + best_window_start + SILENCE_WINDOW_FRAMES / 2;
    (cut_frame * FRAME_BYTES).min(search_end)
}

fn build_http_client() -> Result<reqwest::Client, String> {
    crate::http_client::cloud_api_client().map_err(|_| "无法初始化 HTTPS 客户端".to_string())
}

fn pcm16_wav_header(pcm_len: usize) -> Result<[u8; 44], String> {
    let pcm_len = u32::try_from(pcm_len).map_err(|_| "音频超过 WAV 大小限制")?;
    Ok(OpusWave::wav_header_with_rate(pcm_len, SAMPLE_RATE as u32))
}

fn pcm16_to_wav(pcm16: &[u8]) -> Result<Vec<u8>, String> {
    let header = pcm16_wav_header(pcm16.len())?;
    let mut wav = Vec::with_capacity(44 + pcm16.len());
    wav.extend_from_slice(&header);
    wav.extend_from_slice(pcm16);
    Ok(wav)
}

fn build_wav_multipart(
    boundary: &str,
    fields: &[(&str, &str)],
    filename: &str,
    pcm16: &[u8],
) -> Result<Vec<u8>, String> {
    let header = pcm16_wav_header(pcm16.len())?;
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(b"\"\r\n\r\n");
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"file\"; filename=\"");
    body.extend_from_slice(filename.as_bytes());
    body.extend_from_slice(b"\"\r\nContent-Type: audio/wav\r\n\r\n");
    let tail = format!("\r\n--{boundary}--\r\n");
    // Reserve once before adding audio; never materialize a separate WAV.
    body.reserve_exact(header.len() + pcm16.len() + tail.len());
    body.extend_from_slice(&header);
    body.extend_from_slice(pcm16);
    body.extend_from_slice(tail.as_bytes());
    Ok(body)
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err("语音响应超过 4 MiB 限制".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "语音响应读取中断")?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("语音响应超过 4 MiB 限制".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn origin_and_loopback(endpoint: &str) -> Result<(String, bool), String> {
    let url = reqwest::Url::parse(endpoint).map_err(|_| "语音服务地址无效")?;
    let host = url.host_str().ok_or("语音服务地址无效")?;
    let origin = match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };
    let allow_loopback = url.scheme() == "http" && super::is_loopback_host(&url);
    Ok((origin, allow_loopback))
}

fn format_speaker_id(value: Option<&Value>) -> Option<String> {
    let id = value?.as_u64()?;
    Some(format!("说话人 {}", id.saturating_add(1)))
}

fn parse_sentence_array(sentences: &[Value]) -> Vec<TranscriptSegment> {
    let mut out = Vec::new();
    for item in sentences {
        let Some(text) = item
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let start_ms = item.get("begin_time").and_then(Value::as_u64).unwrap_or(0);
        let end_ms = item
            .get("end_time")
            .and_then(Value::as_u64)
            .unwrap_or(start_ms)
            .max(start_ms);
        let speaker = format_speaker_id(item.get("speaker_id"));
        out.push(TranscriptSegment {
            start_ms,
            end_ms,
            text: text.to_owned(),
            speaker,
        });
    }
    out
}

fn map_blocking_result<T>(
    outcome: Result<Result<T, String>, tokio::task::JoinError>,
) -> Result<T, String> {
    match outcome {
        Ok(inner) => inner,
        Err(join_err) if join_err.is_cancelled() => Err("语音预处理任务已取消".to_string()),
        Err(_) => Err("语音预处理任务异常中断".to_string()),
    }
}

async fn prepare_deepseek_chunk(
    pcm16: Vec<u8>,
    offset: usize,
    boundary: String,
    filename: String,
) -> Result<(Vec<u8>, usize, Vec<u8>), String> {
    let outcome = tokio::task::spawn_blocking(move || {
        let end = deepseek_chunk_end(&pcm16, offset);
        let body = build_wav_multipart(&boundary, &[], &filename, &pcm16[offset..end])?;
        Ok((pcm16, end, body))
    })
    .await;
    map_blocking_result(outcome)
}

async fn prepare_qwen_flash_data_uri(pcm16: Vec<u8>) -> Result<(u64, String), String> {
    if pcm16.len() > QWEN_FLASH_MAX_BYTES {
        return Err(
            "qwen-audio-3.1-asr-flash 仅支持 5 分钟以内的音频；长录音请改用 qwen-audio-3.1-asr-flash-filetrans 或流式模型"
                .into(),
        );
    }
    let duration_ms = (pcm16.len() as u64 * 1000) / BYTES_PER_SEC as u64;
    let outcome = tokio::task::spawn_blocking(move || {
        let wav = pcm16_to_wav(&pcm16)?;
        Ok(format!("data:audio/wav;base64,{}", encode_base64(&wav)))
    })
    .await;
    let data_uri = map_blocking_result(outcome)?;
    Ok((duration_ms, data_uri))
}

struct PreparedOssUpload {
    obj_key: String,
    boundary: String,
    body: Vec<u8>,
}

// Filetrans missed quiet opening words from the D3200. Lift only the upload
// copy, with 6 dB of headroom and at most 8x gain. Never trim or pad samples.
fn lift_quiet_filetrans_pcm(pcm: &mut [u8]) {
    let (samples, _) = pcm.as_chunks_mut::<2>();
    let peak = samples
        .iter()
        .map(|&s| i16::from_le_bytes(s).unsigned_abs())
        .max()
        .unwrap_or(0);
    let gain = (16_384u16 / peak.max(1)).min(8);
    if peak == 0 || gain <= 1 {
        return;
    }
    for s in samples {
        *s = (i16::from_le_bytes(*s) * gain as i16).to_le_bytes();
    }
}

async fn prepare_oss_upload(
    policy: &OssUploadPolicy,
    mut pcm16: Vec<u8>,
) -> Result<PreparedOssUpload, String> {
    let filename = format!("koe-{}.wav", uuid::Uuid::new_v4().simple());
    let obj_key = format!("{}/{filename}", policy.upload_dir.trim_end_matches('/'));
    let boundary = format!("----KoeQwenUpload{}", uuid::Uuid::new_v4().simple());
    let fields = [
        ("OSSAccessKeyId", policy.oss_access_key_id.clone()),
        ("Signature", policy.signature.clone()),
        ("policy", policy.policy.clone()),
        ("x-oss-object-acl", policy.acl.clone()),
        ("x-oss-forbid-overwrite", policy.forbid_overwrite.clone()),
        ("key", obj_key.clone()),
        ("success_action_status", "200".to_string()),
    ];
    let boundary_for_worker = boundary.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        lift_quiet_filetrans_pcm(&mut pcm16);
        let field_refs = fields
            .each_ref()
            .map(|(name, value)| (*name, value.as_str()));
        build_wav_multipart(&boundary_for_worker, &field_refs, &filename, &pcm16)
    })
    .await;
    let body = map_blocking_result(outcome)?;
    Ok(PreparedOssUpload {
        obj_key,
        boundary,
        body,
    })
}

const DOUBAO_BODY_LIMIT: usize = 10 * 1024 * 1024;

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

pub(super) async fn transcribe_doubao(
    config: &ProviderConfig,
    mut pcm16: Vec<u8>,
) -> Result<ProviderOutput, String> {
    let client = build_http_client()?;
    let template = doubao_body(&config.vocabulary);
    let overhead = template.to_string().len();
    // Base64 encodes each three WAV bytes into four JSON-safe characters.
    let limit = ((DOUBAO_BODY_LIMIT.saturating_sub(overhead) / 4 * 3).saturating_sub(44)) & !1;
    if limit < BYTES_PER_SEC {
        return Err("豆包热词超过请求限制".into());
    }
    let single = pcm16.len() <= limit;
    let mut remaining = MAX_RESPONSE_BYTES;
    let mut segments = Vec::new();
    let mut offset = 0;
    while offset < pcm16.len() {
        let mut body = template.clone();
        let (pcm, end, payload) = map_blocking_result(
            tokio::task::spawn_blocking(move || {
                let end = if pcm16.len() - offset <= limit {
                    pcm16.len()
                } else {
                    find_quietest_cut(&pcm16, offset + limit * 9 / 10, offset + limit)
                };
                body["audio"]["data"] =
                    Value::String(encode_base64(&pcm16_to_wav(&pcm16[offset..end])?));
                let payload = serde_json::to_vec(&body).map_err(|_| "豆包请求编码失败")?;
                if payload.len() > DOUBAO_BODY_LIMIT {
                    return Err("豆包请求超过大小限制".into());
                }
                Ok((pcm16, end, payload))
            })
            .await,
        )?;
        pcm16 = pcm;
        let req = client
            .post(&config.endpoint)
            .headers(super::doubao::headers(config)?)
            .header("Content-Type", "application/json")
            .header("X-Api-Sequence", "-1")
            .body(payload);
        let response = req
            .send()
            .await
            .map_err(|_| "豆包语音请求失败，未自动重试")?;
        if !response.status().is_success()
            || response
                .headers()
                .get("X-Api-Status-Code")
                .is_none_or(|v| v != "20000000")
        {
            return Err("豆包语音识别失败，请检查凭据和资源权限".into());
        }
        let bytes = read_bounded_bytes(response, remaining).await?;
        remaining -= bytes.len();
        let value = serde_json::from_slice(&bytes).map_err(|_| "豆包响应格式无效")?;
        segments.extend(doubao_segments(&value, pcm_byte_ms(offset), single)?);
        offset = end;
    }
    Ok(ProviderOutput::Transcript { segments })
}

pub(super) async fn transcribe_deepseek(
    config: &ProviderConfig,
    mut pcm16: Vec<u8>,
) -> Result<ProviderOutput, String> {
    let client = build_http_client()?;
    let mut segments = Vec::new();
    let mut transcript_bytes = 0usize;
    let mut offset = 0;
    let mut index = 0;
    while offset < pcm16.len() {
        let boundary = format!("----KoeDeepSeekAsr{}", uuid::Uuid::new_v4().simple());
        let filename = format!("chunk-{index}.wav");
        let end;
        let body;
        (pcm16, end, body) =
            prepare_deepseek_chunk(pcm16, offset, boundary.clone(), filename).await?;
        let mut req = client
            .post(&config.endpoint)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if !config.api_key.trim().is_empty() {
            req = req.bearer_auth(&config.api_key);
        }
        let response = req.send().await.map_err(|error| {
            if error.is_connect() {
                "无法连接 DeepSeek 语音服务"
            } else {
                "DeepSeek 语音请求中断，结果未知；未自动重试"
            }
        })?;
        if !response.status().is_success() {
            return Err(format!(
                "DeepSeek 语音服务返回 HTTP {}；未自动重试",
                response.status().as_u16()
            ));
        }
        let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES).await?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| "DeepSeek 语音服务返回无效 JSON")?;
        if let Some(text) = value
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            transcript_bytes = transcript_bytes.saturating_add(text.len());
            if transcript_bytes > MAX_RESPONSE_BYTES {
                return Err("DeepSeek 转写累计文字超过 4 MiB 限制".into());
            }
            segments.push(TranscriptSegment {
                start_ms: pcm_byte_ms(offset),
                end_ms: pcm_byte_ms(end),
                text: text.to_owned(),
                speaker: None,
            });
        }
        offset = end;
        index += 1;
    }
    Ok(ProviderOutput::Transcript { segments })
}

fn qwen_flash_request_body(config: &ProviderConfig, data_uri: &str) -> Value {
    let mut parameters = json!({
        "format": "wav",
        "speaker_diarization_enabled": true
    });
    if let Some(vocab) = super::qwen_vocabulary_object(&config.model, &config.vocabulary) {
        parameters["vocabulary"] = Value::Object(vocab);
    }
    json!({
        "model": config.model,
        "input": {
            "messages": [
                {
                    "role": "user",
                    "content": [{"audio": data_uri}]
                }
            ]
        },
        "parameters": parameters
    })
}

pub(super) async fn transcribe_qwen_flash(
    config: &ProviderConfig,
    pcm16: Vec<u8>,
) -> Result<ProviderOutput, String> {
    let (duration_ms, data_uri) = prepare_qwen_flash_data_uri(pcm16).await?;
    let client = build_http_client()?;
    let mut req = client
        .post(&config.endpoint)
        .json(&qwen_flash_request_body(config, &data_uri));
    if !config.api_key.trim().is_empty() {
        req = req.bearer_auth(&config.api_key);
    }
    let response = req.send().await.map_err(|error| {
        if error.is_connect() {
            "无法连接 Qwen 语音服务"
        } else {
            "Qwen 语音请求中断，结果未知；未自动重试"
        }
    })?;
    if !response.status().is_success() {
        return Err(format!(
            "Qwen 语音服务返回 HTTP {}；未自动重试",
            response.status().as_u16()
        ));
    }
    let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES).await?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "Qwen 语音服务返回无效 JSON")?;
    let segments = parse_qwen_flash_response(&value, duration_ms);
    Ok(ProviderOutput::Transcript { segments })
}

fn parse_qwen_flash_response(value: &Value, duration_ms: u64) -> Vec<TranscriptSegment> {
    for ptr in ["/output/sentences", "/output/output/sentences"] {
        if let Some(arr) = value.pointer(ptr).and_then(Value::as_array) {
            let segs = parse_sentence_array(arr);
            if !segs.is_empty() {
                return segs;
            }
        }
    }
    for ptr in ["/output/sentence", "/output/output/sentence"] {
        if let Some(obj) = value.pointer(ptr) {
            let segs = parse_sentence_array(std::slice::from_ref(obj));
            if !segs.is_empty() {
                return segs;
            }
        }
    }
    for ptr in [
        "/output/text",
        "/output/output/text",
        "/output/choices/0/message/content/0/text",
    ] {
        if let Some(text) = value
            .pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return vec![TranscriptSegment {
                start_ms: 0,
                end_ms: duration_ms,
                text: text.to_owned(),
                speaker: None,
            }];
        }
    }
    Vec::new()
}

struct OssUploadPolicy {
    upload_host: reqwest::Url,
    oss_access_key_id: String,
    signature: String,
    policy: String,
    upload_dir: String,
    acl: String,
    forbid_overwrite: String,
}

async fn request_oss_upload_policy(
    client: &reqwest::Client,
    origin: &str,
    config: &ProviderConfig,
    allow_loopback_http: bool,
) -> Result<OssUploadPolicy, String> {
    let policy_url = format!("{origin}/api/v1/uploads?action=getPolicy&model={}", config.model);
    let mut policy_req = client.get(&policy_url);
    if !config.api_key.trim().is_empty() {
        policy_req = policy_req.bearer_auth(&config.api_key);
    }
    let policy_resp = policy_req
        .send()
        .await
        .map_err(|_| "无法获取 Qwen 临时上传凭据；未自动重试")?;
    if !policy_resp.status().is_success() {
        return Err(format!(
            "获取 Qwen 临时上传凭据返回 HTTP {}；未自动重试",
            policy_resp.status().as_u16()
        ));
    }
    let policy_bytes = read_bounded_bytes(policy_resp, MAX_RESPONSE_BYTES).await?;
    let policy_json: Value =
        serde_json::from_slice(&policy_bytes).map_err(|_| "Qwen 上传凭据响应无效")?;
    let data = policy_json
        .get("data")
        .ok_or("Qwen 上传凭据缺少 data 字段")?;
    let upload_host = data
        .get("upload_host")
        .and_then(Value::as_str)
        .ok_or("Qwen 上传凭据缺少 upload_host")?;
    let upload_host = validate_remote_http_url_parsed(upload_host, allow_loopback_http)?;
    let oss_access_key_id = data
        .get("oss_access_key_id")
        .and_then(Value::as_str)
        .ok_or("Qwen 上传凭据缺少 oss_access_key_id")?
        .to_owned();
    let signature = data
        .get("signature")
        .and_then(Value::as_str)
        .ok_or("Qwen 上传凭据缺少 signature")?
        .to_owned();
    let policy = data
        .get("policy")
        .and_then(Value::as_str)
        .ok_or("Qwen 上传凭据缺少 policy")?
        .to_owned();
    let upload_dir = data
        .get("upload_dir")
        .and_then(Value::as_str)
        .ok_or("Qwen 上传凭据缺少 upload_dir")?
        .to_owned();
    let acl = data
        .get("x_oss_object_acl")
        .and_then(Value::as_str)
        .unwrap_or("private")
        .to_owned();
    let forbid_overwrite = data
        .get("x_oss_forbid_overwrite")
        .and_then(Value::as_str)
        .unwrap_or("true")
        .to_owned();
    Ok(OssUploadPolicy {
        upload_host,
        oss_access_key_id,
        signature,
        policy,
        upload_dir,
        acl,
        forbid_overwrite,
    })
}

async fn upload_wav_to_oss(
    client: &reqwest::Client,
    policy: OssUploadPolicy,
    pcm16: Vec<u8>,
) -> Result<String, String> {
    let prepared = prepare_oss_upload(&policy, pcm16).await?;
    let upload_resp = client
        .post(policy.upload_host)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={}", prepared.boundary),
        )
        .body(prepared.body)
        .send()
        .await
        .map_err(|_| "音频上传到 Qwen 临时存储失败；未自动重试")?;
    if !upload_resp.status().is_success() {
        return Err(format!(
            "音频上传返回 HTTP {}；未自动重试",
            upload_resp.status().as_u16()
        ));
    }
    Ok(format!("oss://{}", prepared.obj_key))
}

fn qwen_filetrans_request_body(config: &ProviderConfig, oss_url: &str) -> Value {
    let mut parameters = json!({
        "diarization_enabled": true
    });
    if let Some(vocab) = super::qwen_vocabulary_object(&config.model, &config.vocabulary) {
        parameters["vocabulary"] = Value::Object(vocab);
    }
    json!({
        "model": config.model,
        "input": { "file_url": oss_url },
        "parameters": parameters
    })
}

async fn submit_filetrans_task(
    client: &reqwest::Client,
    config: &ProviderConfig,
    oss_url: &str,
) -> Result<String, String> {
    let mut submit_req = client
        .post(&config.endpoint)
        .header("X-DashScope-Async", "enable")
        .header("X-DashScope-OssResourceResolve", "enable")
        .json(&qwen_filetrans_request_body(config, oss_url));
    if !config.api_key.trim().is_empty() {
        submit_req = submit_req.bearer_auth(&config.api_key);
    }
    let submit_resp = submit_req
        .send()
        .await
        .map_err(|_| "提交 Qwen 异步转写任务失败；未自动重试")?;
    if !submit_resp.status().is_success() {
        return Err(format!(
            "提交 Qwen 异步转写返回 HTTP {}；未自动重试",
            submit_resp.status().as_u16()
        ));
    }
    let submit_bytes = read_bounded_bytes(submit_resp, MAX_RESPONSE_BYTES).await?;
    let submit_json: Value =
        serde_json::from_slice(&submit_bytes).map_err(|_| "Qwen 异步转写响应无效")?;
    let task_id = submit_json
        .pointer("/output/task_id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or("Qwen 异步转写响应缺少有效的 task_id")?
        .to_owned();
    Ok(task_id)
}

const FILETRANS_NO_SPEECH_CODE: &str = "SUCCESS_WITH_NO_VALID_FRAGMENT";

enum FiletransPollOutcome {
    TranscriptionUrl(String),
    NoSpeech,
}

async fn poll_filetrans_task(
    client: &reqwest::Client,
    origin: &str,
    api_key: &str,
    task_id: &str,
) -> Result<FiletransPollOutcome, String> {
    let poll_url = format!("{origin}/api/v1/tasks/{task_id}");
    let mut poll_delay = Duration::from_millis(250);
    loop {
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(1500));
        let mut poll_req = client.get(&poll_url);
        if !api_key.trim().is_empty() {
            poll_req = poll_req.bearer_auth(api_key);
        }
        let poll_resp = poll_req
            .send()
            .await
            .map_err(|_| "查询 Qwen 异步转写状态中断，结果未知；未自动重试")?;
        if !poll_resp.status().is_success() {
            return Err(format!(
                "查询 Qwen 异步转写返回 HTTP {}；未自动重试",
                poll_resp.status().as_u16()
            ));
        }
        let poll_bytes = read_bounded_bytes(poll_resp, MAX_RESPONSE_BYTES).await?;
        let poll_json: Value =
            serde_json::from_slice(&poll_bytes).map_err(|_| "Qwen 任务状态响应无效")?;
        match poll_json
            .pointer("/output/task_status")
            .and_then(Value::as_str)
        {
            Some("SUCCEEDED") => {
                if let Some(sub_status) = poll_json
                    .pointer("/output/results/0/subtask_status")
                    .and_then(Value::as_str)
                    .filter(|s| *s != "SUCCEEDED")
                {
                    let code = poll_json
                        .pointer("/output/results/0/code")
                        .and_then(Value::as_str);
                    if code == Some(FILETRANS_NO_SPEECH_CODE) {
                        return Ok(FiletransPollOutcome::NoSpeech);
                    }
                    let code = code.unwrap_or(sub_status);
                    let safe_code: String = code
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .take(64)
                        .collect();
                    return Err(format!("Qwen 异步转写子任务失败（{safe_code}）；未自动重试"));
                }
                let url = [
                    "/output/result/transcription_url",
                    "/output/results/0/transcription_url",
                    "/output/transcription_url",
                    "/output/output/transcription_url",
                    "/output/output/results/0/transcription_url",
                ]
                .into_iter()
                .find_map(|ptr| poll_json.pointer(ptr).and_then(Value::as_str))
                .ok_or("Qwen 异步转写已完成，但未返回结果链接")?;
                return Ok(FiletransPollOutcome::TranscriptionUrl(url.to_owned()));
            }
            Some("FAILED")
                if poll_json.pointer("/output/code").and_then(Value::as_str)
                    == Some(FILETRANS_NO_SPEECH_CODE) =>
            {
                return Ok(FiletransPollOutcome::NoSpeech);
            }
            Some("FAILED" | "CANCELED" | "UNKNOWN") => {
                let code = poll_json
                    .pointer("/output/code")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        poll_json
                            .pointer("/output/task_status")
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("Failed");
                let safe_code: String = code
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(64)
                    .collect();
                return Err(format!("Qwen 异步转写失败（{safe_code}）；未自动重试"));
            }
            Some("PENDING" | "RUNNING") => {}
            other => {
                let safe_status: String = other
                    .unwrap_or("Unknown")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(32)
                    .collect();
                return Err(format!(
                    "Qwen 异步转写返回异常状态（{safe_status}）；未自动重试"
                ));
            }
        }
    }
}

async fn fetch_unauthenticated_json(
    client: &reqwest::Client,
    result_url: &reqwest::Url,
) -> Result<Value, String> {
    let dl_resp = client
        .get(result_url.clone())
        .send()
        .await
        .map_err(|_| "下载 Qwen 异步转写结果失败；未自动重试")?;
    if !dl_resp.status().is_success() {
        return Err(format!(
            "下载 Qwen 异步转写结果返回 HTTP {}；未自动重试",
            dl_resp.status().as_u16()
        ));
    }
    let dl_bytes = read_bounded_bytes(dl_resp, MAX_RESPONSE_BYTES).await?;
    serde_json::from_slice(&dl_bytes).map_err(|_| "Qwen 异步转写结果 JSON 无效".into())
}

pub(super) async fn transcribe_qwen_filetrans(
    config: &ProviderConfig,
    pcm16: Vec<u8>,
) -> Result<ProviderOutput, String> {
    let (origin, allow_loopback_http) = origin_and_loopback(&config.endpoint)?;
    if config.model.is_empty()
        || !config
            .model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("Qwen 语音模型名称格式无效".into());
    }
    let duration_ms = (pcm16.len() as u64 * 1000) / BYTES_PER_SEC as u64;
    let client = build_http_client()?;
    let policy = request_oss_upload_policy(&client, &origin, config, allow_loopback_http).await?;
    let oss_url = upload_wav_to_oss(&client, policy, pcm16).await?;
    let task_id = submit_filetrans_task(&client, config, &oss_url).await?;
    let transcription_url =
        match poll_filetrans_task(&client, &origin, &config.api_key, &task_id).await? {
            FiletransPollOutcome::TranscriptionUrl(url) => url,
            FiletransPollOutcome::NoSpeech => {
                return Ok(ProviderOutput::Transcript {
                    segments: Vec::new(),
                });
            }
        };
    let result_url = validate_remote_http_url_parsed(&transcription_url, allow_loopback_http)?;
    let dl_json = fetch_unauthenticated_json(&client, &result_url).await?;
    let segments = parse_filetrans_transcript(&dl_json, duration_ms);
    Ok(ProviderOutput::Transcript { segments })
}

fn parse_filetrans_transcript(value: &Value, duration_ms: u64) -> Vec<TranscriptSegment> {
    let mut segments = Vec::new();
    if let Some(transcripts) = value.get("transcripts").and_then(Value::as_array) {
        for channel in transcripts {
            if let Some(sentences) = channel.get("sentences").and_then(Value::as_array) {
                segments.extend(parse_sentence_array(sentences));
            } else if let Some(text) = channel
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                segments.push(TranscriptSegment {
                    start_ms: 0,
                    end_ms: duration_ms,
                    text: text.to_owned(),
                    speaker: None,
                });
            }
        }
    }
    segments.sort_by_key(|s| (s.start_ms, s.end_ms));
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn deepseek_splitter_keeps_short_audio_single_chunk() {
        let pcm = vec![0u8; 60 * BYTES_PER_SEC];
        let end = deepseek_chunk_end(&pcm, 0);
        assert_eq!(end, pcm.len());
        assert_eq!(pcm_byte_ms(end), 60_000);
    }

    #[test]
    fn deepseek_splitter_cuts_long_audio_at_silence_within_110s() {
        let total_samples = 150 * SAMPLE_RATE;
        let mut pcm = Vec::with_capacity(total_samples * 2);
        for i in 0..total_samples {
            let sec = i / SAMPLE_RATE;
            let sample: i16 = if sec == 95 { 0 } else { 12_000 };
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let cut = deepseek_chunk_end(&pcm, 0);
        assert!(
            (95_000..=96_000).contains(&pcm_byte_ms(cut)),
            "expected cut inside 95..96s silence, got {}ms",
            pcm_byte_ms(cut)
        );
        assert_eq!(deepseek_chunk_end(&pcm, cut), pcm.len());
    }

    #[test]
    fn remote_url_validator_blocks_loopback_when_endpoint_is_remote_https() {
        assert!(validate_remote_http_url("https://oss.aliyuncs.com/path/result.json", false).is_ok());
        assert!(validate_remote_http_url("http://127.0.0.1:8080/ssrf", false).is_err());
        assert!(validate_remote_http_url("https://localhost/ssrf", false).is_err());
        assert!(validate_remote_http_url("http://127.0.0.1:8080/mock", true).is_ok());
    }

    #[test]
    fn remote_url_validator_rejects_fqdn_loopback_and_non_global_ip_literals() {
        for blocked in [
            "https://localhost./x",
            "https://LOCALHOST./x",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.1/x",
            "https://172.16.0.1/x",
            "https://192.168.1.1/x",
            "https://100.64.0.1/x",
            "https://0.0.0.0/x",
            "https://224.0.0.1/x",
            "https://[::]/x",
            "https://[::1]/x",
            "https://[fc00::1]/x",
            "https://[fe80::1]/x",
            "https://[ff02::1]/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://[::ffff:169.254.169.254]/x",
            "https://[::ffff:10.0.0.1]/x",
        ] {
            assert!(
                validate_remote_http_url(blocked, false).is_err(),
                "expected remote URL validator to reject {blocked}"
            );
        }
        for blocked_even_in_loopback_mode in [
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.1/x",
            "https://[::ffff:169.254.169.254]/x",
        ] {
            assert!(
                validate_remote_http_url(blocked_even_in_loopback_mode, true).is_err(),
                "expected loopback mode to still reject non-loopback non-global {blocked_even_in_loopback_mode}"
            );
        }
    }

    #[test]
    fn offloaded_audio_preparation_matches_sync_output_and_never_stalls_current_thread_reactor() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current_thread runtime");

        let total_samples = 150 * SAMPLE_RATE;
        let mut long_pcm = Vec::with_capacity(total_samples * 2);
        for i in 0..total_samples {
            let sec = i / SAMPLE_RATE;
            let sample: i16 = if sec == 95 { 0 } else { 12_000 };
            long_pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let pcm_address = long_pcm.as_ptr() as usize;
        let boundary = "fixture-boundary";
        let short_pcm = vec![0x34u8; 4 * BYTES_PER_SEC];
        let expected_flash_uri = format!(
            "data:audio/wav;base64,{}",
            encode_base64(&pcm16_to_wav(&short_pcm).expect("sync flash wav"))
        );

        rt.block_on(async {
            let prep_done = AtomicBool::new(false);
            let sibling_ran_during_deepseek = AtomicBool::new(false);
            let (chunks_res, ()) = tokio::join!(
                async {
                    let res = prepare_deepseek_chunk(long_pcm, 0, boundary.into(), "chunk-0.wav".into()).await;
                    prep_done.store(true, Ordering::SeqCst);
                    res
                },
                async {
                    sibling_ran_during_deepseek
                        .store(!prep_done.load(Ordering::SeqCst), Ordering::SeqCst);
                }
            );
            let (pcm, end, prepared) = chunks_res.expect("offloaded deepseek prep succeeds");
            assert_eq!(pcm.as_ptr() as usize, pcm_address, "reuse the original input buffer");
            assert!((95_000..=96_000).contains(&pcm_byte_ms(end)));
            let start = prepared.windows(4).position(|w| w == b"RIFF").expect("WAV payload");
            assert_eq!(&prepared[start..start + 44 + end], pcm16_to_wav(&pcm[..end]).expect("sync WAV"));
            assert_eq!(&prepared[start + 44 + end..], b"\r\n--fixture-boundary--\r\n");
            assert!(
                sibling_ran_during_deepseek.load(Ordering::SeqCst),
                "sibling task on current_thread reactor must run while deepseek preparation is offloaded"
            );

            let flash_done = AtomicBool::new(false);
            let sibling_ran_during_flash = AtomicBool::new(false);
            let (flash_res, ()) = tokio::join!(
                async {
                    let res = prepare_qwen_flash_data_uri(short_pcm).await;
                    flash_done.store(true, Ordering::SeqCst);
                    res
                },
                async {
                    sibling_ran_during_flash
                        .store(!flash_done.load(Ordering::SeqCst), Ordering::SeqCst);
                }
            );
            let (dur_ms, data_uri) = flash_res.expect("offloaded flash prep succeeds");
            assert_eq!(dur_ms, 4_000);
            assert_eq!(data_uri, expected_flash_uri);
            assert!(
                sibling_ran_during_flash.load(Ordering::SeqCst),
                "sibling task on current_thread reactor must run while flash base64 preparation is offloaded"
            );

            let (empty_dur, empty_uri) = prepare_qwen_flash_data_uri(Vec::new())
                .await
                .expect("empty flash input");
            assert_eq!(empty_dur, 0);
            assert_eq!(
                empty_uri,
                format!(
                    "data:audio/wav;base64,{}",
                    encode_base64(&pcm16_to_wav(&[]).expect("empty wav"))
                )
            );
            assert!(
                prepare_qwen_flash_data_uri(vec![0u8; QWEN_FLASH_MAX_BYTES + 2])
                    .await
                    .is_err()
            );

            let cancelled = tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok::<(), String>(())
            });
            cancelled.abort();
            let err = map_blocking_result(cancelled.await)
                .expect_err("cancelled blocking task must return structured error");
            assert!(err.contains("取消"));
        });
    }

    fn five_minute_35_percent_speech_pcm16() -> (Vec<u8>, Vec<(u64, u64)>) {
        use std::f64::consts::PI;
        let speech_ms = 10_500u64;
        let pause_ms = 19_500u64;
        let speech_samples = (speech_ms as usize) * 16;
        let mut speech = Vec::with_capacity(speech_samples * 2);
        for i in 0..speech_samples {
            let t = i as f64 / 16_000.0;
            let sample = (9_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
            speech.extend_from_slice(&sample.to_le_bytes());
        }
        let silence = vec![0u8; (pause_ms as usize) * 32];
        let mut pcm = Vec::with_capacity(300_000 * 32);
        let mut spans = Vec::with_capacity(10);
        for i in 0..10u64 {
            let orig_start = i * (speech_ms + pause_ms);
            spans.push((orig_start, orig_start + speech_ms));
            pcm.extend_from_slice(&speech);
            pcm.extend_from_slice(&silence);
        }
        (pcm, spans)
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        use std::io::Read;
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        let mut header_end = None;
        let mut content_length = 0usize;
        loop {
            let n = stream.read(&mut buf).expect("read http");
            assert!(n > 0, "unexpected EOF");
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..pos]).into_owned();
                    content_length = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    header_end = Some(pos + 4);
                }
            }
            if let Some(start) = header_end {
                if raw.len() >= start + content_length {
                    let head = String::from_utf8_lossy(&raw[..start - 4]).into_owned();
                    let body = raw[start..start + content_length].to_vec();
                    return (head, body);
                }
            }
        }
    }

    fn wait_http_pool(pool: &mut crate::network::ProviderPool) -> crate::network::ProviderEvent {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(event) = pool.poll().pop() {
                return event;
            }
            assert!(std::time::Instant::now() < deadline, "http pool timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn qwen_http_request_builders_omit_vocabulary_when_empty() {
        let cfg = ProviderConfig::new(
            "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
                .into(),
            "qwen-audio-3.1-asr-flash".into(),
            "key".into(),
        )
        .with_vocabulary(&[]);
        let flash = qwen_flash_request_body(&cfg, "data:audio/wav;base64,AA==");
        assert!(flash["parameters"].get("vocabulary").is_none());
        let filetrans = qwen_filetrans_request_body(&cfg, "oss://bucket/a.wav");
        assert!(filetrans["parameters"].get("vocabulary").is_none());
    }

    #[test]
    fn qwen_http_request_builders_filter_dashscope_hotword_limits_and_gate_by_model() {
        let valid_cjk_15 = "语音识别模型词表测试十五字极限".to_owned();
        let invalid_cjk_16 = "十六个中文字符超出了千问热词长度".to_owned();
        let valid_ascii_7 = "one two three four five six seven".to_owned();
        let invalid_ascii_8 = "one two three four five six seven eight".to_owned();
        let terms = vec![
            valid_cjk_15.clone(),
            invalid_cjk_16.clone(),
            valid_ascii_7.clone(),
            invalid_ascii_8.clone(),
        ];

        for model in [
            "qwen-audio-3.1-asr-flash",
            "qwen-audio-3.1-asr-flash-filetrans",
            "fun-asr",
        ] {
            let cfg = ProviderConfig::new(
                "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
                    .into(),
                model.into(),
                "key".into(),
            )
            .with_vocabulary(&terms);
            for body in [
                qwen_flash_request_body(&cfg, "data:audio/wav;base64,AA=="),
                qwen_filetrans_request_body(&cfg, "oss://bucket/a.wav"),
            ] {
                let vocab = body["parameters"]["vocabulary"]
                    .as_object()
                    .unwrap_or_else(|| panic!("expected vocabulary for {model}"));
                assert_eq!(vocab.len(), 2);
                assert_eq!(vocab.get(&valid_cjk_15), Some(&json!(4)));
                assert_eq!(vocab.get(&valid_ascii_7), Some(&json!(4)));
                assert!(!vocab.contains_key(&invalid_cjk_16));
                assert!(!vocab.contains_key(&invalid_ascii_8));
            }
        }

        for unsupported in [
            "qwen3-asr-flash",
            "paraformer-v2",
            "fun-asr-realtime",
            "fun-asr-flash",
        ] {
            let cfg = ProviderConfig::new(
                "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
                    .into(),
                unsupported.into(),
                "key".into(),
            )
            .with_vocabulary(&terms);
            assert!(
                qwen_flash_request_body(&cfg, "data:audio/wav;base64,AA==")["parameters"]
                    .get("vocabulary")
                    .is_none(),
                "flash body must omit vocabulary for {unsupported}"
            );
            assert!(
                qwen_filetrans_request_body(&cfg, "oss://bucket/a.wav")["parameters"]
                    .get("vocabulary")
                    .is_none(),
                "filetrans body must omit vocabulary for {unsupported}"
            );
        }
    }

    #[test]
    fn qwen_flash_http_squeezes_five_minute_audio_injects_vocab_and_remaps_zero_drift() {
        use std::io::Write;
        let (pcm16, expected_spans) = five_minute_35_percent_speech_pcm16();
        let orig_wav = pcm16_to_wav(&pcm16).expect("orig wav");
        let wav_path =
            std::env::temp_dir().join(format!("koe-flash-squeeze-{}.wav", uuid::Uuid::new_v4()));
        std::fs::write(&wav_path, &orig_wav).expect("write wav");
        let orig_b64_len = encode_base64(&orig_wav).len();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = format!(
            "http://{}/api/v1/services/aigc/multimodal-generation/generation",
            listener.local_addr().expect("addr")
        );

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let (_head, body) = read_http_request(&mut stream);
            let req: Value = serde_json::from_slice(&body).expect("json");
            let vocab = req["parameters"]["vocabulary"]
                .as_object()
                .expect("parameters.vocabulary object");
            assert_eq!(vocab.len(), 200, "oversized vocabulary must cap at 200 terms");
            assert_eq!(vocab.get("Koe"), Some(&json!(4)));

            let data_uri = req["input"]["messages"][0]["content"][0]["audio"]
                .as_str()
                .expect("audio data uri");
            let sent_b64_len = data_uri
                .strip_prefix("data:audio/wav;base64,")
                .expect("data uri prefix")
                .len();

            let sentences: Vec<Value> = (0..10u64)
                .map(|i| {
                    let sq_start = i * 11_000;
                    let sq_end = sq_start + 10_500;
                    json!({
                        "begin_time": sq_start,
                        "end_time": sq_end,
                        "text": format!("flash-utterance-{i}"),
                        "speaker_id": 0
                    })
                })
                .collect();
            let resp = json!({ "output": { "sentences": sentences } }).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp.len(),
                resp
            )
            .expect("write resp");
            sent_b64_len
        });

        let mut oversized_vocab: Vec<String> = vec![" Koe ".into(), "Koe".into(), String::new()];
        oversized_vocab.extend((0..240).map(|i| format!("Term-{i:03}")));
        let mut pool = crate::network::ProviderPool::new().expect("pool");
        pool.submit(
            crate::network::ProviderLane::Audio,
            crate::network::ProviderRequest {
                operation_id: 902,
                record_id: "rec-flash-squeeze".into(),
                config: ProviderConfig::new(
                    endpoint,
                    "qwen-audio-3.1-asr-flash".into(),
                    "unit-key".into(),
                )
                .with_asr_mode(crate::network::AsrTransportMode::DashScopeFlashHttp)
                .with_vocabulary(&oversized_vocab),
                task: crate::network::ProviderTask::TranscribePcm16 { pcm16 },
                timeout: Duration::from_secs(15),
            },
        )
        .expect("submit");

        let event = wait_http_pool(&mut pool);
        let sent_b64_len = server.join().expect("server");
        let reduction = 1.0 - (sent_b64_len as f64 / orig_b64_len as f64);
        assert!(
            reduction >= 0.55,
            "expected >= 55% HTTP Flash payload reduction, got {:.2}% (sent_b64={sent_b64_len}, orig_b64={orig_b64_len})",
            reduction * 100.0
        );

        let ProviderOutput::Transcript { segments } = event.result.expect("transcript") else {
            panic!("expected transcript");
        };
        assert_eq!(segments.len(), 10);
        for (idx, (seg, &(expected_start, expected_end))) in
            segments.iter().zip(expected_spans.iter()).enumerate()
        {
            assert_eq!(seg.start_ms, expected_start, "utterance {idx} start drifted");
            assert_eq!(seg.end_ms, expected_end, "utterance {idx} end drifted");
        }

        assert_eq!(
            std::fs::read(&wav_path).expect("read after"),
            orig_wav,
            "on-disk WAV file must not be modified"
        );
        let _ = std::fs::remove_file(wav_path);
    }

    #[test]
    fn qwen_filetrans_lifts_quiet_upload_only_without_changing_timing() {
        let policy = OssUploadPolicy {
            upload_host: "https://example.invalid".parse().unwrap(),
            oss_access_key_id: String::new(),
            signature: String::new(),
            policy: String::new(),
            upload_dir: String::new(),
            acl: String::new(),
            forbid_overwrite: String::new(),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (source, expected) in [
            ([0i16, -1500, 680, 0], [0i16, -12000, 5440, 0]),
            ([0, 0, 0, 0], [0, 0, 0, 0]),
            ([0, i16::MIN, 680, i16::MAX], [0, i16::MIN, 680, i16::MAX]),
        ] {
            let pcm = source.into_iter().flat_map(i16::to_le_bytes).collect();
            let upload = rt.block_on(prepare_oss_upload(&policy, pcm)).unwrap();
            let start = upload.body.windows(4).position(|w| w == b"RIFF").unwrap();
            let wave = &upload.body[start..];
            assert_eq!(&wave[40..44], &8u32.to_le_bytes());
            assert_eq!(
                &wave[44..52],
                expected
                    .into_iter()
                    .flat_map(i16::to_le_bytes)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn qwen_filetrans_http_bypasses_silence_squeeze_injects_vocab_and_preserves_timestamps() {
        use std::io::Write;
        let (pcm16, expected_spans) = five_minute_35_percent_speech_pcm16();
        let orig_wav_bytes = pcm16.len() + 44;
        let server_spans = expected_spans.clone();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let endpoint = format!("{origin}/api/v1/services/audio/asr/transcription");
        let origin_srv = origin.clone();

        let server = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().expect("policy");
            let (_h1, _) = read_http_request(&mut s1);
            let pol = json!({
                "data": {
                    "upload_host": format!("{origin_srv}/oss"),
                    "oss_access_key_id": "ak",
                    "signature": "sig",
                    "policy": "pol",
                    "upload_dir": "dashscope-instant/test",
                    "x_oss_object_acl": "private",
                    "x_oss_forbid_overwrite": "true"
                }
            })
            .to_string();
            write!(
                s1,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                pol.len(),
                pol
            )
            .expect("write policy");

            let (mut s2, _) = listener.accept().expect("oss");
            let (_h2, body2) = read_http_request(&mut s2);
            let riff_pos = body2
                .windows(4)
                .position(|w| w == b"RIFF")
                .expect("RIFF header in OSS upload");
            let uploaded_wav_len =
                u32::from_le_bytes(body2[riff_pos + 4..riff_pos + 8].try_into().expect("riff size"))
                    as usize
                    + 8;
            write!(
                s2,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("write oss");

            let (mut s3, _) = listener.accept().expect("submit");
            let (_h3, body3) = read_http_request(&mut s3);
            let req3: Value = serde_json::from_slice(&body3).expect("submit json");
            let vocab = req3["parameters"]["vocabulary"]
                .as_object()
                .expect("filetrans parameters.vocabulary");
            assert_eq!(vocab.get("Kido Kantai"), Some(&json!(4)));
            assert_eq!(vocab.get("Kotone"), Some(&json!(4)));
            let sub = json!({"output": {"task_id": "task-sq-1", "task_status": "PENDING"}})
                .to_string();
            write!(
                s3,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sub.len(),
                sub
            )
            .expect("write submit");

            let (mut s4, _) = listener.accept().expect("poll");
            let (_h4, _) = read_http_request(&mut s4);
            let poll_resp = json!({
                "output": {
                    "task_status": "SUCCEEDED",
                    "results": [{"transcription_url": format!("{origin_srv}/result.json")}]
                }
            })
            .to_string();
            write!(
                s4,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                poll_resp.len(),
                poll_resp
            )
            .expect("write poll");

            let (mut s5, _) = listener.accept().expect("result");
            let (_h5, _) = read_http_request(&mut s5);
            let sentences: Vec<Value> = server_spans
                .iter()
                .enumerate()
                .map(|(i, &(orig_start, orig_end))| {
                    json!({
                        "begin_time": orig_start,
                        "end_time": orig_end,
                        "text": format!("ft-utterance-{i}"),
                        "speaker_id": 1
                    })
                })
                .collect();
            let res = json!({
                "transcripts": [{ "channel_id": 0, "sentences": sentences }]
            })
            .to_string();
            write!(
                s5,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                res.len(),
                res
            )
            .expect("write result");
            uploaded_wav_len
        });

        let vocab = vec!["Kido Kantai".into(), "Kotone".into()];
        let mut pool = crate::network::ProviderPool::new().expect("pool");
        pool.submit(
            crate::network::ProviderLane::Audio,
            crate::network::ProviderRequest {
                operation_id: 903,
                record_id: "rec-ft-squeeze".into(),
                config: ProviderConfig::new(
                    endpoint,
                    "qwen-audio-3.1-asr-flash-filetrans".into(),
                    "unit-key".into(),
                )
                .with_asr_mode(crate::network::AsrTransportMode::DashScopeFiletransHttp)
                .with_vocabulary(&vocab),
                task: crate::network::ProviderTask::TranscribePcm16 { pcm16 },
                timeout: Duration::from_secs(15),
            },
        )
        .expect("submit");

        let event = wait_http_pool(&mut pool);
        let uploaded_wav_len = server.join().expect("server");
        assert_eq!(
            uploaded_wav_len, orig_wav_bytes,
            "Filetrans must bypass client silence squeeze and upload original WAV"
        );

        let ProviderOutput::Transcript { segments } = event.result.expect("transcript") else {
            panic!("expected transcript");
        };
        assert_eq!(segments.len(), 10);
        for (idx, (seg, &(expected_start, expected_end))) in
            segments.iter().zip(expected_spans.iter()).enumerate()
        {
            assert_eq!(seg.start_ms, expected_start, "utterance {idx} start drifted");
            assert_eq!(seg.end_ms, expected_end, "utterance {idx} end drifted");
        }
    }

    #[test]
    fn doubao_flash_headers_status_and_unsqueezed_chunks() {
        use crate::network::{
            AsrTransportMode, ProviderLane, ProviderPool, ProviderRequest, ProviderTask,
        };
        use std::io::Write;
        for (key, status, count) in [
            ("single", "20000000", 1),
            ("app:access", "20000000", 2),
            ("single", "40000000", 1),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}/flash", listener.local_addr().unwrap());
            let pcm16 = if count == 2 {
                five_minute_35_percent_speech_pcm16().0
            } else {
                vec![0; 32000]
            };
            let expected = pcm16.len();
            let server = std::thread::spawn(move || {
                let mut offsets = Vec::new();
                let mut total = 0;
                for _ in 0..count {
                    let (mut stream, _) = listener.accept().unwrap();
                    let (head, body) = read_http_request(&mut stream);
                    let h = head.to_ascii_lowercase();
                    assert!(h.contains("x-api-resource-id: volc.bigasr.auc_turbo"));
                    assert!(h.contains("x-api-request-id: ") && h.contains("x-api-sequence: -1"));
                    assert_eq!(h.contains("x-api-key: single"), key == "single");
                    assert_eq!(h.contains("x-api-app-key: app"), key != "single");
                    assert_eq!(h.contains("x-api-access-key: access"), key != "single");
                    assert!(body.len() <= 10 * 1024 * 1024);
                    let req: Value = serde_json::from_slice(&body).unwrap();
                    assert!(req["request"]["corpus"]["context"]
                        .as_str()
                        .unwrap()
                        .contains("Koe"));
                    assert_eq!(req["request"]["enable_speaker_info"], true);
                    let data = req["audio"]["data"].as_str().unwrap();
                    offsets.push(pcm_byte_ms(total));
                    total +=
                        data.len() / 4 * 3 - (data.len() - data.trim_end_matches('=').len()) - 44;
                    let resp=json!({"result":{"utterances":[{"start_time":5,"end_time":20,"text":"hello","additions":{"speaker":"2"}}]}}).to_string();
                    write!(stream,"HTTP/1.1 200 OK\r\nX-Api-Status-Code: {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",resp.len()).unwrap();
                }
                assert_eq!(total, expected);
                offsets
            });
            let mut pool = ProviderPool::new().unwrap();
            pool.submit(
                ProviderLane::Audio,
                ProviderRequest {
                    operation_id: 1,
                    record_id: "db".into(),
                    config: ProviderConfig::new(
                        endpoint,
                        "volc.bigasr.auc_turbo".into(),
                        key.into(),
                    )
                    .with_asr_mode(AsrTransportMode::DoubaoFlashHttp)
                    .with_vocabulary(&["Koe".into()]),
                    task: ProviderTask::TranscribePcm16 { pcm16 },
                    timeout: Duration::from_secs(15),
                },
            )
            .unwrap();
            let result = wait_http_pool(&mut pool).result;
            if status != "20000000" {
                assert!(result.is_err());
                server.join().unwrap();
                continue;
            }
            let ProviderOutput::Transcript { segments } = result.unwrap() else {
                panic!()
            };
            assert_eq!(segments.len(), count);
            for (seg, offset) in segments.iter().zip(server.join().unwrap()) {
                assert_eq!((seg.start_ms, seg.end_ms), (offset + 5, offset + 20));
                assert_eq!(
                    seg.speaker.as_deref(),
                    if count == 1 {
                        Some("说话人 2")
                    } else {
                        None
                    }
                );
            }
        }
    }
}
