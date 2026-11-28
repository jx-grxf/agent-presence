//! T3 Code: a desktop app that runs Claude Code, Codex and a handful of other agents.
//!
//! Claude Code and Codex inside T3 still fire our hooks, and T3 hands them the thread id
//! in `T3CODE_THREAD_ID`, so those sessions need nothing from here except a title. The
//! other providers (Antigravity, OpenCode, Cursor, ...) have no hooks at all; the only
//! place that knows they are working is T3's own server. So the daemon asks it.
//!
//! The server is local and wants a bearer token. `t3 auth session issue` mints one with
//! the read-only `orchestration:read` scope — it can list threads and nothing else — and
//! we keep it in the config directory, readable by the user alone.

use crate::config;
use crate::event::{Activity, Provider};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A thread T3 reports as busy, reduced to what the card can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    pub provider: Provider,
    pub activity: Activity,
    pub model: Option<String>,
    /// The worktree when the thread has one, the project root otherwise. Feeds the same
    /// privacy filter as a hook's `cwd`.
    pub cwd: Option<String>,
    pub title: Option<String>,
}

/// T3's data directory, honouring the override T3 itself honours.
pub fn home() -> PathBuf {
    match std::env::var_os("T3CODE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => config::home().join(".t3"),
    }
}

/// Whether T3 Code has ever run on this machine.
pub fn is_installed() -> bool {
    home().join("userdata").is_dir()
}

/// The `t3` launcher T3 installs, which runs the CLI bundled with the app.
fn cli() -> Option<PathBuf> {
    let bin = home().join("bin");
    ["t3", "t3.cmd", "t3.exe"]
        .into_iter()
        .map(|name| bin.join(name))
        .find(|path| path.is_file())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
}

#[derive(Deserialize)]
struct RuntimeFile {
    pid: u32,
    host: String,
    port: u16,
}

