//! The user's own OpenAI-compatible transcription server on this PC.
//!
//! Safety rules, all enforced here:
//! - http(s) to loopback only: `localhost` (pinned to 127.0.0.1 / ::1, never
//!   resolved through DNS or the hosts file), `127.0.0.0/8`, `::1`.
//! - no proxies, no redirects, no cookies, no credentials (URLs with a
//!   username or password are rejected; no Authorization header is sent).
//! - audio is sent as an in-memory 16 kHz mono 16-bit PCM WAV.
//! - responses are size capped, must be UTF-8, and must carry a text result.
//!
//! HTTPS uses standard certificate validation.

use std::net::{Ipv6Addr, SocketAddr};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use url::{Host, Url};

pub const SAMPLE_RATE: u32 = 16_000;
/// Pulse caps recordings at 90 s; allow a little slack.
const MAX_SECONDS: usize = 95;
const MAX_RESPONSE_BYTES: usize = 1 << 20;
const MAX_TEXT_CHARS: usize = 20_000;
const MAX_PROMPT_CHARS: usize = 800;
const MAX_MODEL_CHARS: usize = 200;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Local CPU servers can be slow on a 90 s clip.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const USER_AGENT: &str = concat!("Pulse/", env!("CARGO_PKG_VERSION"));

/// Transcribes 16 kHz mono samples with a loopback OpenAI-style
/// `/v1/audio/transcriptions` endpoint.
///
/// - `endpoint`: full URL, e.g. `http://127.0.0.1:8080/v1/audio/transcriptions`.
/// - `custom_model`: sent as `model` when not blank.
/// - `words`: vocabulary (comma or newline separated), sent as `prompt` when not blank.
///
/// Returns the cleaned transcript; `Ok("")` means the server heard no speech.
pub async fn transcribe(endpoint: &str, custom_model: &str, words: &str, samples: &[i16]) -> Result<String, String> {
    let url = validate_endpoint(endpoint)?;
    if samples.is_empty() {
        return Err("Nothing was recorded.".into());
    }
    if samples.len() > MAX_SECONDS * SAMPLE_RATE as usize {
        return Err("The recording is too long to transcribe.".into());
    }

    let file = Part::bytes(encode_wav(samples))
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| format!("Could not prepare the audio: {e}"))?;
    let mut form = Form::new().part("file", file).text("response_format", "json");
    let model = clean_field(custom_model, MAX_MODEL_CHARS);
    if !model.is_empty() {
        form = form.text("model", model);
    }
    let prompt = vocabulary_prompt(words);
    if !prompt.is_empty() {
        form = form.text("prompt", prompt);
    }

    let client = endpoint_client(&url)?;
    let response = client
        .post(url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .multipart(form)
        .send()
        .await
        .map_err(|e| describe_send_error(&url, &e))?;

    let status = response.status();
    if status.is_redirection() {
        return Err("The endpoint tried to redirect. Enter the final transcription URL instead.".into());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let body = read_capped(response).await?;
    if !status.is_success() {
        return Err(format!("The endpoint returned HTTP {}{}", status.as_u16(), error_detail(&body)));
    }
    parse_transcription(&content_type, &body)
}

/// Accepts only http(s) URLs on this machine, without credentials. Drops any fragment.
pub fn validate_endpoint(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter your local transcription endpoint URL first.".into());
    }
    let mut url = Url::parse(raw)
        .map_err(|_| "Use a full URL like http://127.0.0.1:8080/v1/audio/transcriptions.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The endpoint must start with http:// or https://.".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Remove the username and password from the endpoint URL. Pulse never sends credentials.".into());
    }
    let local = match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        None => false,
    };
    if !local {
        return Err("Pulse only sends audio to this PC: use localhost, 127.0.0.1 or [::1].".into());
    }
    url.set_fragment(None);
    Ok(url)
}

fn endpoint_client(url: &Url) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT);
    if url.host_str().is_some_and(|h| h.eq_ignore_ascii_case("localhost")) {
        // Never trust the hosts file or DNS for "localhost".
        let port = url.port_or_known_default().unwrap_or(80);
        builder = builder.resolve_to_addrs(
            "localhost",
            &[SocketAddr::from(([127, 0, 0, 1], port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))],
        );
    }
    builder.build().map_err(|e| format!("Could not reach the endpoint: {e}"))
}

fn describe_send_error(url: &Url, e: &reqwest::Error) -> String {
    let target = format!("{}:{}", url.host_str().unwrap_or("?"), url.port_or_known_default().unwrap_or(0));
    if e.is_timeout() {
        format!("The endpoint at {target} timed out.")
    } else if e.is_connect() {
        format!("Could not connect to {target}. Is your transcription server running?")
    } else {
        format!("The request to {target} failed: {e}")
    }
}

