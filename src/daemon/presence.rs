//! Turns a registry snapshot into a Discord activity.
//!
//! This is the **only** place that reads `cwd`, and therefore the only place that can
//! leak a project name off the machine. The privacy filter lives here on purpose.

use crate::config::{Config, Detail};
use crate::daemon::registry::Snapshot;
use crate::discord::{self, Assets, Button, Timestamps};
use crate::git::Checkout;
use globset::GlobSet;
use std::path::Path;

/// `hidden` is compiled by the caller and reused across ticks — building it here meant
/// recompiling every glob in the config every two seconds, and once per TUI frame.
pub fn build(snapshot: &Snapshot, config: &Config, hidden: &GlobSet) -> discord::Activity {
    let session = &snapshot.primary;
    let detail = effective_detail(session.cwd.as_deref(), config, hidden);
    let in_t3 = config.t3_code && session.t3_thread.is_some();
    let provider = session.provider;

    // Line 1: who is working, and on what (if allowed).
    let who = if in_t3 {
        format!("{T3_LABEL} · {}", provider.label())
    } else {
        provider.label().to_string()
    };
    let project = match (detail, project_label(session.cwd.as_deref())) {
        (Detail::Generic, _) | (_, None) => None,
        (_, Some(project)) => Some(match git_branch(session.cwd.as_deref()) {
            Some(branch) => format!("{project} · {branch}"),
            None => project,
        }),
    };
    // A thread title is the user's own words about the work, so it waits for `full`,
    // the level that already publishes file names. It replaces the branch, which in T3
    // is usually generated from the very same title.
    let title = session
        .title
        .as_deref()
        .filter(|_| in_t3 && detail == Detail::Full)
        .map(|t| t.chars().take(60).collect::<String>());
    let details = match (project, title) {
        (_, Some(title)) => match project_label(session.cwd.as_deref()) {
            Some(name) => format!("{name} · {title}"),
            None => title,
        },
        (Some(project), None) => project,
        (None, None) => who,
    };

    // Line 2: what it is doing, plus context that survives the filter.
    let mut state = session.activity.verb().to_string();
    if detail == Detail::Full {
        if let Some(target) = &session.target {
            state = format!("{state}: {target}");
        }
    }
    if config.show_model {
        if let Some(model) = session.model.as_deref().and_then(pretty_model) {
            state = format!("{state} · {model}");
        }
    }
    if snapshot.others > 0 {
        state = format!("{state} · +{} more", snapshot.others);
    }

    discord::Activity {
        kind: 0,
        details: Some(details),
        state: Some(state),
        // "Claude Code" in the member list says more than the application's "Agent". Only
        // while that line cannot be a project name: far more people see the list than
        // ever open the card.
        status_display_type: (detail == Detail::Generic).then_some(discord::SHOW_DETAILS),
        timestamps: Some(Timestamps {
            start: Some(snapshot.oldest_start_unix),
        }),
        assets: Some(if in_t3 {
            Assets {
                large_image: Some(T3_ASSET.to_string()),
                large_text: Some(T3_LABEL.to_string()),
                small_image: provider.asset_key().map(str::to_string),
                small_text: Some(provider.label().to_string()),
            }
        } else {
            Assets {
                large_image: provider.asset_key().map(str::to_string),
                large_text: Some(provider.label().to_string()),
                small_image: None,
                small_text: None,
            }
        }),
        buttons: (!config.buttons.is_empty()).then(|| {
            config
                .buttons
                .iter()
                .take(2)
                .map(|b| Button {
                    label: b.label.clone(),
                    url: b.url.clone(),
                })
                .collect()
        }),
    }
}

const T3_LABEL: &str = "T3 Code";
/// Art-asset key of the T3 Code logo in the Discord application.
const T3_ASSET: &str = "t3";

