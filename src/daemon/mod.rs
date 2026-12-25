//! Long-lived process that owns the Discord connection.
//!
//! Exists because Discord permits one activity per connected application while a user
//! runs several agent sessions at once, and because `SET_ACTIVITY` is rate limited
//! (roughly 5 updates per 20s). Hooks fire far faster than that during a busy turn, so
//! updates are coalesced onto a tick instead of being sent one-per-event.

pub mod focus;
pub mod presence;
pub mod registry;

use crate::config::{self, Config};
use crate::discord::{self, DiscordClient};
use crate::event::HookEvent;
use crate::ipc;
use anyhow::{Context, Result};
use registry::Registry;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Minimum spacing between `SET_ACTIVITY` calls. Comfortably inside Discord's limit.
const TICK: Duration = Duration::from_secs(2);
/// How long to keep running with no sessions before exiting, so an idle machine does
/// not carry a stray process forever.
const SHUTDOWN_AFTER_IDLE: Duration = Duration::from_secs(90);
/// Ceiling on the focused-window query, so a stalled terminal cannot stall the tick.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(800);
/// How long to wait for Discord to take the card down before exiting anyway.
const CLEAR_TIMEOUT: Duration = Duration::from_secs(3);

/// How often to ask T3 for its threads while its server runs. Each answer also keeps
/// the sessions built from it alive, so this has to stay well under the switch margin.
const T3_POLL: Duration = Duration::from_secs(4);
/// How often to look for a T3 server that is not running. One small file read.
const T3_IDLE_POLL: Duration = Duration::from_secs(10);
/// Minimum spacing between two attempts to mint a T3 token, so a server that refuses
/// every token cannot make us spawn its CLI on every poll.
const T3_MINT_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// How many failed polls in a row mean T3 is gone. Its pid file can outlive it, and on
/// Windows the pid is not even checked.
const T3_GIVE_UP: u32 = 3;
/// How often to see whether the daily update check is due.
const UPDATE_TIMER: Duration = Duration::from_secs(60 * 60);
/// How often a resident daemon that found another daemon in charge tries again.
const RESIDENT_RETRY: Duration = Duration::from_secs(30);

/// Pause after a failed accept. The usual cause is running out of descriptors, which
/// passes, and retrying in a tight loop would only add to the load.
const ACCEPT_RETRY: Duration = Duration::from_millis(500);
/// How often to check that the control socket is still where the hooks look for it.
const SOCKET_CHECK: Duration = Duration::from_secs(5);

/// What reaches the event loop from a control connection or the T3 watcher.
enum Incoming {
    Event(HookEvent),
    /// Whether T3's server is up, and the busy threads it reported. `None` when the
    /// poll failed, which leaves the sessions as they were.
    T3 {
        running: bool,
        threads: Option<Vec<crate::t3::Thread>>,
    },
    /// A query, with the channel to answer it on. Handled in the loop because that is
    /// where the registry lives.
    Sessions(tokio::sync::oneshot::Sender<ipc::SessionsReply>),
}

/// Read one control connection to the end, forwarding what it carries to the event loop.
async fn serve<S>(stream: S, tx: mpsc::Sender<Incoming>) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        // A bare event is what a hook from an older build sends. The binaries upgrade
        // together but the daemon outlives the upgrade, so both shapes have to work.
        let request = match serde_json::from_str::<ipc::Request>(&line) {
            Ok(r) => r,
            Err(envelope_error) => match serde_json::from_str::<HookEvent>(&line) {
                Ok(event) => ipc::Request::Event {
                    event: Box::new(event),
                },
                Err(_) => {
                    tracing::warn!("unparseable control message: {envelope_error}");
                    continue;
                }
            },
        };

        match request {
            ipc::Request::Event { event } => {
                if tx.send(Incoming::Event(*event)).await.is_err() {
                    return Ok(());
                }
            }
            ipc::Request::Sessions => {
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                if tx.send(Incoming::Sessions(reply_tx)).await.is_err() {
                    return Ok(());
                }
                let reply = reply_rx.await.context("event loop dropped the query")?;
                let mut body = serde_json::to_vec(&reply)?;
                body.push(b'\n');
                writer.write_all(&body).await?;
                writer.flush().await?;
            }
        }
    }
    Ok(())
}

