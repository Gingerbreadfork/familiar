//! `familiar check`: load the config file the way the daemon does.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use familiar_core::config::Config;

#[derive(Debug, serde::Serialize)]
pub struct Outcome {
    pub path: PathBuf,
    pub ok: bool,
    /// Why the file would not load.
    pub error: Option<String>,
    /// Included files that were found and merged.
    pub included: Vec<PathBuf>,
    /// Bindings that load but can do nothing, such as a key name that is not known.
    pub problems: Vec<String>,
}

/// Loads `path` with its includes and resolves the default profile, which the
/// daemon does when it applies the file.
pub fn check(path: &Path) -> Outcome {
    let (error, included, problems) = match load(path) {
        Ok(c) => (None, c.included.clone(), c.problems()),
        Err(e) => (Some(e), Vec::new(), Vec::new()),
    };
    Outcome { path: path.to_path_buf(), ok: error.is_none(), error, included, problems }
}

fn load(path: &Path) -> Result<Config, String> {
    // The daemon runs without a missing file, but asking to check one is a mistake.
    if matches!(path.try_exists(), Ok(false)) {
        return Err(format!("{}: no such file", path.display()));
    }
    let config = Config::load(path).map_err(|e| e.to_string().trim_end().to_string())?;
    let profile = |e: String| format!("{}: profile \"default\": {e}", path.display());
    config.buttons("default").map_err(profile)?;
    config.wheels("default").map_err(profile)?;
    Ok(config)
}

/// The file the running daemon reads, or the usual place when it is not running.
fn default_file() -> PathBuf {
    let from_daemon = crate::runtime().ok().and_then(|rt| {
        rt.block_on(async {
            let d = familiar_client::connect().await?;
            let m = d.manager().await.ok()?;
            m.config_path().await.ok()
        })
    });
    from_daemon.map(PathBuf::from).unwrap_or_else(Config::default_path)
}

pub fn run(file: Option<PathBuf>, json: bool) -> Result<()> {
    let out = match file {
        Some(path) => check(&path),
        None => {
            let path = default_file();
            // Nobody named this file, and the daemon runs without one.
            if matches!(path.try_exists(), Ok(false)) {
                if json {
                    let nothing = Outcome { path, ok: true, error: None, included: Vec::new(), problems: Vec::new() };
                    crate::print_json(&nothing)?;
                } else {
                    println!("no config file at {}; nothing to check", path.display());
                }
                return Ok(());
            }
            check(&path)
        }
    };
    if json {
        crate::print_json(&out)?;
    } else if out.ok && out.problems.is_empty() {
        println!("config ok: {}", out.path.display());
    } else if out.ok {
        println!("config loads: {}", out.path.display());
        for p in &out.problems {
            println!("does nothing: {p}");
        }
    }
    match out.error {
        Some(e) => Err(anyhow!(e)),
        None if out.problems.is_empty() => Ok(()),
        None => Err(anyhow!("{} binding(s) can do nothing", out.problems.len())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn reports_the_file_and_what_is_wrong() {
        let dir = std::env::temp_dir().join(format!("familiar-check-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let missing = check(&path);
        assert!(!missing.ok);
        assert!(missing.error.unwrap().ends_with("config.toml: no such file"));

        fs::write(&path, "include = [\"extra.toml\"]\n[device.\"B042\"]\ndpi = 1600\n").unwrap();
        fs::write(dir.join("extra.toml"), "[profile.default.buttons]\nback = \"key:alt+left\"\n").unwrap();
        let good = check(&path);
        assert!(good.ok && good.error.is_none());
        assert_eq!(good.included, vec![dir.join("extra.toml")]);

        fs::write(dir.join("extra.toml"), "[profile.default.buttons]\nback = \"key:nope\"\n").unwrap();
        let bad = check(&path);
        assert!(!bad.ok);
        let e = bad.error.unwrap();
        assert!(e.contains("extra.toml") && e.contains("unknown key"), "{e}");

        fs::write(dir.join("extra.toml"), "[profile.default.buttons]\nback = \"key:KEY_NOPE\"\n").unwrap();
        let dead = check(&path);
        assert!(dead.ok, "it loads, so the daemon keeps the rest");
        assert_eq!(dead.problems, ["profile \"default\", back: unknown key KEY_NOPE"]);

        fs::write(&path, "[profile.default]\ninherit = \"other\"\n[profile.other]\ninherit = \"default\"\n").unwrap();
        assert!(check(&path).error.unwrap().contains("inherit loop"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