/// A hidden path is forced back to `Generic` no matter what `detail` says.
fn effective_detail(cwd: Option<&str>, config: &Config, hidden: &GlobSet) -> Detail {
    match cwd {
        Some(path) if config.detail != Detail::Generic && is_hidden(Path::new(path), hidden) => {
            Detail::Generic
        }
        _ => config.detail,
    }
}

/// Hiding a directory hides everything below it, and every worktree of a repository in
/// it: those usually live elsewhere, but their name and branch give the project away.
fn is_hidden(path: &Path, hidden: &GlobSet) -> bool {
    let covered = |path: &Path| path.ancestors().any(|dir| hidden.is_match(dir));
    !hidden.is_empty()
        && (covered(path)
            || Checkout::containing(path)
                .and_then(|checkout| checkout.main_root)
                .is_some_and(|root| covered(&root)))
}

fn git_branch(cwd: Option<&str>) -> Option<String> {
    Checkout::containing(Path::new(cwd?))?.branch()
}

fn project_label(cwd: Option<&str>) -> Option<String> {
    let name = Path::new(cwd?).file_name()?.to_string_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

/// The model's own name out of what a provider calls it, or `None` if there is none.
///
/// Gateways and clouds put more into this field: `anthropic/…` prefixes, `[1m]` for the
/// long context, and on Bedrock an ARN with the account number in it.
fn model_name(raw: &str) -> Option<&str> {
    let name = match raw.rfind("claude-") {
        Some(at) => &raw[at + "claude-".len()..],
        None if raw.starts_with("arn:") => return None,
        None => raw.rsplit('/').next()?,
    };
    let end = name
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ')))
        .unwrap_or(name.len());
    let name = name[..end].trim();
    let name = name.strip_suffix("-v1").unwrap_or(name);
    (!name.is_empty() && name.len() <= 40).then_some(name)
}

/// `claude-opus-4-8` → `Opus 4.8`; `gpt-5-codex` → `GPT 5 Codex`.
fn pretty_model(raw: &str) -> Option<String> {
    let cleaned = model_name(raw)?;
    // Drop dated suffixes like `-20251001`.
    let parts: Vec<&str> = cleaned
        .split('-')
        .filter(|p| !(p.len() >= 6 && p.chars().all(|c| c.is_ascii_digit())))
        .collect();

    // Only *trailing* numeric segments are a version: `opus-4-8` → Opus 4.8, while
    // `gpt-5-codex` keeps "codex" as part of the name.
    let split = parts
        .iter()
        .rposition(|p| !p.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map_or(0, |i| i + 1);
    let (name, version) = parts.split_at(split);

    let name = name
        .iter()
        .map(|p| {
            let upper = p.to_uppercase();
            if upper == "GPT" {
                upper
            } else {
                let mut c = p.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    let version: Vec<&str> = version.iter().copied().filter(|v| v.len() < 5).collect();
    Some(if version.is_empty() {
        name
    } else {
        format!("{name} {}", version.join("."))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::registry::Session;
    use crate::event::{Activity, Provider};
    use std::time::Instant;

    /// The matcher the daemon would have compiled for this config.
    fn hidden(config: &Config) -> globset::GlobSet {
        config.hidden_matcher()
    }

    fn snapshot(cwd: &str, others: usize) -> Snapshot {
        let now = Instant::now();
        Snapshot {
            primary: Session {
                provider: Provider::Claude,
                activity: Activity::Editing,
                cwd: Some(cwd.into()),
                model: Some("claude-opus-4-8".into()),
                target: Some("main.rs".into()),
                tty: None,
                t3_thread: None,
                title: None,
                started_unix: 1000,
                started: now,
                last_seen: now,
            },
            others,
            oldest_start_unix: 900,
        }
    }

    #[test]
    fn generic_default_never_leaks_the_project_name() {
        let a = build(
            &snapshot("/Users/me/secret-thing", 0),
            &Config::default(),
            &hidden(&Config::default()),
        );
        let rendered = format!("{:?}", a);
        assert!(
            !rendered.contains("secret-thing"),
            "default config leaked the repo name"
        );
        assert_eq!(a.details.as_deref(), Some("Claude Code"));
        assert_eq!(a.state.as_deref(), Some("Editing code · Opus 4.8"));
    }

    #[test]
    fn the_member_list_never_shows_a_project() {
        let shown = |config: &Config| {
            build(&snapshot("/w/secret", 0), config, &hidden(config)).status_display_type
        };
        assert_eq!(shown(&Config::default()), Some(discord::SHOW_DETAILS));
        assert_eq!(shown(&hiding(&[])), None);
        assert_eq!(shown(&hiding(&["/w/secret"])), Some(discord::SHOW_DETAILS));
    }

    fn hiding(patterns: &[&str]) -> Config {
        Config {
            detail: Detail::Full,
            hidden_paths: patterns.iter().map(|p| p.to_string()).collect(),
            ..Default::default()
        }
    }

    fn is_generic(cwd: &str, config: &Config) -> bool {
        build(&snapshot(cwd, 0), config, &hidden(config))
            .details
            .as_deref()
            == Some("Claude Code")
    }

    #[test]
    fn hiding_a_directory_covers_it_and_everything_below() {
        for pattern in ["/w/secret", "/w/secret/", "/w/secret/**"] {
            let config = hiding(&[pattern]);
            assert!(is_generic("/w/secret", &config), "{pattern}");
            assert!(is_generic("/w/secret/api/src", &config), "{pattern}");
            assert!(!is_generic("/w/secretary", &config), "{pattern}");
            assert!(!is_generic("/w", &config), "{pattern}");
        }
    }

    #[test]
    fn a_worktree_shows_its_own_branch_and_is_hidden_with_its_repository() {
        let dir = std::env::temp_dir().join(format!("ap-worktree-{}", std::process::id()));
        let git_dir = dir.join("repo/.git/worktrees/wt");
        let worktree = dir.join("elsewhere/wt");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();

        let cwd = worktree.to_str().unwrap();
        let open = hiding(&[]);
        let shown = build(&snapshot(cwd, 0), &open, &hidden(&open)).details;
        let hides = is_generic(cwd, &hiding(&[dir.join("repo").to_str().unwrap()]));
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(shown.as_deref(), Some("wt · feature"));
        assert!(hides, "hiding the repository must hide its worktrees");
    }

    #[test]
    fn only_the_model_name_leaves_the_machine() {
        for (raw, shown) in [
            ("claude-opus-4-8[1m]", Some("Opus 4.8")),
            ("anthropic/claude-opus-4-8", Some("Opus 4.8")),
            ("us.anthropic.claude-opus-4-8-20260101-v1:0", Some("Opus 4.8")),
            ("openai/gpt-5-codex", Some("GPT 5 Codex")),
            (
                "arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude-opus-4-8-v1:0",
                Some("Opus 4.8"),
            ),
            (
                "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/ab12cd",
                None,
            ),
        ] {
            assert_eq!(pretty_model(raw).as_deref(), shown, "{raw}");
        }
    }

    #[test]
    fn project_detail_shows_the_directory() {
        let config = Config {
            detail: Detail::Project,
            ..Default::default()
        };
        let a = build(
            &snapshot("/Users/me/secret-thing", 0),
            &config,
            &hidden(&config),
        );
        assert_eq!(a.details.as_deref(), Some("secret-thing"));
    }

    #[test]
    fn hidden_paths_override_the_detail_setting() {
        let config = Config {
            detail: Detail::Full,
            hidden_paths: vec!["/Users/me/work/**".into()],
            ..Default::default()
        };
        let a = build(
            &snapshot("/Users/me/work/client-repo", 0),
            &config,
            &hidden(&config),
        );
        assert_eq!(
            a.details.as_deref(),
            Some("Claude Code"),
            "hidden path must fall back to generic"
        );
    }

    #[test]
    fn full_detail_appends_the_target() {
        let config = Config {
            detail: Detail::Full,
            ..Default::default()
        };
        let a = build(&snapshot("/Users/me/repo", 0), &config, &hidden(&config));
        assert!(a.state.unwrap().starts_with("Editing code: main.rs"));
    }

    #[test]
    fn concurrent_sessions_are_counted() {
        let a = build(
            &snapshot("/Users/me/repo", 2),
            &Config::default(),
            &hidden(&Config::default()),
        );
        assert!(a.state.unwrap().ends_with("+2 more"));
    }

    #[test]
    fn model_names_are_humanised() {
        assert_eq!(pretty_model("claude-opus-4-8").as_deref(), Some("Opus 4.8"));
        assert_eq!(pretty_model("claude-sonnet-5").as_deref(), Some("Sonnet 5"));
        assert_eq!(pretty_model("gpt-5-codex").as_deref(), Some("GPT 5 Codex"));
        assert_eq!(
            pretty_model("claude-haiku-4-5-20251001").as_deref(),
            Some("Haiku 4.5"),
            "date suffix dropped"
        );
    }

    #[test]
    fn model_can_be_suppressed() {
        let config = Config {
            show_model: false,
            ..Default::default()
        };
        let a = build(&snapshot("/Users/me/repo", 0), &config, &hidden(&config));
        assert_eq!(a.state.as_deref(), Some("Editing code"));
    }

    /// A session inside T3, as the registry would hold it.
    fn in_t3(cwd: &str, provider: Provider) -> Snapshot {
        let mut snap = snapshot(cwd, 0);
        snap.primary.provider = provider;
        snap.primary.t3_thread = Some("thread".into());
        snap.primary.title = Some("Ship the T3 integration".into());
        snap
    }

    #[test]
    fn t3_sessions_wear_the_t3_logo_with_the_provider_as_badge() {
        let config = Config::default();
        let a = build(
            &in_t3("/Users/me/secret-thing", Provider::Antigravity),
            &config,
            &hidden(&config),
        );
        let assets = a.assets.unwrap();
        assert_eq!(assets.large_image.as_deref(), Some("t3"));
        assert_eq!(assets.small_image.as_deref(), Some("antigravity"));
        assert_eq!(assets.small_text.as_deref(), Some("Antigravity"));
        assert_eq!(a.details.as_deref(), Some("T3 Code · Antigravity"));
    }

    #[test]
    fn the_thread_title_waits_for_full_detail() {
        for detail in [Detail::Generic, Detail::Project] {
            let config = Config {
                detail,
                ..Default::default()
            };
            let a = build(
                &in_t3("/Users/me/repo", Provider::Claude),
                &config,
                &hidden(&config),
            );
            assert!(
                !format!("{a:?}").contains("Ship the T3"),
                "the title leaked at {detail:?}"
            );
        }
        let config = Config {
            detail: Detail::Full,
            ..Default::default()
        };
        let a = build(
            &in_t3("/Users/me/repo", Provider::Claude),
            &config,
            &hidden(&config),
        );
        assert_eq!(a.details.as_deref(), Some("repo · Ship the T3 integration"));
    }

    #[test]
    fn hidden_paths_hide_the_thread_title_too() {
        let config = Config {
            detail: Detail::Full,
            hidden_paths: vec!["/Users/me/work/**".into()],
            ..Default::default()
        };
        let a = build(
            &in_t3("/Users/me/work/client", Provider::Claude),
            &config,
            &hidden(&config),
        );
        assert_eq!(a.details.as_deref(), Some("T3 Code · Claude Code"));
    }

    #[test]
    fn turning_t3_off_restores_the_plain_card() {
        let config = Config {
            t3_code: false,
            ..Default::default()
        };
        let a = build(
            &in_t3("/Users/me/repo", Provider::Claude),
            &config,
            &hidden(&config),
        );
        assert_eq!(a.details.as_deref(), Some("Claude Code"));
        assert_eq!(a.assets.unwrap().large_image.as_deref(), Some("claude"));
    }
}