/// Accept control connections for as long as the daemon lives.
///
/// This must never give up. The process would stay alive and keep the single-instance
/// lock, so no hook could start a replacement and the card would stay dark.
async fn listen(
    mut listener: ipc::Listener,
    socket: std::path::PathBuf,
    tx: mpsc::Sender<Incoming>,
) {
    let mut check = tokio::time::interval(SOCKET_CHECK);
    let mut failing = false;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    failing = false;
                    let tx = tx.clone();
                    // One connection may carry several lines; a slow client must not
                    // hold up the next hook, so each is handled independently.
                    tokio::spawn(async move {
                        if let Err(e) = serve(stream, tx).await {
                            tracing::debug!("control connection ended: {e:#}");
                        }
                    });
                }
                Err(e) => {
                    if !failing {
                        tracing::error!("control socket accept failed, retrying: {e:#}");
                        failing = true;
                    }
                    tokio::time::sleep(ACCEPT_RETRY).await;
                }
            },
            _ = check.tick() => {
                if !listener.is_reachable() {
                    match ipc::Listener::bind(&socket).await {
                        Ok(rebound) => {
                            tracing::warn!("control socket was gone, bound it again");
                            listener = rebound;
                        }
                        Err(e) => tracing::error!("could not bind the control socket again: {e:#}"),
                    }
                }
            }
        }
    }
}

/// The config as the daemon sees it: reloaded when the file changes, with the privacy
/// globs compiled once rather than on every tick.
struct LiveConfig {
    config: Config,
    hidden: globset::GlobSet,
    stamp: Option<std::time::SystemTime>,
}

impl LiveConfig {
    fn load() -> Self {
        let config = Config::load();
        Self {
            hidden: config.hidden_matcher(),
            config,
            stamp: file_stamp(),
        }
    }

    /// Pick up hand edits and `agent-presence config` without a restart. One `stat` per
    /// tick; the file is only read when its mtime actually moved.
    ///
    /// A changed `client_id` needs no handling here: it rides along on every presence
    /// update, and the task that owns the connection reconnects when it sees a new one.
    fn reload_if_changed(&mut self) {
        let stamp = file_stamp();
        if stamp == self.stamp {
            return;
        }
        self.stamp = stamp;
        // Half-saved or mistyped: the last good config is closer to what the user wants
        // than the defaults, which would switch a hidden card back on.
        match Config::try_load() {
            Ok(config) => {
                self.hidden = config.hidden_matcher();
                self.config = config;
                tracing::info!("config reloaded");
            }
            Err(e) => tracing::warn!("keeping the previous config: {e:#}"),
        }
    }
}

fn file_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(config::config_path())
        .and_then(|m| m.modified())
        .ok()
}

