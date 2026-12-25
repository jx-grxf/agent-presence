//! Two daemons racing for the lock, run as real processes.
//!
//! The bug this covers was not reproducible in-process: the lock was the *existence* of
//! the pid file and the owner was its *contents*, so the loser had to catch the winner in
//! the window between creating the file and writing to it. That window is microseconds
//! wide, which is exactly how far apart two hooks from the same turn start their daemons.
//!
//! Both survivors bound the same control socket, and `Listener::bind` unlinks whatever it
//! finds — so the second daemon silently stole every event from the first, and the two of
//! them cleared each other's card.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Somewhere for this test's config, pid file and control socket to live, so it cannot
/// collide with the developer's own running daemon.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ap-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("config.toml"),
            "enabled = false\nfollow_focus = false\nupdate_check = false\n",
        )
        .expect("isolated config");
        Self(dir)
    }

    fn spawn_daemon(&self) -> Child {
        let mut daemon = Command::new(env!("CARGO_BIN_EXE_agent-presence"));
        daemon.arg("daemon");
        self.spawn(daemon)
    }

    /// A daemon that may hold only `limit` descriptors, which is how it runs out of them
    /// without the test having to open hundreds.
    #[cfg(unix)]
    fn spawn_daemon_with_descriptors(&self, limit: u32) -> Child {
        let mut daemon = Command::new("sh");
        daemon.args([
            "-c",
            &format!("ulimit -n {limit}; exec \"$0\" daemon"),
            env!("CARGO_BIN_EXE_agent-presence"),
        ]);
        self.spawn(daemon)
    }

    fn spawn(&self, mut daemon: Command) -> Child {
        daemon
            .env("AGENT_PRESENCE_HOME", &self.0)
            // Never reach the T3 Code of whoever runs the tests.
            .env("T3CODE_HOME", std::path::Path::new(&self.0).join("t3"))
            .env_remove("T3CODE_THREAD_ID")
            // No Discord on CI, and a failed connect is a debug-level non-event.
            .env("AGENT_PRESENCE_LOG", "agent_presence=warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn daemon")
    }

    #[cfg(unix)]
    fn socket(&self) -> PathBuf {
        self.0.join("control.sock")
    }

    /// Run a command against this sandbox and return what it printed.
    #[cfg(unix)]
    fn run(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-presence"))
            .args(args)
            .env("AGENT_PRESENCE_HOME", &self.0)
            .env("T3CODE_HOME", self.0.join("t3"))
            .output()
            .expect("run command");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Report a tool call of the session `id`, as Claude Code would.
    #[cfg(unix)]
    fn hook(&self, id: &str) {
        use std::io::Write;

        let mut hook = Command::new(env!("CARGO_BIN_EXE_agent-presence"))
            .args(["hook", "--agent", "claude"])
            .env("AGENT_PRESENCE_HOME", &self.0)
            .env("T3CODE_HOME", self.0.join("t3"))
            .env_remove("T3CODE_THREAD_ID")
            .stdin(Stdio::piped())
            .spawn()
            .expect("run hook");
        let payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": id,
            "cwd": self.0.join(id),
            "tool_name": "Read",
        });
        hook.stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        assert!(hook.wait().unwrap().success());
    }

    /// Poll `sessions` until the daemon answers it, or give up.
    #[cfg(unix)]
    fn answers(&self) -> bool {
        let deadline = Instant::now() + SETTLE;
        while Instant::now() < deadline {
            if self.run(&["sessions"]).contains("no live sessions") {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How long a spawned daemon gets to reach the lock and make its decision.
///
/// Generous on purpose. These are unoptimised binaries, several start at once, and the
/// whole suite may be running in parallel on a loaded machine — a fixed sleep short
/// enough to keep the test snappy was really measuring process startup, and reported a
/// working lock as broken whenever the page cache was cold.
const SETTLE: Duration = Duration::from_secs(15);

fn alive(children: &mut [Child]) -> usize {
    let mut count = 0;
    for child in children.iter_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            count += 1;
        }
    }
    count
}

/// Poll until exactly `expected` of them are left, or give up and report what there is.
///
/// Returning the count rather than asserting keeps the failure message at the call site,
/// where it can say what the number means.
fn settle_to(children: &mut [Child], expected: usize) -> usize {
    let deadline = Instant::now() + SETTLE;
    loop {
        let count = alive(children);
        if count == expected || Instant::now() >= deadline {
            return count;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Block until a daemon in this sandbox has actually taken the lock.
///
/// Waiting on the artefact rather than on the clock: the pid file gains a pid only once
/// `flock` has succeeded, so its arrival is the signal, and a slow machine just waits
/// longer instead of failing.
fn wait_until_locked(sandbox: &Sandbox, child: &mut Child) {
    let path = sandbox.0.join("daemon.pid");
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        let claimed = std::fs::read_to_string(&path)
            .ok()
            .is_some_and(|s| s.trim().parse::<u32>().ok() == Some(child.id()));
        if claimed {
            return;
        }
        if let Some(status) = child.try_wait().expect("poll daemon") {
            panic!(
                "daemon {} exited before claiming {}: {status}",
                child.id(),
                path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    reap(std::slice::from_mut(child));
    panic!("no daemon claimed {} within {SETTLE:?}", path.display());
}

fn reap(children: &mut [Child]) {
    for child in children.iter_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn only_one_daemon_survives_a_racing_start() {
    let sandbox = Sandbox::new("race");

    // Started back to back with no synchronisation, which is how a burst of hook events
    // starts them. Eight, so a rare interleaving still shows up.
    let mut children: Vec<Child> = (0..8).map(|_| sandbox.spawn_daemon()).collect();
    let survivors = settle_to(&mut children, 1);
    reap(&mut children);

    assert_eq!(
        survivors, 1,
        "exactly one daemon may hold the lock; {survivors} were still running"
    );
}

/// The exact window the old lock lost, reproduced without having to win a race.
///
/// It made the file's *existence* the lock and its *contents* the owner, so between
/// `create_new` returning and the pid being written there was a moment where the file
/// existed but named nobody. A second daemon reading it there concluded the lock was
/// stale, deleted it, and claimed one of its own.
///
/// Emptying the file by hand puts a live holder into exactly that state. `flock` does not
/// care what the file says — the kernel holds the lock as long as the fd is open — so the
/// newcomer must still be turned away.
#[cfg(unix)]
#[test]
fn an_empty_pid_file_does_not_hand_the_lock_to_a_newcomer() {
    let sandbox = Sandbox::new("window");

    let mut holder = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut holder);

    std::fs::write(sandbox.0.join("daemon.pid"), b"").expect("empty the pid file");

    let mut newcomer = sandbox.spawn_daemon();
    let exited = settle_to(std::slice::from_mut(&mut newcomer), 0) == 0;
    let holder_alive = alive(std::slice::from_mut(&mut holder));
    reap(std::slice::from_mut(&mut holder));
    reap(std::slice::from_mut(&mut newcomer));

    assert!(
        exited,
        "a live holder with an unwritten pid file still owns the lock"
    );
    assert_eq!(holder_alive, 1, "the holder must not have been displaced");
}

#[test]
fn the_lock_is_released_when_the_holder_is_killed() {
    let sandbox = Sandbox::new("kill");

    let mut first = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut first);

    // SIGKILL, so no Drop runs and the pid file is left behind. A successor must still be
    // able to start — this is the case the old stale-file heuristic existed to handle,
    // and the one `flock` gets right for free.
    first.kill().unwrap();
    first.wait().unwrap();

    let mut second = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut second);
    let running = alive(std::slice::from_mut(&mut second));
    reap(std::slice::from_mut(&mut second));

    assert_eq!(running, 1, "a killed holder must not lock the daemon out");
}

#[test]
fn a_second_daemon_gives_up_promptly() {
    let sandbox = Sandbox::new("loser");

    let mut holder = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut holder);

    let mut loser = sandbox.spawn_daemon();
    let exited = settle_to(std::slice::from_mut(&mut loser), 0) == 0;
    let status = loser.try_wait().expect("poll second daemon");
    reap(std::slice::from_mut(&mut loser));
    reap(std::slice::from_mut(&mut holder));

    assert!(exited, "the second daemon must exit within {SETTLE:?}");
    assert!(
        !status.expect("second daemon exited").success(),
        "the loser must exit with an error rather than run alongside the holder"
    );
}

#[test]
fn an_abandoned_empty_pid_file_can_be_reclaimed() {
    let sandbox = Sandbox::new("empty");
    std::fs::write(sandbox.0.join("daemon.pid"), b"").unwrap();
    let mut daemon = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut daemon);
    reap(std::slice::from_mut(&mut daemon));
}

#[cfg(windows)]
#[test]
fn a_live_lock_cannot_be_deleted_or_overwritten() {
    let sandbox = Sandbox::new("protected");
    let mut holder = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut holder);
    let path = sandbox.0.join("daemon.pid");
    let write = std::fs::write(&path, b"");
    let delete = std::fs::remove_file(&path);
    reap(std::slice::from_mut(&mut holder));
    assert!(write.is_err(), "a live PID file must reject writers");
    assert!(delete.is_err(), "a live PID file must reject deletion");
}

/// A daemon that ran out of descriptors once used to stop listening for good. It kept the
/// lock, so no hook could start a replacement, and the card stayed dark until a reboot.
#[cfg(unix)]
#[test]
fn running_out_of_descriptors_does_not_silence_the_daemon() {
    let sandbox = Sandbox::new("fds");
    let mut daemon = sandbox.spawn_daemon_with_descriptors(24);
    wait_until_locked(&sandbox, &mut daemon);
    let answered_before = sandbox.answers();

    let held: Vec<_> = (0..40)
        .filter_map(|_| std::os::unix::net::UnixStream::connect(sandbox.socket()).ok())
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    let log = std::fs::read_to_string(sandbox.0.join("agent-presence.log")).unwrap_or_default();
    drop(held);

    let answered_after = sandbox.answers();
    reap(std::slice::from_mut(&mut daemon));

    assert!(answered_before, "the daemon must answer to begin with");
    assert!(
        log.contains("accept failed"),
        "the test never exhausted the descriptors: {log}"
    );
    assert!(answered_after, "the daemon must listen again once it can");
}

/// The socket lives in the temp directory, which the system cleans up on its own.
#[cfg(unix)]
#[test]
fn a_deleted_control_socket_comes_back() {
    let sandbox = Sandbox::new("unlinked");
    let mut daemon = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut daemon);
    let answered_before = sandbox.answers();

    std::fs::remove_file(sandbox.socket()).expect("delete the socket");
    let answered_after = sandbox.answers();
    reap(std::slice::from_mut(&mut daemon));

    assert!(answered_before, "the daemon must answer to begin with");
    assert!(answered_after, "the daemon must put its socket back");
}

