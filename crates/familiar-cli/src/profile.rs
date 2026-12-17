//! `familiar profile` and `familiar focus`: which profile the daemon applies.
//! See docs/profiles.md.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, anyhow};
use familiar_core::config::{Config, Match};
use familiar_core::profiles::DEFAULT;

use crate::{Cli, daemon, print_json, via_daemon};

fn not_running() -> anyhow::Error {
    anyhow!("familiard is not running")
}

/// Shows the active profile, or pins `name`, or with `auto` follows the
/// focused window again.
pub fn run(cli: &Cli, name: Option<&str>, auto: bool) -> Result<()> {
    if auto || name.is_some() {
        let name = name.unwrap_or("");
        let now = via_daemon(cli, async |d| {
            let m = d.manager().await?;
            m.set_profile(name).await.map_err(daemon::clean)?;
            Ok((m.profile().await?, m.profile_pinned().await?))
        })?;
        let (active, pinned) = now.ok_or_else(not_running)?;
        if !cli.json {
            println!("{}", describe(&active, pinned));
        }
        return Ok(());
    }

    let shown = via_daemon(cli, async |d| {
        let m = d.manager().await?;
        Ok((m.profile().await?, m.profile_pinned().await?, m.profiles().await?, m.config_path().await?))
    })?;
    let (active, pinned, names, path) = shown.ok_or_else(not_running)?;
    // Match rules are not published, so they are read from the daemon's file.
    let config = Config::load(Path::new(&path));
    let rule = |name: &str| config.as_ref().ok().and_then(|c| c.profile.get(name)).and_then(|p| p.matches.clone());

    if cli.json {
        let list: Vec<_> = names
            .iter()
            .map(|n| {
                let m = rule(n).unwrap_or_default();
                serde_json::json!({
                    "name": n,
                    "match": { "app-id": m.app_id, "exe": m.exe, "title": m.title },
                })
            })
            .collect();
        return print_json(&serde_json::json!({ "profile": active, "pinned": pinned, "profiles": list }));
    }
    println!("{}", describe(&active, pinned));
    let width = names.iter().map(String::len).max().unwrap_or(0);
    for n in &names {
        let mark = if *n == active { "*" } else { " " };
        let when = match rule(n) {
            _ if config.is_err() => String::new(),
            Some(m) if m.fields() > 0 => matching(&m),
            _ if n == DEFAULT => "when nothing else matches".to_string(),
            _ => "only when pinned".to_string(),
        };
        println!("{}", format!("{mark} {n:<width$}  {when}").trim_end());
    }
    if config.is_err() {
        eprintln!("note: match rules are not shown because the config file does not load; see familiar check");
    }
    Ok(())
}

/// Reports a focused window to the daemon.
pub fn focus(cli: &Cli, app_id: Option<&str>, title: Option<&str>, exe: Option<&str>) -> Result<()> {
    let window: HashMap<&str, &str> =
        [("app-id", app_id), ("title", title), ("exe", exe)].into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
    via_daemon(cli, async |d| d.manager().await?.report_focus(window).await.map_err(daemon::clean))?
        .ok_or_else(not_running)
}

/// The line `familiar status` shows, unless the default profile is applied
/// because nothing else was chosen.
pub async fn status_line(m: &daemon::ManagerProxy<'_>) -> Option<String> {
    // A daemon without profiles has none to give.
    let active = m.profile().await.ok()?;
    let pinned = m.profile_pinned().await.unwrap_or_default();
    (active != DEFAULT || pinned).then(|| describe(&active, pinned))
}

fn describe(active: &str, pinned: bool) -> String {
    if pinned {
        format!("profile {active}, pinned; `familiar profile --auto` follows the focused window again")
    } else {
        format!("profile {active}, following the focused window")
    }
}

/// A match rule in words, such as `app-id "gimp" and title contains "Export"`.
fn matching(m: &Match) -> String {
    let parts: Vec<String> = [
        m.app_id.as_ref().map(|v| format!("app-id {v:?}")),
        m.exe.as_ref().map(|v| format!("exe {v:?}")),
        m.title.as_ref().map(|v| format!("title contains {v:?}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    parts.join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reported_title_may_start_with_a_dash() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["familiar", "focus", "--app-id", "kitty", "--title", "-zsh"]).unwrap();
        assert!(matches!(cli.command, crate::Command::Focus { title: Some(t), .. } if t == "-zsh"));
    }

    #[test]
    fn match_rules_read_as_words() {
        let m = Match { app_id: Some("gimp".into()), exe: None, title: Some("Export".into()) };
        assert_eq!(matching(&m), "app-id \"gimp\" and title contains \"Export\"");
        assert_eq!(describe("gimp", false), "profile gimp, following the focused window");
        assert!(describe("video", true).starts_with("profile video, pinned"));
    }

    #[test]
    fn arguments_parse() {
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "familiar",
            "focus",
            "--app-id",
            "gimp",
            "--title",
            "Export",
            "--exe",
            "/usr/bin/gimp",
        ]);
        let crate::Command::Focus { app_id, title, exe } = cli.unwrap().command else { panic!("expected focus") };
        assert_eq!(
            (app_id.as_deref(), title.as_deref(), exe.as_deref()),
            (Some("gimp"), Some("Export"), Some("/usr/bin/gimp"))
        );
        let cli = Cli::try_parse_from(["familiar", "profile", "--auto"]).unwrap();
        assert!(matches!(cli.command, crate::Command::Profile { name: None, auto: true }));
        assert!(Cli::try_parse_from(["familiar", "profile", "gimp", "--auto"]).is_err());
    }
}