/// The server T3 is running right now, if any.
///
/// T3 leaves `server-runtime.json` behind when it quits, so the recorded pid has to be
/// alive too; otherwise every poll would try a port nothing listens on.
pub fn running_server() -> Option<Server> {
    let text = std::fs::read_to_string(home().join("userdata").join("server-runtime.json")).ok()?;
    let runtime: RuntimeFile = serde_json::from_str(&text).ok()?;
    if !pid_alive(runtime.pid) {
        return None;
    }
    // Only ever talk to this machine. A server bound to 0.0.0.0 for remote access is
    // still reachable on loopback, and the token must not travel anywhere else.
    let host = match runtime.host.as_str() {
        "127.0.0.1" | "::1" | "localhost" => runtime.host,
        _ => "127.0.0.1".to_string(),
    };
    Some(Server {
        host,
        port: runtime.port,
    })
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // Signal 0 checks existence without delivering anything. EPERM still means alive.
    let alive = unsafe { kill(pid, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(1)
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    // The port probe fails fast on a dead server, which is all this guards against.
    true
}

// ---------------------------------------------------------------------------
// Switching support on and off
// ---------------------------------------------------------------------------

/// What turning T3 support on did, for the caller to report.
pub struct Enabled {
    pub autostart: crate::autostart::Outcome,
    /// Why no token could be minted yet. Not fatal: the daemon tries again later.
    pub token_error: Option<String>,
}

/// Set up everything T3 support needs: the login item and a read-only token. Blocking.
pub fn switch_on() -> Result<Enabled> {
    let autostart = crate::autostart::install()?;
    let token_error = match stored_token() {
        Some(_) => None,
        None => mint_token().err().map(|e| format!("{e:#}")),
    };
    Ok(Enabled {
        autostart,
        token_error,
    })
}

/// Undo `switch_on`: remove the login item, revoke and delete the token. Blocking.
pub fn switch_off() -> Result<crate::autostart::Outcome> {
    forget_token();
    crate::autostart::remove()
}

// ---------------------------------------------------------------------------
// Token
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct StoredToken {
    token: String,
    session_id: String,
}

fn token_path() -> PathBuf {
    config::config_dir().join("t3-token.json")
}

/// How long a minted token lives. Re-minted automatically on a 401, so this only bounds
/// how long a leaked copy would stay useful.
const TOKEN_TTL: &str = "90d";
const TOKEN_LABEL: &str = "agent-presence";

pub fn stored_token() -> Option<String> {
    let text = std::fs::read_to_string(token_path()).ok()?;
    serde_json::from_str::<StoredToken>(&text)
        .ok()
        .map(|t| t.token)
}

/// Mint a read-only token through the T3 CLI and store it. Blocking.
pub fn mint_token() -> Result<String> {
    let cli = cli().context("T3 Code's `t3` command was not found")?;
    let out = std::process::Command::new(&cli)
        .args([
            "auth",
            "session",
            "issue",
            "--scope",
            "orchestration:read",
            "--ttl",
            TOKEN_TTL,
            "--label",
            TOKEN_LABEL,
            "--json",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("running {}", cli.display()))?;
    if !out.status.success() {
        bail!(
            "t3 auth session issue failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Issued {
        token: String,
        session_id: String,
    }
    let issued: Issued =
        serde_json::from_slice(&out.stdout).context("unexpected output from t3 auth")?;
    let stored = StoredToken {
        token: issued.token,
        session_id: issued.session_id,
    };
    write_private(&token_path(), &serde_json::to_vec(&stored)?)?;
    Ok(stored.token)
}

/// Revoke the stored token on the T3 side and delete it here. Blocking.
///
/// Deleting is the part that matters, so it happens even when T3 is gone and the revoke
/// cannot run; the session then simply expires on its own.
pub fn forget_token() {
    let path = token_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    if let (Ok(stored), Some(cli)) = (serde_json::from_str::<StoredToken>(&text), cli()) {
        let _ = std::process::Command::new(cli)
            .args(["auth", "session", "revoke", &stored.session_id])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = std::fs::remove_file(path);
}

/// Drop a token the server refused, without asking T3 to revoke what it no longer knows.
pub fn discard_token() {
    let _ = std::fs::remove_file(token_path());
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        use std::io::Write;
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Fetching threads
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum FetchError {
    /// The token expired or was revoked. Mint a new one.
    Unauthorized,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for FetchError {
    fn from(e: anyhow::Error) -> Self {
        FetchError::Other(e)
    }
}

impl From<std::io::Error> for FetchError {
    fn from(e: std::io::Error) -> Self {
        FetchError::Other(e.into())
    }
}

const FETCH_TIMEOUT: Duration = Duration::from_secs(3);
/// The snapshot of every thread runs to a few hundred kilobytes. Anything far beyond
/// that is not T3 talking.
const MAX_BODY: usize = 32 * 1024 * 1024;

/// Ask the server which threads are busy right now.
pub async fn fetch_threads(server: &Server, token: &str) -> Result<Vec<Thread>, FetchError> {
    let body = tokio::time::timeout(FETCH_TIMEOUT, get_shell(server, token))
        .await
        .map_err(|_| {
            FetchError::Other(anyhow::anyhow!(
                "T3 did not answer within {FETCH_TIMEOUT:?}"
            ))
        })??;
    let drivers = instance_drivers();
    Ok(parse_shell(&body, &drivers)?)
}

async fn get_shell(server: &Server, token: &str) -> Result<Vec<u8>, FetchError> {
    let mut stream = tokio::net::TcpStream::connect((server.host.as_str(), server.port)).await?;
    let request = format!(
        "GET /api/orchestration/shell?omitOlderSettled=true&omitIdleSubagents=true HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Authorization: Bearer {token}\r\n\
         x-t3-orchestration-protocol: 2\r\n\
         Accept: application/json\r\n\
         Connection: close\r\n\r\n",
        server.host, server.port
    );
    stream.write_all(request.as_bytes()).await?;
    let mut raw = Vec::new();
    (&mut stream)
        .take(MAX_BODY as u64 + 64 * 1024)
        .read_to_end(&mut raw)
        .await?;
    let (status, body) = split_response(&raw)?;
    match status {
        200 => Ok(body),
        401 | 403 => Err(FetchError::Unauthorized),
        other => Err(anyhow::anyhow!("T3 answered HTTP {other}").into()),
    }
}

/// Status code and decoded body of a complete HTTP/1.1 response.
fn split_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("incomplete HTTP response")?;
    let head = std::str::from_utf8(&raw[..head_end]).context("non-UTF-8 HTTP headers")?;
    let body = &raw[head_end + 4..];
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("malformed HTTP status line")?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .context("truncated chunk header")?;
        let size_text = std::str::from_utf8(&data[..line_end])?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).context("bad chunk size")?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 || out.len() + size > MAX_BODY {
            bail!("truncated or oversized chunk");
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

#[derive(Deserialize)]
struct Shell {
    #[serde(default)]
    threads: Vec<RawThread>,
    #[serde(default)]
    projects: Vec<RawProject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    id: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    provider_instance_id: Option<String>,
    #[serde(default)]
    model_selection: Option<RawModel>,
    #[serde(default)]
    worktree_path: Option<String>,
    status: String,
    #[serde(default)]
    blocked_on_thread_wait: bool,
    #[serde(default)]
    pending_runtime_request: Option<RawRequest>,
}

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
struct RawRequest {
    #[serde(default)]
    kind: Option<String>,
    /// False for questions the run keeps working past. Absent on older servers.
    #[serde(default)]
    blocking: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProject {
    id: String,
    #[serde(default)]
    workspace_root: Option<String>,
}

fn parse_shell(body: &[u8], drivers: &HashMap<String, String>) -> Result<Vec<Thread>> {
    let shell: Shell = serde_json::from_slice(body).context("unexpected T3 snapshot shape")?;
    let roots: HashMap<&str, &str> = shell
        .projects
        .iter()
        .filter_map(|p| Some((p.id.as_str(), p.workspace_root.as_deref()?)))
        .collect();

    Ok(shell
        .threads
        .into_iter()
        .filter_map(|t| {
            let activity = activity_of(&t)?;
            let instance = t.provider_instance_id.as_deref().unwrap_or_default();
            let driver = drivers
                .get(instance)
                .map(String::as_str)
                .unwrap_or(instance);
            let cwd = t.worktree_path.clone().or_else(|| {
                t.project_id
                    .as_deref()
                    .and_then(|id| roots.get(id))
                    .map(|root| root.to_string())
            });
            Some(Thread {
                provider: Provider::from_t3_driver(driver),
                activity,
                model: t.model_selection.and_then(|m| m.model),
                cwd,
                title: t.title.filter(|title| !title.trim().is_empty()),
                id: t.id,
            })
        })
        .collect())
}

/// What a thread is doing, or `None` when it is not doing anything.
fn activity_of(thread: &RawThread) -> Option<Activity> {
    let waiting_on_user = thread
        .pending_runtime_request
        .as_ref()
        .filter(|r| r.blocking != Some(false));
    match thread.status.as_str() {
        "preparing" | "queued" | "starting" => Some(Activity::Starting),
        "running" | "waiting" => Some(match waiting_on_user {
            Some(r) if r.kind.as_deref() == Some("user_input") => Activity::AwaitingInput,
            Some(_) => Activity::AwaitingApproval,
            None if thread.blocked_on_thread_wait => Activity::Delegating,
            None => Activity::Working,
        }),
        _ => None,
    }
}

/// Instance id → driver, for instances the user added under their own name, such as a
/// second Claude account. The built-in instances are named after their driver.
fn instance_drivers() -> HashMap<String, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Settings {
        #[serde(default)]
        provider_instances: HashMap<String, Instance>,
    }
    #[derive(Deserialize)]
    struct Instance {
        #[serde(default)]
        driver: Option<String>,
    }
    let Ok(text) = std::fs::read_to_string(home().join("userdata").join("settings.json")) else {
        return HashMap::new();
    };
    serde_json::from_str::<Settings>(&text)
        .map(|s| {
            s.provider_instances
                .into_iter()
                .filter_map(|(id, i)| Some((id, i.driver?)))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &str = r#"{
        "schemaVersion": 2,
        "threads": [
            {"id": "a", "projectId": "p1", "title": "Fix the parser",
             "providerInstanceId": "antigravity",
             "modelSelection": {"instanceId": "antigravity", "model": "gemini-4-neon"},
             "worktreePath": null, "status": "running", "pendingRuntimeRequest": null},
            {"id": "b", "projectId": "p1", "title": "Idle one",
             "providerInstanceId": "codex", "status": "completed",
             "pendingRuntimeRequest": null},
            {"id": "c", "projectId": "p2", "title": "",
             "providerInstanceId": "claude_work", "worktreePath": "/wt/c",
             "status": "waiting",
             "pendingRuntimeRequest": {"id": "r", "kind": "user_input", "blocking": true}},
            {"id": "d", "projectId": "p1", "providerInstanceId": "newdriver",
             "status": "running", "blockedOnThreadWait": true,
             "pendingRuntimeRequest": {"id": "r", "kind": "user_input", "blocking": false}}
        ],
        "projects": [
            {"id": "p1", "workspaceRoot": "/repo/one"},
            {"id": "p2", "workspaceRoot": "/repo/two"}
        ]
    }"#;

    fn parsed() -> Vec<Thread> {
        let drivers = HashMap::from([("claude_work".to_string(), "claudeAgent".to_string())]);
        parse_shell(SNAPSHOT.as_bytes(), &drivers).unwrap()
    }

    #[test]
    fn only_busy_threads_survive() {
        let ids: Vec<_> = parsed().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, ["a", "c", "d"]);
    }

    #[test]
    fn a_running_thread_carries_provider_model_and_project() {
        let a = &parsed()[0];
        assert_eq!(a.provider, Provider::Antigravity);
        assert_eq!(a.activity, Activity::Working);
        assert_eq!(a.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(a.cwd.as_deref(), Some("/repo/one"));
        assert_eq!(a.title.as_deref(), Some("Fix the parser"));
    }

    #[test]
    fn custom_instances_resolve_to_their_driver_and_worktree() {
        let c = &parsed()[1];
        assert_eq!(c.provider, Provider::Claude);
        assert_eq!(
            c.cwd.as_deref(),
            Some("/wt/c"),
            "a worktree beats the project root"
        );
        assert_eq!(c.activity, Activity::AwaitingInput);
        assert_eq!(c.title, None, "an empty title is no title");
    }

    #[test]
    fn a_question_the_run_works_past_is_not_waiting() {
        let d = &parsed()[2];
        assert_eq!(d.provider, Provider::Other);
        assert_eq!(d.activity, Activity::Delegating);
    }

    #[test]
    fn unknown_fields_and_future_statuses_are_tolerated() {
        let body = br#"{"threads":[{"id":"x","status":"rolled_back","extra":1}],"later":true}"#;
        assert!(parse_shell(body, &HashMap::new()).unwrap().is_empty());
    }

    #[test]
    fn decodes_content_length_and_chunked_responses() {
        let plain = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(split_response(plain).unwrap(), (200, b"{}".to_vec()));

        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=y\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(
            split_response(chunked).unwrap(),
            (200, br#"{"a":1}"#.to_vec())
        );

        let refused = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n";
        assert_eq!(split_response(refused).unwrap().0, 401);
    }

    #[test]
    fn a_truncated_chunk_is_an_error_not_a_panic() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nshort";
        assert!(split_response(raw).is_err());
    }
}
