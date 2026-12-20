use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use super::{asr, ProviderConfig, TranscriptSegment};
use crate::wakeup::WakeupSignal;

const AUDIO_QUEUE_CAPACITY: usize = 256;
const EVENT_QUEUE_CAPACITY: usize = 64;
const MAX_CHUNK_BYTES: usize = 64 * 1024;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone, Copy)]
struct LiveTimeouts {
    keepalive_interval: Duration,
    idle_timeout: Duration,
}

impl LiveTimeouts {
    const PRODUCTION: Self = Self {
        keepalive_interval: KEEPALIVE_INTERVAL,
        idle_timeout: IDLE_TIMEOUT,
    };
}

/// A live result for the recording bound to this stream by its caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// An in-progress sentence draft that has not yet been finalized.
    Interim {
        /// Provider sentence identifier, stable within this stream.
        sequence: u64,
        /// Provider draft text and timing, transient until finalized.
        segment: TranscriptSegment,
    },
    /// A finalized sentence. A later event with the same sequence revises that sentence.
    Final {
        /// Provider sentence identifier, stable within this stream.
        sequence: u64,
        /// Provider text and timing, emitted before the recording ends.
        segment: TranscriptSegment,
    },
    /// The matching task-finished event was received after all accepted audio was sent.
    Finished,
    /// Terminal failure. The caller retains local audio for an explicit retry.
    Failed(String),
}

/// A bounded, cancellable live WebSocket session owned by exactly one recording.
///
/// Calls enqueue or poll without waiting for network I/O. Dropping the instance cancels
/// the socket. Audio capacity is 256 chunks of at most 64 KiB each; a full queue is an error.
pub struct LiveTranscription {
    audio: mpsc::Sender<Vec<u8>>,
    events: mpsc::Receiver<LiveEvent>,
    finishing: watch::Sender<bool>,
    cancel: watch::Sender<bool>,
    accepting: AtomicBool,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LiveTranscription {
    /// Starts a background session using the explicit endpoint, model and credential.
    pub fn start(config: ProviderConfig) -> Result<Self, String> {
        Self::start_with_wakeup(config, WakeupSignal::new())
    }

    /// Starts a background session that fires `wakeup` whenever an event is enqueued.
    pub fn start_with_wakeup(
        config: ProviderConfig,
        wakeup: WakeupSignal,
    ) -> Result<Self, String> {
        Self::start_with_wakeup_and_timeouts(config, wakeup, LiveTimeouts::PRODUCTION)
    }

    #[cfg(test)]
    fn start_with_timeouts(
        config: ProviderConfig,
        timeouts: LiveTimeouts,
    ) -> Result<Self, String> {
        Self::start_with_wakeup_and_timeouts(config, WakeupSignal::new(), timeouts)
    }

    fn start_with_wakeup_and_timeouts(
        config: ProviderConfig,
        wakeup: WakeupSignal,
        timeouts: LiveTimeouts,
    ) -> Result<Self, String> {
        super::validate_endpoint(&config, "wss", "ws")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "无法创建实时转写线程".to_string())?;
        let (audio, input) = mpsc::channel(AUDIO_QUEUE_CAPACITY);
        let (output, events) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let (finishing, mut finish) = watch::channel(false);
        let (cancel, mut cancellation) = watch::channel(false);
        let thread = std::thread::Builder::new().name("koe-live-asr".into()).spawn(move || {
            runtime.block_on(async {
                let result = tokio::select! {
                    biased;
                    _ = cancellation.changed() => None,
                    result = tokio::time::timeout(
                        SESSION_TIMEOUT,
                        stream(
                            config,
                            input,
                            &mut finish,
                            output.clone(),
                            wakeup.clone(),
                            timeouts,
                        ),
                    ) => {
                        Some(result.unwrap_or_else(|_| Err("实时转写已达到四小时会话上限".into())))
                    }
                };
                // Keep the finish receiver open until the terminal event is enqueued.
                // A failed finish request then cannot overtake the actual server failure.
                if let Some(result) = result {
                    let terminal = result.map_or_else(LiveEvent::Failed, |()| LiveEvent::Finished);
                    if !*cancellation.borrow() {
                        tokio::select! {
                            biased;
                            _ = cancellation.changed() => {}
                            sent = output.send(terminal) => {
                                if sent.is_ok() {
                                    wakeup.notify();
                                }
                            }
                        }
                    }
                }
            });
            runtime.shutdown_timeout(Duration::from_millis(100));
        }).map_err(|_| "无法启动实时转写线程".to_string())?;
        Ok(Self {
            audio,
            events,
            finishing,
            cancel,
            accepting: AtomicBool::new(true),
            thread: Some(thread),
        })
    }