/// `resident` is the instance the login item starts: it stays up with no session as long
/// as T3 support is on, so a provider without hooks can still light the card up.
pub async fn run(resident: bool) -> Result<()> {
    let _lock = if resident {
        // A hook may have started a daemon before login items ran, or the user restarted
        // one. Waiting for it to finish beats exiting, which launchd would only answer by
        // starting us again.
        loop {
            match SingleInstance::acquire() {
                Ok(lock) => break lock,
                Err(_) if Config::load().t3_code => tokio::time::sleep(RESIDENT_RETRY).await,
                Err(e) => return Err(e),
            }
        }
    } else {
        SingleInstance::acquire()?
    };
    let mut live = LiveConfig::load();
    let socket = config::control_socket_path();

    let (tx, mut rx) = mpsc::channel::<Incoming>(256);
    let (t3_enabled, t3_enabled_rx) = tokio::sync::watch::channel(live.config.t3_code);
    tokio::spawn(watch_t3(tx.clone(), t3_enabled_rx));

    let listener = ipc::Listener::bind(&socket).await?;
    tokio::spawn(listen(listener, socket.clone(), tx));

    tracing::info!("daemon listening on {}", socket.display());

    if live.config.update_check {
        // Off the event loop and off the critical path: curl can sit on a DNS timeout
        // for seconds, and a presence tick must not wait behind it. The result only
        // lands in a cache file that `status` and `doctor` read later.
        tokio::spawn(async {
            let _ = tokio::task::spawn_blocking(crate::update::refresh_if_stale).await;
        });
    }

    // Discord talks over a socket that can take seconds to answer — probing ten IPC slots
    // with the app closed, or waiting out a handshake — and every one of those seconds was
    // spent inside the `select!` arm, so the daemon serviced no events and no queries
    // while it happened. `agent-presence sessions` timed out against a daemon that was
    // running perfectly well. The connection now lives in its own task and the loop only
    // publishes what it wants shown.
    let (presence_tx, presence_rx) = mpsc::channel::<PresenceUpdate>(4);
    let presence = tokio::spawn(drive_presence(presence_rx));

    let mut registry = Registry::default();
    let mut ticker = tokio::time::interval(TICK);
    let mut empty_since: Option<std::time::Instant> = None;
    let mut t3_running = false;
    let mut update_timer =
        tokio::time::interval_at(tokio::time::Instant::now() + UPDATE_TIMER, UPDATE_TIMER);
    // One listener for the whole run: made anew on every pass it would miss a signal that
    // arrives while a tick is being worked on.
    let mut shutdown = std::pin::pin!(shutdown_signal());

    loop {
        tokio::select! {
            Some(incoming) = rx.recv() => {
                match incoming {
                    Incoming::Event(event) => {
                        tracing::debug!(?event.kind, session = %event.session_id, "event");
                        registry.apply(event);
                    }
                    Incoming::T3 { running, threads } => {
                        t3_running = running;
                        if let Some(threads) = threads {
                            registry.sync_t3(&threads);
                        }
                    }
                    // Answering from here rather than from the connection task is what
                    // keeps the registry single-owner and lock-free.
                    Incoming::Sessions(reply) => {
                        let _ = reply.send(ipc::SessionsReply {
                            sessions: registry.describe(),
                            card_enabled: live.config.enabled,
                        });
                    }
                }
            }
            _ = ticker.tick() => {
                live.reload_if_changed();
                t3_enabled.send_if_modified(|on| std::mem::replace(on, live.config.t3_code) != live.config.t3_code);
                let config = &live.config;
                registry.expire(config.idle_timeout);

                // Only worth asking the window server when there is a choice to make.
                let hint = if config.enabled && config.follow_focus && registry.has_multiple() {
                    resolve_focus().await
                } else {
                    None
                };

                let desired = registry
                    .snapshot_focused(hint.as_ref())
                    .filter(|_| config.enabled)
                    .map(|snap| presence::build(&snap, config, &live.hidden));

                // `try_send`, so a Discord round trip that has not finished cannot
                // hold up the tick. Presence is latest-wins: if the queue is full the
                // task is already behind and the next tick supersedes this one anyway.
                let _ = presence_tx.try_send(PresenceUpdate {
                    client_id: config.effective_client_id(),
                    activity: desired,
                });

                // T3 can start a provider that has no hooks at any moment, and nothing
                // else would bring a daemon back for it.
                let keep_for_t3 = config.t3_code && (resident || t3_running);
                if registry.is_empty() {
                    let since = empty_since.get_or_insert_with(std::time::Instant::now);
                    if !keep_for_t3 && since.elapsed() > SHUTDOWN_AFTER_IDLE {
                        tracing::info!("no sessions for {SHUTDOWN_AFTER_IDLE:?}, exiting");
                        clear_card(presence_tx, presence).await;
                        // On the way out is the safest possible moment to replace the
                        // binary: no session is live, and we are about to release the
                        // lock anyway, so the next hook event starts the new build.
                        if live.config.auto_update && live.config.update_check {
                            let _ = tokio::task::spawn_blocking(
                                crate::update::auto_install_if_available,
                            )
                            .await;
                        }
                        return Ok(());
                    }
                } else {
                    empty_since = None;
                }
            }
            // A resident daemon runs for weeks, so checking at startup is not enough, and
            // it never takes the exit above that installs an update.
            _ = update_timer.tick(), if live.config.update_check => {
                let quiet = empty_since.is_some_and(|since| since.elapsed() > SHUTDOWN_AFTER_IDLE);
                if resident && live.config.auto_update && quiet {
                    let install = tokio::task::spawn_blocking(crate::update::auto_install_if_available);
                    if install.await.unwrap_or(false) {
                        clear_card(presence_tx, presence).await;
                        return tokio::task::spawn_blocking(crate::update::start_updated_daemon).await?;
                    }
                }
                tokio::task::spawn_blocking(crate::update::refresh_if_stale);
            }
            _ = &mut shutdown => {
                tracing::info!("shutting down");
                clear_card(presence_tx, presence).await;
                return Ok(());
            }
        }
    }
}

