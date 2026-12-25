use std::{
    net::{IpAddr, Ipv4Addr},
    sync::OnceLock,
    time::Duration,
};
#[cfg(any(feature = "offline-speech", test))]
use std::{collections::HashMap, sync::Mutex};

use koe_engine::product::is_loopback_host_str;

#[cfg(any(feature = "offline-speech", test))]
const MAX_DOWNLOAD_REDIRECTS: usize = 5;

#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn hardened_builder(connect_timeout: Duration, no_proxy: bool) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout);
    if no_proxy {
        builder.no_proxy()
    } else {
        builder
    }
}

static CLOUD_API_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static UPDATE_CLIENT_NO_PROXY: OnceLock<reqwest::Client> = OnceLock::new();
static UPDATE_CLIENT_PROXY: OnceLock<reqwest::Client> = OnceLock::new();

pub(crate) fn cloud_api_client() -> Result<reqwest::Client, reqwest::Error> {
    if let Some(client) = CLOUD_API_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = hardened_builder(Duration::from_secs(15), true)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let _ = CLOUD_API_CLIENT.set(client.clone());
    Ok(client)
}

pub(crate) fn update_check_client(no_proxy: bool) -> Result<reqwest::Client, reqwest::Error> {
    let slot = if no_proxy {
        &UPDATE_CLIENT_NO_PROXY
    } else {
        &UPDATE_CLIENT_PROXY
    };
    if let Some(client) = slot.get() {
        return Ok(client.clone());
    }
    let client = hardened_builder(Duration::from_secs(10), no_proxy)
        .redirect(reqwest::redirect::Policy::none())
        .read_timeout(Duration::from_secs(10))
        .build()?;
    let _ = slot.set(client.clone());
    Ok(client)
}

pub(crate) fn is_loopback_host(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(is_loopback_host_str)
}

fn is_non_global_v4(v4: Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        || a == 0
        || (a == 100 && (b & 0xC0) == 64)
        || (a == 198 && (b & 0xFE) == 18)
        || a >= 240
}

fn is_non_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_global_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_non_global_v4(v4);
            }
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xFE00) == 0xFC00
                || (segs[0] & 0xFFC0) == 0xFE80
                || (segs[0] & 0xFFC0) == 0xFEC0
                || segs[0] == 0x2002
                || segs[..2] == [0x2001, 0x0DB8]
                || segs[..3] == [0x0064, 0xFF9B, 0x0001]
                || segs[..4] == [0x0100, 0, 0, 0]
                || segs[..6] == [0; 6]
                || segs[..6] == [0, 0, 0, 0, 0xFFFF, 0]
                || segs[..6] == [0x0064, 0xFF9B, 0, 0, 0, 0]
        }
    }
}

pub(crate) fn validate_remote_http_url_parsed(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "语音服务返回的临时地址无效")?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err("语音服务返回的临时地址无效".into());
    }
    let Some(host) = url.host_str() else {
        return Err("语音服务返回的临时地址无效".into());
    };
    let loopback = is_loopback_host(&url);
    if loopback {
        if allow_loopback_http && matches!(url.scheme(), "http" | "https") {
            return Ok(url);
        }
        return Err("语音服务返回了不安全或受限的临时地址".into());
    }
    let trimmed = host.trim_end_matches('.');
    if trimmed.to_ascii_lowercase().ends_with(".localhost")
        || trimmed
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(is_non_global_ip)
    {
        return Err("语音服务返回了不安全或受限的临时地址".into());
    }
    if url.scheme() == "https" {
        return Ok(url);
    }
    Err("语音服务返回了不安全或受限的临时地址".into())
}

/// Validates a provider-supplied HTTP(S) upload or result URL against SSRF targets.
pub fn validate_remote_http_url(raw: &str, allow_loopback_http: bool) -> Result<(), String> {
    validate_remote_http_url_parsed(raw, allow_loopback_http).map(|_| ())
}

#[cfg(any(feature = "offline-speech", test))]
pub(crate) fn validate_download_redirect(
    previous_urls: &[reqwest::Url],
    next: &reqwest::Url,
) -> Result<(), &'static str> {
    if previous_urls.len() > MAX_DOWNLOAD_REDIRECTS {
        return Err("download exceeded maximum redirect hops");
    }
    let initial_is_loopback = previous_urls.first().is_some_and(is_loopback_host);
    if validate_remote_http_url_parsed(next.as_str(), initial_is_loopback).is_err() {
        return Err("download redirect target is unsafe or restricted");
    }
    Ok(())
}

#[cfg(any(feature = "offline-speech", test))]
type DownloadClientCache = Mutex<HashMap<(Duration, Duration, bool), reqwest::Client>>;

#[cfg(any(feature = "offline-speech", test))]
static VALIDATED_DOWNLOAD_CLIENTS: OnceLock<DownloadClientCache> = OnceLock::new();

