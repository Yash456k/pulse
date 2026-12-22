//! T3 Code client: pairing (OAuth token exchange), the live shell subscription over
//! the Effect-RPC WebSocket, thread status changes, and user-triggered prompt
//! sends over the same socket.
//!
//! Nothing here ever sends a prompt on its own: `send_prompt` runs only from the
//! `t3_send_prompt` command, i.e. when the user submits one in the HUD.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::config::{ConfigStore, T3Conn};
use crate::events::{emit, EventSink, EVT_T3_DISMISS, EVT_T3_EVENT, EVT_T3_STATE};
use crate::t3_model::{self, Frame, ShellStore, T3StatePayload};

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(15);
/// T3's client `PING_TIMEOUT` is 15 s; ping aggressively so drops recover fast.
const PING_EVERY: Duration = Duration::from_secs(5);
/// No frame at all (not even a Pong) for this long: the socket is dead.
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// Coalesce `t3:state` emits while threads stream updates.
const STATE_EMIT_EVERY: Duration = Duration::from_millis(250);

const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const BOOTSTRAP_TOKEN_TYPE: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";
/// t3code `AuthAccessTokenType` (contracts/src/auth.ts). The server rejects any other value.
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SendPromptResult {
    pub ok: bool,
    pub thread_id: Option<String>,
    pub error: Option<String>,
}

struct WsCommand {
    tag: &'static str,
    payload: Value,
    reply: oneshot::Sender<Result<Value, String>>,
}

#[derive(Default)]
struct Inner {
    store: ShellStore,
    connected: bool,
    error: Option<String>,
    environment_id: Option<String>,
    environment_label: Option<String>,
    dirty: bool,
    last_emitted: Option<T3StatePayload>,
}

impl Inner {
    fn payload(&self, cfg: &crate::config::StoredConfig) -> T3StatePayload {
        T3StatePayload {
            paired: cfg.is_paired(),
            connected: self.connected,
            base_url: cfg.t3_base_url.clone(),
            environment_label: self.environment_label.clone(),
            threads: self.store.summaries(cfg.pinned_thread_id.as_deref()),
            projects: self.store.projects.clone(),
            pinned_thread_id: cfg.pinned_thread_id.clone(),
            error: self.error.clone(),
        }
    }
}

pub struct T3Shared {
    http: reqwest::Client,
    inner: Mutex<Inner>,
    cmd_tx: Mutex<Option<mpsc::Sender<WsCommand>>>,
    next_id: AtomicU64,
}

impl Default for T3Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl T3Shared {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("Pulse/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self { http, inner: Mutex::new(Inner::default()), cmd_tx: Mutex::new(None), next_id: AtomicU64::new(1) }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    fn with_inner<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn thread_choices(&self) -> Vec<t3_model::ThreadChoice> {
        self.with_inner(|inner| inner.store.thread_choices())
    }

    pub(crate) fn set_environment(&self, id: String, label: Option<String>) {
        self.with_inner(|i| {
            i.environment_id = Some(id);
            i.environment_label = label;
        });
    }

    pub async fn desktop_thread_url(&self, config: &ConfigStore, thread_id: &str) -> Result<String, String> {
        let cached = self.with_inner(|i| i.environment_id.clone());
        let environment = match cached {
            Some(id) => id,
            // A transient descriptor failure need not take down the live feed.
            // Retry discovery on click without falling back to a web URL.
            None => {
                let base_url = crate::config::normalize_base_url(&config.snapshot().t3_base_url)
                    .map_err(|_| "Could not identify the T3 server. Check your connection and try again.")?;
                fetch_environment(&self.http, &base_url)
                    .await
                    .map(|(id, _)| id)
                    .ok_or("Could not identify the T3 server. Check your connection and try again.")?
            }
        };
        t3_model::desktop_thread_url(&environment, thread_id)
    }

    pub fn state(&self, config: &ConfigStore) -> T3StatePayload {
        let cfg = config.snapshot();
        self.with_inner(|i| i.payload(&cfg))
    }

    pub fn emit_state(&self, sink: &dyn EventSink, config: &ConfigStore) {
        let cfg = config.snapshot();
        let payload = self.with_inner(|i| {
            i.dirty = false;
            let next = i.payload(&cfg);
            if i.last_emitted.as_ref() == Some(&next) {
                None
            } else {
                i.last_emitted = Some(next.clone());
                Some(next)
            }
        });
        if let Some(payload) = payload {
            emit(sink, EVT_T3_STATE, &payload);
        }
    }

