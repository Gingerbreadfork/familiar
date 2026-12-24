//! A single text file with what is needed to understand a bug report.
//! Nothing is sent anywhere; the user reads the file and shares it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, time};

use anyhow::{Context, Result};
use familiar_core::config::Config;
use hidpp::Policy;

use crate::{daemon, discover, dump, runtime};

fn section(out: &mut String, title: &str) {
    let _ = write!(out, "\n## {title}\n\n");
}

fn command(out: &mut String, program: &str, args: &[&str]) {
    match Command::new(program).args(args).output() {
        Ok(o) => {
            out.push_str(&String::from_utf8_lossy(&o.stdout));
            out.push_str(&String::from_utf8_lossy(&o.stderr));
        }
        Err(e) => {
            let _ = writeln!(out, "({program} not available: {e})");
        }
    }
}

fn file(out: &mut String, path: &Path) {
    match fs::read_to_string(path) {
        Ok(t) => {
            let _ = writeln!(out, "# {}\n{t}", path.display());
        }
        Err(e) => {
            let _ = writeln!(out, "# {}: {e}", path.display());
        }
    }
}

fn os_release() -> String {
    fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_else(|| "unknown".into())
}

/// A value the daemon was asked for, or that it could not say, which an
/// older daemon cannot for what it does not have yet.
fn said<T: std::fmt::Debug>(asked: zbus::Result<T>) -> String {
    asked.map_or_else(|_| "unknown".into(), |v| format!("{v:?}"))
}

/// Writes what the daemon says about itself and its devices, and notes the
/// config file it reads in `config`. Returns whether it is running.
async fn daemon_view(out: &mut String, config: &mut Option<PathBuf>) -> Result<bool> {
    let Some(d) = daemon::connect().await else { return Ok(false) };
    let m = d.manager().await?;
    let path = m.config_path().await?;
    let _ = writeln!(out, "familiard {}, config {path}", m.version().await?);
    *config = Some(PathBuf::from(path));
    let _ = writeln!(out, "config error: {}", said(m.config_error().await));
    let _ = writeln!(out, "conflicts: {:?}", m.conflicts().await?);
    let _ = writeln!(out, "profile: {}, pinned: {}", said(m.profile().await), said(m.profile_pinned().await));
    let _ = writeln!(out, "profiles: {}", said(m.profiles().await));
    for dev in d.devices().await? {
        let _ = writeln!(out, "\n{} ({})", dev.name().await?, dev.unit_id().await?);
        let _ = writeln!(out, "  endpoint {} index {}", dev.endpoint().await?, dev.index().await?);
        let _ = writeln!(out, "  online {}", dev.online().await?);
        let _ = writeln!(out, "  battery {}% {}", dev.battery_percent().await?, dev.battery_status().await?);
        let _ = writeln!(out, "  settings {:?}", daemon::settings(&dev).await?);
        let _ = writeln!(out, "  configured {:?}", daemon::configured(&dev).await?);
        let _ = writeln!(out, "  apply errors {:?}", dev.apply_errors().await?);
        let _ = writeln!(out, "  last applied {}", daemon::ago(dev.last_applied().await?));
        let _ = writeln!(out, "  last reconnect {} ms", dev.reconnect_ms().await?);
    }
    Ok(true)
}

/// A name the user chose, as its length, which is all a bug report needs of it.
fn masked(name: &serde_json::Value) -> serde_json::Value {
    format!("({} characters)", name.as_str().map_or(0, |n| n.chars().count())).into()
}

/// Leaves out the names of the computers the mouse is paired with, and the
/// name the mouse was given when that is not its model's.
fn mask_names(dump: &mut serde_json::Value) {
    if dump.get("friendly_name") != dump.get("name")
        && let Some(given) = dump.get_mut("friendly_name").filter(|n| n.is_string())
    {
        *given = masked(given);
    }
    let hosts = dump.get_mut("hosts").and_then(|h| h.as_array_mut());
    for host in hosts.into_iter().flatten() {
        if let Some(name) = host.get_mut("name") {
            *name = masked(name);
        }
    }
}

/// Writes `private` as `shown` wherever it stands as a whole part of a path
/// or a word of its own, and not where it is the start of a longer name.
fn hide(text: &str, private: &str, shown: &str) -> String {
    let private = private.trim_end_matches('/');
    if private.is_empty() {
        return text.to_string();
    }
    let name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(private) {
        let after = &rest[at + private.len()..];
        let whole = !rest[..at].ends_with(name) && !after.starts_with(name);
        out.push_str(&rest[..at]);
        out.push_str(if whole { shown } else { private });
        rest = after;
    }
    out + rest
}

/// Takes the home directory, which holds the user's name, and the host name
/// out of the report.
fn without_names(text: &str) -> String {
    let text = match std::env::var("HOME") {
        Ok(home) => hide(text, &home, "<home>"),
        Err(_) => text.to_string(),
    };
    hide(&text, &familiar_core::config::hostname(), "<hostname>")
}