async fn read_capped(response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
        return Err("The endpoint response was too large.".into());
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Could not read the endpoint response: {e}"))?;
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("The endpoint response was too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 16 kHz mono 16-bit PCM WAV (44-byte header + little-endian samples).
pub fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Removes control characters, trims, caps length (in chars).
fn clean_field(value: &str, max_chars: usize) -> String {
    value.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(max_chars).collect()
}

/// Vocabulary terms (comma or newline separated) as a short `prompt`:
/// trimmed, de-duplicated case-insensitively, joined with ", ", capped.
pub fn vocabulary_prompt(words: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut out = String::new();
    for term in words.split([',', '\n', '\r']) {
        let term = clean_field(term, 100);
        if term.is_empty() || !seen.insert(term.to_lowercase()) {
            continue;
        }
        let extra = if out.is_empty() { term.chars().count() } else { term.chars().count() + 2 };
        if out.chars().count() + extra > MAX_PROMPT_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&term);
    }
    out
}

/// Keeps newlines and tabs, drops other control characters, trims, caps length.
fn clean_transcript(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_TEXT_CHARS)
        .collect()
}

/// Accepts `{"text": "..."}` JSON (OpenAI `json`/`verbose_json`) or `text/plain`.
pub fn parse_transcription(content_type: &str, body: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(body).map_err(|_| "The endpoint response was not valid text.".to_string())?;
    let looks_json = content_type.contains("json") || text.trim_start().starts_with('{');
    if looks_json {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|_| "The endpoint response was not valid JSON.".to_string())?;
        return match value.get("text") {
            Some(serde_json::Value::String(t)) => Ok(clean_transcript(t)),
            Some(_) => Err("The endpoint response had a non-text \"text\" field.".into()),
            None => match json_error_message(&value) {
                Some(msg) => Err(format!("The endpoint reported an error: {msg}")),
                None => Err("The endpoint response had no \"text\" field.".into()),
            },
        };
    }
    if content_type.starts_with("text/plain") {
        return Ok(clean_transcript(text));
    }
    let shown = if content_type.is_empty() { "none" } else { content_type };
    Err(format!("The endpoint sent an unexpected response type ({}).", clean_field(shown, 60)))
}

