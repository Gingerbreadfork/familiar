//! Checks the installation and says how to fix each problem found.
//! Gathering only reads sysfs, /proc, file metadata, systemd state and the
//! daemon's D-Bus properties; it never opens a device node.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};
use familiar_core::config::{Config, ConfigError};
use serde::Serialize;

use crate::{daemon, print_json, runtime};

const RULE: &str = "70-familiar.rules";
const RULE_DIRS: &[&str] = &["/etc/udev/rules.d", "/run/udev/rules.d", "/usr/lib/udev/rules.d", "/lib/udev/rules.d"];
const INSTALL_RULE: &str = "sudo cp packaging/udev/70-familiar.rules /etc/udev/rules.d/";
const RELOAD_RULES: &str = "sudo udevadm control --reload && sudo udevadm trigger";
const RESTART: &str = "systemctl --user restart familiard";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Allowed,
    Denied,
    Missing,
}

struct Endpoint {
    path: PathBuf,
    name: String,
    vendor: u16,
    product: u16,
    driver: String,
    access: Access,
}

struct Device {
    name: String,
    online: bool,
    apply_errors: Vec<String>,
}

/// What `systemctl --user` says about the service.
struct Systemd {
    enabled: String,
    active: String,
    graphical_session: bool,
}

enum Service {
    Running {
        version: String,
        devices: Vec<Device>,
    },
    /// On the bus, but reading its properties failed.
    Unreadable(String),
    /// Not on the bus. `None` when systemd could not be asked.
    Stopped(Option<Systemd>),
}

enum ConfigState {
    Missing,
    Valid,
    Invalid(String),
}

struct Facts {
    version: String,
    udev_rule: Option<PathBuf>,
    endpoints: Result<Vec<Endpoint>, String>,
    uinput: Access,
    service: Service,
    config_path: PathBuf,
    config: ConfigState,
    conflicts: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Ok,
    Note,
    Problem,
}

#[derive(Debug, Serialize)]
struct Finding {
    check: &'static str,
    level: Level,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fix: Vec<String>,
}

impl Finding {
    fn ok(check: &'static str, message: impl Into<String>) -> Self {
        Finding { check, level: Level::Ok, message: message.into(), fix: Vec::new() }
    }

    fn note(check: &'static str, message: impl Into<String>) -> Self {
        Finding { check, level: Level::Note, message: message.into(), fix: Vec::new() }
    }

    fn problem(check: &'static str, message: impl Into<String>, fix: &[&str]) -> Self {
        let fix = fix.iter().map(|s| s.to_string()).collect();
        Finding { check, level: Level::Problem, message: message.into(), fix }
    }
}

/// Checks `path` with access(2), which honours the ACLs udev grants.
fn access(path: &Path, mode: libc::c_int) -> Access {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return Access::Missing };
    // SAFETY: c is a valid NUL-terminated string that outlives the call.
    if unsafe { libc::access(c.as_ptr(), mode) } == 0 {
        return Access::Allowed;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOENT) => Access::Missing,
        _ => Access::Denied,
    }
}

/// Trimmed stdout of `systemctl --user args`, or `None` when systemctl cannot run.
fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new("systemctl").arg("--user").args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn systemd() -> Option<Systemd> {
    // An empty answer means the user's systemd instance could not be reached.
    let active = systemctl(&["is-active", "familiard.service"]).filter(|s| !s.is_empty())?;
    Some(Systemd {
        enabled: systemctl(&["is-enabled", "familiard.service"]).unwrap_or_default(),
        active,
        graphical_session: systemctl(&["is-active", "graphical-session.target"]).as_deref() == Some("active"),
    })
}

/// A config error without the excerpt of the file that TOML errors carry.
fn describe(e: &ConfigError) -> String {
    let ConfigError::Parse { path, source } = e else { return e.to_string() };
    let line = source.span().and_then(|span| {
        let text = std::fs::read(path).ok()?;
        Some(text.get(..span.start)?.iter().filter(|b| **b == b'\n').count() + 1)
    });
    match line {
        Some(n) => format!("{}, line {n}: {}", path.display(), source.message()),
        None => format!("{}: {}", path.display(), source.message()),
    }
}

fn check_config(path: &Path) -> ConfigState {
    if !path.exists() {
        return ConfigState::Missing;
    }
    let config = match Config::load(path) {
        Ok(c) => c,
        Err(e) => return ConfigState::Invalid(describe(&e)),
    };
    match config.buttons("default").and_then(|_| config.wheels("default")) {
        Ok(_) => ConfigState::Valid,
        Err(e) => ConfigState::Invalid(format!("{}: profile \"default\": {e}", path.display())),
    }
}

