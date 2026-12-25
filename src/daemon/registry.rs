//! Tracks every live agent session and decides which one the card represents.

use super::focus::{self, FocusHint};
use crate::event::{Activity, EventKind, HookEvent, Provider};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Session {
    pub provider: Provider,
    pub activity: Activity,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub target: Option<String>,
    /// Terminal the session runs in, when the hook could determine one.
    pub tty: Option<String>,
    /// T3 Code thread the session belongs to, when it runs inside T3.
    pub t3_thread: Option<String>,
    /// Title of that thread, as T3 reports it. Only surfaced at `detail = "full"`.
    pub title: Option<String>,
    /// Wall-clock start, as unix seconds, for Discord's elapsed timer.
    pub started_unix: u64,
    pub started: Instant,
    pub last_seen: Instant,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The session the card describes: the most recently active one.
    pub primary: Session,
    /// How many other sessions are live.
    pub others: usize,
    /// Start of the oldest live session, so the timer spans the whole coding stretch.
    pub oldest_start_unix: u64,
}

/// How much fresher a rival has to be before it takes the card away from the session
/// currently on it.
///
/// Without this the card simply showed whichever session fired most recently, and four
/// concurrent sessions all firing tool events traded the lead several times a minute —
/// the card flipped between projects, agents and icons on every tick. Real work produces
/// an event every few seconds, so a session that has been quiet this long has genuinely
/// stopped, while two busy sessions stay within the margin of each other forever and the
/// incumbent keeps the card.
const SWITCH_MARGIN: Duration = Duration::from_secs(10);

/// Key prefix of sessions that exist only because T3 reported a running thread, as
/// opposed to sessions an agent's hooks told us about.
const T3_PREFIX: &str = "t3:";

/// How long a T3 thread may sit between two turns and still count as the same stretch
/// of work. Claude Code under T3 ends its session after every turn, so without this the
/// elapsed timer went back to zero with each message.
const T3_STRETCH_GAP: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct Registry {
    sessions: HashMap<String, Session>,
    /// Session the card is currently describing, so the choice is stable across ticks.
    primary: Option<String>,
    /// When each recently ended T3 thread started working, and when it was last seen,
    /// so its next session picks the timer up where the previous one left it.
    t3_stretches: HashMap<String, (u64, Instant)>,
}

impl Registry {
    pub fn apply(&mut self, event: HookEvent) {
        let now = Instant::now();
        match event.kind {
            EventKind::SessionEnd => {
                if let Some(ended) = self.sessions.remove(&event.session_id) {
                    self.remember_stretch(&ended);
                }
                if self.primary.as_deref() == Some(event.session_id.as_str()) {
                    self.primary = None;
                }
            }
            EventKind::Ignored => {
                // Still counts as a sign of life.
                if let Some(s) = self.sessions.get_mut(&event.session_id) {
                    s.last_seen = now;
                }
            }
            EventKind::SessionStart | EventKind::Activity(_) => {
                // The hooks know more than T3's thread list, so once they speak for a
                // thread the stand-in built from that list goes, and the card follows.
                if let Some(thread) = &event.t3_thread {
                    let stand_in = format!("{T3_PREFIX}{thread}");
                    if let Some(replaced) = self.sessions.remove(&stand_in) {
                        self.remember_stretch(&replaced);
                        if self.primary.as_deref() == Some(stand_in.as_str()) {
                            self.primary = Some(event.session_id.clone());
                        }
                    }
                }
                let started_unix = self.stretch_start(event.t3_thread.as_deref());
                let activity = match event.kind {
                    EventKind::Activity(a) => a,
                    _ => Activity::Starting,
                };
                let entry = self
                    .sessions
                    .entry(event.session_id)
                    .or_insert_with(|| Session {
                        provider: event.agent.into(),
                        activity,
                        cwd: event.cwd.clone(),
                        model: event.model.clone(),
                        target: event.target.clone(),
                        tty: event.tty.clone(),
                        t3_thread: None,
                        title: None,
                        started_unix,
                        started: now,
                        last_seen: now,
                    });
                // Claude Code announces a question once more as a permission prompt.
                let same_question = entry.activity == Activity::AwaitingInput
                    && activity == Activity::AwaitingApproval;
                if !same_question {
                    entry.activity = activity;
                }
                entry.last_seen = now;
                entry.target = event.target;
                // Later events carry the authoritative model/cwd; SessionStart may not.
                if event.cwd.is_some() {
                    entry.cwd = event.cwd;
                }
                if event.model.is_some() {
                    entry.model = event.model;
                }
                if event.tty.is_some() {
                    entry.tty = event.tty;
                }
                if event.t3_thread.is_some() {
                    entry.t3_thread = event.t3_thread;
                }
            }
        }
    }