/// Poll T3's server for busy threads and forward them to the event loop.
///
/// Runs for the daemon's whole life but costs one small file read every few seconds
/// while T3 is closed, and nothing at all while T3 support is off.
async fn watch_t3(tx: mpsc::Sender<Incoming>, mut enabled: tokio::sync::watch::Receiver<bool>) {
    let mut last_mint: Option<std::time::Instant> = None;
    let mut report = T3Report::default();
    loop {
        if !*enabled.borrow_and_update() {
            if let Some(news) = report.gone() {
                let _ = tx.send(news).await;
            }
            if enabled.changed().await.is_err() {
                return;
            }
            continue;
        }

        let server = tokio::task::spawn_blocking(crate::t3::running_server)
            .await
            .ok()
            .flatten();
        let Some(server) = server else {
            if let Some(news) = report.gone() {
                let _ = tx.send(news).await;
            }
            pause(&mut enabled, T3_IDLE_POLL).await;
            continue;
        };

        let token = match crate::t3::stored_token() {
            Some(token) => Some(token),
            None if last_mint.is_none_or(|at| at.elapsed() > T3_MINT_COOLDOWN) => {
                last_mint = Some(std::time::Instant::now());
                match tokio::task::spawn_blocking(crate::t3::mint_token).await {
                    Ok(Ok(token)) => {
                        tracing::info!("minted a read-only T3 token");
                        Some(token)
                    }
                    Ok(Err(e)) => {
                        tracing::warn!("could not get a T3 token: {e:#}");
                        None
                    }
                    Err(_) => None,
                }
            }
            None => None,
        };

        let threads = match token {
            Some(token) => match crate::t3::fetch_threads(&server, &token).await {
                Ok(threads) => Some(threads),
                Err(crate::t3::FetchError::Unauthorized) => {
                    tracing::info!("T3 refused the stored token, minting a new one");
                    crate::t3::discard_token();
                    None
                }
                Err(crate::t3::FetchError::Other(e)) => {
                    tracing::debug!("T3 poll failed: {e:#}");
                    None
                }
            },
            None => None,
        };
        if let Some(news) = report.polled(threads) {
            let _ = tx.send(news).await;
        }
        pause(&mut enabled, T3_POLL).await;
    }
}

/// Decides what a poll of T3 means for the event loop.
#[derive(Default)]
struct T3Report {
    /// Whether the event loop already knows that T3 is not running.
    told_gone: bool,
    failures: u32,
}

impl T3Report {
    fn gone(&mut self) -> Option<Incoming> {
        self.failures = 0;
        (!std::mem::replace(&mut self.told_gone, true)).then(|| Incoming::T3 {
            running: false,
            threads: Some(Vec::new()),
        })
    }

