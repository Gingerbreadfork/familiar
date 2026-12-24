//! `familiar bind` and `familiar unbind`: change what a button does in the
//! config file, then have familiard apply it, as the window does.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::builder::PossibleValuesParser;
use familiar_client::Daemon;
use familiar_core::actions::{Action, BUTTONS, Binding, Gestures};
use familiar_core::config::{self, Config};

const EXAMPLES: &str = "\
Examples:
  familiar bind                       list what each button does
  familiar bind back key:alt+left
  familiar bind haptic tap=key:super up=key:volumeup down=key:volumedown
  familiar bind gesture 'shell:notify-send hello'
  familiar unbind back

Giving gestures replaces the button's whole binding, so name every gesture it
should have. Quote an action that contains spaces. Several actions, or a
gesture given more than once, run one after another.";

#[derive(clap::Args)]
#[command(after_help = EXAMPLES)]
pub struct BindArgs {
    /// The button to show or change.
    #[arg(value_parser = PossibleValuesParser::new(BUTTONS))]
    button: Option<String>,
    /// Actions such as key:alt+left, or gesture=action pairs such as
    /// tap=key:super. Gestures replace everything the button had.
    #[arg(value_name = "ACTION")]
    actions: Vec<String>,
    /// The profile to show or change.
    #[arg(long, default_value = "default")]
    profile: String,
}

#[derive(clap::Args)]
pub struct UnbindArgs {
    #[arg(value_parser = PossibleValuesParser::new(BUTTONS))]
    button: String,
    /// The profile to change.
    #[arg(long, default_value = "default")]
    profile: String,
}