/// `status` used to look only at the pid, and called a deaf daemon healthy.
#[cfg(unix)]
#[test]
fn a_daemon_that_does_not_answer_is_reported_as_such() {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;

    let sandbox = Sandbox::new("deaf");
    let path = sandbox.0.join("daemon.pid");
    std::fs::write(&path, std::process::id().to_string()).unwrap();

    // A pid nobody holds the lock for belongs to some other process by now.
    let abandoned = sandbox.run(&["status"]);
    assert!(abandoned.contains("not running"), "{abandoned}");
    assert!(sandbox.run(&["stop"]).contains("no daemon running"));

    // Alive and locked, but not listening: this test process stands in for the daemon.
    let lock = std::fs::File::open(&path).unwrap();
    assert_eq!(unsafe { flock(lock.as_raw_fd(), LOCK_EX) }, 0);
    for command in ["status", "sessions"] {
        let output = sandbox.run(&[command]);
        assert!(output.contains("not answering"), "{command}: {output}");
    }
}

#[cfg(unix)]
#[test]
fn restart_replaces_the_daemon() {
    let sandbox = Sandbox::new("restart");
    let mut daemon = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut daemon);
    sandbox.answers();
    let output = sandbox.run(&["restart"]);
    let replaced = settle_to(std::slice::from_mut(&mut daemon), 0) == 0;
    reap(std::slice::from_mut(&mut daemon));
    sandbox.run(&["stop"]);
    assert!(replaced && output.contains("daemon running"), "{output}");
}

