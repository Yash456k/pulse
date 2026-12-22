//! Pure T3 Code protocol pieces (no sockets, no Tauri): pairing input parsing,
//! Effect-RPC frame building/parsing, the shell store with snapshot/patch handling,
//! status events, and the `t3:state` / `t3:event` payloads.
//!
//! Verified against t3code (`packages/contracts/src/orchestrationV2.ts`, `rpc.ts`,
//! `auth.ts`, `packages/shared/src/remote.ts`) and effect 4.2 `rpc/RpcMessage.ts`.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{json, Map, Value};

pub const SHELL_REQUEST_ID: &str = "shell-1";
pub const TAG_SUBSCRIBE_SHELL: &str = "orchestration.subscribeShell";
pub const TAG_DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";
pub const TAG_LAUNCH_THREAD: &str = "orchestration.launchThread";
pub const MAX_THREADS: usize = 12;

const ACTIVE_STATUSES: [&str; 5] = ["preparing", "queued", "starting", "running", "waiting"];

// ------------------------------------------------------------------ pairing

/// Match PairingGrantStore. Opaque bootstrap credentials remain case sensitive.
pub fn pairing_code(raw: &str) -> Option<String> {
    let code: String = raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 12 && code.bytes().all(|c| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(&c)))
        .then_some(code)
}

pub fn pairing_error(base: &str, status: u16, body: &Value) -> String {
    let host = url::Url::parse(base)
        .ok()
        .map(|url| url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "T3".into());
    let reason = ["reason", "error_description", "message", "error", "code"]
        .iter()
        .find_map(|key| body.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()));
    match reason {
        Some("invalid_credential") => format!(
            "Code rejected by {host} (invalid_credential). In T3 Settings \u{2192} Sharing & access, select the target server and create a fresh code, or paste a full pairing link."
        ),
        Some(reason) => format!("Could not link to {host} ({reason})."),
        None => format!("Could not link to {host} (HTTP {status})."),
    }
}

/// Extracts `(base_url, token)` from what the user pasted:
/// - `t3code://pair?pairingUrl=<encoded url>` (any `t3code-*` channel scheme)
/// - hosted pairing links `...?host=<backend>#token=...`
/// - `https://host:port/pair#token=...`, `?token=`, `#credential=`, `?credential=`
/// - `http://127.0.0.1:port/pair#token=...` (loopback HTTP only)
/// - a bare token or code, which pairs against `fallback_base`.
///
/// Incomplete, malformed, or disallowed links return `("", "")` so credentials
/// are never forwarded to `fallback_base` or an unintended host.
pub fn parse_pairing_input(input: &str, fallback_base: &str) -> (String, String) {
    let trimmed = input.trim();
    let fallback = fallback_base.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        return (fallback, String::new());
    }
    if looks_like_pairing_link(trimmed) {
        // Never forward an incomplete, malformed, or disallowed link to the fallback host.
        return parse_pairing_url(trimmed, 0).unwrap_or_else(|| (String::new(), String::new()));
    }
    (fallback, trimmed.to_string())
}

fn looks_like_pairing_link(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    trimmed.contains("://")
        || trimmed.contains('#')
        || trimmed.contains('?')
        || lower.starts_with("t3code:")
        || lower.starts_with("t3code-")
}

fn parse_url_with_default_scheme(raw: &str) -> Option<url::Url> {
    if raw.contains("://") {
        return url::Url::parse(raw).ok();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("t3code:") || lower.starts_with("t3code-") {
        return url::Url::parse(raw).ok();
    }
    let probe = url::Url::parse(&format!("http://{raw}")).ok()?;
    if crate::config::is_loopback_host(&probe) {
        Some(probe)
    } else {
        url::Url::parse(&format!("https://{raw}")).ok()
    }
}

fn parse_pairing_url(raw: &str, depth: u8) -> Option<(String, String)> {
    if depth > 2 {
        return None;
    }
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let url = parse_url_with_default_scheme(raw)?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let scheme = url.scheme().to_ascii_lowercase();

    if scheme == "t3code" || scheme.starts_with("t3code-") {
        let inner = query_param(&url, "pairingUrl").or_else(|| query_param(&url, "url"));
        if let Some(inner) = inner {
            return parse_pairing_url(&inner, depth + 1);
        }
        let token = credential_from(&url)?;
        let host = query_param(&url, "host")?;
        return Some((origin_of(&host)?, token));
    }

    let token = credential_from(&url)?;
    if has_query_key(&url, "host") {
        let host = query_param(&url, "host")?;
        return Some((origin_of(&host)?, token));
    }
    let base = match scheme.as_str() {
        "http" | "https" | "ws" | "wss" => origin_of(url.as_str())?,
        _ => return None,
    };
    Some((base, token))
}

fn has_query_key(url: &url::Url, key: &str) -> bool {
    url.query_pairs().any(|(k, _)| k == key)
}

fn query_param(url: &url::Url, key: &str) -> Option<String> {
    url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn hash_param(url: &url::Url, key: &str) -> Option<String> {
    let frag = url.fragment()?;
    url::form_urlencoded::parse(frag.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Hash wins over query, like t3code's `getPairingTokenFromUrl`.
fn credential_from(url: &url::Url) -> Option<String> {
    for key in ["token", "credential"] {
        if let Some(v) = hash_param(url, key) {
            return Some(v);
        }
    }
    for key in ["token", "credential"] {
        if let Some(v) = query_param(url, key) {
            return Some(v);
        }
    }
    None
}

/// Validated origin (`https://host:port`, or `http://host:port` for loopback only).
fn origin_of(raw: &str) -> Option<String> {
    crate::config::normalize_base_url(raw).ok()
}

/// `{ws|wss}://host:port/ws?wsTicket=<url-encoded>&orchestrationProtocol=2`
pub fn build_ws_url(base_url: &str, ticket: &str) -> Result<String, String> {
    let normalized = crate::config::normalize_base_url(base_url)?;
    let mut url = url::Url::parse(&normalized).map_err(|e| format!("Invalid T3 URL: {e}"))?;
    let ws_scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("Unsupported T3 URL scheme \"{other}\".")),
    };
    url.set_scheme(ws_scheme).map_err(|_| "Cannot switch the T3 URL to a WebSocket scheme.".to_string())?;
    url.set_path("/ws");
    url.set_fragment(None);
    url.set_query(None);
    url.query_pairs_mut().append_pair("wsTicket", ticket).append_pair("orchestrationProtocol", "2");
    Ok(url.into())
}

/// The desktop protocol's host is "threads". Its two path segments identify
/// the server and thread. No server URL or pairing information belongs here.
pub fn desktop_thread_url(environment_id: &str, thread_id: &str) -> Result<String, String> {
    fn segment(value: &str) -> Result<String, String> {
        let value = value.trim();
        if matches!(value, "" | "." | "..") || value.chars().any(char::is_control) {
            return Err("Missing or invalid T3 environment or thread ID.".into());
        }
        // T3 treats each segment like encodeURIComponent, including embedded
        // slashes, colons, and literal percent escapes in delegated thread IDs.
        Ok(url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>().replace('+', "%20"))
    }
    Ok(format!("t3code://threads/{}/{}", segment(environment_id)?, segment(thread_id)?))
}

// ------------------------------------------------------------------ rpc frames

pub fn request_frame(id: &str, tag: &str, payload: Value) -> String {
    json!({ "_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": [] }).to_string()
}

pub fn subscribe_shell_frame() -> String {
    request_frame(
        SHELL_REQUEST_ID,
        TAG_SUBSCRIBE_SHELL,
        json!({
            "requestCompletionMarker": true,
            "omitIdleSubagents": true,
            "omitOlderSettled": true,
            "acceptShellDeltas": true
        }),
    )
}

pub fn ack_frame(request_id: &Value) -> String {
    json!({ "_tag": "Ack", "requestId": request_id }).to_string()
}

pub fn ping_frame() -> String {
    json!({ "_tag": "Ping" }).to_string()
}

/// Request ids may come back as strings or numbers; compare them as strings.
pub fn id_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Chunk { request_id: Value, values: Vec<Value> },
    Exit { request_id: String, result: Result<Value, String> },
    Defect(String),
    ProtocolError { request_ids: Option<Vec<String>>, message: String },
    Pong,
    Other,
}

/// One WebSocket text message can hold one frame or an array of frames.
pub fn parse_frames(text: &str) -> Vec<Frame> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    match v {
        Value::Array(items) => items.iter().map(parse_frame).collect(),
        other => vec![parse_frame(&other)],
    }
}

fn parse_frame(v: &Value) -> Frame {
    match v.get("_tag").and_then(Value::as_str) {
        Some("Chunk") => Frame::Chunk {
            request_id: v.get("requestId").cloned().unwrap_or(Value::Null),
            values: v.get("values").and_then(Value::as_array).cloned().unwrap_or_default(),
        },
        Some("Exit") => Frame::Exit {
            request_id: v.get("requestId").map(id_string).unwrap_or_default(),
            result: parse_exit(v.get("exit").unwrap_or(&Value::Null)),
        },
        Some("Defect") => Frame::Defect(describe_error(v.get("defect").unwrap_or(&Value::Null))),
        Some("ClientProtocolError") => Frame::ProtocolError {
            request_ids: v.get("requestIds").and_then(Value::as_array).map(|a| a.iter().map(id_string).collect()),
            message: describe_error(v.get("error").unwrap_or(&Value::Null)),
        },
        Some("Pong") => Frame::Pong,
        _ => Frame::Other,
    }
}

/// Effect `ExitEncoded`: `{ _tag: "Success", value }` or `{ _tag: "Failure", cause }`,
/// where `cause` is an array of `Fail { error } | Die { defect } | Interrupt` (older
/// encodings may send a single object).
pub fn parse_exit(exit: &Value) -> Result<Value, String> {
    match exit.get("_tag").and_then(Value::as_str) {
        Some("Success") => Ok(exit.get("value").cloned().unwrap_or(Value::Null)),
        Some("Failure") => {
            let cause = exit.get("cause").cloned().unwrap_or(Value::Null);
            let parts: Vec<Value> = match cause {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                other => vec![other],
            };
            let mut msgs = Vec::new();
            for p in &parts {
                match p.get("_tag").and_then(Value::as_str) {
                    Some("Fail") => msgs.push(describe_error(p.get("error").unwrap_or(&Value::Null))),
                    Some("Die") => msgs.push(describe_error(p.get("defect").unwrap_or(&Value::Null))),
                    Some("Interrupt") => msgs.push("The request was interrupted.".to_string()),
                    _ => msgs.push(describe_error(p)),
                }
            }
            msgs.retain(|m| !m.is_empty());
            Err(if msgs.is_empty() { "T3 rejected the request.".to_string() } else { msgs.join("; ") })
        }
        _ => Err("T3 sent an unknown reply.".to_string()),
    }
}

pub fn describe_error(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Object(o) => {
            for key in ["message", "detail", "reason", "error"] {
                if let Some(s) = o.get(key).and_then(Value::as_str) {
                    return s.to_string();
                }
            }
            if let Some(tag) = o.get("_tag").and_then(Value::as_str) {
                return tag.to_string();
            }
            truncate_chars(&v.to_string(), 300)
        }
        other => truncate_chars(&other.to_string(), 300),
    }
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// A launch title from the prompt: first line, collapsed whitespace, at most 60 chars.
pub fn truncated_title(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let collapsed = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = truncate_chars(&collapsed, 60);
    if t.is_empty() {
        "HUD prompt".to_string()
    } else {
        t
    }
}

// ------------------------------------------------------------------ command payloads

pub fn dispatch_message_payload(thread_id: &str, text: &str, is_running: bool, command_id: &str, message_id: &str) -> Value {
    let mut p = json!({
        "type": "message.dispatch",
        "commandId": command_id,
        "createdBy": "user",
        "creationSource": "web",
        "threadId": thread_id,
        "messageId": message_id,
        "text": text,
        "attachments": [],
        "dispatchMode": { "type": if is_running { "queue_after_active" } else { "start_immediately" } },
    });
    // Same as the web client: `auto` delivery only with start_immediately.
    if !is_running {
        p["deliveryIntent"] = json!("auto");
    }
    p
}

pub fn launch_thread_payload(project_id: &str, text: &str, command_id: &str, message_id: &str) -> Value {
    json!({
        "commandId": command_id,
        "creationSource": "web",
        "projectId": project_id,
        "title": truncated_title(text),
        "generateTitle": true,
        "modelSelection": {
            "instanceId": "antigravity",
            "model": "gemini-pro-orchestrator-neon",
            "options": [{ "id": "thought_level", "value": "high" }]
        },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "workspaceStrategy": { "type": "root" },
        "initialMessage": { "messageId": message_id, "text": text, "attachments": [] }
    })
}