    /// Enqueues little-endian 16 kHz mono PCM. A refusal means these bytes were not accepted.
    pub fn push_audio(&self, pcm: Vec<u8>) -> Result<(), String> {
        if !self.accepting.load(Ordering::Acquire) {
            return Err("实时转写已停止接收音频".into());
        }
        if pcm.is_empty() || !pcm.len().is_multiple_of(2) || pcm.len() > MAX_CHUNK_BYTES {
            return Err("音频块必须为非空 16 位 PCM，且不能超过 64 KiB".into());
        }
        self.audio.try_send(pcm).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => {
                "实时转写队列已满，本段音频未发送；请保留本地录音".into()
            }
            mpsc::error::TrySendError::Closed(_) => "实时转写连接已结束，本段音频未发送".into(),
        })
    }

    /// Stops accepting new audio and requests finish after all accepted chunks drain.
    /// The signal has its own channel, so a full audio queue cannot discard it.
    pub fn finish(&self) -> Result<(), String> {
        if !self.accepting.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        self.finishing
            .send(true)
            .map_err(|_| "实时转写连接已结束".into())
    }

    /// Reports whether any live event is queued for [`LiveTranscription::poll`].
    #[must_use]
    pub fn has_pending_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Drains available sentences, then delivers the terminal result once.
    pub fn poll(&mut self) -> Vec<LiveEvent> {
        self.poll_up_to(EVENT_QUEUE_CAPACITY)
    }

    /// Drains at most `limit` events in order, leaving later events in the bounded channel.
    pub fn poll_up_to(&mut self, limit: usize) -> Vec<LiveEvent> {
        let mut result = Vec::new();
        for _ in 0..limit.min(EVENT_QUEUE_CAPACITY) {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            if matches!(event, LiveEvent::Finished | LiveEvent::Failed(_)) {
                self.accepting.store(false, Ordering::Release);
            }
            result.push(event);
        }
        result
    }
}