    fn set_link(&self, connected: bool, error: Option<String>) {
        self.with_inner(|i| {
            i.connected = connected;
            i.error = error;
            i.dirty = true;
        });
    }

    fn next_request_id(&self) -> String {
        format!("hud-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// User-triggered only. Sends over the live socket and waits up to 15 s for the Exit.
    pub async fn send_prompt(
        &self,
        config: &ConfigStore,
        text: &str,
        thread_id: Option<&str>,
        create_new: bool,
    ) -> SendPromptResult {
        let fail = |e: String| SendPromptResult { ok: false, thread_id: thread_id.map(str::to_string), error: Some(e) };
        if text.trim().is_empty() {
            return fail("Type a prompt first.".into());
        }
        let Some(tx) = self.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return fail(if config.snapshot().is_paired() {
                "Not connected to T3 right now.".into()
            } else {
                "Pair with T3 first.".into()
            });
        };
        let target = thread_id.map(str::trim).filter(|t| !t.is_empty() && !create_new);
        let command_id = uuid::Uuid::new_v4().to_string();
        let message_id = uuid::Uuid::new_v4().to_string();
        let (tag, payload, known_thread) = match target {
            Some(tid) => {
                let running = self.with_inner(|i| i.store.is_running(tid));
                let p = t3_model::dispatch_message_payload(tid, text, running, &command_id, &message_id);
                (t3_model::TAG_DISPATCH_COMMAND, p, Some(tid.to_string()))
            }
            None => {
                let pinned = config.snapshot().pinned_thread_id;
                let Some(project_id) = self.with_inner(|i| i.store.launch_project_id(pinned.as_deref())) else {
                    return fail("T3 has no project to start a thread in.".into());
                };
                (t3_model::TAG_LAUNCH_THREAD, t3_model::launch_thread_payload(&project_id, text, &command_id, &message_id), None)
            }
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        if tx.send(WsCommand { tag, payload, reply: reply_tx }).await.is_err() {
            return fail("The T3 connection closed; try again in a moment.".into());
        }
        match tokio::time::timeout(REPLY_TIMEOUT, reply_rx).await {
            Err(_) => fail("T3 did not confirm within 15 s (it may still arrive).".into()),
            Ok(Err(_)) => fail("The T3 connection dropped before it confirmed.".into()),
            Ok(Ok(Err(e))) => fail(e),
            Ok(Ok(Ok(value))) => {
                let tid = value.get("threadId").map(t3_model::id_string).or(known_thread);
                SendPromptResult { ok: true, thread_id: tid, error: None }
            }
        }
    }
}

// ------------------------------------------------------------------ pairing

/// Exchanges a pairing credential for an access token. If the server refuses the
/// exchange (400/401) the input may already be an access token: accept it when
/// `/api/auth/session` says it is authenticated.
pub async fn exchange_pairing_token(client: &reqwest::Client, base_url: &str, token: &str) -> Result<String, String> {
    let base_url = crate::config::normalize_base_url(base_url)?;
    let token = token.trim();
    if token.is_empty() {
        return Err("Paste a T3 pairing link or code.".into());
    }
    if token.chars().any(char::is_control) {
        return Err("The pairing token contains invalid characters.".into());
    }
    let code = t3_model::pairing_code(token);
    let token = code.as_deref().unwrap_or(token);
    let client_os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let form = [
        ("grant_type", TOKEN_EXCHANGE_GRANT),
        ("subject_token", token),
        ("subject_token_type", BOOTSTRAP_TOKEN_TYPE),
        ("requested_token_type", ACCESS_TOKEN_TYPE),
        ("client_label", "Pulse"),
        ("client_device_type", "desktop"),
        ("client_os", client_os),
    ];
    let resp = client
        .post(format!("{base_url}/oauth/token"))
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Cannot reach T3 at {base_url}: {e}"))?;
    let status = resp.status();
    if status.is_redirection() {
        return Err(format!("T3 at {base_url} redirected the pairing request. Enter the final server URL instead."));
    }
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return body
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "T3 accepted the code but sent no access token.".into());
    }
    // A one time code cannot be a bearer. Avoid a second request on rejection.
    if code.is_none()
        && matches!(status, reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED)
        && session_is_authenticated(client, &base_url, token).await
    {
        return Ok(token.to_string());
    }
    Err(t3_model::pairing_error(&base_url, status.as_u16(), &body))
}

