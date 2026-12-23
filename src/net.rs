//! Shared HTTPS client for every download that Burnstick makes.
//!
//! The agent refuses plain HTTP, including HTTPS-to-HTTP redirects, and fails when a server stops
//! sending data.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::OnceLock;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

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

/// Send an HTTPS GET request.
pub(crate) fn get(url: &str) -> Result<ureq::Response> {
    agent()
        .get(url)
        .call()
        .with_context(|| format!("HTTP GET {url}"))
}

/// Send an HTTPS GET request for GitHub API JSON and return the body.
pub(crate) fn get_github_json(url: &str) -> Result<String> {
    agent()
        .get(url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("HTTP GET {url}"))?
        .into_string()
        .with_context(|| format!("read response from {url}"))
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
}