// ------------------------------------------------------------------ shell store

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub id: String,
    pub title: String,
    pub icon: Option<ProjectIcon>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ProjectIcon {
    pub kind: String,
    pub glyph: String,
    pub color: Option<String>,
}

fn parse_icon(v: &Value) -> Option<ProjectIcon> {
    let kind = str_field(v, "kind")?;
    let glyph = match kind.as_str() {
        "monogram" => str_field(v, "text"),
        "emoji" => str_field(v, "emoji"),
        "lucide" => str_field(v, "name"),
        _ => None,
    }?;
    Some(ProjectIcon { kind, glyph, color: str_field(v, "color") })
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ThreadGroup {
    pub id: String,
    pub name: String,
    pub icon: Option<ProjectIcon>,
}

fn thread_group(thread: &Value) -> Option<ThreadGroup> {
    let group = thread.get("group")?;
    let field = |key: &str| group.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(ThreadGroup {
        id: field("id")?,
        name: field("name")?,
        icon: group.get("icon").and_then(parse_icon),
    })
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LinkBadge {
    pub label: String,
    pub state: Option<String>,
}

// T3 shows the number for one link and +N for a group. Never send the
// repository URL, PR body or issue description to render these tiny badges.
fn pull_request_badge(thread: &Value) -> Option<LinkBadge> {
    let mut links = thread.get("pullRequests").and_then(Value::as_array).into_iter().flatten()
        .filter(|pr| pr.get("source").and_then(Value::as_str) != Some("stack-dismissed"))
        .filter(|pr| pr.get("number").and_then(Value::as_u64).is_some());
    let first = links.next();
    let count = links.count();
    if count > 0 {
        return Some(LinkBadge { label: format!("+{}", count + 1), state: None });
    }
    let link = first.or_else(|| {
        ["linkedPullRequest", "branchPullRequest"].iter()
            .filter_map(|key| thread.get(*key)).find(|v| v.get("number").is_some())
    })?;
    let label = link.get("number")?.as_u64()?.to_string();
    let state = link.get("snapshot").and_then(|snap| {
        if snap["isDraft"] == true && snap["state"] == "open" {
            Some("draft".into())
        } else {
            str_field(snap, "state")
        }
    });
    Some(LinkBadge { label, state })
}

fn issue_badge(thread: &Value) -> Option<String> {
    let issues = thread.get("issues")?.as_array()?;
    let first = issues.first()?;
    if issues.len() > 1 {
        return Some(format!("+{}", issues.len()));
    }
    let key = str_field(first, "displayKey").or_else(|| str_field(first, "key"))?;
    Some(truncate_chars(key.trim_start_matches('#'), 18))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingRequest {
    Approval { id: Option<String>, kind: String },
    UserInput { id: Option<String>, kind: Option<String> },
}

impl PendingRequest {
    fn of(thread: &Value) -> Option<Self> {
        let pending = thread.get("pendingRuntimeRequest").filter(|v| v.is_object())?;
        let id = str_field(pending, "id").filter(|s| !s.trim().is_empty());
        let kind = str_field(pending, "kind").filter(|s| !s.trim().is_empty());
        match kind.as_deref() {
            // Upstream t3code treats auth_refresh and dynamic_tool_call as internal,
            // neither a user approval nor a user input prompt.
            Some("auth_refresh" | "dynamic_tool_call") => None,
            Some("user_input") => Some(Self::UserInput { id, kind }),
            // ProviderRequestKind ("command", "file-read", "file-change",
            // "mcp-elicitation", "permission") plus legacy/test "approval".
            Some(_) => Some(Self::Approval { id, kind: kind.unwrap() }),
            None => Some(Self::UserInput { id, kind: None }),
        }
    }

    fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Approval { id: a_id, kind: a_kind },
                Self::Approval { id: b_id, kind: b_kind },
            ) => match (a_id, b_id) {
                (Some(ai), Some(bi)) => ai == bi,
                _ => a_kind == b_kind,
            },
            (
                Self::UserInput { id: a_id, kind: a_kind },
                Self::UserInput { id: b_id, kind: b_kind },
            ) => match (a_id, b_id) {
                (Some(ai), Some(bi)) => ai == bi,
                _ => a_kind == b_kind,
            },
            _ => false,
        }
    }
}

/// The status facts a toast decision needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusView {
    pub status: String,
    pub waiting: bool,
    pub pending_kind: Option<String>,
    pub last_error: Option<String>,
    last_error_class: Option<String>,
    latest_run_id: Option<String>,
    latest_run_quiet: bool,
    latest_run_stop_requested: bool,
    held_by_background: bool,
    pending_request: Option<PendingRequest>,
    user_action_ids: Vec<String>,
    pending_guest_count: u64,
    has_actionable_plan: bool,
    plan_ready: bool,
}

impl StatusView {
    pub fn of(thread: &Value) -> Self {
        let raw_status = str_field(thread, "status").unwrap_or_default();
        let status = if ACTIVE_STATUSES.contains(&raw_status.as_str()) {
            raw_status
        } else {
            str_field(thread, "activityRunStatus")
                .filter(|s| ACTIVE_STATUSES.contains(&s.as_str()))
                .unwrap_or(raw_status)
        };
        let last_error = str_field(thread, "lastError").filter(|s| !s.trim().is_empty());
        let last_error_class = str_field(thread, "lastErrorClass").filter(|s| !s.trim().is_empty());
        let latest_run_id = str_field(thread, "latestRunId").filter(|s| !s.trim().is_empty());
        let latest_run_quiet = thread.get("latestRunQuiet").and_then(Value::as_bool) == Some(true);
        let latest_run_stop_requested =
            thread.get("latestRunStopRequested").and_then(Value::as_bool) == Some(true);
        let latest_run_bg_wake =
            thread.get("latestRunBackgroundWake").and_then(Value::as_bool) == Some(true);

        let tasks = thread.get("pendingBackgroundTasks").and_then(Value::as_array);
        let bg_holds_completion = tasks.is_some_and(|list| {
            list.iter().any(|t| {
                t.get("awaited").and_then(Value::as_bool) == Some(true)
                    || matches!(str_field(t, "kind").as_deref(), Some("subagent" | "background_task"))
            })
        });
        let monitor_holds_wake = latest_run_bg_wake
            && tasks.is_some_and(|list| {
                list.iter().any(|t| {
                    str_field(t, "kind").as_deref() == Some("monitor")
                        && !str_field(t, "taskId").is_some_and(|id| id.starts_with("pull-request-watch:"))
                })
            });
        let held_by_background = (bg_holds_completion || monitor_holds_wake) && status != "failed";

        let mut user_action_ids: Vec<String> = tasks
            .into_iter()
            .flatten()
            .filter(|t| t.get("needsUserAction").and_then(Value::as_bool) == Some(true))
            .map(|t| str_field(t, "taskId").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "action".into()))
            .collect();
        user_action_ids.sort();
        user_action_ids.dedup();

        let pending_request = PendingRequest::of(thread);
        let pending_guest_count =
            thread.get("pendingGuestMessageCount").and_then(Value::as_u64).unwrap_or(0);
        let has_actionable_plan =
            thread.get("hasActionableProposedPlan").and_then(Value::as_bool) == Some(true);
        let is_plan_mode = str_field(thread, "interactionMode").as_deref() == Some("plan");
        let is_settled = (status == "completed" || status == "idle") && !held_by_background;
        let plan_ready = is_plan_mode
            && has_actionable_plan
            && is_settled
            && !latest_run_quiet
            && !latest_run_stop_requested
            && last_error.is_none()
            && pending_request.is_none()
            && user_action_ids.is_empty();

        let pending_kind = match &pending_request {
            Some(PendingRequest::Approval { kind, .. }) => Some(kind.clone()),
            Some(PendingRequest::UserInput { kind, .. }) => Some(kind.clone().unwrap_or_else(|| "request".into())),
            None if !user_action_ids.is_empty() => Some("user_action".into()),
            None if pending_guest_count > 0 => Some("guest_request".into()),
            None if plan_ready => Some("plan_review".into()),
            None => None,
        };
        let waiting = pending_request.is_some()
            || !user_action_ids.is_empty()
            || pending_guest_count > 0
            || plan_ready;