async fn session_is_authenticated(client: &reqwest::Client, base_url: &str, token: &str) -> bool {
    let Ok(base_url) = crate::config::normalize_base_url(base_url) else {
        return false;
    };
    let Ok(resp) = client.get(format!("{base_url}/api/auth/session")).bearer_auth(token).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    // The route answers 200 for anonymous callers too; only `authenticated: true` counts.
    resp.json::<Value>().await.ok().and_then(|v| v.get("authenticated").and_then(Value::as_bool)).unwrap_or(false)
}

// ------------------------------------------------------------------ live loop

enum SessionError {
    /// The token is no longer valid: stop until the user pairs again.
    Unauthorized(String),
    Other(String, bool),
}

/// Runs until the config store goes away. Restarts on any base URL / token change.
pub async fn run_t3_loop(
    shared: Arc<T3Shared>,
    sink: Arc<dyn EventSink>,
    config: Arc<ConfigStore>,
    mut conn_rx: watch::Receiver<T3Conn>,
) {
    let mut backoff = BACKOFF_MIN;
    loop {
        let conn = conn_rx.borrow_and_update().clone();
        shared.with_inner(|i| {
            i.store.clear();
            i.environment_id = None;
            i.environment_label = None;
        });

        let (base_url, token) = match (
            crate::config::normalize_base_url(&conn.base_url).ok(),
            conn.token.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string),
        ) {
            (Some(base), Some(tok)) => (base, tok),
            _ => {
                shared.set_link(false, None);
                shared.emit_state(sink.as_ref(), &config);
                if conn_rx.changed().await.is_err() {
                    return;
                }
                backoff = BACKOFF_MIN;
                continue;
            }
        };

        loop {
            let result = tokio::select! {
                r = run_session(&shared, sink.as_ref(), &config, &base_url, &token) => Some(r),
                changed = conn_rx.changed() => {
                    if changed.is_err() { return; }
                    None
                }
            };
            shared.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(result) = result else {
                backoff = BACKOFF_MIN;
                break; // config changed: outer loop picks up the new connection
            };
            match result {
                Ok(()) => {
                    shared.set_link(false, Some("T3 closed the connection; reconnecting".into()));
                    backoff = BACKOFF_MIN;
                }
                Err(SessionError::Unauthorized(msg)) => {
                    shared.set_link(false, Some(msg));
                    shared.emit_state(sink.as_ref(), &config);
                    // Wait for a new pairing (or disconnect) instead of hammering the server.
                    if conn_rx.changed().await.is_err() {
                        return;
                    }
                    backoff = BACKOFF_MIN;
                    break;
                }
                Err(SessionError::Other(msg, was_healthy)) => {
                    shared.set_link(false, Some(msg));
                    if was_healthy {
                        backoff = BACKOFF_MIN;
                    }
                }
            }
            shared.emit_state(sink.as_ref(), &config);
            let changed = tokio::select! {
                _ = tokio::time::sleep(backoff) => false,
                changed = conn_rx.changed() => {
                    if changed.is_err() { return; }
                    true
                }
            };
            if changed {
                backoff = BACKOFF_MIN;
                break;
            }
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }
}

async fn fetch_environment(client: &reqwest::Client, base_url: &str) -> Option<(String, Option<String>)> {
    let base_url = crate::config::normalize_base_url(base_url).ok()?;
    let resp = client.get(format!("{base_url}/.well-known/t3/environment")).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    Some((v.get("environmentId")?.as_str()?.into(), v.get("label").and_then(Value::as_str).map(str::to_string)))
}