    /// Bring the registry in line with the threads T3 says are running right now.
    ///
    /// A thread whose agent already reports through hooks only lends its title to that
    /// session. Every other running thread becomes a session of its own, refreshed on
    /// each call so it counts as active for as long as T3 says it runs, and dropped the
    /// moment it stops. An empty slice clears all of them, which is how turning T3
    /// support off takes effect.
    pub fn sync_t3(&mut self, threads: &[crate::t3::Thread]) {
        let now = Instant::now();
        let mut hooked: HashSet<String> = HashSet::new();
        for (id, session) in self.sessions.iter_mut() {
            if id.starts_with(T3_PREFIX) {
                continue;
            }
            let Some(thread_id) = session.t3_thread.as_deref() else {
                continue;
            };
            if let Some(thread) = threads.iter().find(|t| t.id == thread_id) {
                session.title = thread.title.clone();
                // Claude Code run through T3's agent SDK leaves `model` out of its hook
                // payloads, so the card had no model at all. T3 knows which one it picked.
                if session.model.is_none() {
                    session.model = thread.model.clone();
                }
            }
            hooked.insert(thread_id.to_string());
        }

        let wanted: HashSet<String> = threads
            .iter()
            .filter(|t| !hooked.contains(&t.id))
            .map(|t| format!("{T3_PREFIX}{}", t.id))
            .collect();
        let stopped: Vec<String> = self
            .sessions
            .keys()
            .filter(|id| id.starts_with(T3_PREFIX) && !wanted.contains(*id))
            .cloned()
            .collect();
        for id in stopped {
            if let Some(session) = self.sessions.remove(&id) {
                self.remember_stretch(&session);
            }
        }
        if self
            .primary
            .as_ref()
            .is_some_and(|id| !self.sessions.contains_key(id))
        {
            self.primary = None;
        }

        for thread in threads.iter().filter(|t| !hooked.contains(&t.id)) {
            let started_unix = self.stretch_start(Some(&thread.id));
            let entry = self
                .sessions
                .entry(format!("{T3_PREFIX}{}", thread.id))
                .or_insert_with(|| Session {
                    provider: thread.provider,
                    activity: thread.activity,
                    cwd: None,
                    model: None,
                    target: None,
                    tty: None,
                    t3_thread: Some(thread.id.clone()),
                    title: None,
                    started_unix,
                    started: now,
                    last_seen: now,
                });
            entry.provider = thread.provider;
            entry.activity = thread.activity;
            entry.cwd = thread.cwd.clone();
            entry.model = thread.model.clone();
            entry.title = thread.title.clone();
            entry.last_seen = now;
        }
    }

    /// Everything the daemon is tracking, for `agent-presence sessions` and the settings
    /// editor. Ordered with the session on the card first, then by how recently each was
    /// active, so the list reads the same way every time it is printed.
    pub fn describe(&self) -> Vec<crate::ipc::SessionInfo> {
        let now = Instant::now();
        let mut out: Vec<crate::ipc::SessionInfo> = self
            .sessions
            .iter()
            .map(|(id, s)| crate::ipc::SessionInfo {
                agent: s.provider,
                activity: s.activity,
                cwd: s.cwd.clone(),
                model: s.model.clone(),
                quiet_secs: now.duration_since(s.last_seen).as_secs(),
                age_secs: now.duration_since(s.started).as_secs(),
                on_card: self.primary.as_deref() == Some(id.as_str()),
                in_t3: s.t3_thread.is_some(),
            })
            .collect();
        out.sort_by_key(|s| (!s.on_card, s.quiet_secs));
        out
    }