fn gather() -> Result<Facts> {
    let endpoints = hidpp_hidraw::enumerate().map_err(|e| e.to_string()).map(|list| {
        list.into_iter()
            .map(|i| Endpoint {
                access: access(&i.path, libc::R_OK | libc::W_OK),
                path: i.path,
                name: i.name,
                vendor: i.vendor,
                product: i.product,
                driver: i.driver,
            })
            .collect()
    });
    let snapshot = runtime()?.block_on(async { Some(daemon::connect().await?.snapshot().await) });
    let (service, config_path, conflicts) = match snapshot {
        Some(Ok(s)) => {
            let devices = s
                .devices
                .into_iter()
                .map(|d| Device { name: d.name, online: d.online, apply_errors: d.apply_errors })
                .collect();
            (Service::Running { version: s.version, devices }, PathBuf::from(s.config_path), s.conflicts)
        }
        Some(Err(e)) => {
            (Service::Unreadable(format!("{e:#}")), Config::default_path(), familiar_core::conflicts::running())
        }
        None => (Service::Stopped(systemd()), Config::default_path(), familiar_core::conflicts::running()),
    };
    Ok(Facts {
        version: env!("CARGO_PKG_VERSION").to_string(),
        udev_rule: RULE_DIRS.iter().map(|d| Path::new(d).join(RULE)).find(|p| p.exists()),
        endpoints,
        uinput: access(Path::new("/dev/uinput"), libc::W_OK),
        service,
        config: check_config(&config_path),
        config_path,
        conflicts,
    })
}

fn judge(f: &Facts) -> Vec<Finding> {
    let mut out = Vec::new();

    match &f.udev_rule {
        Some(p) => out.push(Finding::ok("udev", format!("udev rule installed at {}", p.display()))),
        None => out.push(Finding::problem(
            "udev",
            format!("the udev rule {RULE} is not installed, so only root can reach the mouse"),
            &[INSTALL_RULE, RELOAD_RULES],
        )),
    }
    let access_fix: &[&str] = if f.udev_rule.is_some() {
        &[RELOAD_RULES, "if that does not help, log out and back in; access is given only to a local login"]
    } else {
        &["install the udev rule as shown above"]
    };

    match &f.endpoints {
        Err(e) => out.push(Finding::problem("hidraw", format!("cannot list hidraw devices: {e}"), &[])),
        Ok(list) if list.is_empty() => {
            out.push(Finding::note("hidraw", "no receiver or mouse found; plug the receiver in or switch the mouse on"))
        }
        Ok(list) => {
            for e in list {
                let driver = if e.driver.is_empty() { "no driver" } else { &e.driver };
                let what =
                    format!("{}: {} ({:04x}:{:04x}, driver {driver})", e.path.display(), e.name, e.vendor, e.product);
                out.push(match e.access {
                    Access::Allowed => Finding::ok("hidraw", what),
                    _ => Finding::problem("hidraw", format!("{what} cannot be read and written by you"), access_fix),
                });
            }
        }
    }

    const UINPUT_NEEDED: &str = "so buttons set to keys and smooth scrolling cannot work";
    out.push(match f.uinput {
        Access::Allowed => Finding::ok("uinput", "/dev/uinput is writable"),
        Access::Missing => Finding::problem(
            "uinput",
            format!("/dev/uinput does not exist, {UINPUT_NEEDED}"),
            &["sudo modprobe uinput"],
        ),
        Access::Denied => {
            Finding::problem("uinput", format!("/dev/uinput is not writable by you, {UINPUT_NEEDED}"), access_fix)
        }
    });

    out.push(match &f.service {
        Service::Running { version, .. } if *version == f.version => {
            Finding::ok("service", format!("familiard {version} is running"))
        }
        Service::Running { version, .. } => Finding::problem(
            "service",
            format!("familiard {version} is running, but this familiar is {}", f.version),
            &[RESTART],
        ),
        Service::Unreadable(e) => {
            Finding::problem("service", format!("familiard is on the session bus but did not answer: {e}"), &[RESTART])
        }
        Service::Stopped(None) => Finding::problem(
            "service",
            "familiard is not running, and systemd could not be asked why",
            &["start familiard from your session's startup commands"],
        ),
        Service::Stopped(Some(s)) => stopped(s),
    });

    out.push(match &f.config {
        ConfigState::Missing => Finding::note("config", format!("no config file yet at {}", f.config_path.display())),
        ConfigState::Valid => Finding::ok("config", format!("config file {} is valid", f.config_path.display())),
        ConfigState::Invalid(e) => Finding::problem(
            "config",
            format!("config file has an error: {e}"),
            &["correct the file; familiard picks up the edit straight away"],
        ),
    });

    out.push(match f.conflicts.as_slice() {
        [] => Finding::ok("conflicts", "no other mouse tool is running"),
        names => {
            let (verb, pronoun) = if names.len() == 1 { ("is", "it") } else { ("are", "them") };
            Finding::problem(
                "conflicts",
                format!("{} {verb} running and may change settings back", names.join(", ")),
                &[&format!("quit {pronoun} and stop {pronoun} starting at login")],
            )
        }
    });

    if let Service::Running { devices, .. } = &f.service {
        if devices.is_empty() {
            out.push(Finding::note("device", "familiard has not seen a mouse yet"));
        }
        for d in devices {
            out.push(if d.online {
                Finding::ok("device", format!("{} is online", d.name))
            } else {
                Finding::note("device", format!("{} is asleep or out of reach; move it to wake it", d.name))
            });
            for e in &d.apply_errors {
                out.push(Finding::problem("device", format!("{}: not applied: {e}", d.name), &[]));
            }
        }
    }
    out
}

