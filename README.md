<div align="center">

# agent-presence

**Discord Rich Presence for Claude Code, Codex and T3 Code.**

Show what your coding agent is doing — live on your Discord profile.

[![CI](https://github.com/jx-grxf/agent-presence/actions/workflows/ci.yml/badge.svg)](https://github.com/jx-grxf/agent-presence/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/jx-grxf/agent-presence?color=blue)](https://github.com/jx-grxf/agent-presence/releases)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg)](#installation)

</div>

---

```
┌──────────────────────────────────────────┐
│  ▣   Claude Code                         │
│      Editing code · Opus 4.8             │
│      12:34 elapsed                       │
└──────────────────────────────────────────┘
```

A single static binary. No Node, no Python, no bot token.

<!-- DEMO: add a screen recording here — screen recording of the Discord profile updating live while Claude Code works
     Record with ⌘⇧5, then: jx-grxf/tools/make-demo.sh <recording.mov> .
<p align="center"><img src=".github/assets/demo.gif" alt="" width="720"></p>
-->

## Why another one?

Existing Discord presence tools for Claude Code are Node or Python scripts that only
cover one agent, and often only one OS. `agent-presence` is one ~1.8 MB binary that:

- supports **both Claude Code and Codex** from one daemon, and every agent inside
  [T3 Code](#t3-code), including the ones that have no hooks
- runs on **macOS, Windows and Linux**
- adds **~6 ms** per agent event, and is a strict no-op if anything goes wrong
- shows **nothing identifying by default** — see [Privacy](#privacy)

## Installation

```bash
# Homebrew (macOS)
brew install jx-grxf/tap/agent-presence

# Scoop (Windows)
scoop bucket add jx-grxf https://github.com/jx-grxf/scoop-bucket
scoop install agent-presence

# Prebuilt binary (macOS arm64/x64, Linux x64, Windows x64)
# https://github.com/jx-grxf/agent-presence/releases/latest

# From source
cargo install --git https://github.com/jx-grxf/agent-presence
```

Claude Code users can skip the hook wiring and take the plugin instead — the binary is
still needed, see [`plugin/`](plugin/README.md):

```
/plugin marketplace add jx-grxf/agent-presence
/plugin install agent-presence@jx-grxf
```

Scoop wires up your agents during install. Homebrew cannot — a formula runs sandboxed
and must not write outside its prefix — so on macOS and Linux, run it once:

```bash
agent-presence
```

```
agent-presence  ● ● ○ ○ ○

│  How much should the card reveal?
│
│  ←  generic  →
│  Nothing identifying. No repository name, no branch, no file names.
│
│  This is what everyone on Discord would see:
│    Agent
│    Claude Code
│    Editing code · Opus 4.8

  ←→ change · enter continue · q quit
```

It detects which agents you have, asks the two questions that matter, installs the
hooks, and reads the files back to confirm. Quitting before the install step leaves
your machine exactly as it was.

That is the whole setup. The daemon starts itself with your next session and exits once
no session has been live for 90 seconds. With [T3 Code](#t3-code) it starts at login and
stays.

Codex skips new and changed hooks until you trust them: run `/hooks` in Codex once after
an install or an update that says so.

To remove it completely:

```bash
agent-presence install --uninstall
```

## Updating

```bash
agent-presence update
```

It works out what installed the binary — Homebrew, Scoop, `cargo install`, or a file you
put there yourself — runs that manager's own upgrade, and restarts the daemon on the new
build. Nothing self-overwrites: a Homebrew binary that replaced itself would leave the
Cellar disagreeing with the receipt and break every later `brew upgrade`. A standalone
install is the one case nothing can do for you, and it says so rather than guessing.

The restart is the part worth having. A running daemon holds the *old* binary open, so
without it the card stays dark until you happen to open a new agent session.

`agent-presence update --check` reports what is available and installs nothing. The
daemon also asks GitHub once a day on its own and caches the answer, so `status` and
`doctor` can mention a new release without ever going to the network themselves:

```
Daemon
  ✓ running (pid 4821)
  ! v0.2.3 available — run `agent-presence update`
```

`update_check` only ever reports. Set `auto_update = true` and the daemon will also
install the release, but only through the package manager that owns the binary and only
while no session is live — an upgrade that lands mid-turn leaves the next
hook pointing at a file the package manager has already deleted. A standalone binary has
no manager to delegate to, so it is skipped with a log line rather than guessed at.

Inside `agent-presence config`, an available release shows up in the header and `u`
installs it. `w` shows what changed in the version you are running.

## Privacy

The default card shows **no repository name, no branch, and no file names**. It says
which agent is running, what kind of work it is doing, and how long you have been at it.

Anything more is opt-in. Either run the settings menu, which previews the card live as
you change things:

```bash
agent-presence config
```

```
  Detail           project
  Show model       on
  Follow focus     on
  ┌─ preview — visible to everyone on Discord ─┐
  │ Agent                                      │
  │ agent-presence · main                      │
  │ Editing code · Opus 4.8                    │
  └────────────────────────────────────────────┘
  ↑↓ move · ←→/space change · enter edit · s save · q quit
```

…or edit `~/.config/agent-presence/config.toml` by hand — it stays the source of truth,
and the menu is only a front end for it:

```toml
# "generic" (default) · "project" · "full"
detail = "generic"

# Show the model name, e.g. "Opus 4.8"
show_model = true

# Always generic for these paths and everything below them, whatever `detail` says.
# Worktrees of a hidden repository are hidden too, wherever they are.
hidden_paths = ["~/work/**", "~/clients/**"]

# Your own Discord application, if you would rather not use the bundled one
client_id = ""

# Sessions silent this long are dropped (agents can die without saying goodbye)
idle_timeout = "15m"

# Turn the card off without uninstalling the hooks
enabled = true

# With several sessions live, show the one in the focused terminal window.
# Off = keep the current session until another is at least 10 seconds fresher.
follow_focus = true

# Let the daemon ask GitHub once a day whether a newer release exists.
update_check = true

# Install it too, on the daemon's own initiative. Off by default. It runs whatever
# package manager owns the binary — nothing self-overwrites — and only while no
# session is live, so an upgrade cannot land mid-turn.
auto_update = false

# Show agents running inside T3 Code, with the T3 logo on the card. Does nothing on a
# machine without T3. See "T3 Code" below.
t3_code = true

# Up to two link buttons on the card
# [[buttons]]
# label = "GitHub"
# url = "https://github.com/jx-grxf/agent-presence"
```

| `detail` | Line 1 | Line 2 |
|---|---|---|
| `generic` | `Claude Code` | `Editing code · Opus 4.8` |
| `project` | `agent-presence · main` | `Editing code · Opus 4.8` |
| `full` | `agent-presence · main` | `Editing code: main.rs · Opus 4.8` |

`hidden_paths` always wins. A repo matching it falls back to `generic` even at
`detail = "full"`.

`full` never publishes free-form text. It reduces whatever the agent is doing to a
shape that cannot carry a secret:

| Agent runs | Card says |
|---|---|
| `ssh prod-db` | `Running commands: ssh` |
| `git push origin main 2>&1 \| tail -3` | `Running commands: git push` |
| `STRIPE_KEY=sk_live_9f2 ./deploy.sh` | `Running commands: deploy.sh` |
| `curl -H "Authorization: Bearer …" https://api.acme.io` | `Running commands: curl` |
| `Edit /Users/you/clients/acme/billing.rs` | `Editing code: billing.rs` |
| a web fetch of `https://api.acme.io/v1?token=…` | `Researching: api.acme.io` |
| a web search | `Researching` — the query is never sent |

Command arguments are dropped wholesale, because that is where keys, hosts, paths and
connection strings live. The word after the program stays only for programs with fixed
subcommands, such as `git` or `cargo`. Paths keep only their file name, URLs only their host.

## What gets shown

| Agent is… | Card says |
|---|---|
| processing your prompt | Thinking |
| writing files | Editing code |
| running shell commands | Running commands |
| reading or searching | Reading code |
| searching the web | Researching |
| running subagents | Delegating to subagents |
| calling an MCP server | Using tools |
| compacting its context | Compacting context |
| waiting on a permission prompt | Waiting for approval |
| waiting for your answer to a question | Waiting for input |
| busy, in a provider without hooks (T3) | Working |
| done, or stopped by Esc or an API error | Idle |

At `detail = "generic"` the member list of a server shows the agent, for example `Claude
Code`. At the other levels it shows the name of the Discord application, so a project name
never ends up there.

Running several sessions at once? The card follows **the terminal window you are
looking at**, and appends `+2 more` for the rest. Switch windows and the card switches
with you. The elapsed timer spans your whole coding stretch, not just the newest session.

Outside the focused window, the card is deliberately sticky: a session has to have been
active ten seconds longer than the one currently shown before it takes over. Without
that, four busy sessions traded the card back and forth every couple of seconds. Ask
`agent-presence sessions` which one is on it and why:

```
Sessions
  ▸ Claude Code    agent-presence         Editing code
    /Users/you/code/agent-presence  ·  quiet 0s  ·  up 41m12s
  · Codex          website                Running commands
    /Users/you/code/website  ·  quiet 18s  ·  up 6m02s
```

Focus following is macOS-only for now (Ghostty, iTerm2 and Terminal.app) and needs the
**Automation** permission macOS asks for the first time it queries your terminal. Deny
it, set `follow_focus = false`, or run anywhere else, and the card keeps the current
session until another is at least ten seconds fresher.

## T3 Code

[T3 Code](https://t3.codes) runs Claude Code, Codex and other agents side by side. When
`agent-presence` finds T3 on the machine, the card for any of them looks like this:

```
┌──────────────────────────────────────────┐
│  ▣ ◩  T3 Code · Antigravity              │
│       Working · Gemini 4 Neon            │
│       12:34 elapsed                      │
└──────────────────────────────────────────┘
```

The large image is the T3 logo, the small badge is the provider. Claude Code and Codex
inside T3 still report through their hooks, so they show the same detailed activity as
in a terminal. T3 passes them the thread id, which is how the daemon tells they run in T3.

Antigravity, OpenCode, Cursor, Grok and Kiro have no hooks. For those the daemon asks
T3's local server every four seconds which threads are running and shows them as
`Working`, `Waiting for approval` or `Waiting for input`. That needs:

- **A read-only token.** `agent-presence install` asks the T3 CLI for one with the
  `orchestration:read` scope. It can list threads and nothing else. It is stored in
  `~/.config/agent-presence/t3-token.json`, readable by you alone, lives 90 days and is
  replaced automatically when it expires. Switching T3 support off revokes it.
- **A login item.** Nothing would start the daemon for a provider without hooks, so on
  macOS (LaunchAgent) and Linux (XDG autostart) a daemon starts at login. It reads one
  small file every ten seconds while T3 is closed and holds no Discord connection while
  there is nothing to show. On Windows the daemon a hook started stays up while T3 runs.

The privacy rules are the same as everywhere else. At `detail = "full"` the thread
title replaces the branch on line 1; at `generic` and `project` it never leaves the
machine, and `hidden_paths` hides it too. With T3 in front, the card follows the T3
sessions.

Turn it off with `agent-presence config` → **T3 Code**. That removes the login item and
revokes the token; agents in T3 then show as plain Claude Code or Codex.

## How it works

```
Claude Code / Codex
       │  lifecycle hook, JSON on stdin
       ▼
agent-presence hook          short-lived · ~6 ms · always exits 0
       │  local socket
       ▼
agent-presence daemon        one instance · owns the Discord connection
       │  SET_ACTIVITY over IPC
       ▼
Discord desktop client
```

Both agents already emit lifecycle hooks (`SessionStart`, `PreToolUse`, `Stop`, …) with
almost identical JSON payloads, so one parser handles both.

The daemon exists for two reasons: Discord allows exactly one activity per application
while you may run many sessions, and `SET_ACTIVITY` is rate limited to roughly 5 calls
per 20 seconds — far slower than hooks fire during a busy turn. The daemon coalesces
updates onto a 2-second tick.

**Rich Presence needs no bot and no token.** The connection is authenticated by the
Discord desktop client you are already logged into. The only credential is a public
Application ID.

### Not breaking your agent

The hook binary runs inside your agent's process tree, so it follows three rules:

1. **Never writes to stdout** — Claude Code injects hook stdout into the model's
   context, so anything printed would become text the model reads.
2. **Always exits 0** — exit code 2 would block the agent's tool call outright.
3. **Bounded delivery** — socket calls time out after 250 ms. A cold start retries
   delivery for up to roughly one second so the first event is not lost.

If Discord is closed, the daemon keeps running and reconnects when it comes back.

## Commands

| Command | Does |
|---|---|
| `agent-presence install` | Add hooks to Claude Code and Codex, and set up T3 Code |
| `agent-presence install --uninstall` | Remove them again |
| `agent-presence config` | Edit settings in a menu, with a live card preview |
| `agent-presence status` | Daemon, live sessions, config and Application ID |
| `agent-presence sessions` | What each live session is doing, and which one is on the card |
| `agent-presence on` / `off` | Show or suppress the card, leaving the hooks in place |
| `agent-presence doctor` | Diagnose a card that is not appearing |
| `agent-presence update` | Upgrade through whatever installed the binary |
| `agent-presence update --check` | Report what is available, install nothing |
| `agent-presence restart` | Replace the daemon, or start one |
| `agent-presence stop` | Stop the daemon |
| `agent-presence debug-activity` | Push a test card, to check the Discord link |

Logs: `~/.config/agent-presence/agent-presence.log`. Raise the level with
`AGENT_PRESENCE_LOG=agent_presence=debug`.

## Discord application

Rich Presence identifies itself with a Discord **Application ID**. This is a public
value, not a secret — there is no bot user, no OAuth and no token, because the
connection is authenticated by the Discord desktop client you are already signed into.

An application ID ships with the binary, so nothing here is required. Set up your own
only if you want the card to carry your own name and artwork:

1. Create an application at [discord.com/developers/applications](https://discord.com/developers/applications).
   Its name becomes the bold first line of the card.
2. Under **Rich Presence → Art Assets**, upload images keyed exactly `claude` and
   `codex`. For T3 Code also `t3`, `antigravity`, `opencode`, `cursor`, `grok` and
   `kiro`; all of them are in [`assets/`](assets).
3. Copy the Application ID into your config:

```toml
client_id = "1234567890123456789"
```

Or export `AGENT_PRESENCE_CLIENT_ID` for a quick test without editing the config.

## Troubleshooting

**No card appears.** Run `agent-presence doctor`. Discord must be the desktop app —
the browser client has no IPC socket. Check that *Settings → Activity Privacy → Display
current activity as a status message* is on.

**Card is stuck.** `agent-presence restart`. `status` and `doctor` say so when the daemon
runs but does not answer.

**Card does not follow the focused window.** macOS needs to have granted
`agent-presence` Automation access to your terminal — check *System Settings → Privacy
& Security → Automation*. Ghostty is matched by working directory rather than terminal
device, so two sessions in the same repo can tie.

**Hooks not firing.** Restart the agent after `install` — both read their hook config at
startup. In Codex, also check `/hooks`: entries it does not trust yet are skipped.

## License

MIT