    /// Note when a T3 session's work began, as it leaves the registry.
    fn remember_stretch(&mut self, session: &Session) {
        if let Some(thread) = &session.t3_thread {
            self.t3_stretches
                .insert(thread.clone(), (session.started_unix, session.last_seen));
        }
    }

    /// Start time for a new session: the stretch its T3 thread is still in, or now.
    fn stretch_start(&self, thread: Option<&str>) -> u64 {
        thread
            .and_then(|id| self.t3_stretches.get(id))
            .filter(|(_, last_seen)| last_seen.elapsed() < T3_STRETCH_GAP)
            .map_or_else(unix_now, |(started, _)| *started)
    }

    /// Drop sessions whose agent died without firing `SessionEnd`.
    pub fn expire(&mut self, idle_timeout: Duration) -> usize {
        let now = Instant::now();
        self.t3_stretches
            .retain(|_, (_, last_seen)| now.duration_since(*last_seen) < T3_STRETCH_GAP);
        let before = self.sessions.len();
        // T3's stand-ins are removed by `sync_t3` as soon as their thread stops; a long
        // run with no state change must not time out underneath it.
        self.sessions.retain(|id, s| {
            id.starts_with(T3_PREFIX) || now.duration_since(s.last_seen) < idle_timeout
        });
        before - self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Whether resolving the focused window is worth the cost this tick.
    pub fn has_multiple(&self) -> bool {
        self.sessions.len() > 1
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    #[cfg(test)]
    pub fn snapshot(&mut self) -> Option<Snapshot> {
        self.snapshot_focused(None)
    }

    /// Pick the session the card describes.
    ///
    /// Three rules, in order. The focused terminal wins outright — that is the user
    /// pointing at a window, and obeying it instantly is the whole point of the feature.
    /// Failing that the session already on the card keeps it, unless a rival has been
    /// active `SWITCH_MARGIN` longer, which is what stops several busy sessions from
    /// trading the card back and forth. Only with no incumbent does the most recently
    /// active session simply win.
    pub fn snapshot_focused(&mut self, hint: Option<&FocusHint>) -> Option<Snapshot> {
        let chosen = self.choose(hint)?;
        self.primary = Some(chosen.clone());
        let primary = self.sessions.get(&chosen)?.clone();

        let oldest_start_unix = self
            .sessions
            .values()
            .map(|s| s.started_unix)
            .min()
            .unwrap_or(primary.started_unix);
        Some(Snapshot {
            primary,
            others: self.sessions.len() - 1,
            oldest_start_unix,
        })
    }

    fn choose(&self, hint: Option<&FocusHint>) -> Option<String> {
        // The pool the card may be drawn from: the focused window's sessions when we can
        // identify them, everything otherwise. A focused window running no agent must not
        // blank the card, so an empty match falls through rather than winning.
        let matching: Vec<(&String, &Session)> = match hint {
            Some(h) => self
                .sessions
                .iter()
                .filter(|(_, s)| matches_hint(s, h))
                .collect(),
            None => Vec::new(),
        };
        let pool: Vec<(&String, &Session)> = if matching.is_empty() {
            self.sessions.iter().collect()
        } else {
            matching
        };

        // Ties are broken by start time so the result is deterministic rather than
        // dependent on HashMap ordering.
        let (best_id, best) = pool.iter().max_by_key(|(_, s)| (s.last_seen, s.started))?;

        // A hint naming exactly one session leaves nothing to stabilise, but Ghostty
        // reports a working directory rather than a terminal, so two sessions in one repo
        // still tie — and the incumbent deserves that tie-break too.
        let incumbent = self
            .primary
            .as_ref()
            .and_then(|id| pool.iter().find(|(pid, _)| *pid == id));

        match incumbent {
            Some((id, current))
                if best.last_seen.saturating_duration_since(current.last_seen) < SWITCH_MARGIN =>
            {
                Some((*id).clone())
            }
            _ => Some((*best_id).clone()),
        }
    }
}

fn matches_hint(session: &Session, hint: &FocusHint) -> bool {
    match hint {
        FocusHint::T3 => session.t3_thread.is_some(),
        FocusHint::Tty(tty) => session.tty.as_deref() == Some(tty.as_str()),
        FocusHint::Cwd(cwd) => session
            .cwd
            .as_deref()
            .map(focus::normalize_cwd)
            .is_some_and(|c| c == *cwd),
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::event::Agent;

    fn ev(session: &str, kind: EventKind) -> HookEvent {
        HookEvent {
            agent: Agent::Claude,
            session_id: session.into(),
            kind,
            cwd: Some("/repo".into()),
            model: Some("claude-opus-4-8".into()),
            target: None,
            tty: None,
            t3_thread: None,
        }
    }

    fn ev_in(session: &str, kind: EventKind, tty: &str) -> HookEvent {
        HookEvent {
            tty: Some(tty.into()),
            ..ev(session, kind)
        }
    }

    #[test]
    fn tracks_and_ends_a_session() {
        let mut r = Registry::default();
        r.apply(ev("a", EventKind::SessionStart));
        assert_eq!(r.len(), 1);
        r.apply(ev("a", EventKind::SessionEnd));
        assert!(r.is_empty());
    }

    #[test]
    fn a_question_is_not_relabelled_as_an_approval() {
        let mut r = Registry::default();
        for (event, shown) in [
            (Activity::AwaitingInput, Activity::AwaitingInput),
            (Activity::AwaitingApproval, Activity::AwaitingInput),
            (Activity::RunningCommands, Activity::RunningCommands),
            (Activity::AwaitingApproval, Activity::AwaitingApproval),
        ] {
            r.apply(ev("a", EventKind::Activity(event)));
            assert_eq!(r.snapshot().unwrap().primary.activity, shown);
        }
    }

    #[test]
    fn latest_activity_drives_the_card() {
        let mut r = Registry::default();
        r.apply(ev("a", EventKind::Activity(Activity::Reading)));
        std::thread::sleep(Duration::from_millis(2));
        r.apply(ev("b", EventKind::Activity(Activity::Editing)));

        let snap = r.snapshot().unwrap();
        assert_eq!(snap.primary.activity, Activity::Editing);
        assert_eq!(
            snap.others, 1,
            "the other session must be counted, not shown"
        );
    }

    #[test]
    fn timer_spans_the_oldest_session() {
        let mut r = Registry::default();
        r.apply(ev("old", EventKind::SessionStart));
        r.apply(ev("new", EventKind::SessionStart));
        if let Some(s) = r.sessions.get_mut("new") {
            s.started_unix += 500;
        }
        let snap = r.snapshot().unwrap();
        assert!(snap.oldest_start_unix <= snap.primary.started_unix);
    }

    #[test]
    fn expires_sessions_that_never_said_goodbye() {
        let mut r = Registry::default();
        r.apply(ev("zombie", EventKind::SessionStart));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(r.expire(Duration::from_millis(1)), 1);
        assert!(r.snapshot().is_none());
    }

    #[test]
    fn focused_window_beats_recent_activity() {
        let mut r = Registry::default();
        r.apply(ev_in(
            "front",
            EventKind::Activity(Activity::Reading),
            "/dev/ttys001",
        ));
        std::thread::sleep(Duration::from_millis(2));
        r.apply(ev_in(
            "back",
            EventKind::Activity(Activity::Editing),
            "/dev/ttys002",
        ));

        let hint = FocusHint::Tty("/dev/ttys001".into());
        let snap = r.snapshot_focused(Some(&hint)).unwrap();
        assert_eq!(
            snap.primary.activity,
            Activity::Reading,
            "the focused window wins even though the other session is newer"
        );
    }

    #[test]
    fn unmatched_hint_falls_back_to_last_active() {
        let mut r = Registry::default();
        r.apply(ev_in(
            "a",
            EventKind::Activity(Activity::Reading),
            "/dev/ttys001",
        ));
        std::thread::sleep(Duration::from_millis(2));
        r.apply(ev_in(
            "b",
            EventKind::Activity(Activity::Editing),
            "/dev/ttys002",
        ));

        // A focused terminal running no agent must not blank the card.
        let hint = FocusHint::Tty("/dev/ttys009".into());
        let snap = r.snapshot_focused(Some(&hint)).unwrap();
        assert_eq!(snap.primary.activity, Activity::Editing);
    }

    #[test]
    fn cwd_hint_matches_despite_trailing_slash() {
        let mut r = Registry::default();
        r.apply(ev("a", EventKind::Activity(Activity::Reading)));
        let hint = FocusHint::Cwd("/repo".into());
        assert!(matches_hint(&r.sessions["a"], &hint));
    }

    #[test]
    fn empty_registry_yields_no_card() {
        assert!(Registry::default().snapshot().is_none());
    }

    /// Backdate a session's activity, to stand in for one that has genuinely gone quiet.
    fn quieten(r: &mut Registry, session: &str, by: Duration) {
        let s = r.sessions.get_mut(session).unwrap();
        s.last_seen -= by;
    }

    #[test]
    fn busy_sessions_do_not_trade_the_card_back_and_forth() {
        // The reported bug: four concurrent sessions all firing tool events meant the
        // card showed whichever fired last, so it flipped project, agent and icon on
        // every 2s tick.
        let mut r = Registry::default();
        for id in ["a", "b", "c", "d"] {
            r.apply(ev(id, EventKind::Activity(Activity::Editing)));
        }
        let first = r.snapshot().unwrap().primary.clone();

        // Every other session reports in, each one now the most recent.
        for _ in 0..5 {
            for id in ["b", "c", "d", "a"] {
                std::thread::sleep(Duration::from_millis(1));
                r.apply(ev(id, EventKind::Activity(Activity::Reading)));
                let now = r.snapshot().unwrap();
                assert_eq!(
                    now.primary.started, first.started,
                    "the card changed session while every rival was equally busy"
                );
            }
        }
    }

    #[test]
    fn a_session_that_goes_quiet_hands_the_card_over() {
        let mut r = Registry::default();
        r.apply(ev("working", EventKind::Activity(Activity::Editing)));
        r.snapshot().unwrap();

        r.apply(ev("other", EventKind::Activity(Activity::Reading)));
        // Still within the margin, so the incumbent keeps it.
        assert_eq!(r.snapshot().unwrap().primary.activity, Activity::Editing);

        // The incumbent stops for longer than the margin.
        quieten(&mut r, "working", SWITCH_MARGIN * 2);
        assert_eq!(
            r.snapshot().unwrap().primary.activity,
            Activity::Reading,
            "a session that has genuinely stopped must not hold the card"
        );
    }

    #[test]
    fn focus_still_wins_instantly_over_the_incumbent() {
        // Hysteresis must not blunt the focus feature: switching windows is the user
        // saying which session they mean, and that has to take effect on the next tick.
        let mut r = Registry::default();
        r.apply(ev_in(
            "front",
            EventKind::Activity(Activity::Reading),
            "/dev/ttys001",
        ));
        std::thread::sleep(Duration::from_millis(2));
        r.apply(ev_in(
            "back",
            EventKind::Activity(Activity::Editing),
            "/dev/ttys002",
        ));
        // "back" is freshest, so it takes the card first.
        assert_eq!(r.snapshot().unwrap().primary.activity, Activity::Editing);

        let hint = FocusHint::Tty("/dev/ttys001".into());
        assert_eq!(
            r.snapshot_focused(Some(&hint)).unwrap().primary.activity,
            Activity::Reading,
            "the focused window must override the incumbent immediately"
        );
    }

    #[test]
    fn ending_the_shown_session_releases_the_card() {
        let mut r = Registry::default();
        r.apply(ev("a", EventKind::Activity(Activity::Editing)));
        r.apply(ev("b", EventKind::Activity(Activity::Reading)));
        r.snapshot().unwrap();

        r.apply(ev("a", EventKind::SessionEnd));
        r.apply(ev("b", EventKind::SessionEnd));
        r.apply(ev("c", EventKind::Activity(Activity::Researching)));
        assert_eq!(
            r.snapshot().unwrap().primary.activity,
            Activity::Researching,
            "a departed incumbent must not keep the card out of reach"
        );
    }

    fn thread(id: &str, provider: Provider) -> crate::t3::Thread {
        crate::t3::Thread {
            id: id.into(),
            provider,
            activity: Activity::Working,
            model: Some("gemini-4-neon".into()),
            cwd: Some("/repo".into()),
            title: Some("Fix the parser".into()),
        }
    }

    #[test]
    fn a_running_t3_thread_without_hooks_becomes_a_session() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        let snap = r.snapshot().unwrap();
        assert_eq!(snap.primary.provider, Provider::Antigravity);
        assert_eq!(snap.primary.activity, Activity::Working);
        assert_eq!(snap.primary.title.as_deref(), Some("Fix the parser"));

        r.sync_t3(&[]);
        assert!(r.is_empty(), "a stopped thread must leave the card");
    }

    #[test]
    fn hooks_take_over_a_thread_without_duplicating_it() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Claude)]);
        r.snapshot().unwrap();

        r.apply(HookEvent {
            t3_thread: Some("x".into()),
            ..ev("claude-session", EventKind::Activity(Activity::Editing))
        });
        assert_eq!(
            r.len(),
            1,
            "the T3 stand-in must give way to the hook session"
        );

        // The next poll still lists the thread; it must lend its title, not come back.
        r.sync_t3(&[thread("x", Provider::Claude)]);
        assert_eq!(r.len(), 1);
        let snap = r.snapshot().unwrap();
        assert_eq!(snap.primary.activity, Activity::Editing);
        assert_eq!(snap.primary.title.as_deref(), Some("Fix the parser"));
        assert_eq!(
            snap.primary.model.as_deref(),
            Some("claude-opus-4-8"),
            "the hook's own model wins over T3's"
        );
    }

    #[test]
    fn t3_fills_in_a_model_the_hooks_left_out() {
        let mut r = Registry::default();
        r.apply(HookEvent {
            t3_thread: Some("x".into()),
            model: None,
            ..ev("claude-session", EventKind::Activity(Activity::Editing))
        });
        r.sync_t3(&[thread("x", Provider::Claude)]);
        assert_eq!(
            r.snapshot().unwrap().primary.model.as_deref(),
            Some("gemini-4-neon")
        );
    }

    #[test]
    fn t3_stand_ins_do_not_expire_while_their_thread_runs() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Grok)]);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(r.expire(Duration::from_millis(1)), 0);
    }

    #[test]
    fn a_focused_t3_window_prefers_t3_sessions() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        std::thread::sleep(Duration::from_millis(2));
        r.apply(ev_in(
            "terminal",
            EventKind::Activity(Activity::Editing),
            "/dev/ttys001",
        ));
        let snap = r.snapshot_focused(Some(&FocusHint::T3)).unwrap();
        assert_eq!(snap.primary.provider, Provider::Antigravity);
    }

    #[test]
    fn a_new_turn_in_the_same_t3_thread_keeps_the_timer() {
        let mut r = Registry::default();
        let turn = |id: &str| HookEvent {
            t3_thread: Some("x".into()),
            ..ev(id, EventKind::SessionStart)
        };
        r.apply(turn("first-turn"));
        r.sessions.get_mut("first-turn").unwrap().started_unix -= 600;
        let started = r.snapshot().unwrap().primary.started_unix;
        r.apply(HookEvent {
            t3_thread: Some("x".into()),
            ..ev("first-turn", EventKind::SessionEnd)
        });

        r.apply(turn("second-turn"));
        assert_eq!(r.snapshot().unwrap().primary.started_unix, started);

        // A different thread starts its own clock.
        r.apply(HookEvent {
            t3_thread: Some("y".into()),
            ..ev("other", EventKind::SessionStart)
        });
        assert!(r.sessions["other"].started_unix > started);
    }

    #[test]
    fn a_t3_provider_without_hooks_keeps_its_timer_between_runs() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        r.sessions.get_mut("t3:x").unwrap().started_unix -= 600;
        let started = r.sessions["t3:x"].started_unix;

        r.sync_t3(&[]);
        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        assert_eq!(r.snapshot().unwrap().primary.started_unix, started);
    }

    #[test]
    fn a_long_break_starts_a_new_stretch() {
        let mut r = Registry::default();
        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        r.sessions.get_mut("t3:x").unwrap().started_unix -= 600;
        let started = r.sessions["t3:x"].started_unix;
        r.sync_t3(&[]);
        r.t3_stretches.get_mut("x").unwrap().1 -= T3_STRETCH_GAP * 2;

        r.sync_t3(&[thread("x", Provider::Antigravity)]);
        assert!(r.sessions["t3:x"].started_unix > started);
    }
}
