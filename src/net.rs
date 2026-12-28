//! Shared HTTPS client for every download that Burnstick makes.
//!
//! The agent refuses plain HTTP, including HTTPS-to-HTTP redirects, and fails when a server stops
//! sending data.

use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct CachedJson {
    etag: String,
    body: String,
}

fn github_json_cache() -> &'static Mutex<HashMap<String, CachedJson>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedJson>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn build_agent(https_only: bool, connect: Duration, read: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .https_only(https_only)
        .timeout_connect(connect)
        .timeout_read(read)
        .timeout_write(read)
        .user_agent(concat!("burnstick/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| build_agent(true, CONNECT_TIMEOUT, READ_TIMEOUT))
}

fn map_ureq_error(url: &str, err: ureq::Error) -> anyhow::Error {
    match err {
        ureq::Error::Status(code, resp) => {
            if (code == 403 || code == 429) && url.contains("api.github.com") {
                return anyhow!("GitHub API rate limit exceeded (HTTP {code}) for {url}");
            }
            let reason = resp.status_text().trim();
            if reason.is_empty() {
                anyhow!("HTTP {code} for {url}")
            } else {
                anyhow!("HTTP {code} {reason} for {url}")
            }
        }
        ureq::Error::Transport(_) => anyhow::Error::new(err).context(format!("HTTP GET {url}")),
    }
}

/// Send an HTTPS GET request.
pub(crate) fn get(url: &str) -> Result<ureq::Response> {
    agent()
        .get(url)
        .call()
        .map_err(|err| map_ureq_error(url, err))
}

/// Send an HTTPS HEAD request and return the final URL after following redirects.
pub(crate) fn resolve_final_url(url: &str) -> Result<String> {
    let resp = agent()
        .head(url)
        .call()
        .map_err(|err| map_ureq_error(url, err))?;
    Ok(resp.get_url().to_string())
}

fn get_github_json_with(
    client: &ureq::Agent,
    url: &str,
    cache: &Mutex<HashMap<String, CachedJson>>,
) -> Result<String> {
    let cached = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(url)
        .cloned();

    let mut req = client.get(url).set("Accept", "application/vnd.github+json");
    if let Some(ref entry) = cached {
        req = req.set("If-None-Match", &entry.etag);
    }

    let resp = match req.call() {
        Ok(resp) => resp,
        Err(ureq::Error::Status(304, _)) => {
            if let Some(entry) = cached {
                return Ok(entry.body);
            }
            return Err(anyhow!(
                "HTTP 304 Not Modified for {url} without cached response"
            ));
        }
        Err(err) => return Err(map_ureq_error(url, err)),
    };

    if resp.status() == 304 {
        if let Some(entry) = cached {
            return Ok(entry.body);
        }
        return Err(anyhow!(
            "HTTP 304 Not Modified for {url} without cached response"
        ));
    }

    let etag = resp.header("ETag").map(str::to_string);
    let body = resp
        .into_string()
        .with_context(|| format!("read response from {url}"))?;
    if let Some(etag) = etag {
        cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                url.to_string(),
                CachedJson {
                    etag,
                    body: body.clone(),
                },
            );
    }
    Ok(body)
}

/// Send an HTTPS GET request for GitHub API JSON with `ETag`/`If-None-Match` caching
/// so repeated checks receiving `304 Not Modified` do not consume rate-limit quota.
pub(crate) fn get_github_json(url: &str) -> Result<String> {
    get_github_json_with(agent(), url, github_json_cache())
}

/// Download a small text file.
pub(crate) fn get_text(url: &str) -> Result<String> {
    get(url)?
        .into_string()
        .with_context(|| format!("read response from {url}"))
}

/// Return the `Content-Length` of a response, or 0 when it is unknown.
pub(crate) fn content_length(resp: &ureq::Response) -> u64 {
    resp.header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Copy a response body to `out`, report progress, and return its lowercase SHA-256 digest.
pub(crate) fn save_body(
    resp: ureq::Response,
    out: &mut impl Write,
    mut progress: impl FnMut(u64),
) -> Result<String> {
    let mut reader = resp.into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).context("read download stream")?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        progress(n as u64);
    }
    out.flush()?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn shared_agent_rejects_plain_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/image", listener.local_addr().unwrap());
        let err = format!("{:#}", get(&url).unwrap_err());
        assert!(err.contains("https_only"), "unexpected error: {err}");
    }

    #[test]
    fn stalled_download_returns_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/image", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\npartial")
                .unwrap();
            stream.flush().unwrap();
            // Hold the connection open without data until the client stops waiting.
            let _ = stream.read(&mut request);
        });

        let started = Instant::now();
        let agent = build_agent(false, Duration::from_secs(5), Duration::from_millis(200));
        let resp = agent.get(&url).call().unwrap();
        assert_eq!(content_length(&resp), 1000);
        assert!(save_body(resp, &mut Vec::new(), |_| {}).is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(agent);
        server.join().unwrap();
    }

    #[test]
    fn github_json_uses_etag_cache_on_304_not_modified() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/releases", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            // Request 1: return 200 with ETag.
            let (mut s1, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = s1.read(&mut buf);
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nETag: \"abc123\"\r\nConnection: close\r\nContent-Length: 14\r\n\r\n{\"tag\":\"v1.0\"}",
            )
            .unwrap();
            s1.flush().unwrap();
            drop(s1);

            // Request 2: expect If-None-Match and return 304.
            let (mut s2, _) = listener.accept().unwrap();
            let n = s2.read(&mut buf).unwrap_or(0);
            let req2 = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req2.to_ascii_lowercase()
                    .contains("if-none-match: \"abc123\""),
                "second request missing If-None-Match header: {req2}"
            );
            s2.write_all(
                b"HTTP/1.1 304 Not Modified\r\nETag: \"abc123\"\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            s2.flush().unwrap();
        });

        let client = build_agent(false, Duration::from_secs(5), Duration::from_secs(5));
        let cache = Mutex::new(HashMap::new());

        let first = get_github_json_with(&client, &url, &cache).unwrap();
        assert_eq!(first, "{\"tag\":\"v1.0\"}");

        let second = get_github_json_with(&client, &url, &cache).unwrap();
        assert_eq!(second, "{\"tag\":\"v1.0\"}");

        server.join().unwrap();
    }

    #[test]
    fn status_error_does_not_duplicate_url() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/releases", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            stream.flush().unwrap();
        });

        let client = build_agent(false, Duration::from_secs(5), Duration::from_secs(5));
        let cache = Mutex::new(HashMap::new());
        let err = get_github_json_with(&client, &url, &cache).unwrap_err();
        let msg = format!("{err:#}");
        assert_eq!(
            msg.matches(&url).count(),
            1,
            "URL should appear once in error message, got: {msg}"
        );
        assert!(msg.contains("403"), "expected 403 in error: {msg}");

        server.join().unwrap();
    }
}