/// Writes the report and returns where it went.
pub fn write(path: Option<&Path>, hidraw: Option<&Path>, index: Option<u8>) -> Result<PathBuf> {
    let mut out = String::new();
    let now = time::SystemTime::now().duration_since(time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = writeln!(out, "# Familiar diagnostics\n");
    let _ = writeln!(out, "familiar {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out, "created at unix time {now}");
    let _ = writeln!(out, "system {}", os_release());
    command(&mut out, "uname", &["-srm"]);
    let _ = writeln!(out, "desktop {}", std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default());
    let _ = writeln!(out, "session {}", std::env::var("XDG_SESSION_TYPE").unwrap_or_default());

    section(&mut out, "HID++ endpoints");
    match hidpp_hidraw::enumerate() {
        Ok(list) if list.is_empty() => out.push_str("none found\n"),
        Ok(list) => {
            for i in list {
                let _ = writeln!(
                    out,
                    "{}  bus {:02x}  {:04x}:{:04x}  driver {}  reports {:?}  {}",
                    i.path.display(),
                    i.bus,
                    i.vendor,
                    i.product,
                    i.driver,
                    i.kinds,
                    i.name
                );
            }
        }
        Err(e) => {
            let _ = writeln!(out, "cannot list hidraw devices: {e}");
        }
    }

    section(&mut out, "Device");
    match discover::select(hidraw, index, Policy::Normal) {
        Ok(mut sel) => match dump::collect(&mut sel.device, sel.path.display().to_string()) {
            Ok(d) => {
                // One compact line per field keeps long lists such as DPI readable.
                let mut dump = serde_json::to_value(&d)?;
                mask_names(&mut dump);
                for (key, value) in dump.as_object().into_iter().flatten() {
                    let _ = writeln!(out, "{key}: {value}");
                }
            }
            Err(e) => {
                let _ = writeln!(out, "dump failed: {e:#}");
            }
        },
        Err(e) => {
            let _ = writeln!(out, "{e:#}");
        }
    }
    out.push('\n');

    section(&mut out, "Daemon");
    let rt = runtime()?;
    let mut view = String::new();
    let mut config_path = None;
    match rt.block_on(daemon_view(&mut view, &mut config_path)) {
        Ok(true) => out.push_str(&view),
        Ok(false) => out.push_str("familiard is not running\n"),
        Err(e) => {
            let _ = writeln!(out, "{view}\nerror talking to familiard: {e:#}");
        }
    }
    let config_path = config_path.unwrap_or_else(Config::default_path);
    // The log has a section of its own below, without the host name.
    command(&mut out, "systemctl", &["--user", "--no-pager", "--lines=0", "status", "familiard.service"]);

    section(&mut out, "Config");
    file(&mut out, &config_path);
    match Config::load(&config_path) {
        Ok(c) => {
            for inc in &c.included {
                file(&mut out, inc);
            }
            for problem in c.problems() {
                let _ = writeln!(out, "does nothing: {problem}");
            }
        }
        Err(e) => {
            let _ = writeln!(out, "does not load, so included files are not shown: {}", e.to_string().trim_end());
        }
    }

    section(&mut out, "Recent daemon log");
    command(
        &mut out,
        "journalctl",
        &["--user", "-u", "familiard.service", "-n", "200", "--no-pager", "--no-hostname", "-o", "short-iso"],
    );

    let out = without_names(&out);
    let path = path.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(format!("familiar-diagnostics-{now}.txt")));
    fs::write(&path, out).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use hidpp::features::hosts::Host;

    use super::*;

    #[test]
    fn names_the_user_chose_are_left_out() {
        let hosts = dump::Field::Ok(vec![
            Host { index: 0, paired: true, name: "desk".into() },
            Host { index: 1, paired: false, name: String::new() },
        ]);
        let mut d = serde_json::json!({ "name": "MX Master 4", "friendly_name": "Sam's mouse", "hosts": hosts });
        mask_names(&mut d);
        assert_eq!(d["hosts"][0]["name"], "(4 characters)");
        assert_eq!(d["hosts"][1]["name"], "(0 characters)");
        assert_eq!(d["hosts"][0]["paired"], true);
        assert_eq!(d["friendly_name"], "(11 characters)");
        assert_eq!(d["name"], "MX Master 4");

        let mut same = serde_json::json!({ "name": "MX Master 4", "friendly_name": "MX Master 4" });
        mask_names(&mut same);
        assert_eq!(same["friendly_name"], "MX Master 4", "the model's own name says nothing about the user");

        let failed: dump::Field<Vec<Host>> = dump::Field::Err { error: "no reply".into() };
        let mut d = serde_json::json!({ "hosts": failed });
        mask_names(&mut d);
        assert_eq!(d["hosts"]["error"], "no reply");
    }

    #[test]
    fn only_whole_names_are_hidden() {
        let home = |text: &str| hide(text, "/home/sam", "<home>");
        assert_eq!(home("/home/sam/.config/familiar/config.toml"), "<home>/.config/familiar/config.toml");
        assert_eq!(home("cd /home/sam; ls '/home/sam'"), "cd <home>; ls '<home>'");
        assert_eq!(home("/home/samuel/x and /home/sam-two"), "/home/samuel/x and /home/sam-two");
        assert_eq!(hide("/home/sam/x", "/home/sam/", "<home>"), "<home>/x");
        assert_eq!(hide("anything", "", "<home>"), "anything");
        assert_eq!(hide("/", "/", "<home>"), "/");

        let host = |text: &str| hide(text, "desk", "<hostname>");
        assert_eq!(host("# /c/hosts/desk.toml"), "# /c/hosts/<hostname>.toml");
        assert_eq!(host("desktop GNOME"), "desktop GNOME");
    }
}
