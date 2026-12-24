# agent-presence

Discord Rich Presence for Claude Code, Codex and T3 Code. One Rust binary (edition 2021, MSRV 1.85) that is both the
short-lived hook and the long-lived daemon. Runs on macOS, Linux and Windows.

## Commands

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
```

CI runs these on all three systems but has no Discord client. `docs/verification.md` lists the manual checks for a
release.

To try a build without touching your own setup, set `AGENT_PRESENCE_HOME` to a temporary folder; config, lock and
control socket all move there. Set `T3CODE_HOME` as well, or the daemon talks to the real T3 Code.
`install` ignores both and edits the real `~/.claude/settings.json` and `~/.codex/hooks.json`.
`AGENT_PRESENCE_LOG=agent_presence=debug` raises the log level.

## Map

| Where | What |
|---|---|
| `src/hook.rs`, `src/event.rs` | hook process; one parser for both agents' JSON |
| `src/ipc.rs` | local socket between hook, commands and daemon |
| `src/daemon/` | single instance and tick (`mod.rs`), sessions (`registry.rs`), card text (`presence.rs`), focused window (`focus.rs`) |
| `src/discord/` | Discord IPC client |
| `src/t3.rs`, `src/autostart.rs` | T3 Code server and token; login item |
| `src/install.rs`, `src/onboarding.rs`, `src/tui.rs` | hook wiring, first run, settings menu |
| `src/update.rs` | update check, delegates to the package manager |
| `plugin/`, `.claude-plugin/` | Claude Code plugin with the same hooks |
| `packaging/` | release notes, Homebrew and Scoop manifests |

## Rules

- **The hook never writes to stdout, always exits 0 and never waits unbounded.** Hook stdout ends up in the model's
  context, and exit code 2 blocks the tool call.
- **Hooks are one command string, no `args` array.** Cursor also runs the hooks in `~/.claude/settings.json` and ignores
  `args`; that once blocked every tool call.
- **Privacy is decided in `daemon/presence.rs`.** The default card names no repository, branch or file, and
  `hidden_paths` beats `detail`. Even at `full`, commands lose their arguments, paths keep the file name and URLs the
  host (`event.rs`). Any new text on the card needs a test for this.
- **One daemon per user.** The lock is held in the kernel, not by the pid file's existence. `tests/single_instance.rs`
  covers the races with real processes.
- **Discord allows about 5 updates per 20 s**, so changes go out on the 2 s tick, never per event.
- **The card is sticky on purpose:** without window focus, another session must be 10 s fresher to take over.
- **Never overwrite the binary.** Updates run the package manager that owns it, and automatic ones only while no session
  is live.
- **No console window may flash on Windows**, neither for the hook nor for the daemon.
- Claude hook events exist twice, in `install.rs` and `plugin/hooks/hooks.json`. A test compares them.

## Release

Set the version in `Cargo.toml` and `plugin/.claude-plugin/plugin.json` (a test compares them), run `cargo check` so
`Cargo.lock` follows, and add a `## vX.Y.Z` section to `RELEASE_NOTES.md`. After the merge, push the tag `vX.Y.Z`: it
publishes the GitHub release and updates the Homebrew tap and the Scoop bucket.