/// Why the service is not running, judged from systemd's answers.
fn stopped(s: &Systemd) -> Finding {
    if s.enabled.is_empty() || s.enabled == "not-found" {
        Finding::problem(
            "service",
            "familiard is not running, and its systemd user service is not installed",
            &["reinstall the package, or run packaging/install-user.sh from the source directory"],
        )
    } else if s.active == "failed" {
        Finding::problem(
            "service",
            "familiard is not running: it stopped with an error",
            &["journalctl --user -u familiard -n 50", RESTART],
        )
    } else if s.enabled != "enabled" {
        Finding::problem(
            "service",
            format!("familiard is not running and is not set to start at login ({})", s.enabled),
            &["systemctl --user enable --now familiard"],
        )
    } else if !s.graphical_session {
        Finding::problem(
            "service",
            "familiard is not running: it starts with graphical-session.target, which this session has not \
             reached. Window managers reach it only when the session starts it, for example through uwsm.",
            &["systemctl --user start familiard, and add that to your window manager's startup commands"],
        )
    } else {
        Finding::problem(
            "service",
            format!("familiard is not running (systemd reports it {})", s.active),
            &["systemctl --user start familiard"],
        )
    }
}

pub fn run(json: bool) -> Result<()> {
    let findings = judge(&gather()?);
    if json {
        print_json(&findings)?;
    } else {
        for f in &findings {
            let mark = match f.level {
                Level::Ok => "ok",
                Level::Note => "note",
                Level::Problem => "problem",
            };
            println!("{mark:<8}{}", f.message);
            for (i, fix) in f.fix.iter().enumerate() {
                let label = if i == 0 { "fix:" } else { "" };
                println!("{:<8}{label:<5}{fix}", "");
            }
        }
    }
    match findings.iter().filter(|f| f.level == Level::Problem).count() {
        0 => Ok(()),
        1 => bail!("1 problem found"),
        n => bail!("{n} problems found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            version: "1.0.0".into(),
            udev_rule: Some(PathBuf::from("/usr/lib/udev/rules.d/70-familiar.rules")),
            endpoints: Ok(vec![Endpoint {
                path: PathBuf::from("/dev/hidraw3"),
                name: "Logitech USB Receiver".into(),
                vendor: 0x046d,
                product: 0xc548,
                driver: "logitech-djreceiver".into(),
                access: Access::Allowed,
            }]),
            uinput: Access::Allowed,
            service: Service::Running {
                version: "1.0.0".into(),
                devices: vec![Device { name: "MX Master 4".into(), online: true, apply_errors: Vec::new() }],
            },
            config_path: PathBuf::from("/home/u/.config/familiar/config.toml"),
            config: ConfigState::Valid,
            conflicts: Vec::new(),
        }
    }

    fn problems(f: &Facts) -> Vec<Finding> {
        judge(f).into_iter().filter(|f| f.level == Level::Problem).collect()
    }

    fn stopped_with(enabled: &str, active: &str, graphical_session: bool) -> Facts {
        let s = Systemd { enabled: enabled.into(), active: active.into(), graphical_session };
        Facts { service: Service::Stopped(Some(s)), ..healthy() }
    }

    #[test]
    fn healthy_system_has_no_problems() {
        let found = judge(&healthy());
        assert!(found.iter().all(|f| f.level == Level::Ok), "{found:?}");
        assert!(found.iter().any(|f| f.message.contains("driver logitech-djreceiver")));
    }

    #[test]
    fn missing_rule_gives_install_commands_and_explains_denied_nodes() {
        let mut f = healthy();
        f.udev_rule = None;
        if let Ok(list) = &mut f.endpoints {
            list[0].access = Access::Denied;
        }
        f.uinput = Access::Denied;
        let p = problems(&f);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].fix, [INSTALL_RULE, RELOAD_RULES]);
        assert_eq!(p[1].check, "hidraw");
        assert_eq!(p[1].fix, ["install the udev rule as shown above"]);
        assert_eq!(p[2].check, "uinput");
    }

    #[test]
    fn denied_node_with_rule_installed_suggests_reloading_rules() {
        let mut f = healthy();
        f.uinput = Access::Denied;
        let p = problems(&f);
        assert_eq!(p.len(), 1);
        assert!(p[0].message.contains("smooth scrolling"));
        assert_eq!(p[0].fix[0], RELOAD_RULES);
    }

    #[test]
    fn missing_uinput_suggests_loading_the_module() {
        let f = Facts { uinput: Access::Missing, ..healthy() };
        assert_eq!(problems(&f)[0].fix, ["sudo modprobe uinput"]);
    }

    #[test]
    fn no_endpoint_is_a_note() {
        let f = Facts { endpoints: Ok(Vec::new()), ..healthy() };
        assert!(problems(&f).is_empty());
        assert!(judge(&f).iter().any(|x| x.level == Level::Note && x.message.contains("plug the receiver in")));
    }

    #[test]
    fn version_mismatch_asks_for_a_restart() {
        let f = Facts { service: Service::Running { version: "0.9.0".into(), devices: Vec::new() }, ..healthy() };
        let p = problems(&f);
        assert_eq!(p.len(), 1);
        assert!(p[0].message.contains("0.9.0") && p[0].message.contains("1.0.0"));
        assert_eq!(p[0].fix, [RESTART]);
    }

    #[test]
    fn stopped_service_explains_why() {
        let p = problems(&stopped_with("enabled", "inactive", false));
        assert!(p[0].message.contains("graphical-session.target"));
        assert!(p[0].fix[0].contains("startup commands"));

        let p = problems(&stopped_with("disabled", "inactive", true));
        assert_eq!(p[0].fix, ["systemctl --user enable --now familiard"]);

        let p = problems(&stopped_with("not-found", "inactive", true));
        assert!(p[0].message.contains("not installed"));

        let p = problems(&stopped_with("enabled", "failed", true));
        assert!(p[0].fix[0].starts_with("journalctl"));

        let p = problems(&stopped_with("enabled", "inactive", true));
        assert_eq!(p[0].fix, ["systemctl --user start familiard"]);

        let f = Facts { service: Service::Stopped(None), ..healthy() };
        assert!(problems(&f)[0].message.contains("systemd could not be asked"));
    }

    #[test]
    fn device_checks_only_when_running() {
        let f = stopped_with("enabled", "inactive", true);
        assert!(judge(&f).iter().all(|x| x.check != "device"));
    }

    #[test]
    fn asleep_device_is_a_note_and_apply_errors_are_problems() {
        let devices =
            vec![Device { name: "MX Master 4".into(), online: false, apply_errors: vec!["dpi: device busy".into()] }];
        let f = Facts { service: Service::Running { version: "1.0.0".into(), devices }, ..healthy() };
        let found = judge(&f);
        assert!(found.iter().any(|x| x.level == Level::Note && x.message.contains("asleep")));
        let p = problems(&f);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].message, "MX Master 4: not applied: dpi: device busy");
    }

    #[test]
    fn config_states() {
        let f = Facts { config: ConfigState::Missing, ..healthy() };
        assert!(problems(&f).is_empty());
        let f = Facts { config: ConfigState::Invalid("line 3: expected a value".into()), ..healthy() };
        assert!(problems(&f)[0].message.ends_with("line 3: expected a value"));
    }

    #[test]
    fn conflicts_are_problems() {
        let f = Facts { conflicts: vec!["Solaar".into()], ..healthy() };
        let p = problems(&f);
        assert_eq!(p[0].message, "Solaar is running and may change settings back");
        assert_eq!(p[0].fix, ["quit it and stop it starting at login"]);
    }

    #[test]
    fn parse_errors_name_the_line_without_the_text() {
        let path = std::env::temp_dir().join(format!("familiar-doctor-{}.toml", std::process::id()));
        std::fs::write(&path, "version = 1\n\nsecret = \"unterminated\n").unwrap();
        let state = check_config(&path);
        std::fs::remove_file(&path).unwrap();
        let ConfigState::Invalid(e) = state else { panic!("expected an error") };
        assert!(e.contains("line 3"), "{e}");
        assert!(!e.contains("unterminated"), "{e}");
    }
}
