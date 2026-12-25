//! Start a resident daemon at login, for T3 Code.
//!
//! Hooks start the daemon for Claude Code and Codex, but a provider inside T3 without
//! hooks never fires anything, so nothing would ever start one for it. The login item
//! runs `agent-presence daemon --resident`, which idles on a file read every few seconds
//! until T3 runs, holds no Discord connection while there is nothing to show, and exits
//! on its own once T3 support is switched off.
//!
//! macOS gets a LaunchAgent and Linux an XDG autostart entry. Windows has no way to
//! start a console binary at login without flashing a window, so there the daemon a
//! hook started simply stays up for as long as T3 runs.

use anyhow::{Context, Result};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Installed,
    AlreadyInstalled,
    Removed,
    NotInstalled,
    Unsupported,
}

#[cfg(target_os = "macos")]
const LABEL: &str = "io.github.jx-grxf.agent-presence";

fn entry_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(
            crate::config::home()
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::config::home().join(".config"));
        Some(base.join("autostart").join("agent-presence.desktop"))
    }
    #[cfg(windows)]
    {
        None
    }
}

pub fn is_installed() -> bool {
    entry_path().is_some_and(|p| p.exists())
}

pub fn install() -> Result<Outcome> {
    let Some(path) = entry_path() else {
        return Ok(Outcome::Unsupported);
    };
    let exe = crate::install::stable_exe_path()?;
    let body = entry_body(&exe);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == body) && is_loaded() {
        return Ok(Outcome::AlreadyInstalled);
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, &body).with_context(|| format!("writing {}", path.display()))?;
    start_now(&path, &exe);
    Ok(Outcome::Installed)
}

pub fn remove() -> Result<Outcome> {
    let Some(path) = entry_path() else {
        return Ok(Outcome::Unsupported);
    };
    if !path.exists() {
        return Ok(Outcome::NotInstalled);
    }
    stop_now();
    std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    Ok(Outcome::Removed)
}

#[cfg(target_os = "macos")]
fn entry_body(exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>daemon</string>
		<string>--resident</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Background</string>
	<key>LowPriorityIO</key>
	<true/>
	<key>StandardOutPath</key>
	<string>/dev/null</string>
	<key>StandardErrorPath</key>
	<string>/dev/null</string>
</dict>
</plist>
"#,
        xml_escape(exe)
    )
}

#[cfg(target_os = "macos")]
fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn entry_body(exe: &str) -> String {
    // Exec takes its own quoting rules; a quoted path survives spaces.
    let quoted = format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""));
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=agent-presence\n\
         Comment=Discord Rich Presence for coding agents in T3 Code\n\
         Exec={quoted} daemon --resident\n\
         NoDisplay=true\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(windows)]
fn entry_body(_exe: &str) -> String {
    String::new()
}

#[cfg(target_os = "macos")]
fn domain() -> String {
    extern "C" {
        fn getuid() -> u32;
    }
    format!("gui/{}", unsafe { getuid() })
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("launchctl")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
fn is_loaded() -> bool {
    launchctl(&["print", &format!("{}/{LABEL}", domain())])
}

#[cfg(not(target_os = "macos"))]
fn is_loaded() -> bool {
    true
}

/// Start the resident daemon again after an update, the way the login item would.
/// Returns false when there is none, and an ordinary daemon is the right one to start.
pub fn restart(exe: &std::path::Path) -> bool {
    // The login item runs in the default home, so it is not the daemon of an isolated one.
    if !is_installed() || std::env::var_os("AGENT_PRESENCE_HOME").is_some() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = exe;
        launchctl(&["kickstart", "-k", &format!("{}/{LABEL}", domain())])
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::daemon::spawn_detached_with(exe, true).is_ok()
    }
}

/// Load the entry so the daemon runs now, not only after the next login.
#[cfg(target_os = "macos")]
fn start_now(path: &std::path::Path, _exe: &str) {
    // A previous version of the entry has to go first, or bootstrap refuses the new one.
    launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
    launchctl(&["bootstrap", &domain(), &path.to_string_lossy()]);
}

#[cfg(all(unix, not(target_os = "macos")))]
fn start_now(_path: &std::path::Path, exe: &str) {
    let _ = crate::daemon::spawn_detached_with(std::path::Path::new(exe), true);
}

#[cfg(windows)]
fn start_now(_path: &std::path::Path, _exe: &str) {}

#[cfg(target_os = "macos")]
fn stop_now() {
    launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
}

/// A resident daemon notices T3 support going off and exits on its own.
#[cfg(not(target_os = "macos"))]
fn stop_now() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_entry_runs_a_resident_daemon_of_this_binary() {
        let body = entry_body("/opt/homebrew/bin/agent-presence");
        assert!(body.contains("/opt/homebrew/bin/agent-presence"));
        assert!(body.contains("daemon"));
        assert!(body.contains("--resident"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_path_with_markup_cannot_break_the_plist() {
        let body = entry_body("/Users/a&b/<bin>/agent-presence");
        assert!(body.contains("/Users/a&amp;b/&lt;bin&gt;/agent-presence"));
    }
}