/// The actions given for each slot of a binding, in the order given.
#[derive(Default)]
struct Given {
    direct: Vec<Action>,
    gestures: Vec<(&'static str, Vec<Action>)>,
}

/// Reads the arguments after the button name. An argument is a gesture pair
/// when the text before its first `=` has no `:`, which no action can have
/// since every action other than `none` starts with its kind and a colon.
fn parse_binding(args: &[String]) -> Result<Binding, String> {
    let mut given = Given::default();
    for arg in args {
        match arg.split_once('=') {
            Some((name, action)) if !name.contains(':') => {
                let Some(&gesture) = Gestures::NAMES.iter().find(|g| **g == name) else {
                    return Err(format!("unknown gesture {name:?}; gestures are {}", Gestures::NAMES.join(", ")));
                };
                let action = action.parse().map_err(|e| format!("{gesture}: {e}"))?;
                match given.gestures.iter_mut().find(|(g, _)| *g == gesture) {
                    Some((_, list)) => list.push(action),
                    None => given.gestures.push((gesture, vec![action])),
                }
            }
            _ => given.direct.push(arg.parse().map_err(|e| format!("{e}"))?),
        }
    }
    given.into_binding()
}

impl Given {
    fn into_binding(self) -> Result<Binding, String> {
        if !self.direct.is_empty() && !self.gestures.is_empty() {
            return Err("give actions, or gesture=action pairs, not both".into());
        }
        if self.gestures.is_empty() {
            return Ok(Binding::Direct(slot(self.direct)?));
        }
        let mut g = Gestures::default();
        for (name, actions) in self.gestures {
            let action = slot(actions).map_err(|e| format!("{name}: {e}"))?;
            *g.slot_mut(name).expect("a known gesture name") = Some(action);
        }
        if let Some(why) = g.conflict() {
            return Err(why.into());
        }
        Ok(Binding::Gestures(Box::new(g)))
    }
}

/// What a slot holds: the one action given, or a list of several.
fn slot(mut actions: Vec<Action>) -> Result<Action, String> {
    match actions.len() {
        0 => Err("no action given".into()),
        1 => Ok(actions.remove(0)),
        _ => Action::list(actions).map_err(|e| e.to_string()),
    }
}

/// A TOML string. JSON string escapes are valid in TOML basic strings.
fn quoted(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

/// An action as it is written in the config file: a string, or an array for a list.
fn render_action(a: &Action) -> String {
    match a {
        Action::List(list) => {
            let items: Vec<String> = list.iter().map(|a| quoted(&a.to_string())).collect();
            format!("[{}]", items.join(", "))
        }
        a => quoted(&a.to_string()),
    }
}

/// A binding as it is written in the config file.
fn render(b: &Binding) -> String {
    match b {
        Binding::Direct(a) => render_action(a),
        Binding::Gestures(g) => {
            let pairs: Vec<String> = g.set().map(|(name, a)| format!("{name} = {}", render_action(a))).collect();
            format!("{{ {} }}", pairs.join(", "))
        }
    }
}

fn action_json(a: &Action) -> serde_json::Value {
    match a {
        Action::List(list) => list.iter().map(|a| serde_json::Value::from(a.to_string())).collect(),
        a => a.to_string().into(),
    }
}

fn to_json(b: &Binding) -> serde_json::Value {
    match b {
        Binding::Direct(a) => action_json(a),
        Binding::Gestures(g) => g.set().map(|(name, a)| (name.to_string(), action_json(a))).collect(),
    }
}

/// Loads the file as it is, so nothing is written on top of a mistake.
fn load(path: &Path) -> Result<Config> {
    Config::load(path)
        .map_err(|e| anyhow!("{}", e.to_string().trim_end()))
        .context("the config file does not load, so nothing was changed; fix it first")
}

/// The nearest profile, starting with `profile` itself, whose own table binds `button`.
fn bound_in(config: &Config, profile: &str, button: &str) -> Option<String> {
    let mut at = Some(profile.to_string());
    for _ in 0..=config.profile.len() {
        let name = at?;
        let p = config.profile.get(&name)?;
        if p.buttons.contains_key(button) {
            return Some(name);
        }
        at = p.inherit.clone();
    }
    None
}

#[derive(Debug, PartialEq)]
struct Row {
    button: &'static str,
    binding: Option<Binding>,
    /// The profile the binding comes from, when it is set.
    from: Option<String>,
}

fn list(path: &Path, profile: &str) -> Result<Vec<Row>> {
    let config = load(path)?;
    if profile != "default" && !config.profile.contains_key(profile) {
        bail!("no profile {profile:?} in {}", path.display());
    }
    let mut buttons = config.buttons(profile).map_err(|e| anyhow!("profile {profile:?}: {e}"))?;
    Ok(BUTTONS
        .iter()
        .map(|&button| Row { button, binding: buttons.remove(button), from: bound_in(&config, profile, button) })
        .collect())
}

#[derive(Debug, PartialEq)]
enum Saved {
    Bound {
        line: String,
        new_profile: bool,
    },
    Unbound,
    /// The profile's own binding is gone, so the one from the named profile applies.
    Inherited(String),
    AlreadyNormal,
}

/// Writes one button of `profile` in the file at `path`; `None` removes its binding.
fn save(path: &Path, profile: &str, button: &str, binding: Option<&Binding>) -> Result<Saved> {
    let config = load(path)?;
    let saved = match binding {
        Some(b) => Saved::Bound {
            line: format!("{button} = {}", render(b)),
            new_profile: profile != "default" && !config.profile.contains_key(profile),
        },
        None => match bound_in(&config, profile, button) {
            None => return Ok(Saved::AlreadyNormal),
            Some(from) if from != profile => bail!(
                "profile {profile:?} inherits {button} from {from:?}, so it was not changed; \
                 to change it there: familiar unbind {button} --profile {from}"
            ),
            Some(_) => {
                let parent = config.profile.get(profile).and_then(|p| p.inherit.as_deref());
                match parent.and_then(|p| bound_in(&config, p, button)) {
                    Some(from) => Saved::Inherited(from),
                    None => Saved::Unbound,
                }
            }
        },
    };
    config::persist_button(path, profile, button, binding)
        .map_err(|e| anyhow!("{}", e.to_string().trim_end()))
        .context("not saved")?;
    Ok(saved)
}

/// The file the running daemon reads, or the usual place when it is not
/// running. A daemon that runs but cannot be asked is an error, since its
/// file may be another one.
async fn config_path(running: Option<&Daemon>) -> Result<PathBuf> {
    let Some(d) = running else { return Ok(Config::default_path()) };
    let asked = async { d.manager().await?.config_path().await.map_err(familiar_client::clean) };
    asked.await.map(PathBuf::from).context("familiard is running but did not say which config file it reads")
}

/// What the mouse could not take for `button`, from every online device.
async fn not_applied(d: &Daemon, button: &str) -> Vec<String> {
    let prefix = format!("{button}: ");
    let mut out = Vec::new();
    for dev in d.devices().await.unwrap_or_default() {
        if dev.online().await.unwrap_or(false) {
            out.extend(dev.apply_errors().await.unwrap_or_default().into_iter().filter(|e| e.starts_with(&prefix)));
        }
    }
    out
}

fn show(profile: &str, button: Option<&str>, json: bool) -> Result<()> {
    let path = crate::runtime()?.block_on(async { config_path(familiar_client::connect().await.as_ref()).await })?;
    let rows = list(&path, profile)?;
    let rows = rows.iter().filter(|r| button.is_none_or(|b| b == r.button));
    if json {
        let map: serde_json::Map<String, serde_json::Value> =
            rows.map(|r| (r.button.to_string(), r.binding.as_ref().map(to_json).unwrap_or_default())).collect();
        return crate::print_json(&map);
    }
    for r in rows {
        match (&r.binding, &r.from) {
            (None, _) => println!("# {} is normal", r.button),
            (Some(b), Some(from)) if from != profile => {
                println!("{} = {}  # from profile {from:?}", r.button, render(b))
            }
            (Some(b), _) => println!("{} = {}", r.button, render(b)),
        }
    }
    Ok(())
}

fn change(profile: &str, button: &str, binding: Option<&Binding>) -> Result<()> {
    crate::runtime()?.block_on(async {
        let running = familiar_client::connect().await;
        let path = config_path(running.as_ref()).await?;
        let saved = save(&path, profile, button, binding)?;
        // An inherited binding that takes over can fail to apply like a new one.
        let applies = !matches!(saved, Saved::Unbound);
        match saved {
            Saved::Bound { line, new_profile } => {
                if new_profile {
                    eprintln!(
                        "note: profile {profile:?} is new and starts empty; \
                         add inherit = \"default\" under [profile.{profile}] to start from the default buttons"
                    );
                }
                println!("{line}");
            }
            Saved::Unbound => println!("{button} is normal again"),
            Saved::Inherited(from) => println!("{button} now comes from profile {from:?}"),
            Saved::AlreadyNormal => {
                println!("{button} is already normal");
                return Ok(());
            }
        }
        let Some(d) = running else {
            eprintln!("note: familiard is not running; the change is saved and applies when it starts");
            return Ok(());
        };
        let reload = async { d.manager().await?.reload().await.map_err(familiar_client::clean) };
        reload.await.map_err(|e| anyhow!("saved, but the mouse was not updated: {e:#}"))?;
        if applies {
            for e in not_applied(&d, button).await {
                eprintln!("not applied: {e}");
            }
        }
        Ok(())
    })
}

pub fn bind(args: &BindArgs, json: bool) -> Result<()> {
    let Some(button) = &args.button else { return show(&args.profile, None, json) };
    if args.actions.is_empty() {
        return show(&args.profile, Some(button), json);
    }
    let binding = parse_binding(&args.actions).map_err(|e| anyhow!(e))?;
    change(&args.profile, button, Some(&binding))
}

pub fn unbind(args: &UnbindArgs) -> Result<()> {
    change(&args.profile, &args.button, None)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn parse(args: &[&str]) -> Result<Binding, String> {
        parse_binding(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    fn gestures(b: &Binding) -> Vec<(&'static str, String)> {
        let Binding::Gestures(g) = b else { panic!("expected gestures, got {b:?}") };
        g.set().map(|(n, a)| (n, a.to_string())).collect()
    }

    #[test]
    fn parses_a_direct_action() {
        assert_eq!(parse(&["key:alt+left"]).unwrap(), Binding::Direct("key:alt+left".parse().unwrap()));
        assert_eq!(parse(&["none"]).unwrap(), Binding::Direct(Action::None));
        assert!(parse(&["key:nope"]).unwrap_err().contains("unknown key"));
        assert!(parse(&["alt+left"]).unwrap_err().contains("is not an action"));
        assert_eq!(parse(&[]).unwrap_err(), "no action given");
    }

    #[test]
    fn an_action_may_contain_an_equals_sign() {
        let b = parse(&["shell:FOO=bar cmd"]).unwrap();
        assert_eq!(b, Binding::Direct(Action::Shell("FOO=bar cmd".into())));
        let b = parse(&["tap=shell:FOO=bar cmd"]).unwrap();
        assert_eq!(gestures(&b), vec![("tap", "shell:FOO=bar cmd".to_string())]);
    }

    #[test]
    fn parses_gestures() {
        let b = parse(&["tap=key:super", "up=key:volumeup", "down-left=key:volumedown"]).unwrap();
        assert_eq!(
            gestures(&b),
            vec![
                ("tap", "key:KEY_LEFTMETA".to_string()),
                ("up", "key:KEY_VOLUMEUP".to_string()),
                ("down-left", "key:KEY_VOLUMEDOWN".to_string()),
            ]
        );
        assert_eq!(gestures(&parse(&["toggle=mouse:left"]).unwrap()), vec![("toggle", "mouse:left".to_string())]);
        assert!(parse(&["hold=key:nope"]).unwrap_err().starts_with("hold: unknown key"));
    }

    #[test]
    fn rejects_what_cannot_be_one_binding() {
        let e = parse(&["key:a", "tap=key:b"]).unwrap_err();
        assert_eq!(e, "give actions, or gesture=action pairs, not both");
        let e = parse(&["key:a", "none"]).unwrap_err();
        assert!(e.contains("cannot be part of a list"), "{e}");
        let e = parse(&["tap=key:a", "tap=none"]).unwrap_err();
        assert!(e.starts_with("tap: ") && e.contains("cannot be part of a list"), "{e}");
        let e = parse(&["toggle=mouse:left", "tap=none"]).unwrap_err();
        assert_eq!(e, "toggle cannot be combined with other gestures");
    }

    #[test]
    fn several_actions_make_a_list() {
        let b = parse(&["key:alt+left", "haptic:knock"]).unwrap();
        assert_eq!(render(&b), r#"["key:KEY_LEFTALT+KEY_LEFT", "haptic:knock"]"#);
        assert_eq!(to_json(&b), serde_json::json!(["key:KEY_LEFTALT+KEY_LEFT", "haptic:knock"]));
        let b = parse(&["tap=key:super", "hold=key:super+tab", "hold=haptic:knock"]).unwrap();
        let want = r#"{ tap = "key:KEY_LEFTMETA", hold = ["key:KEY_LEFTMETA+KEY_TAB", "haptic:knock"] }"#;
        assert_eq!(render(&b), want);
        let Binding::Gestures(g) = &b else { panic!("expected gestures") };
        assert_eq!(g.hold.as_ref().unwrap().parts().len(), 2);
    }

    #[test]
    fn a_word_before_equals_must_be_a_gesture() {
        let e = parse(&["tapp=key:a"]).unwrap_err();
        assert!(e.starts_with("unknown gesture \"tapp\"; gestures are toggle, tap, double"), "{e}");
        assert!(parse(&["=key:a"]).unwrap_err().starts_with("unknown gesture \"\""));
    }

    #[test]
    fn renders_as_the_config_writes_it() {
        assert_eq!(render(&parse(&["key:alt+left"]).unwrap()), r#""key:KEY_LEFTALT+KEY_LEFT""#);
        assert_eq!(render(&parse(&[r#"shell:echo "hi""#]).unwrap()), r#""shell:echo \"hi\"""#);
        let b = parse(&["up=key:volumeup", "tap=key:super"]).unwrap();
        assert_eq!(render(&b), r#"{ tap = "key:KEY_LEFTMETA", up = "key:KEY_VOLUMEUP" }"#);
        assert_eq!(to_json(&b), serde_json::json!({"tap": "key:KEY_LEFTMETA", "up": "key:KEY_VOLUMEUP"}));
    }

    #[test]
    fn help_lists_buttons_and_says_gestures_replace() {
        use clap::Args;
        let mut cmd = BindArgs::augment_args(clap::Command::new("bind"));
        let help = cmd.render_long_help().to_string();
        assert!(help.contains("replaces the button's whole binding"), "{help}");
        assert!(help.contains("smartshift"), "{help}");
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("familiar-bind-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn file(&self, text: &str) -> PathBuf {
            let path = self.0.join("config.toml");
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn direct(s: &str) -> Binding {
        Binding::Direct(s.parse().unwrap())
    }

    #[test]
    fn binds_into_a_new_file() {
        let dir = Dir::new("new");
        let path = dir.0.join("config.toml");
        let saved = save(&path, "default", "back", Some(&direct("key:alt+left"))).unwrap();
        let line = r#"back = "key:KEY_LEFTALT+KEY_LEFT""#;
        assert_eq!(saved, Saved::Bound { line: line.into(), new_profile: false });
        assert!(fs::read_to_string(&path).unwrap().contains(line));

        let g = parse(&["tap=key:super", "up=key:volumeup"]).unwrap();
        let Saved::Bound { line, .. } = save(&path, "default", "haptic", Some(&g)).unwrap() else { panic!() };
        assert!(fs::read_to_string(&path).unwrap().contains(&line), "{line}");

        let rows = list(&path, "default").unwrap();
        assert_eq!(rows.len(), BUTTONS.len());
        let back = rows.iter().find(|r| r.button == "back").unwrap();
        assert_eq!(back.binding, Some(direct("key:alt+left")));
        assert_eq!(back.from.as_deref(), Some("default"));
        assert!(rows.iter().find(|r| r.button == "middle").unwrap().binding.is_none());
    }

    #[test]
    fn rebinding_keeps_comments() {
        let dir = Dir::new("comments");
        let path = dir.file(
            "# my mouse\n[device.\"B042\"]\ndpi = 1600\n\n[profile.default.buttons]\n# go back\nback = \"key:alt+left\" # browser\n",
        );
        save(&path, "default", "back", Some(&direct("mouse:middle"))).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my mouse") && text.contains("# go back"), "{text}");
        assert!(text.contains("back = \"mouse:middle\" # browser"), "{text}");
        assert!(config::backup_path(&path).exists());
    }

    #[test]
    fn unbinds() {
        let dir = Dir::new("unbind");
        let path = dir.file("[profile.default.buttons]\nback = \"key:alt+left\"\nforward = \"key:alt+right\"\n");
        assert_eq!(save(&path, "default", "back", None).unwrap(), Saved::Unbound);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("back") && text.contains("forward"), "{text}");
        assert_eq!(save(&path, "default", "back", None).unwrap(), Saved::AlreadyNormal);
    }

    #[test]
    fn writes_the_named_profile() {
        let dir = Dir::new("profile");
        let path =
            dir.file("[profile.default.buttons]\nback = \"key:alt+left\"\n\n[profile.work]\ninherit = \"default\"\n");
        let saved = save(&path, "work", "forward", Some(&direct("key:f5"))).unwrap();
        assert_eq!(saved, Saved::Bound { line: r#"forward = "key:KEY_F5""#.into(), new_profile: false });
        let config = Config::load(&path).unwrap();
        assert_eq!(config.profile["work"].buttons["forward"], direct("key:f5"));
        assert!(!config.profile["default"].buttons.contains_key("forward"));

        let rows = list(&path, "work").unwrap();
        let back = rows.iter().find(|r| r.button == "back").unwrap();
        assert_eq!(back.from.as_deref(), Some("default"));
        assert!(list(&path, "play").unwrap_err().to_string().starts_with("no profile \"play\""));

        let saved = save(&path, "play", "back", Some(&direct("none"))).unwrap();
        assert!(matches!(saved, Saved::Bound { new_profile: true, .. }));
    }

    #[test]
    fn leaves_an_inherited_binding_alone() {
        let dir = Dir::new("inherited");
        let text = "[profile.base.buttons]\nback = \"key:alt+left\"\n\n[profile.default]\ninherit = \"base\"\n";
        let path = dir.file(text);
        let e = save(&path, "default", "back", None).unwrap_err().to_string();
        assert!(e.contains("inherits back from \"base\"") && e.contains("--profile base"), "{e}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn removes_an_override_of_an_inherited_binding() {
        let dir = Dir::new("override");
        let path = dir.file(
            "[profile.default.buttons]\nback = \"key:alt+left\"\n\n\
             [profile.work]\ninherit = \"default\"\n\n[profile.work.buttons]\nback = \"key:f5\"\n",
        );
        assert_eq!(save(&path, "work", "back", None).unwrap(), Saved::Inherited("default".into()));
        let config = Config::load(&path).unwrap();
        assert_eq!(config.buttons("work").unwrap()["back"], direct("key:alt+left"));
        assert!(save(&path, "work", "back", None).unwrap_err().to_string().contains("inherits back from"));
    }

    #[test]
    fn an_override_gives_way_to_the_nearest_profile_that_binds_the_button() {
        let dir = Dir::new("override-deep");
        let path = dir.file(
            "[profile.base.buttons]\nback = \"key:alt+left\"\n\n[profile.mid]\ninherit = \"base\"\n\n\
             [profile.work]\ninherit = \"mid\"\n\n[profile.work.buttons]\nback = \"key:f5\"\n\n\
             [profile.play]\ninherit = \"default\"\n\n[profile.play.buttons]\nback = \"key:f6\"\n",
        );
        assert_eq!(save(&path, "work", "back", None).unwrap(), Saved::Inherited("base".into()));
        assert_eq!(save(&path, "play", "back", None).unwrap(), Saved::Unbound, "default binds nothing");
    }

    #[test]
    fn refuses_to_write_over_a_broken_file() {
        let dir = Dir::new("broken");
        let text = "[profile.default.buttons]\nback = \"key:nope\"\n";
        let path = dir.file(text);
        let e = save(&path, "default", "forward", Some(&direct("key:f5"))).unwrap_err();
        assert!(format!("{e:#}").contains("does not load") && format!("{e:#}").contains("unknown key"), "{e:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(!config::backup_path(&path).exists());
    }
}
