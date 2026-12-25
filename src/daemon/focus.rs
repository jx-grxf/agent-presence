//! Which terminal window is in front, so the card follows the window you are looking at.
//!
//! Terminals expose their state over AppleScript, but not uniformly: Terminal.app and
//! iTerm2 hand out the tty of the focused tab, Ghostty does not — it only exposes the
//! working directory. So the hint is one of two shapes and the registry matches on
//! whichever it gets.
//!
//! Only macOS is implemented. Everywhere else this returns `None` and the daemon falls
//! back to its last-active policy, which is also what happens when the user denies the
//! Automation permission macOS asks for on first use.

/// How the focused window identifies itself.
// Nothing constructs these off macOS yet; the registry still matches against them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusHint {
    /// Device path of the focused tab's terminal, e.g. `/dev/ttys004`.
    Tty(String),
    /// Working directory of the focused tab. Coarser: two sessions in one repo tie.
    Cwd(String),
    /// T3 Code is in front. It does not say which thread is open, so this matches every
    /// session running inside T3.
    T3,
}

impl FocusHint {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn parse(line: &str) -> Option<Self> {
        let (kind, value) = line.trim().split_once('\t')?;
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        match kind {
            "tty" => Some(Self::Tty(value.to_string())),
            "cwd" => Some(Self::Cwd(normalize_cwd(value))),
            _ => None,
        }
    }
}

/// Trailing slashes and `file://` prefixes vary between terminals; strip both so the
/// hint compares equal to the `cwd` the agent reported.
pub fn normalize_cwd(raw: &str) -> String {
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    raw.trim_end_matches('/').to_string()
}

/// Bundle identifier prefix of the T3 Code desktop app, release and beta alike.
#[cfg(target_os = "macos")]
const T3_BUNDLE_PREFIX: &str = "com.t3tools.t3code";

/// Ask the frontmost terminal what it is showing. Dropping the future kills whatever
/// process it is waiting for.
#[cfg(target_os = "macos")]
pub async fn focused_target() -> Option<FocusHint> {
    // `lsappinfo` reads the frontmost app from Launch Services without an Automation
    // grant, which is what T3 would otherwise cost: an Electron app answers AppleScript
    // only after a second permission prompt.
    let front = frontmost_bundle_id().await?;
    if front.starts_with(T3_BUNDLE_PREFIX) {
        return Some(FocusHint::T3);
    }
    let (kind, script) = terminal_query(&front)?;
    let value = capture("osascript", &["-e", script]).await?;
    FocusHint::parse(&format!("{kind}\t{value}"))
}

/// How to ask a terminal for its focused tab, by bundle identifier.
///
/// One script per app: AppleScript needs an app's dictionary to compile a script that
/// mentions it, so a single script for all of them failed wherever one was missing.
#[cfg(target_os = "macos")]
fn terminal_query(bundle_id: &str) -> Option<(&'static str, &'static str)> {
    Some(match bundle_id {
        "com.mitchellh.ghostty" => (
            "cwd",
            r#"tell application "Ghostty" to get working directory of focused terminal of selected tab of front window"#,
        ),
        "com.googlecode.iterm2" => (
            "tty",
            r#"tell application "iTerm2" to get tty of current session of current window"#,
        ),
        "com.apple.Terminal" => (
            "tty",
            r#"tell application "Terminal" to get tty of selected tab of front window"#,
        ),
        _ => return None,
    })
}

/// Run a command and return what it printed, or `None` if it failed.
#[cfg(target_os = "macos")]
async fn capture(program: &str, args: &[&str]) -> Option<String> {
    let out = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        // Denied Automation permission lands here. Degrading to last-active is the
        // right answer, so this stays at debug level rather than nagging every tick.
        tracing::debug!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "macos")]
async fn frontmost_bundle_id() -> Option<String> {
    let front = capture("lsappinfo", &["front"]).await?;
    let asn = front.trim();
    if asn.is_empty() {
        return None;
    }
    parse_bundle_id(&capture("lsappinfo", &["info", "-only", "bundleid", asn]).await?)
}

/// `"CFBundleIdentifier"="com.t3tools.t3code"` or `bundleID="..."`, depending on the
/// macOS release — take whatever sits in the last pair of quotes on the matching line.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_bundle_id(output: &str) -> Option<String> {
    let line = output
        .lines()
        .find(|l| l.contains("bundleID=") || l.contains("CFBundleIdentifier"))?;
    let value = line.rsplit('=').next()?.trim().trim_matches('"');
    (!value.is_empty() && value != "[ NULL ]").then(|| value.to_string())
}

#[cfg(not(target_os = "macos"))]
pub async fn focused_target() -> Option<FocusHint> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_hint_shapes() {
        assert_eq!(
            FocusHint::parse("tty\t/dev/ttys004\n"),
            Some(FocusHint::Tty("/dev/ttys004".into()))
        );
        assert_eq!(
            FocusHint::parse("cwd\t/a/repo/\n"),
            Some(FocusHint::Cwd("/a/repo".into())),
            "trailing slash must be normalized away"
        );
    }

    #[test]
    fn reads_the_bundle_id_in_both_lsappinfo_shapes() {
        assert_eq!(
            parse_bundle_id("    bundleID=\"com.t3tools.t3code\"\n"),
            Some("com.t3tools.t3code".into())
        );
        assert_eq!(
            parse_bundle_id("\"CFBundleIdentifier\"=\"com.mitchellh.ghostty\"\n"),
            Some("com.mitchellh.ghostty".into())
        );
        assert_eq!(parse_bundle_id("    bundleID=[ NULL ]\n"), None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_query_that_times_out_leaves_no_process_behind() {
        use std::time::{Duration, Instant};

        let pid_file = std::env::temp_dir().join(format!("ap-focus-{}", std::process::id()));
        let script = format!("echo $$ > '{}'; exec sleep 60", pid_file.display());
        let args = ["-c", script.as_str()];
        let query = capture("sh", &args);
        assert!(tokio::time::timeout(Duration::from_secs(2), query)
            .await
            .is_err());

        let pid = std::fs::read_to_string(&pid_file).expect("the query started");
        let _ = std::fs::remove_file(&pid_file);
        let alive = || {
            std::process::Command::new("ps")
                .args(["-p", pid.trim()])
                .output()
                .is_ok_and(|out| out.status.success())
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive(), "the timed-out query is still running");
    }

    /// Terminal.app is on every Mac, so its script has to compile on every Mac.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_terminal_script_compiles_without_other_terminals() {
        let (_, script) = terminal_query("com.apple.Terminal").unwrap();
        let compiled = std::env::temp_dir().join(format!("ap-{}.scpt", std::process::id()));
        let out = std::process::Command::new("osacompile")
            .args(["-e", script, "-o"])
            .arg(&compiled)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&compiled);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(terminal_query("com.hnc.Discord").is_none());
    }

    #[test]
    fn no_terminal_in_front_yields_no_hint() {
        assert_eq!(FocusHint::parse(""), None);
        assert_eq!(FocusHint::parse("cwd\t"), None);
    }
}