async fn mint_ws_ticket(client: &reqwest::Client, base_url: &str, token: &str) -> Result<String, SessionError> {
    let base_url = crate::config::normalize_base_url(base_url).map_err(|e| SessionError::Other(e, false))?;
    let mut resp = post_ticket(client, &format!("{base_url}/api/auth/websocket-ticket/rpc"), token).await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        // Servers before ticket audiences only have the bare route.
        resp = post_ticket(client, &format!("{base_url}/api/auth/websocket-ticket"), token).await?;
    }
    let status = resp.status();
    if status.is_redirection() {
        return Err(SessionError::Other("T3 redirected the session request; check the server URL.".into(), false));
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(SessionError::Unauthorized("T3 rejected this session. Right click the HUD, choose Unlink T3, then link again.".into()));
    }
    if !status.is_success() {
        return Err(SessionError::Other(format!("T3 ticket request failed with HTTP {}", status.as_u16()), false));
    }
    let v: Value = resp.json().await.map_err(|e| SessionError::Other(format!("T3 sent a bad ticket reply: {e}"), false))?;
    v.get("ticket")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| SessionError::Other("T3 sent no WebSocket ticket.".into(), false))
}

async fn post_ticket(client: &reqwest::Client, url: &str, token: &str) -> Result<reqwest::Response, SessionError> {
    client
        .post(url)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| SessionError::Other(format!("Cannot reach T3: {e}"), false))
}