        Self {
            status,
            waiting,
            pending_kind,
            last_error,
            last_error_class,
            latest_run_id,
            latest_run_quiet,
            latest_run_stop_requested,
            held_by_background,
            pending_request,
            user_action_ids,
            pending_guest_count,
            has_actionable_plan,
            plan_ready,
        }
    }

    fn is_working(&self) -> bool {
        ACTIVE_STATUSES.contains(&self.status.as_str()) || self.held_by_background
    }

    // T3 may ask an asynchronous question while status is still "running".
    // Carry its identity on both the event and state streams so the renderer
    // can recover missed transitions without repeating a pending question.
    fn attention_key(&self, thread: &Value) -> Option<String> {
        if let Some(req) = &self.pending_request {
            let (kind, id) = match req {
                PendingRequest::UserInput { id, .. } => ("input", id),
                PendingRequest::Approval { id, .. } => ("approval", id),
            };
            let identity = id.clone().or_else(|| str_field(&thread["pendingRuntimeRequest"], "createdAt"))
                .or_else(|| self.latest_run_id.clone())?;
            return Some(format!("{kind}:{identity}"));
        }
        if !self.user_action_ids.is_empty() {
            return Some(format!("tasks:{}", self.user_action_ids.join(",")));
        }
        if self.pending_guest_count > 0 {
            return Some(format!("guest:{}:{}", self.latest_run_id.as_deref().unwrap_or(""), self.pending_guest_count));
        }
        if self.plan_ready && thread.get("settledOverride").and_then(Value::as_str) != Some("settled") {
            return self.latest_run_id.as_ref().map(|run| format!("plan:{run}"));
        }
        None
    }

    fn section(&self, thread: &Value) -> ThreadSection {
        // T3's settlement is independent of whether the latest run finished.
        // Pinned and grouped threads stay in place while they work.
        if thread.get("settledOverride").and_then(Value::as_str) == Some("settled") {
            ThreadSection::Settled
        } else if self.waiting || thread.get("pinnedAt").is_some_and(|p| !p.is_null())
            || thread.get("group").is_some_and(Value::is_object)
        {
            ThreadSection::Open
        } else if self.is_working() {
            ThreadSection::Working
        } else {
            ThreadSection::Open
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThreadSection {
    Open,
    Working,
    Settled,
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn is_subagent(thread: &Value) -> bool {
    thread
        .get("lineage")
        .and_then(Value::as_object)
        .and_then(|l| l.get("relationshipToParent"))
        .and_then(Value::as_str)
        == Some("subagent")
}

fn is_archived_or_deleted(thread: &Value) -> bool {
    let set = |k: &str| thread.get(k).is_some_and(|v| !v.is_null());
    set("archivedAt") || set("deletedAt")
}

fn is_hidden(thread: &Value) -> bool {
    if is_archived_or_deleted(thread) {
        return true;
    }
    if let Some(lineage) = thread.get("lineage").and_then(Value::as_object) {
        if lineage.get("relationshipToParent").and_then(Value::as_str) == Some("subagent") {
            return true;
        }
        if lineage.get("sideChat").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        if lineage.get("workflowStep").and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    false
}

fn parse_rfc3339_ms(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
}

fn last_visited_ms(t: &Value) -> Option<i64> {
    parse_rfc3339_ms(t.get("lastVisitedAt"))
}

fn opened_at_ms(t: &Value) -> Option<i64> {
    let raw = t.get("opens")?.get("openedAt")?;
    raw.as_i64()
        .or_else(|| raw.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| raw.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as i64))
}

fn latest_run_completed_ms(t: &Value) -> Option<i64> {
    parse_rfc3339_ms(t.get("latestRunCompletedAt"))
}

fn updated_ms(t: &Value) -> Option<i64> {
    parse_rfc3339_ms(t.get("updatedAt"))
}

fn is_already_visited_completion(t: &Value) -> bool {
    let Some(visited) = last_visited_ms(t) else { return false };
    let Some(done_at) = latest_run_completed_ms(t).or_else(|| updated_ms(t)) else { return false };
    visited >= done_at
}

fn is_already_visited_failure(t: &Value) -> bool {
    let Some(visited) = last_visited_ms(t) else { return false };
    let Some(failed_at) = latest_run_completed_ms(t).or_else(|| updated_ms(t)) else { return false };
    visited >= failed_at
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct T3DismissPayload {
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplyResult {
    pub events: Vec<T3EventPayload>,
    pub dismissals: Vec<T3DismissPayload>,
    pub changed: bool,
}

impl ApplyResult {
    fn empty(changed: bool) -> Self {
        Self { events: Vec::new(), dismissals: Vec::new(), changed }
    }
}

fn dismiss_all(thread_id: &str, reason: &str) -> T3DismissPayload {
    T3DismissPayload { thread_id: thread_id.into(), kinds: None, reason: reason.into() }
}

fn dismiss_kinds(thread_id: &str, kinds: &[&str], reason: &str) -> T3DismissPayload {
    T3DismissPayload {
        thread_id: thread_id.into(),
        kinds: Some(kinds.iter().map(|k| (*k).into()).collect()),
        reason: reason.into(),
    }
}

fn subagent_parent_ids(sub: &Value) -> Vec<String> {
    let Some(lineage) = sub.get("lineage").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in ["parentThreadId", "rootThreadId"] {
        if let Some(id) = lineage.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if !out.iter().any(|existing| existing == id) {
                out.push(id.to_owned());
            }
        }
    }
    out
}

fn with_subagent_request(thread: &Value, sub_req: Option<&Value>) -> Value {
    if PendingRequest::of(thread).is_some() {
        return thread.clone();
    }
    let Some(req) = sub_req else {
        return thread.clone();
    };
    let mut cloned = thread.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.insert("pendingRuntimeRequest".into(), req.clone());
    }
    cloned
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct T3EventPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_key: Option<String>,
    pub kind: String,
    pub tone: String,
    pub thread_id: String,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention_key: Option<String>,
    pub section: ThreadSection,
    pub id: String,
    pub group: Option<ThreadGroup>,
    pub project_id: String,
    pub project_title: Option<String>,
    pub provider: Option<String>,
    pub running_subagents: u64,
    pub pull_request: Option<LinkBadge>,
    pub issue: Option<String>,
    pub title: String,
    pub status: String,
    pub waiting: bool,
    pub running: bool,
    pub pending_request_kind: Option<String>,
    pub needs_review: bool,
    pub last_error: Option<String>,
    pub latest_message: Option<String>,
    pub latest_message_role: Option<String>,
    pub updated_at: Option<String>,
    pub working_since: Option<String>,
    pub pinned: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct T3StatePayload {
    pub paired: bool,
    pub connected: bool,
    pub base_url: String,
    pub environment_label: Option<String>,
    pub pinned_thread_id: Option<String>,
    pub threads: Vec<ThreadSummary>,
    pub projects: Vec<ProjectInfo>,
    pub error: Option<String>,
}

/// Only the fields the destination picker needs. Never include message content.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadChoice {
    section: ThreadSection,
    running: bool,
    pub id: String,
    title: String,
    project_id: String,
    group_name: Option<String>,
}

#[derive(Debug, Default)]
pub struct ShellStore {
    pub projects: Vec<ProjectInfo>,
    pub threads: HashMap<String, Value>,
    pub subagents: HashMap<String, Value>,
    /// True once the server said `synchronized` on the current subscription.
    pub synchronized: bool,
    /// True once any subscription has synchronized; a later snapshot (reconnect)
    /// is then diffed against what we knew so nothing that happened offline is lost.
    pub had_baseline: bool,
}

impl ShellStore {
    /// A new socket: keep the data (for the reconnect diff) but wait for `synchronized`.
    pub fn begin_subscription(&mut self) {
        self.synchronized = false;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn subagent_pending_raw(&self, parent_id: &str) -> Option<Value> {
        let mut best_approval: Option<(String, Value)> = None;
        let mut best_input: Option<(String, Value)> = None;
        for (sub_id, sub) in &self.subagents {
            let matches_parent = sub.get("lineage").and_then(Value::as_object).is_some_and(|l| {
                l.get("parentThreadId").and_then(Value::as_str) == Some(parent_id)
                    || l.get("rootThreadId").and_then(Value::as_str) == Some(parent_id)
            });
            if !matches_parent {
                continue;
            }
            let Some(req) = PendingRequest::of(sub) else { continue };
            let Some(mut raw_req) = sub.get("pendingRuntimeRequest").filter(|v| v.is_object()).cloned() else {
                continue;
            };
            // Namespace the request id when absent or to keep attentionKey unique per subagent.
            if let Some(obj) = raw_req.as_object_mut() {
                let id_val = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(|id| format!("sub:{sub_id}:{id}"))
                    .unwrap_or_else(|| {
                        let created = obj.get("createdAt").and_then(Value::as_str).unwrap_or("req");
                        format!("sub:{sub_id}:{created}")
                    });
                obj.insert("id".into(), Value::String(id_val));
            }
            match req {
                PendingRequest::Approval { .. } => {
                    if best_approval.as_ref().map_or(true, |(id, _)| sub_id < id) {
                        best_approval = Some((sub_id.clone(), raw_req));
                    }
                }
                PendingRequest::UserInput { .. } => {
                    if best_input.as_ref().map_or(true, |(id, _)| sub_id < id) {
                        best_input = Some((sub_id.clone(), raw_req));
                    }
                }
            }
        }
        best_approval.or(best_input).map(|(_, v)| v)
    }

    fn effective_thread(&self, id: &str, thread: &Value) -> Value {
        let sub_req = self.subagent_pending_raw(id);
        with_subagent_request(thread, sub_req.as_ref())
    }

    fn apply_subagent_change(
        &self,
        parents: Vec<String>,
        prev_reqs: HashMap<String, Option<Value>>,
    ) -> ApplyResult {
        if !self.synchronized {
            return ApplyResult::empty(false);
        }
        let mut events = Vec::new();
        let mut dismissals = Vec::new();
        let mut changed = false;
        for parent_id in parents {
            let Some(parent) = self.threads.get(&parent_id) else { continue };
            let old_sub = prev_reqs.get(&parent_id).and_then(|o| o.as_ref());
            let new_sub = self.subagent_pending_raw(&parent_id);
            if old_sub == new_sub.as_ref() {
                continue;
            }
            let prev_eff = with_subagent_request(parent, old_sub);
            let next_eff = with_subagent_request(parent, new_sub.as_ref());
            let ev = transition_events(&prev_eff, &next_eff);
            let dm = dismissal_events(&prev_eff, &next_eff);
            if !ev.is_empty() || !dm.is_empty() {
                changed = true;
            } else if PendingRequest::of(parent).is_none() {
                changed = true;
            }
            events.extend(ev);
            dismissals.extend(dm);
        }
        ApplyResult { events, dismissals, changed }
    }

    /// Applies one shell stream item. Returns emitted events, dismissals, and whether the
    /// visible state changed.
    pub fn apply(&mut self, item: &Value) -> ApplyResult {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        match kind {
            "synchronized" => {
                let changed = !self.synchronized;
                self.synchronized = true;
                self.had_baseline = true;
                ApplyResult::empty(changed)
            }
            "snapshot" => {
                let snap = item.get("snapshot").unwrap_or(&Value::Null);
                if item.get("resolvedRepositoryIdentityRoots").is_some_and(|v| !v.is_null()) {
                    ApplyResult::empty(self.apply_enrichment_snapshot(snap))
                } else {
                    let (events, dismissals) = self.apply_snapshot(snap);
                    ApplyResult { events, dismissals, changed: true }
                }
            }
            "project.updated" => {
                if let Some(p) = item.get("project") {
                    self.upsert_project(p);
                }
                ApplyResult::empty(true)
            }
            "project.removed" => {
                let id = item.get("projectId").map(id_string).unwrap_or_default();
                self.projects.retain(|p| p.id != id);
                ApplyResult::empty(true)
            }
            "thread.updated" => {
                let Some(thread) = item.get("thread") else { return ApplyResult::empty(false) };
                let archived = item.get("location").and_then(Value::as_str) == Some("archive");
                let id = thread.get("id").map(id_string).unwrap_or_default();
                if id.is_empty() {
                    return ApplyResult::empty(false);
                }
                if is_subagent(thread) {
                    let old_sub = self.subagents.get(&id).cloned();
                    let mut parents = old_sub.as_ref().map(subagent_parent_ids).unwrap_or_default();
                    for p in subagent_parent_ids(thread) {
                        if !parents.contains(&p) {
                            parents.push(p);
                        }
                    }
                    let prev_reqs: HashMap<String, Option<Value>> = parents
                        .iter()
                        .map(|p| (p.clone(), self.subagent_pending_raw(p)))
                        .collect();
                    if archived || is_archived_or_deleted(thread) {
                        self.subagents.remove(&id);
                    } else {
                        self.subagents.insert(id, thread.clone());
                    }
                    return self.apply_subagent_change(parents, prev_reqs);
                }
                if archived || is_hidden(thread) {
                    let removed = self.threads.remove(&id).is_some();
                    let dismissals = if removed && self.synchronized {
                        vec![dismiss_all(&id, "removed")]
                    } else {
                        Vec::new()
                    };
                    return ApplyResult { events: Vec::new(), dismissals, changed: removed };
                }
                let sub_req = self.subagent_pending_raw(&id);
                let prev = self.threads.insert(id.clone(), thread.clone());
                let prev_eff = prev.as_ref().map(|p| with_subagent_request(p, sub_req.as_ref()));
                let next_eff = with_subagent_request(thread, sub_req.as_ref());
                let events = self.transition(prev_eff.as_ref(), &next_eff);
                let dismissals = match prev_eff.as_ref() {
                    Some(p) if self.synchronized => dismissal_events(p, &next_eff),
                    _ => Vec::new(),
                };
                ApplyResult { events, dismissals, changed: true }
            }
            "thread.patched" => {
                let id = item.get("threadId").map(id_string).unwrap_or_default();
                let Some(patch) = item.get("patch").and_then(Value::as_object) else {
                    return ApplyResult::empty(false);
                };
                let archive = item.get("location").and_then(Value::as_str) == Some("archive");
                if let Some(prev_sub) = self.subagents.get(&id).cloned() {
                    let mut parents = subagent_parent_ids(&prev_sub);
                    let prev_reqs: HashMap<String, Option<Value>> = parents
                        .iter()
                        .map(|p| (p.clone(), self.subagent_pending_raw(p)))
                        .collect();
                    if archive {
                        self.subagents.remove(&id);
                    } else {
                        let mut next = prev_sub;
                        merge_patch(&mut next, patch);
                        for p in subagent_parent_ids(&next) {
                            if !parents.contains(&p) {
                                parents.push(p);
                            }
                        }
                        if is_archived_or_deleted(&next) || !is_subagent(&next) {
                            self.subagents.remove(&id);
                        } else {
                            self.subagents.insert(id, next);
                        }
                    }
                    let mut all_prev_reqs = prev_reqs;
                    for p in &parents {
                        all_prev_reqs.entry(p.clone()).or_insert_with(|| self.subagent_pending_raw(p));
                    }
                    return self.apply_subagent_change(parents, all_prev_reqs);
                }
                if archive {
                    let removed = self.threads.remove(&id).is_some();
                    let dismissals = if removed && self.synchronized {
                        vec![dismiss_all(&id, "removed")]
                    } else {
                        Vec::new()
                    };
                    return ApplyResult { events: Vec::new(), dismissals, changed: removed };
                }
                let Some(prev) = self.threads.get(&id).cloned() else {
                    // A patch for a thread we never saw: nothing to merge onto.
                    return ApplyResult::empty(false);
                };
                let mut next = prev.clone();
                merge_patch(&mut next, patch);
                if is_hidden(&next) {
                    self.threads.remove(&id);
                    let dismissals = if self.synchronized {
                        vec![dismiss_all(&id, "removed")]
                    } else {
                        Vec::new()
                    };
                    return ApplyResult { events: Vec::new(), dismissals, changed: true };
                }
                let sub_req = self.subagent_pending_raw(&id);
                let prev_eff = with_subagent_request(&prev, sub_req.as_ref());
                let next_eff = with_subagent_request(&next, sub_req.as_ref());
                self.threads.insert(id, next);
                let events = self.transition(Some(&prev_eff), &next_eff);
                let dismissals = if self.synchronized {
                    dismissal_events(&prev_eff, &next_eff)
                } else {
                    Vec::new()
                };
                ApplyResult { events, dismissals, changed: true }
            }
            "thread.removed" => {
                let id = item.get("threadId").map(id_string).unwrap_or_default();
                if let Some(old_sub) = self.subagents.get(&id).cloned() {
                    let parents = subagent_parent_ids(&old_sub);
                    let prev_reqs: HashMap<String, Option<Value>> = parents
                        .iter()
                        .map(|p| (p.clone(), self.subagent_pending_raw(p)))
                        .collect();
                    self.subagents.remove(&id);
                    return self.apply_subagent_change(parents, prev_reqs);
                }
                let removed = self.threads.remove(&id).is_some();
                let dismissals = if removed && self.synchronized {
                    vec![dismiss_all(&id, "removed")]
                } else {
                    Vec::new()
                };
                ApplyResult { events: Vec::new(), dismissals, changed: removed }
            }
            _ => ApplyResult::empty(false),
        }
    }

    fn apply_enrichment_snapshot(&mut self, snap: &Value) -> bool {
        let Some(projects) = snap.get("projects").and_then(Value::as_array) else {
            return false;
        };
        let mut changed = false;
        for p in projects {
            self.upsert_project(p);
            changed = true;
        }
        changed
    }

    fn apply_snapshot(&mut self, snap: &Value) -> (Vec<T3EventPayload>, Vec<T3DismissPayload>) {
        self.projects.clear();
        if let Some(projects) = snap.get("projects").and_then(Value::as_array) {
            for p in projects {
                self.upsert_project(p);
            }
        }
        let old_sub_reqs: HashMap<String, Option<Value>> = self
            .threads
            .keys()
            .map(|id| (id.clone(), self.subagent_pending_raw(id)))
            .collect();
        let old = std::mem::take(&mut self.threads);
        self.subagents.clear();
        if let Some(threads) = snap.get("threads").and_then(Value::as_array) {
            for t in threads {
                let Some(id) = t.get("id").map(id_string).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if is_subagent(t) {
                    if !is_archived_or_deleted(t) {
                        self.subagents.insert(id, t.clone());
                    }
                    continue;
                }
                if is_hidden(t) {
                    continue;
                }
                self.threads.insert(id, t.clone());
            }
        }
        if !self.had_baseline {
            return (Vec::new(), Vec::new());
        }
        // Reconnect: surface offline changes and clear anything resolved/visited/removed offline.
        let mut out = Vec::new();
        let mut dismissals = Vec::new();
        let mut old_ids: Vec<&String> = old.keys().collect();
        old_ids.sort();
        for id in old_ids {
            if !self.threads.contains_key(id) {
                dismissals.push(dismiss_all(id, "removed"));
            }
        }
        let mut ids: Vec<&String> = self.threads.keys().collect();
        ids.sort();
        for id in ids {
            let next_eff = self.effective_thread(id, &self.threads[id]);
            if let Some(prev) = old.get(id) {
                let prev_eff = with_subagent_request(
                    prev,
                    old_sub_reqs.get(id).and_then(|o| o.as_ref()),
                );
                out.extend(transition_events(&prev_eff, &next_eff));
                dismissals.extend(dismissal_events(&prev_eff, &next_eff));
            } else if StatusView::of(&next_eff).waiting {
                out.extend(transition_events(&Value::Null, &next_eff));
            }
        }
        (out, dismissals)
    }

    fn upsert_project(&mut self, p: &Value) {
        let Some(id) = p.get("id").map(id_string).filter(|s| !s.is_empty()) else { return };
        if p.get("archivedAt").is_some_and(|v| !v.is_null()) || p.get("deletedAt").is_some_and(|v| !v.is_null()) {
            self.projects.retain(|x| x.id != id);
            return;
        }
        let title = str_field(p, "title").unwrap_or_else(|| id.clone());
        let icon = p.get("projectIcon").and_then(parse_icon);
        match self.projects.iter_mut().find(|x| x.id == id) {
            Some(existing) => {
                existing.title = title;
                if p.get("projectIcon").is_some() {
                    existing.icon = icon;
                }
            }
            None => self.projects.push(ProjectInfo { id, title, icon }),
        }
    }

    fn transition(&self, prev: Option<&Value>, next: &Value) -> Vec<T3EventPayload> {
        if !self.synchronized {
            return Vec::new();
        }
        match prev {
            Some(p) => transition_events(p, next),
            None => transition_events(&Value::Null, next),
        }
    }

    pub fn is_running(&self, thread_id: &str) -> bool {
        self.threads.get(thread_id).is_some_and(|t| {
            let s = StatusView::of(t);
            ACTIVE_STATUSES.contains(&s.status.as_str())
        })
    }

    /// Where a new HUD thread goes: the pinned thread's project, else the most
    /// recently updated thread's project, else the first project the server listed.
    pub fn launch_project_id(&self, pinned_thread_id: Option<&str>) -> Option<String> {
        let known = |id: &str| self.projects.iter().any(|p| p.id == id);
        if let Some(pid) = pinned_thread_id
            .and_then(|t| self.threads.get(t))
            .and_then(|t| str_field(t, "projectId"))
            .filter(|p| known(p))
        {
            return Some(pid);
        }
        let mut recent: Vec<&Value> = self.threads.values().collect();
        recent.sort_by_key(|t| std::cmp::Reverse(updated_key(t)));
        if let Some(pid) = recent.iter().filter_map(|t| str_field(t, "projectId")).find(|p| known(p)) {
            return Some(pid);
        }
        self.projects.first().map(|p| p.id.clone())
    }

    /// The HUD is intentionally capped. Search all visible threads on demand.
    pub fn thread_choices(&self) -> Vec<ThreadChoice> {
        let mut rows: Vec<_> = self.threads.iter().map(|(id, t)| {
            let status = StatusView::of(t);
            (std::cmp::Reverse(updated_key(t)), ThreadChoice {
                section: status.section(t),
                running: status.is_working(),
                id: id.clone(),
                title: str_field(t, "title").filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Untitled thread".into()),
                project_id: str_field(t, "projectId").unwrap_or_default(),
                group_name: thread_group(t).map(|g| g.name),
            })
        }).collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
        rows.into_iter().map(|(_, row)| row).collect()
    }

    /// Waiting first, then running/starting, then most recently updated.
    /// Keep loaded group members together even beyond the recent cutoff.
    pub fn summaries(&self, pinned_thread_id: Option<&str>) -> Vec<ThreadSummary> {
        let mut rows: Vec<(u8, i64, ThreadSummary)> = self
            .threads
            .iter()
            .map(|(key, raw)| {
                let eff = self.effective_thread(key, raw);
                let t = &eff;
                let s = StatusView::of(t);
                let running = s.is_working();
                let rank = if s.waiting {
                    0
                } else if running {
                    1
                } else {
                    2
                };
                let id = t.get("id").map(id_string).unwrap_or_default();
                let project_id = str_field(t, "projectId").unwrap_or_default();
                let latest = t.get("latestVisibleMessage").filter(|v| !v.is_null());
                let working_since = if s.plan_ready {
                    str_field(t, "latestRunCompletedAt").or_else(|| str_field(t, "updatedAt"))
                } else if s.waiting || running {
                    str_field(t, "activityRunStartedAt")
                        .or_else(|| str_field(t, "latestRunStartedAt"))
                        .or_else(|| str_field(t, "latestRunRequestedAt"))
                        .or_else(|| str_field(t, "updatedAt"))
                } else {
                    None
                };
                let summary = ThreadSummary {
                    attention_key: s.attention_key(t),
                    section: s.section(t),
                    group: thread_group(t),
                    pinned: pinned_thread_id == Some(id.as_str()),
                    provider: str_field(t, "providerInstanceId")
                        .or_else(|| t.get("modelSelection").and_then(|m| str_field(m, "providerInstanceId"))),
                    running_subagents: t.get("runningSubagentCount").and_then(Value::as_u64).unwrap_or(0),
                    pull_request: pull_request_badge(t),
                    issue: issue_badge(t),
                    project_title: self.projects.iter().find(|p| p.id == project_id).map(|p| p.title.clone()),
                    title: str_field(t, "title").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Untitled thread".into()),
                    status: s.status.clone(),
                    waiting: s.waiting,
                    running,
                    pending_request_kind: s.pending_kind.clone(),
                    needs_review: s.plan_ready || matches!(s.pending_request, Some(PendingRequest::Approval { .. })),
                    last_error: s.last_error.as_deref().map(|e| truncate_chars(e, 240)),
                    latest_message: latest.and_then(|m| str_field(m, "text")).map(|x| truncate_chars(&x, 240)),
                    latest_message_role: latest.and_then(|m| str_field(m, "role")),
                    updated_at: str_field(t, "updatedAt"),
                    working_since,
                    id,
                    project_id,
                };
                (rank, updated_key(t), summary)
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.id.cmp(&b.2.id)));
        let reserve_pin = rows.iter().skip(MAX_THREADS).any(|r| r.2.pinned);
        let cutoff = MAX_THREADS - usize::from(reserve_pin);
        rows.into_iter().enumerate()
            .filter(|(index, (_, _, row))| *index < cutoff || row.pinned || row.group.is_some() || row.running || row.waiting)
            .map(|(_, (_, _, row))| row)
            .collect()
    }
}

fn merge_patch(target: &mut Value, patch: &Map<String, Value>) {
    if let Value::Object(obj) = target {
        for (k, v) in patch {
            obj.insert(k.clone(), v.clone());
        }
    }
}

/// Milliseconds since the epoch of `updatedAt` (0 when missing or unparsable).
fn updated_key(t: &Value) -> i64 {
    t.get("updatedAt")
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

/// The toast rules. `prev` is `Value::Null` for a thread that just appeared.
///
/// Emits at most one short notification per transition, only for terminal
/// completion (`completed`) or explicit user-attention states (`review`,
/// `waiting`, `failed`). Working/running transitions (including bare
/// `status: "waiting"` without a pending request, which t3code uses for
/// checkpoint capture) are always silent.
pub fn transition_events(prev: &Value, next: &Value) -> Vec<T3EventPayload> {
    let a = if prev.is_null() { StatusView::default() } else { StatusView::of(prev) };
    let b = StatusView::of(next);
    let thread_id = next.get("id").map(id_string).unwrap_or_default();
    let title = str_field(next, "title").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Untitled thread".into());
    let latest_text = next
        .get("latestVisibleMessage")
        .filter(|v| !v.is_null())
        .and_then(|m| str_field(m, "text"))
        .map(|t| truncate_chars(&t, 160));
    let ev = |kind: &str, tone: &str, detail: String| T3EventPayload {
        attention_key: if matches!(kind, "waiting" | "review") { b.attention_key(next) } else { None },
        kind: kind.into(),
        tone: tone.into(),
        thread_id: thread_id.clone(),
        title: title.clone(),
        detail,
    };

    let mut out = Vec::new();
    let new_run = b.latest_run_id.is_some() && b.latest_run_id != a.latest_run_id;

    // 1. Failure: emit once per failed run or newly surfaced error.
    let failed_now = (b.status == "failed" && (a.status != "failed" || new_run))
        || (!b.is_working() && b.status != "failed" && b.last_error.is_some() && b.last_error != a.last_error);
    if failed_now {
        if is_already_visited_failure(next) {
            return out;
        }
        let detail = b
            .last_error
            .as_deref()
            .map(|e| truncate_chars(e, 200))
            .unwrap_or_else(|| {
                if b.last_error_class.as_deref() == Some("usage_limit") {
                    "Usage limit reached.".into()
                } else {
                    "The run failed.".into()
                }
            });
        out.push(ev("failed", "error", detail));
        return out;
    }

    // 2. Explicit pending approval -> "review" (takes priority even if status is completed/idle).
    if let Some(req @ PendingRequest::Approval { kind, .. }) = &b.pending_request {
        let is_new = a.pending_request.as_ref().map_or(true, |prev_req| !req.same_as(prev_req));
        if is_new {
            let detail = if kind.eq_ignore_ascii_case("approval") {
                "Approval needed".to_string()
            } else {
                format!("Approval needed: {}", humanize_kind(kind))
            };
            out.push(ev("review", "warn", detail));
        }
        return out;
    }

    // 3. Explicit user input / user action / guest request -> "waiting".
    if let Some(req @ PendingRequest::UserInput { kind, .. }) = &b.pending_request {
        let is_new = a.pending_request.as_ref().map_or(true, |prev_req| !req.same_as(prev_req));
        if is_new {
            let detail = match kind.as_deref() {
                Some(k) => format!("Needs you: {}", humanize_kind(k)),
                None => "Waiting for your input".to_string(),
            };
            out.push(ev("waiting", "warn", detail));
        }
        return out;
    }
    if !b.user_action_ids.is_empty() {
        let has_new = b.user_action_ids.iter().any(|id| !a.user_action_ids.contains(id));
        if has_new {
            out.push(ev("waiting", "warn", "Waiting for your action".into()));
        }
        return out;
    }
    if b.pending_guest_count > 0 {
        if a.pending_guest_count == 0 {
            out.push(ev("waiting", "warn", "Guest request waiting".into()));
        }
        return out;
    }

    // 4. Active / working runs (including checkpoint waiting and awaited background work) stay silent.
    if b.is_working() {
        return out;
    }

    // 5. Cleanly settled run: actionable proposed plan -> "review", else ordinary -> "completed".
    let settled_ok = (b.status == "completed" || b.status == "idle")
        && b.last_error.is_none()
        && !b.latest_run_quiet
        && !b.latest_run_stop_requested;
    if !settled_ok || prev.is_null() {
        return out;
    }
    if b.plan_ready {
        if (!a.plan_ready && (a.is_working() || !a.has_actionable_plan)) || new_run {
            out.push(ev("review", "warn", "Plan ready for review".into()));
        }
        return out;
    }
    if a.is_working() || (b.status == "completed" && new_run) {
        if !is_already_visited_completion(next) {
            out.push(ev("completed", "success", latest_text.unwrap_or_else(|| "Done".into())));
        }
    }
    out
}

/// Emits targeted dismissals from the full thread store (never capped by MAX_THREADS).
pub fn dismissal_events(prev: &Value, next: &Value) -> Vec<T3DismissPayload> {
    if prev.is_null() {
        return Vec::new();
    }
    let thread_id = next.get("id").map(id_string).unwrap_or_default();
    if thread_id.is_empty() {
        return Vec::new();
    }
    let was_settled = prev.get("settledOverride").and_then(Value::as_str) == Some("settled");
    let now_settled = next.get("settledOverride").and_then(Value::as_str) == Some("settled");
    if now_settled && !was_settled {
        return vec![dismiss_all(&thread_id, "settled")];
    }
    let visit_advanced = match (last_visited_ms(prev), last_visited_ms(next)) {
        (Some(a), Some(b)) => b > a,
        (None, Some(_)) => true,
        _ => false,
    };
    let open_advanced = match (opened_at_ms(prev), opened_at_ms(next)) {
        (Some(a), Some(b)) => b > a,
        (None, Some(_)) => true,
        _ => false,
    };
    if visit_advanced || open_advanced {
        return vec![dismiss_all(&thread_id, "visited")];
    }

    let a = StatusView::of(prev);
    let b = StatusView::of(next);
    let mut out = Vec::new();
    if a.waiting && !b.waiting {
        out.push(dismiss_kinds(&thread_id, &["waiting", "review"], "resolved"));
    }
    if b.is_working() && (!a.is_working() || (b.latest_run_id.is_some() && b.latest_run_id != a.latest_run_id)) {
        out.push(dismiss_kinds(&thread_id, &["completed", "failed"], "restarted"));
    }
    out
}

fn humanize_kind(kind: &str) -> String {
    let spaced: String = kind
        .chars()
        .flat_map(|c| {
            if c == '_' || c == '-' || c == '.' {
                vec![' ']
            } else if c.is_ascii_uppercase() {
                vec![' ', c.to_ascii_lowercase()]
            } else {
                vec![c]
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FB: &str = "https://fallback.example:3773";

    fn thread(id: &str, status: &str, updated: &str) -> Value {
        json!({
            "id": id, "projectId": "p1", "title": format!("Thread {id}"), "status": status,
            "pendingRuntimeRequest": null, "lastError": null, "archivedAt": null,
            "latestVisibleMessage": {"id": "m", "role": "assistant", "text": "All tests pass.", "updatedAt": updated},
            "updatedAt": updated
        })
    }

    fn synced_store(threads: Vec<Value>) -> ShellStore {
        let mut s = ShellStore::default();
        s.apply(&json!({"kind": "snapshot", "snapshot": {"schemaVersion": 1, "snapshotSequence": 1,
            "projects": [{"id": "p1", "title": "Repo"}], "threads": threads, "archivedThreads": []}}));
        s.apply(&json!({"kind": "synchronized"}));
        s
    }

    // ---------------- pairing

    #[test]
    fn pairing_format_matches_issued_codes_only() {
        assert_eq!(pairing_code(" abcd-Efgh 2345 ").as_deref(), Some("ABCDEFGH2345"));
        assert_eq!(pairing_code("0000-abcd-efgh"), None);
        assert_eq!(pairing_code("caseSensitiveToken"), None);
    }

    #[test]
    fn pairing_errors_name_destination_and_prefer_t3_reason() {
        let base = "https://server.example:3773";
        let error = pairing_error(base, 401, &json!({"code":"auth_invalid", "reason":"invalid_credential"}));
        for part in ["server.example:3773", "invalid_credential", "target server", "full pairing link"] {
            assert!(error.contains(part), "missing {part:?} in {error:?}");
        }
        assert!(pairing_error(base, 400, &json!({"reason":"invalid_scope"})).contains("invalid_scope"));
        assert!(pairing_error(base, 400, &json!({"error":"bad", "error_description":"Expired"})).contains("Expired"));
        assert!(pairing_error(base, 502, &Value::Null).contains("HTTP 502"));
    }

    #[test]
    fn pairing_bare_token_uses_fallback_or_empty_first_run() {
        assert_eq!(parse_pairing_input("  abc123  ", FB), (FB.to_string(), "abc123".to_string()));
        assert_eq!(parse_pairing_input("abc", "https://server.example:3773/"), ("https://server.example:3773".to_string(), "abc".to_string()));
        assert_eq!(parse_pairing_input("ABCD-EFGH-2345", ""), (String::new(), "ABCD-EFGH-2345".to_string()));
        assert_eq!(parse_pairing_input("ABCD-EFGH-2345", "127.0.0.1:3773"), ("127.0.0.1:3773".to_string(), "ABCD-EFGH-2345".to_string()));
    }

    #[test]
    fn pairing_hash_and_query_tokens() {
        let (b, t) = parse_pairing_input("https://server.example:3773/pair#token=TOK1", FB);
        assert_eq!((b.as_str(), t.as_str()), ("https://server.example:3773", "TOK1"));
        let (b, t) = parse_pairing_input("https://server.example:3773/?token=TOK2", FB);
        assert_eq!((b.as_str(), t.as_str()), ("https://server.example:3773", "TOK2"));
        let (_, t) = parse_pairing_input("https://server.example/pair?token=Q#token=H", FB);
        assert_eq!(t, "H", "hash wins over query");
        let (b, t) = parse_pairing_input("http://127.0.0.1:3773/#credential=C1", FB);
        assert_eq!((b.as_str(), t.as_str()), ("http://127.0.0.1:3773", "C1"));
        let (b, t) = parse_pairing_input("http://localhost:3773/pair#token=L1", "");
        assert_eq!((b.as_str(), t.as_str()), ("http://localhost:3773", "L1"));
        let (b, t) = parse_pairing_input("http://[::1]:3773/pair#token=L6", "");
        assert_eq!((b.as_str(), t.as_str()), ("http://[::1]:3773", "L6"));
        let (b, t) = parse_pairing_input("localhost:3773/pair#token=LB", "");
        assert_eq!((b.as_str(), t.as_str()), ("http://localhost:3773", "LB"));
        let (b, t) = parse_pairing_input("127.0.0.1:3773/pair#token=LB4", "");
        assert_eq!((b.as_str(), t.as_str()), ("http://127.0.0.1:3773", "LB4"));
        let (_, t) = parse_pairing_input("https://server.example/x?credential=C2", FB);
        assert_eq!(t, "C2");
        let (b, t) = parse_pairing_input("server.example:3773/pair#token=T3", FB);
        assert_eq!((b.as_str(), t.as_str()), ("https://server.example:3773", "T3"));
    }

    #[test]
    fn pairing_percent_encoded_token() {
        let (_, t) = parse_pairing_input("https://server.example/pair#token=a%2Bb%3D", FB);
        assert_eq!(t, "a+b=");
    }

    #[test]
    fn pairing_app_link_and_hosted_link() {
        let inner = "https://server.example:3773/pair#token=APP";
        let enc: String = url::form_urlencoded::byte_serialize(inner.as_bytes()).collect();
        let (b, t) = parse_pairing_input(&format!("t3code://pair?pairingUrl={enc}"), "");
        assert_eq!((b.as_str(), t.as_str()), ("https://server.example:3773", "APP"));
        let (b, t) = parse_pairing_input(&format!("t3code-nightly://pair?pairingUrl={enc}"), "");
        assert_eq!((b.as_str(), t.as_str()), ("https://server.example:3773", "APP"));
        let (b, t) = parse_pairing_input("https://app.t3.codes/pair?host=wss%3A%2F%2Fremote.example%3A3773&label=Box#token=HOSTED", FB);
        assert_eq!((b.as_str(), t.as_str()), ("https://remote.example:3773", "HOSTED"));
        let (b, t) = parse_pairing_input("https://app.t3.codes/pair?host=http%3A%2F%2F127.0.0.1%3A3773#token=LOCAL", FB);
        assert_eq!((b.as_str(), t.as_str()), ("http://127.0.0.1:3773", "LOCAL"));
    }

    #[test]
    fn malformed_or_disallowed_links_are_never_sent_to_the_fallback() {
        for link in [
            "https://server.example/pair",
            "https://server.example/pair?host=ftp://bad#token=TEST",
            "https://app.t3.codes/pair?host=#token=TEST",
            "https://app.t3.codes/pair?host=http%3A%2F%2Fremote.example%3A3773#token=TEST",
            "http://remote.example:3773/pair#token=TEST",
            "http://10.0.0.2:3773/#credential=C1",
            "https://user:pass@server.example:3773/pair#token=TEST",
            "t3code://pair?pairingUrl=incomplete",
            "t3code://pair?pairingUrl=http%3A%2F%2Fremote.example%3A3773%2Fpair%23token%3DTEST",
        ] {
            let (base, token) = parse_pairing_input(link, FB);
            assert!(base.is_empty() && token.is_empty(), "expected rejection for {link:?}, got ({base:?}, {token:?})");
        }
    }

    #[test]
    fn ws_url_encodes_ticket() {
        let u = build_ws_url("https://server.example:3773", "a+b/c=d&e").unwrap();
        assert_eq!(u, "wss://server.example:3773/ws?wsTicket=a%2Bb%2Fc%3Dd%26e&orchestrationProtocol=2");
        let u = build_ws_url("http://127.0.0.1:3773", "t").unwrap();
        assert_eq!(u, "ws://127.0.0.1:3773/ws?wsTicket=t&orchestrationProtocol=2");
        let u = build_ws_url("http://[::1]:3773", "t").unwrap();
        assert_eq!(u, "ws://[::1]:3773/ws?wsTicket=t&orchestrationProtocol=2");
        assert!(build_ws_url("http://remote.example:3773", "t").is_err());
        assert!(build_ws_url("https://user:pass@server.example:3773", "t").is_err());
        assert!(build_ws_url("", "t").is_err());
    }

    #[test]
    fn thread_links_go_directly_to_the_desktop_route() {
        assert_eq!(desktop_thread_url("env-1", "mcp:1").unwrap(), "t3code://threads/env-1/mcp%3A1");
        assert_eq!(
            desktop_thread_url("remote/server", "thread:delegated-task:a%3Ab+1 ?prompt=x#y").unwrap(),
            "t3code://threads/remote%2Fserver/thread%3Adelegated-task%3Aa%253Ab%2B1%20%3Fprompt%3Dx%23y"
        );
    }

    #[test]
    fn thread_links_never_fall_back_to_the_server_homepage() {
        for bad in ["", "  ", ".", "..", "a\0b"] {
            assert!(desktop_thread_url(bad, "thread").is_err());
            assert!(desktop_thread_url("env", bad).is_err());
        }
    }

    // ---------------- frames

    #[test]
    fn frames_round_trip() {
        let req: Value = serde_json::from_str(&subscribe_shell_frame()).unwrap();
        assert_eq!(
            req,
            json!({
                "_tag": "Request",
                "id": "shell-1",
                "tag": "orchestration.subscribeShell",
                "payload": {
                    "requestCompletionMarker": true,
                    "omitIdleSubagents": true,
                    "omitOlderSettled": true,
                    "acceptShellDeltas": true
                },
                "headers": []
            })
        );
        assert_eq!(ack_frame(&json!("shell-1")), r#"{"_tag":"Ack","requestId":"shell-1"}"#);
        assert_eq!(ping_frame(), r#"{"_tag":"Ping"}"#);

        let frames = parse_frames(r#"[{"_tag":"Chunk","requestId":"shell-1","values":[{"kind":"synchronized"}]},{"_tag":"Pong"}]"#);
        assert_eq!(frames.len(), 2);
        assert!(matches!(&frames[0], Frame::Chunk { values, .. } if values.len() == 1));
        assert_eq!(frames[1], Frame::Pong);
    }

    #[test]
    fn exit_success_and_failure_shapes() {
        let f = parse_frames(r#"{"_tag":"Exit","requestId":"hud-1","exit":{"_tag":"Success","value":{"threadId":"t9"}}}"#);
        assert_eq!(f[0], Frame::Exit { request_id: "hud-1".into(), result: Ok(json!({"threadId":"t9"})) });
        let f = parse_frames(r#"{"_tag":"Exit","requestId":7,"exit":{"_tag":"Failure","cause":[{"_tag":"Fail","error":{"_tag":"OrchestrationV2DispatchCommandError","message":"Thread is archived"}}]}}"#);
        assert_eq!(f[0], Frame::Exit { request_id: "7".into(), result: Err("Thread is archived".into()) });
        assert_eq!(parse_exit(&json!({"_tag":"Failure","cause":{"_tag":"Die","defect":"boom"}})), Err("boom".into()));
        assert_eq!(parse_exit(&json!({"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":1}]})), Err("The request was interrupted.".into()));
        assert!(parse_exit(&json!({"_tag":"Failure","cause":[]})).is_err());
        assert!(matches!(&parse_frames(r#"{"_tag":"ClientProtocolError","error":{"message":"bad"},"requestIds":["a"]}"#)[0],
            Frame::ProtocolError { request_ids: Some(ids), message } if ids == &vec!["a".to_string()] && message == "bad"));
        assert!(parse_frames("not json").is_empty());
    }

    #[test]
    fn command_payload_shapes() {
        let p = dispatch_message_payload("t1", "hi", false, "c1", "m1");
        assert_eq!(p["type"], "message.dispatch");
        assert_eq!(p["createdBy"], "user");
        assert_eq!(p["creationSource"], "web");
        assert_eq!(p["dispatchMode"]["type"], "start_immediately");
        assert_eq!(p["deliveryIntent"], "auto");
        assert_eq!(p["attachments"], json!([]));
        let p = dispatch_message_payload("t1", "hi", true, "c1", "m1");
        assert_eq!(p["dispatchMode"]["type"], "queue_after_active");
        assert!(p.get("deliveryIntent").is_none());

        let l = launch_thread_payload("p1", "  fix the build\nmore", "c2", "m2");
        assert_eq!(l["title"], "fix the build");
        assert_eq!(l["modelSelection"]["instanceId"], "antigravity");
        assert_eq!(l["modelSelection"]["model"], "gemini-pro-orchestrator-neon");
        assert_eq!(l["modelSelection"]["options"][0], json!({"id":"thought_level","value":"high"}));
        assert_eq!(l["workspaceStrategy"], json!({"type":"root"}));
        assert_eq!(l["initialMessage"]["text"], "  fix the build\nmore");
        assert_eq!(truncated_title(&"x".repeat(100)).chars().count(), 60);
        assert_eq!(truncated_title("   "), "HUD prompt");
    }

    // ---------------- store + transitions

    #[test]
    fn snapshot_filters_archived_and_deleted() {
        let mut archived = thread("a", "idle", "2026-12-19T10:00:00.000Z");
        archived["archivedAt"] = json!("2026-12-19T10:00:00.000Z");
        let mut deleted = thread("d", "idle", "2026-12-19T10:00:00.000Z");
        deleted["deletedAt"] = json!("2026-12-19T10:00:00.000Z");
        let s = synced_store(vec![thread("t1", "idle", "2026-12-19T10:00:00.000Z"), archived, deleted]);
        assert_eq!(s.threads.len(), 1);
        assert!(s.threads.contains_key("t1"));
        assert_eq!(s.projects, vec![ProjectInfo { id: "p1".into(), title: "Repo".into(), icon: None }]);
    }

    #[test]
    fn no_toasts_before_synchronized() {
        let mut s = ShellStore::default();
        let mut pending_approval = thread("t2", "running", "2026-12-19T10:00:00Z");
        pending_approval["pendingRuntimeRequest"] =
            json!({"id":"r1","kind":"command","createdAt":"2026-12-19T10:00:00Z"});
        let mut pending_input = thread("t3", "completed", "2026-12-19T10:00:00Z");
        pending_input["pendingRuntimeRequest"] =
            json!({"id":"r2","kind":"user_input","createdAt":"2026-12-19T10:00:00Z"});
        let mut plan_ready = thread("t4", "completed", "2026-12-19T10:00:00Z");
        plan_ready["interactionMode"] = json!("plan");
        plan_ready["hasActionableProposedPlan"] = json!(true);
        let mut failed = thread("t5", "failed", "2026-12-19T10:00:00Z");
        failed["lastError"] = json!("boom");

        let ev = s.apply(&json!({"kind":"snapshot","snapshot":{"projects":[],"threads":[
            thread("t1","idle","2026-12-19T10:00:00Z"),
            pending_approval,
            pending_input,
            plan_ready,
            failed
        ]}})).events;
        assert!(ev.is_empty(), "initial snapshot must stay silent");
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t1","running","2026-12-19T10:00:01Z")})).events;
        assert!(ev.is_empty());
        s.apply(&json!({"kind":"synchronized"}));
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t1","completed","2026-12-19T10:00:02Z")})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "completed");
        assert_eq!(ev[0].tone, "success");
        assert_eq!(ev[0].detail, "All tests pass.");
    }

    #[test]
    fn asynchronous_question_has_one_stable_key_on_event_and_snapshot() {
        let t = thread("t", "running", "2026-12-21T15:10:00Z");
        let mut store = synced_store(vec![t]);
        for id in ["q1", "q2"] {
            let change = json!({"kind":"thread.patched","threadId":"t","location":"active",
                "patch":{"pendingRuntimeRequest":{"id":id,"kind":"user_input","blocking":false}}});
            let alerts = store.apply(&change).events;
            assert_eq!(alerts.len(), 1);
            let row = &store.summaries(None)[0];
            assert!(row.waiting && row.running);
            assert_eq!(alerts[0].kind, "waiting");
            assert_eq!(alerts[0].attention_key, row.attention_key);
            assert_eq!(row.attention_key, Some(format!("input:{id}")));
            assert!(store.apply(&change).events.is_empty());
        }
        store.apply(&json!({"kind":"thread.patched","threadId":"t","patch":{"pendingRuntimeRequest":null}}));
        assert!(store.summaries(None)[0].attention_key.is_none());
    }

    #[test]
    fn reconnect_recovers_a_new_thread_with_an_unanswered_question() {
        let mut store = synced_store(vec![]);
        store.begin_subscription();
        let mut t = thread("t", "running", "2026-12-21T15:10:00Z");
        t["pendingRuntimeRequest"] = json!({"id":"q","kind":"user_input","blocking":false});
        let events = store.apply(&json!({"kind":"snapshot","snapshot":{"threads":[t]}})).events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].attention_key.as_deref(), Some("input:q"));
    }

    #[test]
    fn full_lifecycle_toasts() {
        let mut s = synced_store(vec![thread("t1", "idle", "2026-12-19T10:00:00Z")]);
        let up = |s: &mut ShellStore, t: Value| s.apply(&json!({"kind":"thread.updated","location":"active","thread": t})).events;

        // Working / running transitions never emit "started".
        assert!(up(&mut s, thread("t1", "queued", "2026-12-19T10:00:01Z")).is_empty());
        assert!(up(&mut s, thread("t1", "preparing", "2026-12-19T10:00:01Z")).is_empty());
        assert!(up(&mut s, thread("t1", "starting", "2026-12-19T10:00:01Z")).is_empty());
        assert!(up(&mut s, thread("t1", "running", "2026-12-19T10:00:02Z")).is_empty());

        // Explicit approval emits "review", not "waiting", and never duplicates on same request id.
        let mut a = thread("t1", "running", "2026-12-19T10:00:03Z");
        a["pendingRuntimeRequest"] = json!({"id":"r1","kind":"command","createdAt":"2026-12-19T10:00:03Z"});
        let ev = up(&mut s, a.clone());
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].kind.as_str(), ev[0].tone.as_str()), ("review", "warn"));
        assert_eq!(ev[0].detail, "Approval needed: command");
        assert_eq!(ev[0].thread_id, "t1");
        assert_eq!(ev[0].title, "Thread t1");
        assert!(up(&mut s, a).is_empty(), "same approval id must not duplicate");

        // Resuming work is quiet; bare status "waiting" (checkpoint capture) is quiet too -> single completed.
        assert!(up(&mut s, thread("t1", "running", "2026-12-19T10:00:04Z")).is_empty());
        assert!(up(&mut s, thread("t1", "waiting", "2026-12-19T10:00:04Z")).is_empty(), "bare waiting status is active checkpoint wait");
        let ev = up(&mut s, thread("t1", "completed", "2026-12-19T10:00:05Z"));
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "completed");

        // Explicit user_input emits "waiting".
        let mut inp = thread("t1", "running", "2026-12-19T10:00:06Z");
        inp["pendingRuntimeRequest"] = json!({"id":"q1","kind":"user_input","createdAt":"2026-12-19T10:00:06Z"});
        let ev = up(&mut s, inp);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].kind.as_str(), ev[0].tone.as_str()), ("waiting", "warn"));
        assert_eq!(ev[0].detail, "Needs you: user input");

        // Failure emits once per failed run; follow-up error detail patch on same run does not duplicate.
        let mut f_no_msg = thread("t1", "failed", "2026-12-19T10:00:07Z");
        f_no_msg["latestRunId"] = json!("run-f1");
        let ev = up(&mut s, f_no_msg);
        assert_eq!((ev.len(), ev[0].kind.as_str(), ev[0].tone.as_str()), (1, "failed", "error"));
        assert_eq!(ev[0].detail, "The run failed.");

        let mut f_with_msg = thread("t1", "failed", "2026-12-19T10:00:08Z");
        f_with_msg["latestRunId"] = json!("run-f1");
        f_with_msg["lastError"] = json!("Provider crashed");
        assert!(up(&mut s, f_with_msg.clone()).is_empty(), "same failed run must not toast twice");
        assert!(up(&mut s, f_with_msg).is_empty(), "identical failure patch must not toast twice");

        let mut f_new_run = thread("t1", "failed", "2026-12-19T10:00:09Z");
        f_new_run["latestRunId"] = json!("run-f2");
        f_new_run["lastError"] = json!("Provider crashed");
        let ev = up(&mut s, f_new_run);
        assert_eq!((ev.len(), ev[0].kind.as_str(), ev[0].detail.as_str()), (1, "failed", "Provider crashed"));
    }

    #[test]
    fn no_waiting_then_completed_pair_on_checkpoint_or_persisting_requests() {
        // Case 1: running -> bare waiting (checkpoint capture) -> completed emits only completed.
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let ev1 = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t1","waiting","2026-12-19T10:00:01Z")})).events;
        assert!(ev1.is_empty());
        assert!(s.summaries(None)[0].running);
        assert!(!s.summaries(None)[0].waiting);
        let ev2 = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t1","completed","2026-12-19T10:00:02Z")})).events;
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].kind, "completed");

        // Case 2: pending user_input persisting into completed (e.g. link card) emits only waiting.
        let mut s = synced_store(vec![thread("t2", "running", "2026-12-19T10:00:00Z")]);
        let mut w_run = thread("t2", "running", "2026-12-19T10:00:01Z");
        w_run["pendingRuntimeRequest"] = json!({"id":"link-1","kind":"user_input","userOnly":true,"createdAt":"2026-12-19T10:00:01Z"});
        let ev1 = s.apply(&json!({"kind":"thread.updated","location":"active","thread": w_run})).events;
        assert_eq!(ev1.len(), 1);
        assert_eq!(ev1[0].kind, "waiting");
        let mut w_done = thread("t2", "completed", "2026-12-19T10:00:02Z");
        w_done["pendingRuntimeRequest"] = json!({"id":"link-1","kind":"user_input","userOnly":true,"createdAt":"2026-12-19T10:00:01Z"});
        let ev2 = s.apply(&json!({"kind":"thread.updated","location":"active","thread": w_done})).events;
        assert!(ev2.is_empty(), "same pending input on completion must not emit completed");

        // Case 3: pending approval arriving together with completed emits only review.
        let mut s = synced_store(vec![thread("t3", "running", "2026-12-19T10:00:00Z")]);
        let mut done_approval = thread("t3", "completed", "2026-12-19T10:00:01Z");
        done_approval["pendingRuntimeRequest"] = json!({"id":"ap-1","kind":"file-change","createdAt":"2026-12-19T10:00:01Z"});
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": done_approval})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "review");
        assert_eq!(ev[0].detail, "Approval needed: file change");
        // Clearing approval on an already-completed thread must not fire a bogus completed toast.
        let ev_clear = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t3","completed","2026-12-19T10:00:02Z")})).events;
        assert!(ev_clear.is_empty());
    }

    #[test]
    fn approval_kinds_plan_review_and_manual_settle_distinction() {
        // Every ProviderRequestKind plus legacy "approval" maps to "review".
        let before = thread("t1", "running", "2026-12-19T10:00:00Z");
        for (kind, expected_detail) in [
            ("command", "Approval needed: command"),
            ("file-read", "Approval needed: file read"),
            ("file-change", "Approval needed: file change"),
            ("mcp-elicitation", "Approval needed: mcp elicitation"),
            ("permission", "Approval needed: permission"),
            ("approval", "Approval needed"),
        ] {
            let mut after = thread("t1", "running", "2026-12-19T10:00:01Z");
            after["pendingRuntimeRequest"] = json!({"id": format!("id-{kind}"), "kind": kind, "createdAt": "2026-12-19T10:00:01Z"});
            let ev = transition_events(&before, &after);
            assert_eq!(ev.len(), 1, "kind {kind}");
            assert_eq!(ev[0].kind, "review", "kind {kind}");
            assert_eq!(ev[0].detail, expected_detail, "kind {kind}");
        }

        // Internal runtime request kinds are ignored.
        for internal in ["auth_refresh", "dynamic_tool_call"] {
            let mut after = thread("t1", "running", "2026-12-19T10:00:01Z");
            after["pendingRuntimeRequest"] = json!({"id":"int-1","kind": internal, "createdAt":"2026-12-19T10:00:01Z"});
            assert!(transition_events(&before, &after).is_empty(), "{internal} must stay quiet");
        }

        // Actionable proposed plan in plan mode emits "review" when the run settles, not "completed".
        let mut s = synced_store(vec![{
            let mut t = thread("p1", "running", "2026-12-19T10:00:00Z");
            t["interactionMode"] = json!("plan");
            t["hasActionableProposedPlan"] = json!(false);
            t["latestRunId"] = json!("run-1");
            t
        }]);
        let ev_mid = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"p1",
            "patch":{"hasActionableProposedPlan":true}})).events;
        assert!(ev_mid.is_empty(), "plan streaming during running stays quiet");
        let ev_done = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"p1",
            "patch":{"status":"completed","updatedAt":"2026-12-19T10:00:02Z"}})).events;
        assert_eq!(ev_done.len(), 1);
        assert_eq!(ev_done[0].kind, "review");
        assert_eq!(ev_done[0].detail, "Plan ready for review");
        assert!(s.summaries(None)[0].waiting);
        assert_eq!(s.summaries(None)[0].pending_request_kind.as_deref(), Some("plan_review"));
        assert!(s.summaries(None)[0].needs_review);
        // Subsequent patch or manual settle must not duplicate review or emit completed.
        let ev_settle = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"p1",
            "patch":{"settledOverride":"settled","settledAt":"2026-12-19T10:00:03Z"}})).events;
        assert!(ev_settle.is_empty());

        // Ordinary completed text mentioning review/approval is still "completed" (no text guessing),
        // and manual settle on an ordinary completed thread emits nothing.
        let mut s = synced_store(vec![thread("c1", "running", "2026-12-19T10:00:00Z")]);
        let mut done = thread("c1", "completed", "2026-12-19T10:00:01Z");
        done["latestRunId"] = json!("run-c1");
        done["latestVisibleMessage"]["text"] = json!("Ready for review, please approve.");
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": done})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "completed");
        let ev_manual_settle = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"c1",
            "patch":{"settledOverride":"settled","settledAt":"2026-12-19T10:00:02Z"}})).events;
        assert!(ev_manual_settle.is_empty(), "manual settle must never notify");
    }

    #[test]
    fn background_work_holds_completion_and_user_action_or_guest_toasts_waiting() {
        // Subagent background task holds completion until it clears.
        let mut s = synced_store(vec![thread("b1", "running", "2026-12-19T10:00:00Z")]);
        let ev1 = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"b1",
            "patch":{"status":"completed","pendingBackgroundTasks":[{"taskId":"sub-1","kind":"subagent"}]}})).events;
        assert!(ev1.is_empty(), "awaited background subagent holds completion");
        assert!(s.summaries(None)[0].running);
        let ev2 = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"b1",
            "patch":{"pendingBackgroundTasks":[]}})).events;
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].kind, "completed");

        // Task with needsUserAction -> waiting (once per taskId).
        let mut s = synced_store(vec![thread("u1", "running", "2026-12-19T10:00:00Z")]);
        let ev = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"u1",
            "patch":{"status":"completed","pendingBackgroundTasks":[{"taskId":"act-1","kind":"command","needsUserAction":true}]}})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "waiting");
        assert_eq!(ev[0].detail, "Waiting for your action");
        let ev_dup = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"u1",
            "patch":{"updatedAt":"2026-12-19T10:00:05Z"}})).events;
        assert!(ev_dup.is_empty());

        // Guest request count 0 -> 1 emits waiting once.
        let mut s = synced_store(vec![thread("g1", "idle", "2026-12-19T10:00:00Z")]);
        let ev = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"g1",
            "patch":{"pendingGuestMessageCount":1}})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "waiting");
        assert_eq!(ev[0].detail, "Guest request waiting");
        assert!(s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"g1",
            "patch":{"pendingGuestMessageCount":2}})).events.is_empty());
    }

    #[test]
    fn quiet_stopped_interrupted_and_cancelled_runs_stay_silent() {
        let before = thread("t1", "running", "2026-12-19T10:00:00Z");
        for terminal in ["interrupted", "cancelled", "rolled_back"] {
            assert!(transition_events(&before, &thread("t1", terminal, "2026-12-19T10:00:01Z")).is_empty());
        }
        let mut quiet = thread("t1", "completed", "2026-12-19T10:00:01Z");
        quiet["latestRunQuiet"] = json!(true);
        assert!(transition_events(&before, &quiet).is_empty());
        let mut stopped = thread("t1", "completed", "2026-12-19T10:00:01Z");
        stopped["latestRunStopRequested"] = json!(true);
        assert!(transition_events(&before, &stopped).is_empty());
    }

    #[test]
    fn completed_with_error_is_not_success_and_idle_counts() {
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("t1","idle","2026-12-19T10:00:01Z")})).events;
        assert_eq!(ev[0].kind, "completed");
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let mut t = thread("t1", "completed", "2026-12-19T10:00:01Z");
        t["lastError"] = json!("rate limited");
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": t})).events;
        assert_eq!(ev[0].kind, "failed");
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let mut lim = thread("t1", "failed", "2026-12-19T10:00:01Z");
        lim["lastErrorClass"] = json!("usage_limit");
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": lim})).events;
        assert_eq!(ev[0].kind, "failed");
        assert_eq!(ev[0].detail, "Usage limit reached.");
    }

    #[test]
    fn new_thread_appearing_running_or_completed_is_quiet_but_attention_notifies() {
        let mut s = synced_store(vec![]);
        assert!(s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("n1","running","2026-12-19T10:00:00Z")})).events.is_empty());
        assert!(s.apply(&json!({"kind":"thread.updated","location":"active","thread": thread("n2","completed","2026-12-19T10:00:00Z")})).events.is_empty());
        let mut need_review = thread("n3", "running", "2026-12-19T10:00:00Z");
        need_review["pendingRuntimeRequest"] = json!({"id":"r1","kind":"permission","createdAt":"2026-12-19T10:00:00Z"});
        let ev = s.apply(&json!({"kind":"thread.updated","location":"active","thread": need_review})).events;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "review");
    }

    #[test]
    fn patch_merges_and_toasts() {
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let res = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t1",
            "patch": {"status":"completed","updatedAt":"2026-12-19T10:00:09Z"}}));
        assert!(res.changed);
        assert_eq!(res.events[0].kind, "completed");
        assert_eq!(s.threads["t1"]["title"], "Thread t1", "untouched keys survive");
        assert_eq!(s.threads["t1"]["status"], "completed");
        // Unknown thread: ignored. Archive location: removed.
        assert!(!s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"zz","patch":{"status":"running"}})).changed);
        let res = s.apply(&json!({"kind":"thread.patched","location":"archive","threadId":"t1","patch":{}}));
        assert!(res.changed);
        assert_eq!(res.dismissals, vec![dismiss_all("t1", "removed")]);
        assert!(s.threads.is_empty());
    }

    #[test]
    fn archive_update_and_remove() {
        let mut s = synced_store(vec![thread("t1", "idle", "2026-12-19T10:00:00Z"), thread("t2", "idle", "2026-12-19T10:00:00Z")]);
        s.apply(&json!({"kind":"thread.updated","location":"archive","thread": thread("t1","idle","2026-12-19T10:00:01Z")}));
        s.apply(&json!({"kind":"thread.removed","location":"active","threadId":"t2"}));
        assert!(s.threads.is_empty());
        s.apply(&json!({"kind":"project.updated","project":{"id":"p2","title":"Other"}}));
        s.apply(&json!({"kind":"project.updated","project":{"id":"p1","title":"Renamed"}}));
        assert_eq!(s.projects[0].title, "Renamed");
        assert_eq!(s.projects.len(), 2);
        s.apply(&json!({"kind":"project.removed","projectId":"p2"}));
        assert_eq!(s.projects.len(), 1);
    }

    #[test]
    fn reconnect_snapshot_surfaces_offline_changes_but_not_starts() {
        let mut t4 = thread("t4", "completed", "2026-12-19T10:00:00Z");
        t4["latestRunId"] = json!("run-1");
        let mut s = synced_store(vec![
            thread("t1", "running", "2026-12-19T10:00:00Z"),
            thread("t2", "idle", "2026-12-19T10:00:00Z"),
            thread("t3", "running", "2026-12-19T10:00:00Z"),
            t4,
        ]);
        s.begin_subscription();
        let mut w = thread("t1", "running", "2026-12-19T10:05:00Z");
        w["pendingRuntimeRequest"] = json!({"id":"r","kind":"user_input","createdAt":"2026-12-19T10:05:00Z"});
        let mut ap = thread("t3", "completed", "2026-12-19T10:05:00Z");
        ap["pendingRuntimeRequest"] = json!({"id":"a1","kind":"command","createdAt":"2026-12-19T10:05:00Z"});
        let mut t4_next = thread("t4", "completed", "2026-12-19T10:05:00Z");
        t4_next["latestRunId"] = json!("run-2");
        let ev = s.apply(&json!({"kind":"snapshot","snapshot":{"projects":[{"id":"p1","title":"Repo"}],
            "threads":[w, thread("t2","running","2026-12-19T10:05:00Z"), ap, t4_next]}})).events;
        assert_eq!(ev.len(), 3);
        assert_eq!((ev[0].thread_id.as_str(), ev[0].kind.as_str(), ev[0].detail.as_str()), ("t1", "waiting", "Needs you: user input"));
        assert_eq!((ev[1].thread_id.as_str(), ev[1].kind.as_str(), ev[1].detail.as_str()), ("t3", "review", "Approval needed: command"));
        assert_eq!((ev[2].thread_id.as_str(), ev[2].kind.as_str()), ("t4", "completed"));
        assert!(!s.synchronized);
    }

    #[test]
    fn sections_follow_t3_settlement_in_live_summaries_and_search() {
        let now = "2026-12-19T10:00:00Z";
        let mut approval = thread("approval", "running", now);
        approval["pendingRuntimeRequest"] = json!({"id":"r","kind":"approval"});
        let mut grouped = thread("grouped", "running", now);
        grouped["group"] = json!({"id":"g","name":"Release"});
        let mut pinned = thread("pinned", "running", now);
        pinned["pinnedAt"] = json!(now);
        let mut store = synced_store(vec![
            thread("done", "completed", now), thread("run", "running", now), approval, grouped, pinned
        ]);
        let check = |store: &ShellStore, id: &str, section: ThreadSection| {
            let full = store.thread_choices().into_iter().find(|t| t.id == id).unwrap();
            let live = store.summaries(None).into_iter().find(|t| t.id == id).unwrap();
            assert_eq!(live.section, section);
            assert_eq!(full.section, section);
            assert_eq!(full.running, live.running);
        };
        for id in ["done", "grouped", "pinned", "approval"] {
            check(&store, id, ThreadSection::Open);
        }
        check(&store, "run", ThreadSection::Working);
        for (value, section) in [("settled", ThreadSection::Settled), ("active", ThreadSection::Open)] {
            let res = store.apply(&json!({
                "kind":"thread.patched","location":"active","threadId":"done",
                "patch":{"settledOverride":value}
            }));
            assert!(res.events.is_empty() && res.changed);
            check(&store, "done", section);
        }
    }

    #[test]
    fn summaries_sort_and_cap() {
        let mut threads = Vec::new();
        for i in 0..20 {
            threads.push(thread(&format!("idle{i:02}"), "completed", &format!("2026-12-19T10:{i:02}:00Z")));
        }
        threads.push(thread("run", "running", "2026-12-19T09:00:00Z"));
        let mut w = thread("wait", "running", "2026-12-19T08:00:00Z");
        w["pendingRuntimeRequest"] = json!({"id":"r","kind":"approval","createdAt":"x"});
        threads.push(w);
        let s = synced_store(threads);
        let rows = s.summaries(None);
        assert_eq!(rows.len(), MAX_THREADS);
        let choices = s.thread_choices();
        assert_eq!(choices.len(), 22);
        assert!(choices.iter().any(|c| c.id == "idle00"));
        assert_eq!(choices[0].id, "idle19");
        assert_eq!(rows[0].id, "wait");
        assert!(rows[0].waiting);
        assert_eq!(rows[1].id, "run");
        assert!(rows[1].running);
        assert_eq!(rows[2].id, "idle19", "newest idle next");
        assert_eq!(rows[2].project_title.as_deref(), Some("Repo"));

        let pinned = s.summaries(Some("idle00"));
        assert_eq!(pinned.len(), MAX_THREADS);
        assert!(pinned.iter().any(|t| t.id == "idle00" && t.pinned));
    }

    #[test]
    fn groups_follow_native_shell_updates_and_survive_the_recent_cutoff() {
        let mut threads: Vec<_> = (0..15).map(|i| thread(&format!("t{i:02}"), "idle", "2026-12-19T10:00:00Z")).collect();
        let group = json!({"id":"g1", "name":"Ship Pulse", "icon":{"kind":"lucide", "name":"activity", "color":"blue"}});
        threads[0]["group"] = group.clone();
        threads[14]["group"] = group;
        let mut store = synced_store(threads);
        let rows = store.summaries(None);
        assert_eq!(rows.len(), MAX_THREADS + 1);
        let last = rows.last().unwrap();
        assert_eq!(last.id, "t14");
        assert_eq!(last.group, rows[0].group);
        let wire = serde_json::to_value(last).unwrap();
        assert_eq!(wire["group"]["icon"]["glyph"], "activity");
        assert_eq!(wire["group"]["name"], "Ship Pulse");
        for change in [json!({"id":"g2","name":"Release"}), Value::Null] {
            let res = store.apply(&json!({"kind":"thread.patched","threadId":"t00","patch":{"group":change}}));
            assert!(res.changed && res.events.is_empty());
            assert_eq!(store.summaries(None)[0].group.as_ref().map(|g| g.id.as_str()), change["id"].as_str());
        }
    }

    #[test]
    fn running_and_launch_project() {
        let mut t = thread("t2", "idle", "2026-12-19T11:00:00Z");
        t["projectId"] = json!("p9");
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z"), t]);
        assert!(s.is_running("t1"));
        assert!(!s.is_running("t2"));
        assert!(!s.is_running("missing"));
        // p9 is not a known project, so the most recent *known* project wins.
        assert_eq!(s.launch_project_id(None).as_deref(), Some("p1"));
        s.apply(&json!({"kind":"project.updated","project":{"id":"p9","title":"Nine"}}));
        assert_eq!(s.launch_project_id(None).as_deref(), Some("p9"));
        assert_eq!(s.launch_project_id(Some("t1")).as_deref(), Some("p1"));
        assert_eq!(ShellStore::default().launch_project_id(None), None);
    }

    #[test]
    fn enrichment_snapshot_preserves_threads_and_projects() {
        let mut s = synced_store(vec![thread("t1", "running", "2026-12-19T10:00:00Z")]);
        let res = s.apply(&json!({
            "kind": "snapshot",
            "resolvedRepositoryIdentityRoots": ["/workspace/repo"],
            "snapshot": {
                "schemaVersion": 1,
                "snapshotSequence": 2,
                "projects": [{"id": "p2", "title": "Other"}],
                "threads": [],
                "archivedThreads": []
            }
        }));
        assert!(res.events.is_empty());
        assert!(res.changed);
        assert_eq!(s.threads.len(), 1);
        assert!(s.threads.contains_key("t1"));
        assert_eq!(s.projects.len(), 2);
        assert!(s.projects.iter().any(|p| p.id == "p1"));
        assert!(s.projects.iter().any(|p| p.id == "p2"));
    }

    #[test]
    fn working_since_activity_status_and_lineage_filtering() {
        let mut activity = thread("a1", "idle", "2026-12-19T10:05:00Z");
        activity["activityRunStatus"] = json!("running");
        activity["activityRunStartedAt"] = json!("2026-12-19T10:01:00Z");
        activity["latestRunStartedAt"] = json!("2026-12-19T10:02:00Z");

        let mut fallback_started = thread("a2", "running", "2026-12-19T10:04:00Z");
        fallback_started["latestRunStartedAt"] = json!("2026-12-19T10:03:00Z");
        fallback_started["latestRunRequestedAt"] = json!("2026-12-19T10:02:30Z");

        let mut fallback_requested = thread("a3", "starting", "2026-12-19T10:03:30Z");
        fallback_requested["latestRunRequestedAt"] = json!("2026-12-19T10:03:10Z");

        let idle = thread("i1", "idle", "2026-12-19T10:00:00Z");

        let mut subagent = thread("sub", "running", "2026-12-19T10:06:00Z");
        subagent["lineage"] = json!({"parentThreadId": "a1", "relationshipToParent": "subagent", "rootThreadId": "a1"});
        let mut side = thread("side", "running", "2026-12-19T10:06:00Z");
        side["lineage"] = json!({"parentThreadId": "a1", "relationshipToParent": null, "rootThreadId": "a1", "sideChat": true});
        let mut step = thread("step", "running", "2026-12-19T10:06:00Z");
        step["lineage"] = json!({"parentThreadId": "a1", "relationshipToParent": null, "rootThreadId": "a1", "workflowStep": true});

        let s = synced_store(vec![activity, fallback_started, fallback_requested, idle, subagent, side, step]);
        let rows = s.summaries(None);
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|r| !["sub", "side", "step"].contains(&r.id.as_str())));

        let by_id = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
        assert!(by_id("a1").running);
        assert_eq!(by_id("a1").working_since.as_deref(), Some("2026-12-19T10:01:00Z"));
        assert_eq!(by_id("a2").working_since.as_deref(), Some("2026-12-19T10:03:00Z"));
        assert_eq!(by_id("a3").working_since.as_deref(), Some("2026-12-19T10:03:10Z"));
        assert_eq!(by_id("i1").working_since, None);
    }

    #[test]
    fn sidebar_metadata_follows_shell_updates() {
        let mut t = thread("t1", "running", "2026-12-19T10:00:00Z");
        t["providerInstanceId"] = json!("codex");
        t["runningSubagentCount"] = json!(2);
        t["pullRequests"] = json!([{"number":7,"snapshot":{"state":"merged"}},{"number":8,"source":"stack-dismissed"}]);
        t["issues"] = json!([{"displayKey":"#42","title":"not part of badge"}]);
        let mut store = synced_store(vec![t]);
        store.apply(&json!({"kind":"project.updated","project":{"id":"p1","title":"Sample Project",
            "projectIcon":{"kind":"monogram","text":"SP","color":"violet"}}}));
        let row = &store.summaries(None)[0];
        assert_eq!(row.provider.as_deref(), Some("codex"));
        assert_eq!(row.running_subagents, 2);
        assert_eq!(row.issue.as_deref(), Some("42"));
        assert_eq!(row.pull_request, Some(LinkBadge { label: "7".into(), state: Some("merged".into()) }));
        assert_eq!(store.projects[0].icon.as_ref().unwrap().glyph, "SP");
        store.apply(&json!({"kind":"thread.patched","threadId":"t1","location":"active","patch":{
            "providerInstanceId":"antigravity","pullRequests":[{"number":1},{"number":2}],
            "runningSubagentCount":0,"issues":[]}}));
        let row = &store.summaries(None)[0];
        assert_eq!(row.provider.as_deref(), Some("antigravity"));
        assert_eq!(row.pull_request.as_ref().unwrap().label, "+2");
        assert_eq!(row.running_subagents, 0);
        assert_eq!(row.issue, None);
        assert_eq!(pull_request_badge(&json!({"branchPullRequest":{"number":72}})).unwrap().label, "72");
    }

    #[test]
    fn payload_key_names_are_exact() {
        let e = T3EventPayload { attention_key: None, kind: "waiting".into(), tone: "warn".into(), thread_id: "t".into(), title: "x".into(), detail: "d".into() };
        let v = serde_json::to_value(&e).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["detail", "kind", "threadId", "title", "tone"]);
        let st = T3StatePayload { paired: false, connected: false, base_url: "b".into(), environment_label: None, pinned_thread_id: None, threads: vec![], projects: vec![], error: None };
        let v = serde_json::to_value(&st).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["baseUrl", "connected", "environmentLabel", "error", "paired", "pinnedThreadId", "projects", "threads"]);
    }

    #[test]
    fn dismissals_fire_on_visit_open_resolve_restart_settle_and_remove_beyond_cap() {
        let mut threads = Vec::new();
        for i in 0..16 {
            threads.push(thread(&format!("t{i:02}"), "running", "2026-12-21T10:00:00Z"));
        }
        let mut s = synced_store(threads);
        // t00 is well past MAX_THREADS when sorted by id/updatedAt; dismissals still emit.
        let r = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t00",
            "patch":{"lastVisitedAt":"2026-12-21T10:01:00Z"}}));
        assert_eq!(r.dismissals, vec![dismiss_all("t00", "visited")]);

        let r = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t01",
            "patch":{"opens":{"openedAt":1766311260000_i64}}}));
        assert_eq!(r.dismissals, vec![dismiss_all("t01", "visited")]);

        let mut waiting = thread("t02", "running", "2026-12-21T10:00:00Z");
        waiting["pendingRuntimeRequest"] = json!({"id":"q1","kind":"user_input"});
        s.apply(&json!({"kind":"thread.updated","location":"active","thread": waiting}));
        let r = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t02",
            "patch":{"pendingRuntimeRequest":null}}));
        assert_eq!(r.dismissals, vec![dismiss_kinds("t02", &["waiting", "review"], "resolved")]);

        s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t03",
            "patch":{"status":"completed","latestRunId":"r1"}}));
        let r = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t03",
            "patch":{"status":"running","latestRunId":"r2"}}));
        assert_eq!(r.dismissals, vec![dismiss_kinds("t03", &["completed", "failed"], "restarted")]);

        let r = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"t04",
            "patch":{"settledOverride":"settled"}}));
        assert_eq!(r.dismissals, vec![dismiss_all("t04", "settled")]);

        let r = s.apply(&json!({"kind":"thread.removed","location":"active","threadId":"t05"}));
        assert_eq!(r.dismissals, vec![dismiss_all("t05", "removed")]);
    }

    #[test]
    fn reconnect_suppresses_already_visited_and_dismisses_offline_resolutions() {
        let mut t_wait = thread("t_wait", "running", "2026-12-21T10:00:00Z");
        t_wait["pendingRuntimeRequest"] = json!({"id":"q1","kind":"user_input"});
        let t_gone = thread("t_gone", "running", "2026-12-21T10:00:00Z");
        let t_read = thread("t_read", "running", "2026-12-21T10:00:00Z");
        let t_fail = thread("t_fail", "running", "2026-12-21T10:00:00Z");
        let mut s = synced_store(vec![t_wait, t_gone, t_read, t_fail]);
        s.begin_subscription();

        let t_wait_next = thread("t_wait", "running", "2026-12-21T10:02:00Z");
        let mut t_read_next = thread("t_read", "completed", "2026-12-21T10:02:00Z");
        t_read_next["latestRunCompletedAt"] = json!("2026-12-21T10:01:00Z");
        t_read_next["lastVisitedAt"] = json!("2026-12-21T10:01:05Z");
        let mut t_fail_next = thread("t_fail", "failed", "2026-12-21T10:02:00Z");
        t_fail_next["latestRunCompletedAt"] = json!("2026-12-21T10:01:00Z");
        t_fail_next["lastVisitedAt"] = json!("2026-12-21T10:01:10Z");
        let r = s.apply(&json!({"kind":"snapshot","snapshot":{"projects":[{"id":"p1","title":"Repo"}],
            "threads":[t_wait_next, t_read_next, t_fail_next]}}));
        assert!(r.events.is_empty(), "already-visited completion/failure must stay quiet: {:?}", r.events);
        assert!(r.dismissals.contains(&dismiss_all("t_gone", "removed")));
        assert!(r.dismissals.contains(&dismiss_kinds("t_wait", &["waiting", "review"], "resolved")));
    }

    #[test]
    fn subagent_pending_request_surfaces_on_parent_and_clears_when_resolved() {
        let parent = thread("parent", "running", "2026-12-21T10:00:00Z");
        let mut s = synced_store(vec![parent]);
        let mut sub = thread("sub1", "running", "2026-12-21T10:00:01Z");
        sub["lineage"] = json!({"parentThreadId":"parent","relationshipToParent":"subagent","rootThreadId":"parent"});
        sub["pendingRuntimeRequest"] = json!({"id":"ap1","kind":"command"});
        let r = s.apply(&json!({"kind":"thread.updated","location":"active","thread": sub}));
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0].thread_id, "parent");
        assert_eq!(r.events[0].kind, "review");
        assert_eq!(r.events[0].attention_key.as_deref(), Some("approval:sub:sub1:ap1"));
        let rows = s.summaries(None);
        assert_eq!(rows.len(), 1, "subagent stays hidden from summaries");
        assert_eq!(rows[0].id, "parent");
        assert!(rows[0].waiting && rows[0].needs_review);
        assert_eq!(rows[0].attention_key.as_deref(), Some("approval:sub:sub1:ap1"));

        let r_clear = s.apply(&json!({"kind":"thread.patched","location":"active","threadId":"sub1",
            "patch":{"pendingRuntimeRequest":null}}));
        assert_eq!(r_clear.dismissals, vec![dismiss_kinds("parent", &["waiting", "review"], "resolved")]);
        assert!(!s.summaries(None)[0].waiting);
    }
}
