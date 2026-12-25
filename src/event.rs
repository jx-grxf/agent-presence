//! One event model for both agents.
//!
//! Claude Code and Codex both deliver a single JSON object on stdin and agree on the
//! core field names (`session_id`, `cwd`, `model`, `hook_event_name`, `tool_name`,
//! `tool_input`), so one parser covers both. They differ only in a few event names,
//! which `EventKind::parse` reconciles.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
        }
    }
}

/// Who does the work in a session: one of the agents whose hooks we install, or a
/// provider that only T3 Code can tell us about, because it has no hooks of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    Antigravity,
    OpenCode,
    Cursor,
    Grok,
    Kiro,
    Pi,
    /// A T3 driver this build does not know yet. Shown without a badge.
    Other,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::Claude => Agent::Claude.label(),
            Provider::Codex => Agent::Codex.label(),
            Provider::Antigravity => "Antigravity",
            Provider::OpenCode => "OpenCode",
            Provider::Cursor => "Cursor",
            Provider::Grok => "Grok",
            Provider::Kiro => "Kiro",
            Provider::Pi => "Pi",
            Provider::Other => "Agent",
        }
    }

    /// Art-asset key uploaded to the Discord application, if there is one.
    pub fn asset_key(self) -> Option<&'static str> {
        Some(match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Antigravity => "antigravity",
            Provider::OpenCode => "opencode",
            Provider::Cursor => "cursor",
            Provider::Grok => "grok",
            Provider::Kiro => "kiro",
            Provider::Pi | Provider::Other => return None,
        })
    }

    /// Map a T3 provider driver (`claudeAgent`, `antigravity`, ...) to a provider.
    pub fn from_t3_driver(driver: &str) -> Self {
        match driver {
            "claudeAgent" => Provider::Claude,
            "codex" => Provider::Codex,
            "antigravity" => Provider::Antigravity,
            "opencode" => Provider::OpenCode,
            "cursor" => Provider::Cursor,
            "grok" => Provider::Grok,
            "kiro" => Provider::Kiro,
            "pi" => Provider::Pi,
            _ => Provider::Other,
        }
    }
}

impl From<Agent> for Provider {
    fn from(agent: Agent) -> Self {
        match agent {
            Agent::Claude => Provider::Claude,
            Agent::Codex => Provider::Codex,
        }
    }
}

impl std::str::FromStr for Agent {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Ok(Agent::Claude),
            "codex" => Ok(Agent::Codex),
            other => anyhow::bail!("unknown agent {other:?} (expected 'claude' or 'codex')"),
        }
    }
}

/// What the agent is doing, already collapsed to the handful of states worth showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    Starting,
    Thinking,
    Editing,
    RunningCommands,
    Reading,
    Researching,
    Delegating,
    /// Calling a tool of an MCP server. Which one stays off the card: server names can
    /// give away a client or an employer.
    UsingTools,
    Compacting,
    AwaitingApproval,
    /// The agent asked the user a question and is waiting for the answer.
    AwaitingInput,
    /// Busy, without saying on what. All T3 reports for providers that have no hooks.
    Working,
    Idle,
}

impl Activity {
    pub fn verb(self) -> &'static str {
        match self {
            Activity::Starting => "Starting up",
            Activity::Thinking => "Thinking",
            Activity::Editing => "Editing code",
            Activity::RunningCommands => "Running commands",
            Activity::Reading => "Reading code",
            Activity::Researching => "Researching",
            Activity::Delegating => "Delegating to subagents",
            Activity::UsingTools => "Using tools",
            Activity::Compacting => "Compacting context",
            Activity::AwaitingApproval => "Waiting for approval",
            Activity::AwaitingInput => "Waiting for input",
            Activity::Working => "Working",
            Activity::Idle => "Idle",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    SessionStart,
    Activity(Activity),
    SessionEnd,
    /// A hook we install but do not act on. Kept so the daemon can still refresh the
    /// session's last-seen timestamp.
    Ignored,
}

/// A normalized event, ready to send to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEvent {
    pub agent: Agent,
    pub session_id: String,
    pub kind: EventKind,
    /// Absolute path of the session's working directory. The daemon applies the
    /// privacy filter — this is never sent to Discord as-is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the current tool is acting on (file name, command). Only surfaced at
    /// `detail = "full"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Controlling terminal of the agent process, e.g. `/dev/ttys004`. Neither agent
    /// reports this, so the hook fills it in from its own process — see `hook.rs`. Used
    /// only to match the session against the focused terminal window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<String>,
    /// The T3 Code thread this session belongs to, when the agent runs inside T3. T3 puts
    /// it in the agent's environment, so the hook reads it from there — see `hook.rs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3_thread: Option<String>,
}