impl Drop for LiveTranscription {
    fn drop(&mut self) {
        let _ = self.cancel.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn stream(
    config: ProviderConfig,
    mut audio: mpsc::Receiver<Vec<u8>>,
    finish: &mut watch::Receiver<bool>,
    output: mpsc::Sender<LiveEvent>,
    wakeup: WakeupSignal,
    timeouts: LiveTimeouts,
) -> Result<(), String> {
    let ready = tokio::time::timeout(CONNECT_TIMEOUT, asr::connect(&config, true))
        .await
        .map_err(|_| "实时转写连接或任务启动超时")??;
    let task_id = ready.task_id;
    let (sink, mut source) = ready.socket.split();
    let sink = tokio::sync::Mutex::new(sink);
    let finished_sending = AtomicBool::new(false);
    let finish_started = Cell::new(None::<tokio::time::Instant>);
    let upload = async {
        let mut closing = *finish.borrow_and_update();
        if closing {
            audio.close();
        }
        loop {
            let chunk = tokio::select! {
                biased;
                _ = finish.changed(), if !closing => {
                    closing = true;
                    audio.close();
                    continue;
                }
                chunk = audio.recv() => chunk,
            };
            let Some(chunk) = chunk else {
                break;
            };
            for bytes in chunk.chunks(3_200) {
                tokio::time::timeout(timeouts.idle_timeout, async {
                    sink.lock()
                        .await
                        .send(Message::Binary(bytes.to_vec().into()))
                        .await
                })
                .await
                .map_err(|_| "实时音频发送超时")?
                .map_err(|_| "实时音频发送中断，原始录音需要保留")?;
            }
        }
        finished_sending.store(true, Ordering::Release);
        tokio::time::timeout(timeouts.idle_timeout, async {
            sink.lock().await.send(asr::finish_message(&task_id)).await
        })
        .await
        .map_err(|_| "实时转写收尾发送超时")?
        .map_err(|_| "实时转写收尾发送失败")?;
        finish_started.set(Some(tokio::time::Instant::now()));
        Ok::<_, String>(())
    };
    let receive = async {
        let mut keepalive = tokio::time::interval_at(
            tokio::time::Instant::now() + timeouts.keepalive_interval,
            timeouts.keepalive_interval,
        );
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // Reserve before reading: once decoded, a Final is already guaranteed a slot.
            // Local backpressure is not evidence that the server stopped responding.
            let blocked_since = (output.capacity() == 0).then(tokio::time::Instant::now);
            let permit = output
                .reserve()
                .await
                .map_err(|_| "实时转写结果接收者已关闭")?;
            let now = tokio::time::Instant::now();
            let finish_remaining = finish_started.get().map(|mut started| {
                if let Some(blocked_since) = blocked_since {
                    started += now.saturating_duration_since(blocked_since.max(started));
                    finish_started.set(Some(started));
                }
                timeouts
                    .idle_timeout
                    .saturating_sub(now.saturating_duration_since(started))
            });
            let read_timeout = finish_remaining.unwrap_or(timeouts.idle_timeout);
            if read_timeout.is_zero() {
                return Err("实时转写超过一分钟未收到任务结束响应".into());
            }
            // Only an incoming frame refreshes the read deadline, not sending a probe.
            let message = tokio::time::timeout(read_timeout, async {
                loop {
                    tokio::select! {
                        biased;
                        message = source.next() => break Ok::<_, String>(message),
                        _ = keepalive.tick() => {
                            sink.lock().await.send(Message::Ping(Vec::new().into())).await
                                .map_err(|_| "实时转写保活发送失败")?;
                        }
                    }
                }
            })
            .await
            .map_err(|_| {
                if finish_remaining.is_some() {
                    "实时转写超过一分钟未收到任务结束响应"
                } else {
                    "实时转写超过一分钟未收到服务端响应"
                }
            })??
            .ok_or("实时转写连接提前断开")?
            .map_err(|error| asr::read_error(error, "实时转写读取中断"))?;
            match message {
                Message::Text(text) => {
                    match asr::decode_event(&text, &task_id)? {
                        asr::Event::Interim(Some((sequence, segment))) => {
                            drop(permit);
                            // At most one draft can occupy the queue; finals never wait for draft spam.
                            if output.capacity() == EVENT_QUEUE_CAPACITY
                                && output
                                    .try_send(LiveEvent::Interim { sequence, segment })
                                    .is_ok()
                            {
                                wakeup.notify();
                            }
                        }
                        asr::Event::Final { sequence, segment } => {
                            permit.send(LiveEvent::Final { sequence, segment });
                            wakeup.notify();
                        }
                        asr::Event::Interim(None) => {}
                        asr::Event::Finished if finished_sending.load(Ordering::Acquire) => {
                            return Ok::<_, String>(())
                        }
                        _ => return Err("实时转写服务返回了不符合当前阶段的事件".into()),
                    }
                }
                // Reading a Ping queued its Pong; flush even with no outbound audio.
                Message::Ping(_) => {
                    tokio::time::timeout(timeouts.idle_timeout, async {
                        sink.lock().await.flush().await
                    })
                    .await
                    .map_err(|_| "实时转写保活发送超时")?
                    .map_err(|_| "实时转写保活发送失败")?
                }
                Message::Pong(_) => {}
                _ => return Err("实时转写连接提前断开或返回无效数据".into()),
            }
        }
    };
    tokio::try_join!(upload, receive)?;
    let _ = sink.into_inner().close().now_or_never();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DASHSCOPE_ASR_MODEL;
    use serde_json::{json, Value};
    use std::time::Instant;

    // Preserves the 1:3 ratio of production defaults (20s keepalive / 60s idle)
    // while giving CI scheduling enough headroom to avoid timing flakes.
    const TEST_TIMEOUTS: LiveTimeouts = LiveTimeouts {
        keepalive_interval: Duration::from_millis(100),
        idle_timeout: Duration::from_millis(300),
    };

    const _: () = {
        assert!(LiveTimeouts::PRODUCTION.keepalive_interval.as_secs() == 20);
        assert!(LiveTimeouts::PRODUCTION.idle_timeout.as_secs() == 60);
    };

    type ServerSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    fn test_config(endpoint: String) -> ProviderConfig {
        ProviderConfig::new(endpoint, DASHSCOPE_ASR_MODEL.into(), "unit-test-key".into())
    }

    async fn ready(stream: tokio::net::TcpStream) -> (ServerSocket, String) {
        let (socket, id, _) = ready_with_request(stream).await;
        (socket, id)
    }

    async fn ready_with_request(stream: tokio::net::TcpStream) -> (ServerSocket, String, Value) {
        let mut socket = tokio_tungstenite::accept_async(stream).await.expect("ws");
        let run_text = socket
            .next()
            .await
            .expect("run frame")
            .expect("ok")
            .into_text()
            .expect("text");
        let run: Value = serde_json::from_str(&run_text).expect("run json");
        assert_eq!(run["payload"]["model"], "qwen-audio-3.1-asr-flash-streaming");
        let id = run["header"]["task_id"].as_str().expect("id").to_owned();
        socket
            .send(event(&id, "task-started"))
            .await
            .expect("started");
        (socket, id, run)
    }

    fn event(id: &str, name: &str) -> Message {
        Message::Text(
            json!({"header":{"task_id":id,"event":name},"payload":{}})
                .to_string()
                .into(),
        )
    }

    fn final_sentence(id: &str, text: &str) -> Message {
        Message::Text(
            json!({"header":{"task_id":id,"event":"result-generated"},
                "payload":{"output":{"sentence":{"sentence_id":7,"sentence_end":true,"begin_time":0,"end_time":100,"text":text}}}
            })
            .to_string()
            .into(),
        )
    }

    #[test]
    fn live_transcription_sends_sanitized_qwen_vocabulary_in_run_task() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("ws://{}", listener.local_addr().expect("addr"));

        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt");
            rt.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                let (stream, _) = listener.accept().await.expect("accept");
                let mut ws = tokio_tungstenite::accept_async(stream).await.expect("ws");
                let run_text = ws
                    .next()
                    .await
                    .expect("run frame")
                    .expect("ok")
                    .into_text()
                    .expect("text");
                let run: Value = serde_json::from_str(&run_text).expect("json");
                let id = run["header"]["task_id"].as_str().expect("id").to_owned();
                let vocab = run["payload"]["parameters"]["vocabulary"]
                    .as_object()
                    .expect("parameters.vocabulary object");
                assert_eq!(vocab.get("Antigravity"), Some(&json!(4)));
                assert_eq!(vocab.get("DashScope"), Some(&json!(4)));
                assert_eq!(vocab.len(), 2);
                ws.send(Message::Text(
                    json!({"header":{"event":"task-started","task_id":id},"payload":{}})
                        .to_string()
                        .into(),
                ))
                .await
                .expect("started");
                let finish_text = ws
                    .next()
                    .await
                    .expect("finish")
                    .expect("ok")
                    .into_text()
                    .expect("text");
                let finish: Value = serde_json::from_str(&finish_text).expect("finish json");
                assert_eq!(finish["header"]["action"], "finish-task");
                ws.send(Message::Text(
                    json!({"header":{"event":"task-finished","task_id":id},"payload":{}})
                        .to_string()
                        .into(),
                ))
                .await
                .expect("finished");
            })
        });

        let vocab = vec![
            " Antigravity ".to_owned(),
            "DashScope".to_owned(),
            "Antigravity".to_owned(),
        ];
        let mut live = LiveTranscription::start(
            ProviderConfig::new(
                endpoint,
                "qwen-audio-3.1-asr-flash-streaming".into(),
                "unit-key".into(),
            )
            .with_vocabulary(&vocab),
        )
        .expect("start live");
        live.finish().expect("finish");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let events = live.poll();
            if events.contains(&LiveEvent::Finished) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "live finish timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().expect("server");
    }

    #[test]
    fn live_ws_keeps_healthy_connection_without_audio_for_over_a_minute() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("ws://{}", listener.local_addr().expect("addr"));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (pause_tx, pause_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt")
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                    let (tcp, _) = listener.accept().await.expect("accept");
                    let (mut socket, id, request) = ready_with_request(tcp).await;
                    assert!(matches!(
                        socket.next().await.expect("binary").expect("ok"),
                        Message::Binary(_)
                    ));
                    let mut probes = 0;
                    let mut saw_pong = false;
                    socket
                        .send(Message::Ping(vec![6, 1].into()))
                        .await
                        .expect("ping");
                    ready_tx.send(()).expect("ready");
                    // Pause longer than TEST_TIMEOUTS.idle_timeout (300ms) and >= 2 keepalive ticks (100ms).
                    let pause = tokio::time::sleep(Duration::from_millis(350));
                    tokio::pin!(pause);
                    let paused = loop {
                        tokio::select! {
                            _ = &mut pause => break true,
                            frame = socket.next() => match frame {
                                Some(Ok(Message::Ping(_))) => {
                                    probes += 1;
                                    socket.flush().await.expect("flush pong");
                                }
                                Some(Ok(Message::Pong(data))) if data.as_ref() == [6, 1] => saw_pong = true,
                                _ => break false,
                            },
                        }
                    };
                    pause_tx.send(paused).expect("pause result");
                    if !paused {
                        return;
                    }
                    assert!(saw_pong && probes >= 2, "keepalives must work in both directions");
                    assert_eq!(request["payload"]["parameters"]["heartbeat"], true);
                    tokio::time::timeout(Duration::from_secs(2), async {
                        loop {
                            match socket.next().await.expect("post-pause frame").expect("ok") {
                                Message::Ping(_) => socket.flush().await.expect("flush pong"),
                                Message::Text(text) => {
                                    let command: Value = serde_json::from_str(&text).expect("command");
                                    assert_eq!(command["header"]["action"], "finish-task");
                                    break;
                                }
                                other => panic!("unexpected frame after pause: {other:?}"),
                            }
                        }
                        socket
                            .send(final_sentence(&id, "after pause"))
                            .await
                            .expect("final");
                        socket
                            .send(event(&id, "task-finished"))
                            .await
                            .expect("finished");
                    })
                    .await
                    .expect("finish sequence after pause");
                });
        });
        let mut live =
            LiveTranscription::start_with_timeouts(test_config(endpoint), TEST_TIMEOUTS)
                .expect("start live");
        live.push_audio(vec![1; 3200]).expect("push audio");
        ready_rx.recv_timeout(Duration::from_secs(2)).expect("ready");
        assert!(
            pause_rx.recv_timeout(Duration::from_secs(2)).expect("paused"),
            "healthy socket closed during the audio pause: {:?}",
            live.poll()
        );
        live.finish().expect("finish");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = Vec::new();
        while !events
            .iter()
            .any(|e| matches!(e, LiveEvent::Finished | LiveEvent::Failed(_)))
        {
            events.extend(live.poll());
            assert!(Instant::now() < deadline, "missing final/terminal after pause");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(&events[..], [LiveEvent::Final { segment, .. }, LiveEvent::Finished] if segment.text == "after pause"),
            "{events:?}"
        );
        server.join().expect("server");
    }

    #[test]
    fn live_ws_times_out_when_open_server_stops_responding() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("ws://{}", listener.local_addr().expect("addr"));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release, hold) = tokio::sync::oneshot::channel();
        let server = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt")
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                    let (tcp, _) = listener.accept().await.expect("accept");
                    let (mut socket, _) = ready(tcp).await;
                    assert!(matches!(
                        socket.next().await.expect("binary").expect("ok"),
                        Message::Binary(_)
                    ));
                    ready_tx.send(()).expect("ready");
                    // A TCP socket that stays open but never reads or answers keepalive probes.
                    let _ = hold.await;
                    drop(socket);
                });
        });
        let mut live =
            LiveTranscription::start_with_timeouts(test_config(endpoint), TEST_TIMEOUTS)
                .expect("start live");
        live.push_audio(vec![1; 3200]).expect("push audio");
        ready_rx.recv_timeout(Duration::from_secs(2)).expect("ready");
        let deadline = Instant::now() + Duration::from_secs(2);
        let event = loop {
            if let Some(event) = live.poll().pop() {
                break event;
            }
            assert!(
                Instant::now() < deadline,
                "sending probes must not reset the receive timeout"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(matches!(event, LiveEvent::Failed(message) if message.contains("未收到服务端响应")));
        release.send(()).expect("release");
        server.join().expect("server");
    }

    #[test]
    fn final_backpressure_survives_more_than_a_minute_after_finish() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let endpoint = format!("ws://{}", listener.local_addr().expect("addr"));
        let (sent, received) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt")
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                    let (tcp, _) = listener.accept().await.expect("accept");
                    let (mut socket, id) = ready(tcp).await;
                    assert!(matches!(
                        socket.next().await.expect("binary").expect("ok"),
                        Message::Binary(_)
                    ));
                    let finish = socket.next().await.expect("finish").expect("ok");
                    let finish: Value =
                        serde_json::from_str(finish.to_text().expect("text")).expect("json");
                    assert_eq!(finish["header"]["action"], "finish-task");
                    for n in 0..80 {
                        socket
                            .send(final_sentence(&id, &format!("tail {n}")))
                            .await
                            .expect("final");
                    }
                    socket
                        .send(event(&id, "task-finished"))
                        .await
                        .expect("finished");
                    sent.send(()).expect("sent");
                });
        });
        let mut live =
            LiveTranscription::start_with_timeouts(test_config(endpoint), TEST_TIMEOUTS)
                .expect("start live");
        live.push_audio(vec![1; 3200]).expect("push audio");
        live.finish().expect("finish");
        received
            .recv_timeout(Duration::from_secs(2))
            .expect("received");

        // Simulate a store consumer unable to drain more finals than its bounded channel can hold
        // for longer than TEST_TIMEOUTS.idle_timeout (300ms).
        std::thread::sleep(Duration::from_millis(360));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = Vec::new();
        while !events
            .iter()
            .any(|event| matches!(event, LiveEvent::Finished | LiveEvent::Failed(_)))
        {
            events.extend(live.poll());
            assert!(
                Instant::now() < deadline,
                "stream did not complete after polling resumed"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(events.pop(), Some(LiveEvent::Finished));
        assert_eq!(events.len(), 80);
        for (n, event) in events.into_iter().enumerate() {
            assert!(
                matches!(event, LiveEvent::Final { segment, .. } if segment.text == format!("tail {n}"))
            );
        }
        server.join().expect("server");
    }
}