    /// `None` is a failed poll. One or two of them change nothing, so a hiccup does not
    /// take a running thread off the card and put it back four seconds later.
    fn polled(&mut self, threads: Option<Vec<crate::t3::Thread>>) -> Option<Incoming> {
        if threads.is_none() {
            self.failures = self.failures.saturating_add(1);
            if self.failures >= T3_GIVE_UP {
                let failures = self.failures;
                let news = self.gone();
                self.failures = failures;
                return news;
            }
        } else {
            self.failures = 0;
        }
        self.told_gone = false;
        Some(Incoming::T3 {
            running: true,
            threads,
        })
    }
}

/// Sleep, but wake early when T3 support is switched on or off.
async fn pause(enabled: &mut tokio::sync::watch::Receiver<bool>, how_long: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(how_long) => {}
        _ = enabled.changed() => {}
    }
}

/// What the event loop wants shown, handed to the task that owns the Discord connection.
struct PresenceUpdate {
    /// Carried per update so a `client_id` changed in the config takes effect without the
    /// loop having to reach into the connection.
    client_id: String,
    activity: Option<discord::Activity>,
}

/// Own the Discord connection and push whatever the loop last asked for.
///
/// Every slow thing about Discord lives in here: connecting, the handshake, waiting for
/// the echo of a `SET_ACTIVITY`, and reconnecting after the app quits. None of it can
/// delay an event or a query any more.
async fn drive_presence(mut updates: mpsc::Receiver<PresenceUpdate>) {
    let mut client: Option<(String, DiscordClient)> = None;

    while let Some(mut update) = updates.recv().await {
        // A delayed Discord reply must not replay obsolete cards after reconnecting.
        while let Ok(newer) = updates.try_recv() {
            update = newer;
        }
        // Nothing to show and nothing shown: stay off Discord's socket entirely, so a
        // daemon waiting for T3 is not a connected app on the user's profile.
        if update.activity.is_none() && client.is_none() {
            continue;
        }
        let reconnect = client
            .as_ref()
            .is_none_or(|(id, _)| *id != update.client_id);
        if reconnect {
            // A different application is a different connection; clear the old card
            // first so it does not linger under the previous identity.
            if let Some((_, old)) = client.as_mut() {
                let _ = old.set_activity(None).await;
            }
            client = Some((
                update.client_id.clone(),
                DiscordClient::new(update.client_id),
            ));
        }

        let clearing = update.activity.is_none();
        let cleared = match client.as_mut() {
            Some((_, client)) => match client.set_activity(update.activity).await {
                Ok(()) => clearing,
                Err(e) => {
                    // Expected whenever Discord is closed. Stay alive and retry next tick.
                    tracing::debug!("presence update deferred: {e:#}");
                    false
                }
            },
            None => false,
        };
        // The card is down, so the connection can go with it.
        if cleared {
            client = None;
        }
    }
}

/// Take the card down and wait for Discord to acknowledge it, within reason.
///
/// Worth waiting for: leaving a stale card up is exactly what a user notices, and the
/// process is about to exit anyway. Not worth waiting forever, since Discord being
/// unreachable is the ordinary reason this would hang.
async fn clear_card(tx: mpsc::Sender<PresenceUpdate>, mut task: tokio::task::JoinHandle<()>) {
    // The budget includes enqueueing: a full queue behind a stalled Discord connection
    // must not delay shutdown indefinitely before the timeout even starts.
    let shutdown = async {
        let _ = tx
            .send(PresenceUpdate {
                client_id: Config::load().effective_client_id(),
                activity: None,
            })
            .await;
        drop(tx);
        let _ = (&mut task).await;
    };
    if tokio::time::timeout(CLEAR_TIMEOUT, shutdown).await.is_err() {
        task.abort();
        let _ = task.await;
    }
}