#[cfg(any(feature = "offline-speech", test))]
pub(crate) fn validated_download_client(
    connect_timeout: Duration,
    read_timeout: Duration,
    no_proxy: bool,
) -> Result<reqwest::Client, reqwest::Error> {
    let cache = VALIDATED_DOWNLOAD_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (connect_timeout, read_timeout, no_proxy);
    if let Ok(guard) = cache.lock() {
        if let Some(client) = guard.get(&key) {
            return Ok(client.clone());
        }
    }
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        match validate_download_redirect(attempt.previous(), attempt.url()) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    });
    let client = hardened_builder(connect_timeout, no_proxy)
        .redirect(policy)
        .read_timeout(read_timeout)
        .build()?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, client.clone());
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    use super::*;

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).expect("valid test url")
    }

    fn accept_with_timeout(listener: &TcpListener, timeout: Duration) -> Option<TcpStream> {
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .expect("restore blocking mode on accepted socket");
                    return Some(stream);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    #[test]
    fn validate_download_redirect_allows_https_cdn_redirect() {
        let initial = [url(
            "https://huggingface.co/owner/repo/resolve/main/model.gguf",
        )];
        let cdn = url("https://cdn-lfs-us-1.hf.co/repos/abc/model.gguf?response-content-disposition=attachment");
        assert!(validate_download_redirect(&initial, &cdn).is_ok());
    }

    #[test]
    fn validate_download_redirect_rejects_ssrf_and_downgrade_targets() {
        let initial = [url(
            "https://huggingface.co/owner/repo/resolve/main/model.gguf",
        )];
        let blocked = [
            "http://169.254.169.254/latest/meta-data/",
            "https://127.0.0.1/internal/model.gguf",
            "https://[::1]/internal/model.gguf",
            "https://localhost/internal/model.gguf",
            "https://sub.localhost/internal/model.gguf",
            "http://cdn.example.com/model.gguf",
            "https://10.0.0.1/model.gguf",
            "https://192.168.1.1/model.gguf",
            "https://100.64.0.1/model.gguf",
            "https://[fc00::1]/model.gguf",
            "https://[::ffff:127.0.0.1]/model.gguf",
        ];
        for target in blocked {
            let next = url(target);
            assert!(
                validate_download_redirect(&initial, &next).is_err(),
                "expected redirect target to be rejected: {target}"
            );
        }
    }

    #[test]
    fn validate_download_redirect_enforces_five_hop_limit() {
        let chain: Vec<reqwest::Url> = (0..=5)
            .map(|hop| url(&format!("https://cdn.example.com/hop-{hop}")))
            .collect();
        let next = url("https://cdn.example.com/final.gguf");
        assert!(validate_download_redirect(&chain[..5], &next).is_ok());
        assert!(validate_download_redirect(&chain[..6], &next).is_err());
    }

    #[tokio::test]
    async fn validated_download_client_rejects_loopback_redirect_loop_over_five_hops() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        listener
            .set_nonblocking(true)
            .expect("enable nonblocking accept");
        let addr = listener.local_addr().expect("listener addr");
        let requests = Arc::new(AtomicUsize::new(0));
        let server_requests = Arc::clone(&requests);
        let server = thread::spawn(move || {
            for _ in 0..8 {
                let Some(mut stream) = accept_with_timeout(&listener, Duration::from_secs(3))
                else {
                    break;
                };
                let hop = server_requests.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/hop-{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes());
                if hop >= 6 {
                    break;
                }
            }
        });

        let client =
            validated_download_client(Duration::from_secs(5), Duration::from_secs(5), true)
                .expect("build validated download client");
        let result = client.get(format!("http://{addr}/hop-0")).send().await;
        server.join().expect("server thread finished");

        assert!(result.is_err(), "redirect loop past 5 hops must fail");
        assert_eq!(
            requests.load(Ordering::SeqCst),
            6,
            "client must perform initial request plus 5 followed redirects and reject the 6th"
        );
    }

    #[tokio::test]
    async fn validated_download_client_rejects_loopback_redirect_to_metadata_ip() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        listener
            .set_nonblocking(true)
            .expect("enable nonblocking accept");
        let addr = listener.local_addr().expect("listener addr");
        let server = thread::spawn(move || {
            let Some(mut stream) = accept_with_timeout(&listener, Duration::from_secs(3)) else {
                return;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
        });

        let client =
            validated_download_client(Duration::from_secs(5), Duration::from_secs(5), true)
                .expect("build validated download client");
        let result = client.get(format!("http://{addr}/model")).send().await;
        server.join().expect("server thread finished");

        assert!(
            result.is_err(),
            "redirect to metadata IP 169.254.169.254 must be rejected"
        );
    }
}