/// One socket lifetime. `Ok(())` when the server closed it cleanly.
async fn run_session(
    shared: &T3Shared,
    sink: &dyn EventSink,
    config: &ConfigStore,
    base_url: &str,
    token: &str,
) -> Result<(), SessionError> {
    if let Some((id, label)) = fetch_environment(&shared.http, base_url).await {
        shared.set_environment(id, label);
    }
    let ticket = mint_ws_ticket(&shared.http, base_url, token).await?;
    let ws_url = t3_model::build_ws_url(base_url, &ticket).map_err(|e| SessionError::Other(e, false))?;

    let (socket, _resp) = match tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(ws_url.as_str())).await {
        Err(_) => return Err(SessionError::Other("T3 WebSocket connect timed out".into(), false)),
        Ok(Err(e)) => return Err(SessionError::Other(format!("T3 WebSocket connect failed: {e}"), false)),
        Ok(Ok(s)) => s,
    };
    let (mut write, mut read) = socket.split();
    let send = |text: String| Message::Text(text);

    write
        .send(send(t3_model::subscribe_shell_frame()))
        .await
        .map_err(|e| SessionError::Other(format!("T3 subscribe failed: {e}"), false))?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<WsCommand>(16);
    *shared.cmd_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(cmd_tx);
    let had_baseline = shared.with_inner(|i| {
        i.store.begin_subscription();
        i.store.had_baseline
    });
    if had_baseline {
        shared.set_link(true, None);
        shared.emit_state(sink, config);
    }

    let mut pending: HashMap<String, oneshot::Sender<Result<Value, String>>> = HashMap::new();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    let mut flush = tokio::time::interval(STATE_EMIT_EVERY);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut healthy = false;

    // Only inbound frames prove that the server is alive. Recreating the
    // timeout on each select would restart it on the 250 ms UI flush.
    let mut read_deadline = tokio::time::Instant::now() + READ_IDLE_TIMEOUT;
    let outcome: Result<(), SessionError> = loop {
        tokio::select! {
            _ = tokio::time::sleep_until(read_deadline) => {
                break Err(SessionError::Other("T3 stopped responding; reconnecting".into(), healthy));
            }
            msg = read.next() => {
                let msg = match msg {
                    None => break Ok(()),
                    Some(Err(e)) => break Err(SessionError::Other(format!("T3 connection dropped: {e}"), healthy)),
                    Some(Ok(m)) => m,
                };
                read_deadline = tokio::time::Instant::now() + READ_IDLE_TIMEOUT;
                let text = match msg {
                    Message::Text(t) => t.to_string(),
                    Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                    Message::Close(_) => break Ok(()),
                    _ => continue,
                };
                let mut acks = Vec::new();
                let mut fatal = None;
                for frame in t3_model::parse_frames(&text) {
                    match frame {
                        Frame::Chunk { request_id, values } => {
                            acks.push(t3_model::ack_frame(&request_id));
                            if t3_model::id_string(&request_id) == t3_model::SHELL_REQUEST_ID {
                                let (toasts, dismissals, became_synced) = shared.with_inner(|i| {
                                    let was_synced = i.store.synchronized;
                                    let mut all = Vec::new();
                                    let mut all_dismissals = Vec::new();
                                    for item in &values {
                                        let res = i.store.apply(item);
                                        all.extend(res.events);
                                        all_dismissals.extend(res.dismissals);
                                        i.dirty |= res.changed;
                                    }
                                    // The first real snapshot is displayable even on servers
                                    // that don't send a separate completion marker.
                                    if (i.store.synchronized || !i.store.threads.is_empty())
                                        && (!i.connected || i.error.is_some())
                                    {
                                        i.connected = true;
                                        i.error = None;
                                        i.dirty = true;
                                    }
                                    (all, all_dismissals, !was_synced && i.store.synchronized)
                                });
                                if became_synced {
                                    healthy = true;
                                    shared.emit_state(sink, config);
                                }
                                for d in &dismissals {
                                    emit(sink, EVT_T3_DISMISS, d);
                                }
                                for t in &toasts {
                                    emit(sink, EVT_T3_EVENT, t);
                                }
                            }
                        }
                        Frame::Exit { request_id, result } => {
                            if request_id == t3_model::SHELL_REQUEST_ID {
                                fatal = Some(match result {
                                    Err(e) if e.to_ascii_lowercase().contains("authoriz") => SessionError::Unauthorized(e),
                                    Err(e) => SessionError::Other(format!("T3 ended the shell stream: {e}"), healthy),
                                    Ok(_) => SessionError::Other("T3 ended the shell stream".into(), healthy),
                                });
                            } else if let Some(tx) = pending.remove(&request_id) {
                                let _ = tx.send(result);
                            }
                        }
                        Frame::Defect(d) => {
                            fatal = Some(SessionError::Other(format!("T3 protocol defect: {d}"), healthy));
                        }
                        Frame::ProtocolError { request_ids, message } => {
                            let ids: Vec<String> = request_ids.unwrap_or_else(|| {
                                let mut all: Vec<String> = pending.keys().cloned().collect();
                                all.push(t3_model::SHELL_REQUEST_ID.to_string());
                                all
                            });
                            for id in &ids {
                                if let Some(tx) = pending.remove(id) {
                                    let _ = tx.send(Err(message.clone()));
                                }
                            }
                            if ids.iter().any(|i| i == t3_model::SHELL_REQUEST_ID) {
                                fatal = Some(SessionError::Other(format!("T3 protocol error: {message}"), healthy));
                            }
                        }
                        Frame::Pong | Frame::Other => {}
                    }
                }
                for a in acks {
                    if let Err(e) = write.send(send(a)).await {
                        fatal.get_or_insert(SessionError::Other(format!("T3 connection dropped: {e}"), healthy));
                        break;
                    }
                }
                if let Some(f) = fatal {
                    break Err(f);
                }
            }
            _ = ping.tick() => {
                if let Err(e) = write.send(send(t3_model::ping_frame())).await {
                    break Err(SessionError::Other(format!("T3 connection dropped: {e}"), healthy));
                }
            }
            _ = flush.tick() => {
                if shared.with_inner(|i| i.dirty && (i.store.had_baseline || i.connected || i.error.is_some())) {
                    shared.emit_state(sink, config);
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                let id = shared.next_request_id();
                let frame = t3_model::request_frame(&id, cmd.tag, cmd.payload);
                match write.send(send(frame)).await {
                    Ok(()) => { pending.insert(id, cmd.reply); }
                    Err(e) => {
                        let _ = cmd.reply.send(Err(format!("T3 connection dropped: {e}")));
                        break Err(SessionError::Other(format!("T3 connection dropped: {e}"), healthy));
                    }
                }
            }
        }
    };

    // Fail whatever was still waiting so callers get an answer right away.
    for (_, tx) in pending.drain() {
        let _ = tx.send(Err("The T3 connection dropped before it confirmed.".into()));
    }
    cmd_rx.close();
    while let Ok(cmd) = cmd_rx.try_recv() {
        let _ = cmd.reply.send(Err("The T3 connection dropped before it was sent.".into()));
    }
    let _ = write.close().await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn desktop_route_uses_the_connected_environment_without_another_request() {
        let shared = T3Shared::new();
        let store = ConfigStore::new(None, crate::config::StoredConfig {
            t3_base_url: "invalid".into(),
            ..Default::default()
        });
        assert!(shared.desktop_thread_url(&store, "thread").await.is_err());
        shared.set_environment("server-a".into(), None);
        assert_eq!(shared.desktop_thread_url(&store, "thread").await.unwrap(), "t3code://threads/server-a/thread");
        shared.set_environment("server-b".into(), None);
        assert_eq!(shared.desktop_thread_url(&store, "thread").await.unwrap(), "t3code://threads/server-b/thread");
    }

    #[test]
    fn send_prompt_result_shape() {
        let r = SendPromptResult { ok: true, thread_id: Some("t".into()), error: None };
        assert_eq!(serde_json::to_value(&r).unwrap(), serde_json::json!({"ok": true, "threadId": "t", "error": null}));
    }

    #[tokio::test]
    async fn send_prompt_without_connection_fails_cleanly() {
        let shared = T3Shared::new();
        let store = ConfigStore::new(None, crate::config::StoredConfig::default());
        let r = shared.send_prompt(&store, "hello", Some("t1"), false).await;
        assert!(!r.ok);
        assert_eq!(r.error.as_deref(), Some("Pair with T3 first."));
        let r = shared.send_prompt(&store, "   ", None, true).await;
        assert_eq!(r.error.as_deref(), Some("Type a prompt first."));
    }

    #[tokio::test]
    async fn send_prompt_round_trips_through_the_command_channel() {
        let shared = Arc::new(T3Shared::new());
        let store = Arc::new(ConfigStore::new(None, crate::config::StoredConfig::default()));
        shared.with_inner(|i| {
            i.store.apply(&serde_json::json!({"kind":"snapshot","snapshot":{"projects":[{"id":"p1","title":"Repo"}],"threads":[
                {"id":"t1","projectId":"p1","title":"T","status":"running","pendingRuntimeRequest":null,"archivedAt":null,"updatedAt":"2026-12-19T10:00:00Z"}]}}));
        });
        let (tx, mut rx) = mpsc::channel::<WsCommand>(4);
        *shared.cmd_tx.lock().unwrap() = Some(tx);
        let fake_server = tokio::spawn(async move {
            let cmd = rx.recv().await.unwrap();
            assert_eq!(cmd.tag, t3_model::TAG_DISPATCH_COMMAND);
            assert_eq!(cmd.payload["dispatchMode"]["type"], "queue_after_active", "t1 is running");
            cmd.reply.send(Ok(serde_json::json!({"sequence": 5}))).unwrap();
            let cmd = rx.recv().await.unwrap();
            assert_eq!(cmd.tag, t3_model::TAG_LAUNCH_THREAD);
            assert_eq!(cmd.payload["projectId"], "p1");
            cmd.reply.send(Ok(serde_json::json!({"threadId": "new-1", "resumed": false}))).unwrap();
            let cmd = rx.recv().await.unwrap();
            cmd.reply.send(Err("Thread is archived".into())).unwrap();
        });
        let r = shared.send_prompt(&store, "continue", Some("t1"), false).await;
        assert_eq!(r, SendPromptResult { ok: true, thread_id: Some("t1".into()), error: None });
        let r = shared.send_prompt(&store, "new idea", Some("t1"), true).await;
        assert_eq!(r, SendPromptResult { ok: true, thread_id: Some("new-1".into()), error: None });
        let r = shared.send_prompt(&store, "again", Some("t1"), false).await;
        assert_eq!(r.error.as_deref(), Some("Thread is archived"));
        fake_server.await.unwrap();
    }

    #[test]
    fn emit_state_deduplicates_unchanged_payloads() {
        let shared = T3Shared::new();
        let store = ConfigStore::new(None, crate::config::StoredConfig::default());
        let sink = crate::events::test_sink::RecordingSink::default();

        shared.with_inner(|i| {
            i.connected = true;
            i.store.apply(&serde_json::json!({"kind":"snapshot","snapshot":{"projects":[{"id":"p1","title":"Repo"}],"threads":[
                {"id":"t1","projectId":"p1","title":"Alpha","status":"running","pendingRuntimeRequest":null,"archivedAt":null,"updatedAt":"2026-12-19T10:00:00Z"}]}}));
            i.store.apply(&serde_json::json!({"kind":"synchronized"}));
        });

        shared.emit_state(&sink, &store);
        assert_eq!(sink.named(EVT_T3_STATE).len(), 1);

        // Non-visible patch field must not trigger a duplicate t3:state IPC emit.
        shared.with_inner(|i| {
            i.store.apply(&serde_json::json!({"kind":"thread.patched","location":"active","threadId":"t1","patch":{"internalSequence":42}}));
        });
        shared.emit_state(&sink, &store);
        assert_eq!(sink.named(EVT_T3_STATE).len(), 1);

        // Visible status change emits a fresh t3:state update.
        shared.with_inner(|i| {
            i.store.apply(&serde_json::json!({"kind":"thread.patched","location":"active","threadId":"t1","patch":{"status":"completed"}}));
        });
        shared.emit_state(&sink, &store);
        assert_eq!(sink.named(EVT_T3_STATE).len(), 2);
    }

    async fn serve_once(response: String) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..pos]);
                    let content_len = headers
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
                        })
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + content_len {
                        break;
                    }
                }
            }
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
            String::from_utf8_lossy(&buf).into_owned()
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[tokio::test]
    async fn exchange_pairing_token_uses_pulse_headers_and_label_over_loopback() {
        let body = r#"{"access_token":"synth-access-1"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (base, req_handle) = serve_once(resp).await;
        let shared = T3Shared::new();
        let access = exchange_pairing_token(shared.http(), &base, "abcd-efgh-2345").await.unwrap();
        assert_eq!(access, "synth-access-1");

        let raw_req = req_handle.await.unwrap();
        let lower = raw_req.to_ascii_lowercase();
        let expected_ua = format!("user-agent: pulse/{}", env!("CARGO_PKG_VERSION")).to_ascii_lowercase();
        assert!(lower.contains(&expected_ua), "unexpected request headers:\n{raw_req}");
        assert!(raw_req.contains("client_label=Pulse"), "expected Pulse OAuth label:\n{raw_req}");
        assert!(raw_req.contains("subject_token=ABCDEFGH2345"), "expected normalized pairing code:\n{raw_req}");
    }

    #[tokio::test]
    async fn exchange_pairing_token_rejects_unvalidated_or_remote_http_hosts() {
        let shared = T3Shared::new();
        for bad in ["", "http://remote.example:3773", "https://user:pass@server.example:3773"] {
            assert!(exchange_pairing_token(shared.http(), bad, "ABCD-EFGH-2345").await.is_err());
        }
    }

    #[tokio::test]
    async fn redirects_never_forward_pairing_or_bearer_credentials() {
        let evil = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let evil_addr = evil.local_addr().unwrap();
        let evil_hits = Arc::new(AtomicU64::new(0));
        let evil_hits_bg = Arc::clone(&evil_hits);
        let evil_task = tokio::spawn(async move {
            while let Ok((_stream, _)) = evil.accept().await {
                evil_hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let redirect_resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            evil_addr.port()
        );
        let shared = T3Shared::new();

        let (base1, h1) = serve_once(redirect_resp.clone()).await;
        assert!(exchange_pairing_token(shared.http(), &base1, "opaque-secret-token").await.is_err());
        let _ = h1.await;

        let (base2, h2) = serve_once(redirect_resp).await;
        assert!(mint_ws_ticket(shared.http(), &base2, "bearer-secret-token").await.is_err());
        let _ = h2.await;

        tokio::time::sleep(Duration::from_millis(50)).await;
        evil_task.abort();
        assert_eq!(evil_hits.load(Ordering::SeqCst), 0, "redirect target must receive zero requests");
    }

    #[tokio::test]
    async fn loop_never_auto_connects_without_valid_pairing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let shared = Arc::new(T3Shared::new());
        let sink = Arc::new(crate::events::test_sink::RecordingSink::default());
        let store = Arc::new(ConfigStore::new(None, crate::config::StoredConfig::default()));
        let rx = store.subscribe_t3();
        let loop_task = tokio::spawn(run_t3_loop(
            Arc::clone(&shared),
            Arc::clone(&sink) as Arc<dyn EventSink>,
            Arc::clone(&store),
            rx,
        ));

        // Even setting a server URL without a token must not trigger any connection attempt.
        store.update(|c| c.t3_base_url = format!("http://127.0.0.1:{port}")).unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        loop_task.abort();
        server.abort();

        assert_eq!(hits.load(Ordering::SeqCst), 0, "unpaired client must never connect");
        let states = sink.named(EVT_T3_STATE);
        assert!(!states.is_empty());
        assert_eq!(states.last().unwrap()["paired"], false);
        assert_eq!(states.last().unwrap()["connected"], false);
    }
}