/// Resolve the focused terminal. The query shells out to `osascript`, which can hang on a
/// wedged app, so it is capped well below the tick. Running into the cap drops the query,
/// and that kills its process: left alone, one piled up per tick, each holding two pipes,
/// until the daemon was out of descriptors.
async fn resolve_focus() -> Option<focus::FocusHint> {
    match tokio::time::timeout(FOCUS_TIMEOUT, focus::focused_target()).await {
        Ok(hint) => hint,
        Err(_) => {
            tracing::debug!("focus query timed out, keeping last-active session");
            None
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return std::future::pending().await,
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Lock file holding the daemon PID, so concurrent hooks racing to spawn a daemon end
/// up with exactly one.
///
/// Losing this race has to be reliable: both winners would bind the control socket, and
/// `Listener::bind` unlinks whatever it finds — so a second daemon silently steals every
/// event from the first, and each clears the other's card.
struct SingleInstance {
    /// Keep the same file open until shutdown. Never unlink it: another process may
    /// already have opened that inode while waiting to claim it.
    locked: std::fs::File,
}

impl SingleInstance {
    /// Tries for a moment before giving up: `running_pid` takes the lock for an instant to
    /// see whether anybody holds it, and that must not turn a starting daemon away.
    fn acquire() -> Result<Self> {
        for _ in 0..4 {
            if let Ok(lock) = Self::try_acquire() {
                return Ok(lock);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Self::try_acquire()
    }

    /// Whether some process holds the lock right now.
    fn is_held() -> bool {
        let path = config::config_dir().join("daemon.pid");
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            const LOCK_SH: i32 = 1;
            const LOCK_NB: i32 = 4;
            std::fs::File::open(path)
                .is_ok_and(|file| unsafe { flock(file.as_raw_fd(), LOCK_SH | LOCK_NB) } != 0)
        }
        #[cfg(windows)]
        {
            const ERROR_SHARING_VIOLATION: i32 = 32;
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
        }
    }

    fn try_acquire() -> Result<Self> {
        use std::io::Write;

        let path = config::config_dir().join("daemon.pid");
        std::fs::create_dir_all(config::config_dir()).context("creating daemon state directory")?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);

        // Windows keeps this writer exclusive until its handle closes, including on
        // process death. Readers (status/doctor) remain allowed, but writers and file
        // deletion are refused. No stale-file detection or staging file is needed.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            options.share_mode(FILE_SHARE_READ);
        }

        let mut file = options.open(&path).with_context(|| {
            format!(
                "opening daemon lock {} (another daemon may hold it)",
                path.display()
            )
        })?;

        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            const LOCK_EX: i32 = 2;
            const LOCK_NB: i32 = 4;
            if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("acquiring daemon lock (another daemon may hold it)");
            }
        }

        // Only the lock holder may replace the informational PID.
        file.set_len(0)?;
        file.write_all(std::process::id().to_string().as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        file.flush()?;
        Ok(Self { locked: file })
    }
}

#[cfg(unix)]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

/// Launch `exe daemon` fully detached, so it outlives whatever started it.
///
/// Shared by the hook (which starts a daemon when none is listening) and `update`
/// (which has to bring one back after replacing the binary underneath it).
pub fn spawn_detached(exe: &std::path::Path) -> Result<()> {
    spawn_detached_with(exe, false)
}

/// As `spawn_detached`, optionally as the resident instance a login item would start.
pub fn spawn_detached_with(exe: &std::path::Path, resident: bool) -> Result<()> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon");
    if resident {
        cmd.arg("--resident");
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    // Not in the project the hook ran in: Windows refuses to delete or rename a directory
    // that some process works in.
    let home = config::config_dir();
    if home.is_absolute() && home.is_dir() {
        cmd.current_dir(home);
    }

    #[cfg(unix)]
    {
        // New session, so closing the terminal does not SIGHUP the daemon.
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Not together with DETACHED_PROCESS, which cancels it: the daemon would have no
        // console at all, and every console program it runs would open one of its own.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn()
        .with_context(|| format!("spawning {}", exe.display()))?;
    Ok(())
}

#[cfg(unix)]
extern "C" {
    fn setsid() -> i32;
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // Clear the informational PID while still holding the lock. Keeping the file
        // in place prevents two contenders from locking different inodes at this path.
        if let Err(error) = self.locked.set_len(0) {
            tracing::warn!("could not clear daemon PID: {error}");
        }
    }
}

/// Whether there is a daemon, and whether it does its job.
pub enum Health {
    Stopped,
    Answering(u32, ipc::SessionsReply),
    /// The process is alive and holds the lock, but does not react to queries. Hooks
    /// cannot reach it either, so the card shows nothing or something stale.
    Silent(u32),
}

pub async fn health() -> Health {
    match (running_pid(), ipc::sessions_or_none().await) {
        (None, _) => Health::Stopped,
        (Some(pid), Some(reply)) => Health::Answering(pid, reply),
        (Some(pid), None) => Health::Silent(pid),
    }
}

/// The daemon's pid. Only believed while the lock is held: a daemon that was killed leaves
/// its pid behind, the system hands the number to something else, and `stop` would then
/// terminate that.
pub fn running_pid() -> Option<u32> {
    if !SingleInstance::is_held() {
        return None;
    }
    let contents = std::fs::read_to_string(config::config_dir().join("daemon.pid")).ok()?;
    let pid = contents.trim().parse::<u32>().ok()?;
    process_alive(pid).then_some(pid)
}

/// Block until the daemon `pid` is gone, or `budget` runs out. Returns whether it is.
///
/// Gone means it let go of the lock, which is what a successor waits for and the last thing
/// a daemon does. The process itself can stay in the table until its parent collects it.
///
/// A stopped daemon does not die at the instant it is signalled: it still has to clear
/// the Discord card, which is a round trip to a socket that may not answer. Starting a
/// replacement before that finishes means the replacement loses the lock and exits, and
/// nothing is left running at all — the exact failure `update` used to report as success.
pub fn await_exit(pid: u32, budget: Duration) -> bool {
    let deadline = std::time::Instant::now() + budget;
    while running_pid() == Some(pid) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    // Signal 0 performs the permission and existence checks without delivering.
    unsafe { kill(pid as i32, 0) == 0 }
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    // No cheap syscall without a windows crate; ask the task list instead.
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(news: Option<Incoming>) -> Option<(bool, Option<usize>)> {
        news.map(|news| match news {
            Incoming::T3 { running, threads } => (running, threads.map(|t| t.len())),
            _ => panic!("not a T3 report"),
        })
    }

    #[test]
    fn t3_quitting_is_reported_even_with_no_thread_running() {
        let mut report = T3Report::default();
        assert_eq!(told(report.polled(Some(Vec::new()))), Some((true, Some(0))));
        assert_eq!(told(report.gone()), Some((false, Some(0))));
        assert_eq!(told(report.gone()), None, "once is enough");
    }

    #[test]
    fn a_dead_t3_server_is_given_up_on_and_found_again() {
        let mut report = T3Report::default();
        assert_eq!(told(report.polled(None)), Some((true, None)));
        assert_eq!(told(report.polled(None)), Some((true, None)));
        assert_eq!(told(report.polled(None)), Some((false, Some(0))));
        assert_eq!(told(report.polled(None)), None);
        assert_eq!(told(report.polled(Some(Vec::new()))), Some((true, Some(0))));
    }

    #[tokio::test]
    async fn shutdown_is_bounded_even_with_a_full_presence_queue() {
        let (tx, rx) = mpsc::channel(1);
        tx.send(PresenceUpdate {
            client_id: String::new(),
            activity: None,
        })
        .await
        .unwrap();
        let task = tokio::spawn(async move {
            let _rx = rx;
            std::future::pending::<()>().await;
        });
        let handle = task.abort_handle();
        let result =
            tokio::time::timeout(CLEAR_TIMEOUT + Duration::from_secs(2), clear_card(tx, task))
                .await;
        if result.is_err() {
            handle.abort();
        }
        assert!(
            result.is_ok(),
            "shutdown must bound the send and the Discord task"
        );
        assert!(
            handle.is_finished(),
            "a timed-out Discord task must be stopped"
        );
    }
}