/// Just enough of Discord to accept a card.
#[cfg(unix)]
mod fake_discord {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::{Duration, Instant};

    pub fn accept(listener: &UnixListener, within: Duration) -> Option<UnixStream> {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if let Ok((stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                return Some(stream);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// Read one frame and answer it, returning what it said.
    pub fn answer(stream: &mut UnixStream, reply: &str) -> String {
        let mut header = [0u8; 8];
        stream.read_exact(&mut header).unwrap();
        let mut body = vec![0u8; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
        stream.read_exact(&mut body).unwrap();

        let mut frame = 1u32.to_le_bytes().to_vec();
        frame.extend((reply.len() as u32).to_le_bytes());
        frame.extend(reply.as_bytes());
        stream.write_all(&frame).unwrap();
        String::from_utf8(body).unwrap()
    }
}

/// The card used to stay gone after a Discord restart until the agent did something new,
/// because an unchanged card is not sent again.
#[cfg(unix)]
#[test]
fn an_unchanged_card_comes_back_after_discord_restarts() {
    use std::os::unix::net::UnixListener;

    let sandbox = Sandbox::new("discord");
    std::fs::write(
        sandbox.0.join("config.toml"),
        "follow_focus = false\nupdate_check = false\n",
    )
    .unwrap();
    let endpoint = sandbox.0.join("discord-ipc-0");
    let discord = UnixListener::bind(&endpoint).unwrap();

    let mut daemon = Command::new(env!("CARGO_BIN_EXE_agent-presence"));
    daemon.arg("daemon").env("XDG_RUNTIME_DIR", &sandbox.0);
    let mut daemon = sandbox.spawn(daemon);
    wait_until_locked(&sandbox, &mut daemon);
    sandbox.answers();
    sandbox.hook("alpha");

    let card = |listener: &UnixListener| {
        let mut stream = fake_discord::accept(listener, SETTLE)?;
        fake_discord::answer(&mut stream, r#"{"evt":"READY"}"#);
        let sent = fake_discord::answer(&mut stream, "{}");
        Some((stream, sent))
    };
    let before = card(&discord);
    let had_card = before.is_some();
    // The successor is in place before the old one hangs up. With a gap in between, the
    // daemon would go on to the next candidate: the Discord of whoever runs the tests.
    let successor = sandbox.0.join("restarted");
    let restarted = UnixListener::bind(&successor).unwrap();
    std::fs::rename(&successor, &endpoint).unwrap();
    drop(before);
    drop(discord);
    let after = card(&restarted);
    reap(std::slice::from_mut(&mut daemon));

    assert!(had_card, "the card must be up before the restart");
    let (_, sent) = after.expect("the daemon must notice that Discord restarted");
    assert!(sent.contains("Claude Code"), "{sent}");
}

/// A signal that arrived while a tick was busy was lost, and `stop` gave up.
#[cfg(target_os = "macos")]
#[test]
fn a_stop_during_a_focus_query_is_not_lost() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new("signal");
    std::fs::write(sandbox.0.join("config.toml"), "update_check = false\n").unwrap();
    // The query only runs while the card is on. This stands in for Discord and never
    // answers, so nothing reaches the real one.
    let _discord = std::os::unix::net::UnixListener::bind(sandbox.0.join("discord-ipc-0")).unwrap();
    let marker = sandbox.0.join("querying");
    let query = sandbox.0.join("lsappinfo");
    std::fs::write(
        &query,
        format!("#!/bin/sh\n: > '{}'\nexec sleep 0.6\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&query, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path = format!("{}:{}", sandbox.0.display(), std::env::var("PATH").unwrap());
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_agent-presence"));
    daemon
        .arg("daemon")
        .env("PATH", path)
        .env("XDG_RUNTIME_DIR", &sandbox.0);
    let mut daemon = sandbox.spawn(daemon);
    wait_until_locked(&sandbox, &mut daemon);
    sandbox.answers();
    // Two sessions, because with one there is nothing to choose and no query.
    sandbox.hook("alpha");
    sandbox.hook("beta");

    let deadline = Instant::now() + SETTLE;
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let queried = marker.exists();
    let _ = Command::new("kill").arg(daemon.id().to_string()).status();
    let stopped = settle_to(std::slice::from_mut(&mut daemon), 0) == 0;
    reap(std::slice::from_mut(&mut daemon));

    assert!(queried, "the daemon never asked for the focused window");
    assert!(stopped, "the signal was lost");
}

/// Exercise the public commands against a real daemon, including both agent parsers.
#[test]
fn sessions_and_card_switches_work_without_restarting_the_daemon() {
    use std::io::Write;

    let sandbox = Sandbox::new("controls");
    let mut daemon = sandbox.spawn_daemon();
    wait_until_locked(&sandbox, &mut daemon);
    // Always reap the daemon, even when an assertion below fails.
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            reap(std::slice::from_mut(&mut self.0));
        }
    }
    let _daemon = Running(daemon);
    let command = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-presence"))
            .args(args)
            .env("AGENT_PRESENCE_HOME", &sandbox.0)
            // Never reach the T3 Code of whoever runs the tests.
            .env("T3CODE_HOME", std::path::Path::new(&sandbox.0).join("t3"))
            .env_remove("T3CODE_THREAD_ID")
            .output()
            .expect("run command");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let wait_for = |expected: &str| {
        let deadline = Instant::now() + SETTLE;
        loop {
            let output = command(&["sessions"]);
            if output.contains(expected) {
                return output;
            }
            assert!(
                Instant::now() < deadline,
                "sessions missing {expected:?}: {output}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    wait_for("no live sessions");
    let hook = |agent: &str, id: &str, event: &str| {
        let payload = serde_json::json!({
            "hook_event_name": event,
            "session_id": id,
            "cwd": sandbox.0.join(id),
            "tool_name": "Read",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-presence"))
            .args(["hook", "--agent", agent])
            .env("AGENT_PRESENCE_HOME", &sandbox.0)
            // Never reach the T3 Code of whoever runs the tests.
            .env("T3CODE_HOME", std::path::Path::new(&sandbox.0).join("t3"))
            .env_remove("T3CODE_THREAD_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty(), "hooks must keep stdout empty");
    };
    let sessions = [
        ("claude", "alpha"),
        ("claude", "beta"),
        ("codex", "gamma"),
        ("codex", "delta"),
    ];
    for (agent, id) in sessions {
        hook(agent, id, "SessionStart");
    }
    let output = wait_for("delta");
    for (_, id) in sessions {
        assert!(output.contains(id), "missing session {id}: {output}");
    }
    command(&["on"]);
    let deadline = Instant::now() + SETTLE;
    let incumbent = loop {
        let output = command(&["sessions"]);
        if !output.contains("switched off") {
            if let Some(line) = output.lines().find(|line| line.contains('▸')) {
                break line.to_owned();
            }
        }
        assert!(Instant::now() < deadline, "on was not picked up: {output}");
        std::thread::sleep(Duration::from_millis(100));
    };
    for _ in 0..3 {
        for (agent, id) in sessions {
            hook(agent, id, "PreToolUse");
        }
        std::thread::sleep(Duration::from_secs(2));
        let output = command(&["sessions"]);
        let marked: Vec<_> = output.lines().filter(|line| line.contains('▸')).collect();
        assert_eq!(marked.len(), 1, "exactly one session must be selected");
        // Activity can change; the selected project must not.
        let primary = sessions
            .iter()
            .find(|(_, id)| incumbent.contains(id))
            .unwrap()
            .1;
        assert!(
            marked[0].contains(primary),
            "busy sessions changed selection: {output}"
        );
    }
    command(&["off"]);
    wait_for("switched off");
    assert_eq!(
        std::fs::read_to_string(sandbox.0.join("daemon.pid")).unwrap(),
        _daemon.0.id().to_string()
    );
    for (agent, id) in sessions {
        hook(agent, id, "SessionEnd");
    }
    wait_for("no live sessions");
}