impl HookEvent {
    pub fn parse(agent: Agent, raw: &serde_json::Value) -> anyhow::Result<Self> {
        let event_name = raw["hook_event_name"].as_str().unwrap_or_default();
        let tool_name = raw["tool_name"].as_str().unwrap_or_default();

        let kind = match event_name {
            "SessionStart" => EventKind::SessionStart,
            "SessionEnd" => EventKind::SessionEnd,
            "UserPromptSubmit" => EventKind::Activity(Activity::Thinking),
            // Only the first of them fires for a turn that ran to its end.
            "Stop" | "StopFailure" | "Interrupt" => EventKind::Activity(Activity::Idle),
            "PreToolUse" => EventKind::Activity(classify_tool(tool_name)),
            // Codex names this event directly; Claude Code routes it through Notification.
            "PermissionRequest" => EventKind::Activity(match classify_tool(tool_name) {
                Activity::AwaitingInput => Activity::AwaitingInput,
                _ => Activity::AwaitingApproval,
            }),
            // Subscribed only for tools that wait for the user, who has now answered.
            "PostToolUse" => EventKind::Activity(Activity::Thinking),
            "Notification" => match raw["notification_type"].as_str() {
                Some("permission_prompt") => EventKind::Activity(Activity::AwaitingApproval),
                Some("elicitation_dialog") => EventKind::Activity(Activity::AwaitingInput),
                Some("idle_prompt") => EventKind::Activity(Activity::Idle),
                _ => EventKind::Ignored,
            },
            "SubagentStart" => EventKind::Activity(Activity::Delegating),
            // The subagent is done, so the parent is back to reasoning about its result.
            // Without this the card stayed on "Delegating" until the next tool call.
            "SubagentStop" => EventKind::Activity(Activity::Thinking),
            // Compaction can take a while and produces no tool events, so the card would
            // otherwise sit on whatever came before it.
            "PreCompact" => EventKind::Activity(Activity::Compacting),
            "PostCompact" => EventKind::Activity(Activity::Thinking),
            _ => EventKind::Ignored,
        };

        let session_id = raw["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            // Codex omits session_id on some events; fall back to the cwd so those
            // still land on the right session instead of spawning a phantom one.
            .or_else(|| raw["cwd"].as_str().map(|c| format!("cwd:{c}")))
            .ok_or_else(|| anyhow::anyhow!("event has neither session_id nor cwd"))?;

        Ok(Self {
            agent,
            session_id,
            kind,
            cwd: raw["cwd"].as_str().map(str::to_owned),
            model: raw["model"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            target: extract_target(tool_name, &raw["tool_input"]),
            tty: None,
            t3_thread: None,
        })
    }
}

fn classify_tool(tool_name: &str) -> Activity {
    match tool_name {
        "Edit" | "Write" | "NotebookEdit" | "MultiEdit" | "apply_patch" => Activity::Editing,
        "Bash" | "BashOutput" | "PowerShell" | "shell" | "local_shell" => Activity::RunningCommands,
        "Read" | "Grep" | "Glob" | "read_file" | "LSP" => Activity::Reading,
        "WebSearch" | "WebFetch" | "web_search" => Activity::Researching,
        "Task" | "Agent" | "Workflow" | "spawn_agent" => Activity::Delegating,
        "AskUserQuestion" => Activity::AwaitingInput,
        "ExitPlanMode" => Activity::AwaitingApproval,
        _ if tool_name.starts_with("mcp__") => Activity::UsingTools,
        _ => Activity::Thinking,
    }
}

/// Pull a short human-readable target out of the tool input.
///
/// Every branch is an allowlist, and deliberately so. Tool inputs carry arbitrary
/// secrets — an API key in `STRIPE_KEY=… deploy`, credentials inside a
/// `postgres://user:pass@host` string, a client's name in an absolute path — and
/// whatever comes back here is published to Discord verbatim at `detail = "full"`.
/// So each branch reduces its input to a shape that *cannot* carry a secret instead
/// of trying to recognize secrets in free-form text, which never holds up.
fn extract_target(tool_name: &str, input: &serde_json::Value) -> Option<String> {
    let label = match tool_name {
        "Bash" | "PowerShell" | "shell" | "local_shell" => {
            command_label(input["command"].as_str()?)?
        }
        "WebFetch" => host_of(input["url"].as_str()?)?,
        // A search query is prose the user never meant to publish, and it has no safe
        // reduction — there is no "harmless part" of it. The card just says
        // "Researching".
        "WebSearch" | "web_search" => return None,
        _ => file_label(
            input["file_path"]
                .as_str()
                .or_else(|| input["path"].as_str())?,
        )?,
    };
    let label = label.trim();
    (!label.is_empty()).then(|| label.chars().take(60).collect())
}

/// `/Users/me/clients/acme/billing.rs` → `billing.rs`.
///
/// This branch is reached for *any* tool we do not recognise, MCP servers included, so
/// it cannot assume the value is really a path. A field named `path` on some third-party
/// tool may hold anything at all, and whatever survives here is published verbatim. So
/// the value has to look like a path before its last segment is taken — it needs a
/// separator or a file extension — and that segment has to be a plain name.
fn file_label(raw: &str) -> Option<String> {
    let looks_like_a_path = raw.contains('/') || raw.contains('\\') || raw.contains('.');
    if !looks_like_a_path {
        return None;
    }
    // Only the file name — never the full path, which would leak directory structure
    // even before the privacy filter runs.
    let name = std::path::Path::new(raw).file_name()?.to_str()?;
    plain_word_of_len(name, 60).map(str::to_owned)
}

/// Programs whose first argument is a fixed vocabulary, so it names an action. Anywhere
/// else it is data: `ssh prod-db`, `cd acme-corp`, `echo hunter2`.
const HAS_SUBCOMMANDS: &[&str] = &[
    "brew",
    "cargo",
    "docker",
    "dotnet",
    "gh",
    "git",
    "go",
    "kubectl",
    "npm",
    "pip",
    "swift",
    "terraform",
    "uv",
];

/// `git push origin main 2>&1 | tail -3` → `git push`.
///
/// Only the program and, for a few known ones, its subcommand survive. Arguments are
/// dropped wholesale: they are where the tokens, hosts, paths and connection strings
/// live, and `git push` is what is worth reading on the card anyway.
fn command_label(command: &str) -> Option<String> {
    let words = leading_words(command.lines().next()?)?;
    let mut words = words.iter().map(String::as_str);

    // Through `file_name`, so `./scripts/deploy.sh` cannot carry the directories above it.
    let program = plain_word(std::path::Path::new(words.next()?).file_name()?.to_str()?)?;
    let subcommand = words
        .next()
        .filter(|_| HAS_SUBCOMMANDS.contains(&program))
        .and_then(plain_word);
    Some(match subcommand {
        Some(subcommand) => format!("{program} {subcommand}"),
        None => program.to_string(),
    })
}

/// The program and its first argument, without the `KEY=value` assignments in front.
///
/// Those are a common way to hand a secret to a single command, and a quoted one can
/// contain spaces, so the words are split the way a shell does it. `None` when a quote
/// never closes, because then there is no telling where the secret ends.
fn leading_words(line: &str) -> Option<Vec<String>> {
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = line.chars();
    loop {
        let c = chars.next();
        match (c, quote) {
            (None, Some(_)) => return None,
            (Some(c), Some(q)) if c == q => quote = None,
            (Some('\\'), q) if q != Some('\'') => word.extend(chars.next()),
            (Some(c), Some(_)) => word.push(c),
            (Some(c @ ('"' | '\'')), None) => quote = Some(c),
            (Some(c), None) if !c.is_whitespace() => word.push(c),
            // The end of a word, or of the line.
            (_, None) => {
                let assignment = words.is_empty() && word.contains('=');
                if !word.is_empty() && !assignment {
                    words.push(std::mem::take(&mut word));
                }
                word.clear();
                if c.is_none() || words.len() == 2 {
                    return Some(words);
                }
            }
        }
    }
}

/// A bare word: letters, digits, `.`, `-`, `_`. Anything else — a path, a flag, a URL, an
/// assignment, a shell operator, a redirect — is not something we are willing to publish.
fn plain_word(word: &str) -> Option<&str> {
    plain_word_of_len(word, 24)
}

fn plain_word_of_len(word: &str, max: usize) -> Option<&str> {
    let plain = !word.is_empty()
        && word.len() <= max
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    plain.then_some(word)
}

/// `https://user:tok@api.example.com:8443/v1/x?key=…` → `api.example.com`.
///
/// The path and query are where one-time tokens and presigned signatures live, and the
/// userinfo is credentials outright, so only the host survives.
fn host_of(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split(':').next()?;

    let plain = !host.is_empty()
        && host.len() <= 40
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    plain.then(|| host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(agent: Agent, json: &str) -> HookEvent {
        HookEvent::parse(agent, &serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn parses_claude_pretooluse_edit() {
        let e = parse(
            Agent::Claude,
            r#"{"hook_event_name":"PreToolUse","session_id":"s1","cwd":"/a/b",
                "model":"claude-opus-4-8","tool_name":"Edit",
                "tool_input":{"file_path":"/a/b/src/main.rs"}}"#,
        );
        assert_eq!(e.kind, EventKind::Activity(Activity::Editing));
        assert_eq!(
            e.target.as_deref(),
            Some("main.rs"),
            "must reduce to the file name only"
        );
        assert_eq!(e.session_id, "s1");
    }

    #[test]
    fn parses_codex_shell_the_same_way() {
        let e = parse(
            Agent::Codex,
            r#"{"hook_event_name":"PreToolUse","session_id":"s2","cwd":"/a",
                "tool_name":"shell","tool_input":{"command":"cargo test\nsecond line"}}"#,
        );
        assert_eq!(e.kind, EventKind::Activity(Activity::RunningCommands));
        assert_eq!(
            e.target.as_deref(),
            Some("cargo test"),
            "only the first line"
        );
    }

    fn activity(event: &str, tool: &str) -> EventKind {
        let json = format!(
            r#"{{"hook_event_name":"{event}","session_id":"s","tool_name":"{tool}","tool_input":{{}}}}"#
        );
        parse(Agent::Claude, &json).kind
    }

    #[test]
    fn a_turn_that_was_cut_short_is_over() {
        for event in ["Stop", "StopFailure", "Interrupt"] {
            assert_eq!(
                activity(event, ""),
                EventKind::Activity(Activity::Idle),
                "{event}"
            );
        }
    }

    #[test]
    fn waiting_for_the_user_is_not_thinking() {
        for (event, tool, expected) in [
            ("PreToolUse", "AskUserQuestion", Activity::AwaitingInput),
            (
                "PermissionRequest",
                "AskUserQuestion",
                Activity::AwaitingInput,
            ),
            ("PostToolUse", "AskUserQuestion", Activity::Thinking),
            ("PreToolUse", "ExitPlanMode", Activity::AwaitingApproval),
            ("PermissionRequest", "Bash", Activity::AwaitingApproval),
            ("PreToolUse", "mcp__acme__search", Activity::UsingTools),
        ] {
            assert_eq!(
                activity(event, tool),
                EventKind::Activity(expected),
                "{event} {tool}"
            );
        }
        assert!(!Activity::UsingTools.verb().contains("acme"));
    }

    #[test]
    fn command_labels_carry_no_data() {
        for (command, label) in [
            (
                r#"DB_PASSWORD="correct horse battery" ./deploy.sh"#,
                Some("deploy.sh"),
            ),
            (r"TOKEN='a b' KEY=c\ d cargo test", Some("cargo test")),
            (r#"TOKEN="never closed ./deploy.sh"#, None),
            ("cd acme-corp", Some("cd")),
            ("ssh prod-db", Some("ssh")),
            ("echo hunter2", Some("echo")),
            ("git push origin main", Some("git push")),
        ] {
            assert_eq!(command_label(command).as_deref(), label, "{command}");
        }
    }

    /// Everything below is a thing that used to reach Discord verbatim. The assertion
    /// that matters in each case is the `!contains` one — the exact surviving label is
    /// cosmetic, the absence of the secret is not.
    #[test]
    fn command_labels_drop_every_argument() {
        let cases = [
            ("git push origin main 2>&1 | tail -3", Some("git push")),
            ("cargo test --all-features", Some("cargo test")),
            ("npm run build", Some("npm run")),
            // The leak vectors.
            ("STRIPE_KEY=sk_live_9f2 ./deploy.sh", Some("deploy.sh")),
            (
                "curl -H \"Authorization: Bearer tok_x\" https://api.acme.io",
                Some("curl"),
            ),
            ("cat /Users/me/clients/acme/.env", Some("cat")),
            (
                "psql postgres://admin:hunter2@prod-db.internal/app",
                Some("psql"),
            ),
            ("ssh deploy@10.13.7.2", Some("ssh")),
            ("gh api /repos/acme-corp/private-thing", Some("gh api")),
            // Nothing publishable left once the assignment is stepped over.
            ("AWS_SECRET_ACCESS_KEY=wJalr", None),
            // Not a plain program name, so we decline rather than guess.
            ("(cd ~/clients/acme && make)", None),
        ];
        for (command, expected) in cases {
            let label = command_label(command);
            assert_eq!(label.as_deref(), expected, "command: {command}");
            if let Some(label) = &label {
                let leaked = [
                    "sk_live", "tok_x", "hunter2", "acme", "10.13", "wJalr", "clients",
                ]
                .into_iter()
                .find(|secret| label.contains(secret));
                assert_eq!(leaked, None, "leaked from: {command}");
            }
        }
    }

    #[test]
    fn web_fetch_keeps_only_the_host() {
        assert_eq!(
            host_of("https://user:tok_x@api.example.com:8443/v1/keys?token=abc#f").as_deref(),
            Some("api.example.com"),
        );
        assert_eq!(host_of("http://LOCALHOST/x").as_deref(), Some("localhost"));
        assert_eq!(host_of("not a url").as_deref(), None);
    }

    #[test]
    fn web_search_query_is_never_published() {
        let e = parse(
            Agent::Claude,
            r#"{"hook_event_name":"PreToolUse","session_id":"s","tool_name":"WebSearch",
                "tool_input":{"query":"how to fix the acme corp payroll bug"}}"#,
        );
        assert_eq!(e.kind, EventKind::Activity(Activity::Researching));
        assert_eq!(e.target, None);
    }

    #[test]
    fn maps_both_approval_shapes() {
        let claude = parse(
            Agent::Claude,
            r#"{"hook_event_name":"Notification","notification_type":"permission_prompt","session_id":"s"}"#,
        );
        let codex = parse(
            Agent::Codex,
            r#"{"hook_event_name":"PermissionRequest","session_id":"s"}"#,
        );
        assert_eq!(claude.kind, EventKind::Activity(Activity::AwaitingApproval));
        assert_eq!(codex.kind, claude.kind);
    }

    #[test]
    fn unknown_events_are_ignored_not_errors() {
        // Both agents keep adding events; one we do not model must be a no-op, never an
        // error, because an erroring hook is one the user has to notice.
        let e = parse(
            Agent::Claude,
            r#"{"hook_event_name":"WorktreeCreate","session_id":"s"}"#,
        );
        assert_eq!(e.kind, EventKind::Ignored);
    }

    #[test]
    fn compaction_is_its_own_activity() {
        let e = parse(
            Agent::Claude,
            r#"{"hook_event_name":"PreCompact","session_id":"s"}"#,
        );
        assert_eq!(e.kind, EventKind::Activity(Activity::Compacting));
    }

    #[test]
    fn a_finished_subagent_returns_to_thinking() {
        let e = parse(
            Agent::Codex,
            r#"{"hook_event_name":"SubagentStop","session_id":"s"}"#,
        );
        assert_eq!(
            e.kind,
            EventKind::Activity(Activity::Thinking),
            "the card must not stay on Delegating after the subagent is done"
        );
    }

    #[test]
    fn an_mcp_path_field_must_look_like_a_path() {
        // The fallback branch is reached for every unrecognised tool, so a `path` field
        // holding something that is not a path must be declined, not published.
        assert_eq!(file_label("/repo/src/main.rs").as_deref(), Some("main.rs"));
        assert_eq!(file_label("notes.md").as_deref(), Some("notes.md"));
        assert_eq!(
            file_label("sk_live_9f2xxxxxxxx"),
            None,
            "no separator, no dot"
        );
        assert_eq!(
            file_label("a deploy key"),
            None,
            "spaces are not a file name"
        );
    }

    #[test]
    fn falls_back_to_cwd_when_session_id_missing() {
        let e = parse(
            Agent::Codex,
            r#"{"hook_event_name":"Stop","cwd":"/some/repo"}"#,
        );
        assert_eq!(e.session_id, "cwd:/some/repo");
    }

    #[test]
    fn unknown_tools_do_not_panic() {
        let e = parse(
            Agent::Claude,
            r#"{"hook_event_name":"PreToolUse","session_id":"s","tool_name":"mcp__railway__deploy","tool_input":{}}"#,
        );
        assert_eq!(e.kind, EventKind::Activity(Activity::UsingTools));
        assert_eq!(e.target, None);
    }
}