fn json_error_message(value: &serde_json::Value) -> Option<String> {
    let err = value.get("error").or_else(|| value.get("detail"))?;
    let msg = match err {
        serde_json::Value::String(s) => s.clone(),
        other => other.get("message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| other.to_string()),
    };
    Some(clean_field(&msg, 200))
}

/// `": <reason>"` for an error status body, or empty.
fn error_detail(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let msg = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| json_error_message(&v))
        .unwrap_or_else(|| clean_field(&text, 200));
    if msg.is_empty() {
        String::new()
    } else {
        format!(": {msg}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn endpoint_must_be_loopback_http_without_credentials() {
        for ok in [
            "http://127.0.0.1:8080/v1/audio/transcriptions",
            " http://localhost:9000/inference ",
            "https://[::1]:8443/v1/audio/transcriptions",
            "http://127.0.0.5/",
            "http://[::ffff:127.0.0.1]:8080/",
            "HTTP://LOCALHOST:1/x#frag",
        ] {
            let url = validate_endpoint(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
            assert!(url.fragment().is_none());
        }
        for bad in [
            "",
            "127.0.0.1:8080/v1/audio/transcriptions",
            "ftp://127.0.0.1/",
            "file:///C:/x",
            "http://example.com/v1/audio/transcriptions",
            "http://192.168.1.10:8080/",
            "http://10.0.0.1/",
            "http://0.0.0.0:8080/",
            "http://localhost.example.com/",
            "http://user:pass@127.0.0.1:8080/",
            "http://token@localhost/",
            "https://api.openai.com/v1/audio/transcriptions",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn wav_header_is_16k_mono_pcm() {
        let wav = encode_wav(&[0, 1, -1, i16::MAX]);
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32_000);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        assert_eq!(&wav[44..], &[0, 0, 1, 0, 0xff, 0xff, 0xff, 0x7f]);
    }

    #[test]
    fn vocabulary_prompt_dedupes_and_caps() {
        assert_eq!(vocabulary_prompt(""), "");
        assert_eq!(vocabulary_prompt(" Tauri, rustls\nT3 Code\r\n,tauri,, \t"), "Tauri, rustls, T3 Code");
        let long = (0..500).map(|i| format!("term{i}")).collect::<Vec<_>>().join(",");
        let p = vocabulary_prompt(&long);
        assert!(p.chars().count() <= MAX_PROMPT_CHARS);
        assert!(p.starts_with("term0, term1"));
    }

    #[test]
    fn responses_are_validated() {
        assert_eq!(parse_transcription("application/json", br#"{"text":"  hello\r\nworld \u0007"}"#).unwrap(), "hello\nworld");
        assert_eq!(parse_transcription("application/json; charset=utf-8", br#"{"text":"","segments":[]}"#).unwrap(), "");
        assert_eq!(parse_transcription("text/plain; charset=utf-8", b" plain words \n").unwrap(), "plain words");
        assert_eq!(parse_transcription("", br#"{"text":"sniffed"}"#).unwrap(), "sniffed");
        assert!(parse_transcription("application/json", br#"{"text":5}"#).unwrap_err().contains("non-text"));
        assert!(parse_transcription("application/json", br#"{"segments":[]}"#).unwrap_err().contains("no \"text\""));
        assert!(parse_transcription("application/json", br#"{"error":{"message":"model not loaded"}}"#)
            .unwrap_err()
            .contains("model not loaded"));
        assert!(parse_transcription("application/json", b"{nope").unwrap_err().contains("JSON"));
        assert!(parse_transcription("text/html", b"<html>").unwrap_err().contains("text/html"));
        assert!(parse_transcription("text/plain", &[0xff, 0xfe]).unwrap_err().contains("valid text"));
        let huge = format!(r#"{{"text":"{}"}}"#, "a".repeat(MAX_TEXT_CHARS + 50));
        assert_eq!(parse_transcription("application/json", huge.as_bytes()).unwrap().len(), MAX_TEXT_CHARS);
        assert_eq!(error_detail(br#"{"detail":"bad model"}"#), ": bad model");
        assert_eq!(error_detail(b""), "");
    }

    struct Seen {
        head: String,
        body: Vec<u8>,
    }

    /// One-shot loopback server: records the request, sends `response` verbatim.
    async fn serve_once(response: String) -> (u16, Arc<Mutex<Option<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(None));
        let record = seen.clone();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .expect("multipart body has a known length");
            while buf.len() < header_end + len {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            *record.lock().unwrap() = Some(Seen { head, body: buf[header_end..].to_vec() });
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        (port, seen)
    }

    fn http_response(status: &str, content_type: &str, body: &str, extra: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn round_trip_with_a_loopback_server() {
        let (port, seen) =
            serve_once(http_response("200 OK", "application/json", r#"{"text":" hello pulse "}"#, "")).await;
        let samples: Vec<i16> = (0..1600).map(|i| (i % 100) as i16).collect();
        let url = format!("http://localhost:{port}/v1/audio/transcriptions");
        let text = transcribe(&url, " whisper-1 ", "Tauri, Pulse", &samples).await.unwrap();
        assert_eq!(text, "hello pulse");

        let seen = seen.lock().unwrap().take().unwrap();
        assert!(seen.head.starts_with("post /v1/audio/transcriptions http/1.1"));
        assert!(seen.head.contains("content-type: multipart/form-data"));
        assert!(!seen.head.contains("authorization"));
        assert!(!seen.head.contains("cookie"));
        let body = String::from_utf8_lossy(&seen.body);
        assert!(body.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(body.contains("audio/wav"));
        assert!(body.contains("RIFF") && body.contains("WAVEfmt "));
        assert!(body.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(body.contains("name=\"prompt\"\r\n\r\nTauri, Pulse\r\n"));
        assert!(body.contains("name=\"response_format\"\r\n\r\njson\r\n"));
    }

    #[tokio::test]
    async fn blank_model_and_words_are_omitted() {
        let (port, seen) = serve_once(http_response("200 OK", "text/plain", "ok", "")).await;
        let url = format!("http://127.0.0.1:{port}/x");
        assert_eq!(transcribe(&url, "  ", "", &[1, 2, 3]).await.unwrap(), "ok");
        let seen = seen.lock().unwrap().take().unwrap();
        let body = String::from_utf8_lossy(&seen.body);
        assert!(!body.contains("name=\"model\"") && !body.contains("name=\"prompt\""));
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (port, _) = serve_once(http_response(
            "307 Temporary Redirect",
            "text/plain",
            "",
            "Location: http://example.com/steal\r\n",
        ))
        .await;
        let err = transcribe(&format!("http://127.0.0.1:{port}/v1/audio/transcriptions"), "", "", &[0; 16])
            .await
            .unwrap_err();
        assert!(err.contains("redirect"), "{err}");
    }

    #[tokio::test]
    async fn error_status_surfaces_the_server_reason() {
        let (port, _) = serve_once(http_response(
            "500 Internal Server Error",
            "application/json",
            r#"{"error":{"message":"model not loaded"}}"#,
            "",
        ))
        .await;
        let err = transcribe(&format!("http://127.0.0.1:{port}/t"), "", "", &[0; 16]).await.unwrap_err();
        assert_eq!(err, "The endpoint returned HTTP 500: model not loaded");
    }

    #[tokio::test]
    async fn rejects_bad_input_before_any_network() {
        assert!(transcribe("http://10.0.0.1/v1/audio/transcriptions", "", "", &[0; 16]).await.unwrap_err().contains("this PC"));
        assert!(transcribe("http://127.0.0.1:9/x", "", "", &[]).await.unwrap_err().contains("Nothing"));
        let too_long = vec![0i16; (MAX_SECONDS + 1) * SAMPLE_RATE as usize];
        assert!(transcribe("http://127.0.0.1:9/x", "", "", &too_long).await.unwrap_err().contains("too long"));
    }

    #[tokio::test]
    async fn connection_refused_is_explained() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let err = transcribe(&format!("http://127.0.0.1:{port}/x"), "", "", &[0; 16]).await.unwrap_err();
        assert!(err.contains("Could not connect"), "{err}");
    }
}
