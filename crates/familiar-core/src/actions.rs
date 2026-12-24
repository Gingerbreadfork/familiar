//! What a button can do, written as short strings in the config file.
//!
//! ```toml
//! [profile.default.buttons]
//! back = "key:alt+left"                    # acts like a key while held
//! haptic = { tap = "key:super", hold = "haptic:completed" }
//! middle = { tap = "mouse:middle", up = "key:super+page_up", down = "key:super+page_down" }
//! forward = ["key:super", "haptic:knock"]  # several actions at once
//! ```

use std::fmt;

use hidpp::features::haptic::Waveform;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    pub fn name(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
            MouseButton::Back => "back",
            MouseButton::Forward => "forward",
        }
    }

    /// The evdev button this maps to.
    pub fn evdev(self) -> &'static str {
        match self {
            MouseButton::Left => "BTN_LEFT",
            MouseButton::Right => "BTN_RIGHT",
            MouseButton::Middle => "BTN_MIDDLE",
            MouseButton::Back => "BTN_SIDE",
            MouseButton::Forward => "BTN_EXTRA",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            "back" => MouseButton::Back,
            "forward" => MouseButton::Forward,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// A shortcut that follows the button: modifiers stay down while it is
    /// held and the other keys are pressed once. Keys as evdev names such as
    /// `KEY_LEFTCTRL`.
    Keys(Vec<String>),
    /// A shortcut pressed and let go at once, whatever the button does next.
    Press(Vec<String>),
    Mouse(MouseButton),
    /// Run through `sh -c`, with the button and gesture in the environment.
    Shell(String),
    Haptic(Waveform),
    Dpi(u16),
    /// Step through these DPI values, one per trigger.
    DpiCycle(Vec<u16>),
    /// Use this DPI while the button is held.
    DpiShift(u16),
    SmartShiftToggle,
    /// Easy-Switch channel, numbered from 1.
    Host(u8),
    /// Several actions started in the order written, made with [`Action::list`].
    /// Written in the config as an array; there is no string form.
    List(Vec<Action>),
    /// Pins this profile, or with `auto` follows the focused window again.
    Profile(String),
}

impl Action {
    /// Actions that have a pressed and a released state follow the button.
    pub fn is_held(&self) -> bool {
        match self {
            Action::List(list) => list.iter().any(Action::is_held),
            a => matches!(a, Action::Keys(_) | Action::Mouse(_) | Action::DpiShift(_)),
        }
    }

    /// Whether this action sends keys or buttons through the virtual input device.
    pub fn needs_output(&self) -> bool {
        match self {
            Action::List(list) => list.iter().any(Action::needs_output),
            a => matches!(a, Action::Keys(_) | Action::Press(_) | Action::Mouse(_)),
        }
    }

    /// A list of at least two actions, none of them `none` or another list.
    pub fn list(actions: Vec<Action>) -> Result<Action, ActionError> {
        if actions.iter().any(|a| matches!(a, Action::List(_))) {
            return Err(ActionError("a list of actions cannot hold another list".into()));
        }
        if actions.contains(&Action::None) {
            return Err(ActionError("\"none\" cannot be part of a list of actions".into()));
        }
        if actions.len() < 2 {
            return Err(ActionError(
                "a list needs at least two actions; write a single action without brackets".into(),
            ));
        }
        Ok(Action::List(actions))
    }

    /// Why this action can do nothing, if it cannot: a key that cannot be
    /// sent, or a DPI of zero. Such an action still loads, so that one mistake
    /// does not cost the rest of the file.
    pub fn problem(&self) -> Option<String> {
        match self {
            Action::Keys(keys) | Action::Press(keys) => {
                keys.iter().find(|k| !crate::keys::is_known(k)).map(|k| format!("unknown key {k}"))
            }
            Action::Dpi(0) | Action::DpiShift(0) => Some("a DPI of 0 cannot be set".into()),
            Action::DpiCycle(list) if list.contains(&0) => Some("a DPI of 0 cannot be set".into()),
            Action::List(list) => list.iter().find_map(Action::problem),
            _ => None,
        }
    }

    /// The actions this one runs: the items of a list, or itself.
    pub fn parts(&self) -> &[Action] {
        match self {
            Action::List(list) => list,
            a => std::slice::from_ref(a),
        }
    }
}

/// Whether an evdev key name is Ctrl, Shift, Alt, AltGr or Super.
pub fn is_modifier(name: &str) -> bool {
    matches!(
        name,
        "KEY_LEFTCTRL"
            | "KEY_RIGHTCTRL"
            | "KEY_LEFTSHIFT"
            | "KEY_RIGHTSHIFT"
            | "KEY_LEFTALT"
            | "KEY_RIGHTALT"
            | "KEY_LEFTMETA"
            | "KEY_RIGHTMETA"
    )
}

/// Friendly key names and the evdev names they stand for.
const KEY_ALIASES: &[(&str, &str)] = &[
    ("ctrl", "KEY_LEFTCTRL"),
    ("control", "KEY_LEFTCTRL"),
    ("shift", "KEY_LEFTSHIFT"),
    ("alt", "KEY_LEFTALT"),
    ("altgr", "KEY_RIGHTALT"),
    ("super", "KEY_LEFTMETA"),
    ("meta", "KEY_LEFTMETA"),
    ("win", "KEY_LEFTMETA"),
    ("enter", "KEY_ENTER"),
    ("return", "KEY_ENTER"),
    ("esc", "KEY_ESC"),
    ("escape", "KEY_ESC"),
    ("tab", "KEY_TAB"),
    ("space", "KEY_SPACE"),
    ("backspace", "KEY_BACKSPACE"),
    ("delete", "KEY_DELETE"),
    ("insert", "KEY_INSERT"),
    ("home", "KEY_HOME"),
    ("end", "KEY_END"),
    ("pageup", "KEY_PAGEUP"),
    ("page_up", "KEY_PAGEUP"),
    ("pagedown", "KEY_PAGEDOWN"),
    ("page_down", "KEY_PAGEDOWN"),
    ("up", "KEY_UP"),
    ("down", "KEY_DOWN"),
    ("left", "KEY_LEFT"),
    ("right", "KEY_RIGHT"),
    ("print", "KEY_SYSRQ"),
    ("printscreen", "KEY_SYSRQ"),
    ("volumeup", "KEY_VOLUMEUP"),
    ("volume_up", "KEY_VOLUMEUP"),
    ("volumedown", "KEY_VOLUMEDOWN"),
    ("volume_down", "KEY_VOLUMEDOWN"),
    ("mute", "KEY_MUTE"),
    ("micmute", "KEY_MICMUTE"),
    ("playpause", "KEY_PLAYPAUSE"),
    ("play_pause", "KEY_PLAYPAUSE"),
    ("next", "KEY_NEXTSONG"),
    ("previous", "KEY_PREVIOUSSONG"),
    ("stop", "KEY_STOPCD"),
    ("brightnessup", "KEY_BRIGHTNESSUP"),
    ("brightnessdown", "KEY_BRIGHTNESSDOWN"),
    ("back", "KEY_BACK"),
    ("forward", "KEY_FORWARD"),
    ("calculator", "KEY_CALC"),
    ("minus", "KEY_MINUS"),
    ("equal", "KEY_EQUAL"),
    ("comma", "KEY_COMMA"),
    ("dot", "KEY_DOT"),
    ("slash", "KEY_SLASH"),
    ("semicolon", "KEY_SEMICOLON"),
    ("apostrophe", "KEY_APOSTROPHE"),
    ("grave", "KEY_GRAVE"),
    ("leftbrace", "KEY_LEFTBRACE"),
    ("rightbrace", "KEY_RIGHTBRACE"),
    ("backslash", "KEY_BACKSLASH"),
];

/// Resolves one key name: an alias, a single letter or digit, `f1` to `f24`,
/// or an evdev name such as `KEY_ZOOM` passed through as written.
fn key_name(s: &str) -> Option<String> {
    if s.starts_with("KEY_") || s.starts_with("BTN_") {
        return Some(s.to_string());
    }
    let lower = s.to_ascii_lowercase();
    if let Some((_, k)) = KEY_ALIASES.iter().find(|(a, _)| *a == lower) {
        return Some(k.to_string());
    }
    if lower.len() == 1 && lower.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(format!("KEY_{}", lower.to_ascii_uppercase()));
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
        && (1..=24).contains(&n)
    {
        return Some(format!("KEY_F{n}"));
    }
    None
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ActionError(String);

fn dpi(s: &str) -> Result<u16, ActionError> {
    s.trim().parse().map_err(|_| ActionError(format!("expected a DPI value, got {s:?}")))
}

impl std::str::FromStr for Action {
    type Err = ActionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "none" {
            return Ok(Action::None);
        }
        if s == "smartshift:toggle" {
            return Ok(Action::SmartShiftToggle);
        }
        let (kind, arg) = s.split_once(':').ok_or_else(|| ActionError(format!("{s:?} is not an action")))?;
        match kind {
            "key" | "press" => {
                let keys = arg
                    .split('+')
                    .map(|k| key_name(k.trim()).ok_or_else(|| ActionError(format!("unknown key {k:?}"))))
                    .collect::<Result<Vec<_>, _>>()?;
                if keys.is_empty() {
                    return Err(ActionError(format!("{kind}: needs at least one key")));
                }
                Ok(if kind == "key" { Action::Keys(keys) } else { Action::Press(keys) })
            }
            "mouse" => MouseButton::parse(arg)
                .map(Action::Mouse)
                .ok_or_else(|| ActionError(format!("unknown mouse button {arg:?}"))),
            "shell" if !arg.trim().is_empty() => Ok(Action::Shell(arg.to_string())),
            "haptic" => Waveform::from_name(arg)
                .map(Action::Haptic)
                .ok_or_else(|| ActionError(format!("unknown waveform {arg:?}"))),
            "dpi" => Ok(Action::Dpi(dpi(arg)?)),
            "dpi-shift" => Ok(Action::DpiShift(dpi(arg)?)),
            "dpi-cycle" => {
                let list = arg.split(',').map(dpi).collect::<Result<Vec<_>, _>>()?;
                if list.len() < 2 {
                    return Err(ActionError("dpi-cycle: needs at least two values".into()));
                }
                Ok(Action::DpiCycle(list))
            }
            "host" => match arg.parse::<u8>() {
                Ok(n @ 1..=3) => Ok(Action::Host(n)),
                _ => Err(ActionError(format!("host: expects 1, 2 or 3, got {arg:?}"))),
            },
            "profile" if arg.trim().is_empty() => Err(ActionError("profile: needs a profile name or auto".into())),
            "profile" => Ok(Action::Profile(arg.trim().to_string())),
            _ => Err(ActionError(format!("{s:?} is not an action"))),
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Action::None => f.write_str("none"),
            Action::Keys(k) => write!(f, "key:{}", k.join("+")),
            Action::Press(k) => write!(f, "press:{}", k.join("+")),
            Action::Mouse(b) => write!(f, "mouse:{}", b.name()),
            Action::Shell(c) => write!(f, "shell:{c}"),
            Action::Haptic(w) => write!(f, "haptic:{}", w.name()),
            Action::Dpi(d) => write!(f, "dpi:{d}"),
            Action::DpiCycle(l) => {
                write!(f, "dpi-cycle:{}", l.iter().map(u16::to_string).collect::<Vec<_>>().join(","))
            }
            Action::DpiShift(d) => write!(f, "dpi-shift:{d}"),
            Action::SmartShiftToggle => f.write_str("smartshift:toggle"),
            Action::Host(n) => write!(f, "host:{n}"),
            Action::List(list) => {
                let items: Vec<String> = list.iter().map(|a| format!("{:?}", a.to_string())).collect();
                write!(f, "[{}]", items.join(", "))
            }
            Action::Profile(p) => write!(f, "profile:{p}"),
        }
    }
}

impl Serialize for Action {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Action::List(list) => {
                let mut seq = s.serialize_seq(Some(list.len()))?;
                for a in list {
                    seq.serialize_element(a)?;
                }
                seq.end()
            }
            a => s.collect_str(a),
        }
    }
}

/// Reads an action from a string, or a list from an array of strings.
struct ActionVisitor;

impl<'de> Visitor<'de> for ActionVisitor {
    type Value = Action;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an action or a list of actions")
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Action, E> {
        s.parse().map_err(E::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Action, A::Error> {
        let mut list = Vec::new();
        while let Some(ListItem(a)) = seq.next_element()? {
            list.push(a);
        }
        Action::list(list).map_err(de::Error::custom)
    }
}

/// One action inside a list, which must be a string.
struct ListItem(Action);

impl<'de> Deserialize<'de> for ListItem {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Item;
        impl<'de> Visitor<'de> for Item {
            type Value = Action;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an action")
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Action, E> {
                s.parse().map_err(E::custom)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Action, A::Error> {
                Err(de::Error::custom("a list of actions cannot hold another list"))
            }
        }
        d.deserialize_any(Item).map(ListItem)
    }
}

impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ActionVisitor)
    }
}

/// The directions a held button can be moved in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
    UpLeft,
    UpRight,
    DownLeft,
    DownRight,
}

/// Actions for one button, by gesture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Gestures {
    /// Press once to hold the action down, press again to let it go. For
    /// anyone who finds holding a button hard. Cannot be combined with others.
    pub toggle: Option<Action>,
    pub tap: Option<Action>,
    pub double: Option<Action>,
    pub hold: Option<Action>,
    pub up: Option<Action>,
    pub down: Option<Action>,
    pub left: Option<Action>,
    pub right: Option<Action>,
    pub up_left: Option<Action>,
    pub up_right: Option<Action>,
    pub down_left: Option<Action>,
    pub down_right: Option<Action>,
}

impl Gestures {
    pub fn direction(&self, d: Direction) -> Option<&Action> {
        match d {
            Direction::Up => self.up.as_ref(),
            Direction::Down => self.down.as_ref(),
            Direction::Left => self.left.as_ref(),
            Direction::Right => self.right.as_ref(),
            Direction::UpLeft => self.up_left.as_ref(),
            Direction::UpRight => self.up_right.as_ref(),
            Direction::DownLeft => self.down_left.as_ref(),
            Direction::DownRight => self.down_right.as_ref(),
        }
    }

    pub fn has_directions(&self) -> bool {
        self.up.is_some() || self.down.is_some() || self.left.is_some() || self.right.is_some() || self.has_diagonals()
    }

    /// Explains why these gestures cannot work together, if they cannot.
    pub fn conflict(&self) -> Option<&'static str> {
        let others = self.tap.is_some() || self.double.is_some() || self.hold.is_some() || self.has_directions();
        (self.toggle.is_some() && others).then_some("toggle cannot be combined with other gestures")
    }

    pub fn has_diagonals(&self) -> bool {
        self.up_left.is_some() || self.up_right.is_some() || self.down_left.is_some() || self.down_right.is_some()
    }

    /// Gesture names as the config spells them, in the order they are written.
    pub const NAMES: &[&str] = &[
        "toggle",
        "tap",
        "double",
        "hold",
        "up",
        "down",
        "left",
        "right",
        "up-left",
        "up-right",
        "down-left",
        "down-right",
    ];

    /// The action slot for a gesture name.
    pub fn slot_mut(&mut self, name: &str) -> Option<&mut Option<Action>> {
        Some(match name {
            "toggle" => &mut self.toggle,
            "tap" => &mut self.tap,
            "double" => &mut self.double,
            "hold" => &mut self.hold,
            "up" => &mut self.up,
            "down" => &mut self.down,
            "left" => &mut self.left,
            "right" => &mut self.right,
            "up-left" => &mut self.up_left,
            "up-right" => &mut self.up_right,
            "down-left" => &mut self.down_left,
            "down-right" => &mut self.down_right,
            _ => return None,
        })
    }

    /// Each gesture that has an action, with its name, in `NAMES` order.
    pub fn set(&self) -> impl Iterator<Item = (&'static str, &Action)> {
        [
            ("toggle", &self.toggle),
            ("tap", &self.tap),
            ("double", &self.double),
            ("hold", &self.hold),
            ("up", &self.up),
            ("down", &self.down),
            ("left", &self.left),
            ("right", &self.right),
            ("up-left", &self.up_left),
            ("up-right", &self.up_right),
            ("down-left", &self.down_left),
            ("down-right", &self.down_right),
        ]
        .into_iter()
        .filter_map(|(name, a)| Some((name, a.as_ref()?)))
    }

    /// Every action that is set.
    pub fn actions(&self) -> impl Iterator<Item = &Action> {
        self.set().map(|(_, a)| a)
    }
}

/// What one button does: either acts as a single action that follows the
/// button, or recognises gestures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    Direct(Action),
    Gestures(Box<Gestures>),
}

impl Binding {
    /// Whether the device has to report pointer movement while this button is held.
    pub fn needs_motion(&self) -> bool {
        matches!(self, Binding::Gestures(g) if g.has_directions())
    }

    /// Whether any of its actions sends keys or buttons through the virtual input device.
    pub fn needs_output(&self) -> bool {
        match self {
            Binding::Direct(a) => a.needs_output(),
            Binding::Gestures(g) => g.actions().any(Action::needs_output),
        }
    }

    /// What in this binding can do nothing, each with the gesture it is set
    /// for. The binding still loads; new ones like it are refused when saved.
    pub fn problems(&self) -> Vec<String> {
        const SHIFT: &str = "dpi-shift lasts while the button is held, so it only fits hold, toggle or a button \
                             bound straight to it";
        match self {
            Binding::Direct(a) => a.problem().into_iter().collect(),
            Binding::Gestures(g) => g
                .set()
                .flat_map(|(name, a)| {
                    // Everything but a hold and a toggle is over as soon as it is recognised.
                    let brief = !matches!(name, "hold" | "toggle");
                    let shifts = brief && a.parts().iter().any(|p| matches!(p, Action::DpiShift(_)));
                    let found = a.problem().into_iter().chain(shifts.then(|| SHIFT.to_string()));
                    found.map(move |p| format!("{name}: {p}"))
                })
                .collect(),
        }
    }
}

impl Serialize for Binding {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Binding::Direct(a) => a.serialize(s),
            Binding::Gestures(g) => g.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Binding {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct BindingVisitor;
        impl<'de> Visitor<'de> for BindingVisitor {
            type Value = Binding;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an action, a list of actions or a table of gestures")
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Binding, E> {
                ActionVisitor.visit_str(s).map(Binding::Direct)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Binding, A::Error> {
                ActionVisitor.visit_seq(seq).map(Binding::Direct)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Binding, A::Error> {
                let g = Gestures::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(Binding::Gestures(Box::new(g)))
            }
        }
        d.deserialize_any(BindingVisitor)
    }
}

/// Button names usable in `[profile.<name>.buttons]`.
pub const BUTTONS: &[&str] = &["middle", "back", "forward", "gesture", "smartshift", "haptic"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions() {
        let a: Action = "key:ctrl+shift+t".parse().unwrap();
        assert_eq!(a, Action::Keys(vec!["KEY_LEFTCTRL".into(), "KEY_LEFTSHIFT".into(), "KEY_T".into()]));
        assert_eq!("key:super+page_up".parse::<Action>().unwrap().to_string(), "key:KEY_LEFTMETA+KEY_PAGEUP");
        assert_eq!("key:f24".parse::<Action>().unwrap(), Action::Keys(vec!["KEY_F24".into()]));
        assert_eq!("key:KEY_ZOOM".parse::<Action>().unwrap(), Action::Keys(vec!["KEY_ZOOM".into()]));
        let once: Action = "press:alt+tab".parse().unwrap();
        assert_eq!(once, Action::Press(vec!["KEY_LEFTALT".into(), "KEY_TAB".into()]));
        assert_eq!(once.to_string(), "press:KEY_LEFTALT+KEY_TAB");
        assert!(!once.is_held());
        assert!("press:".parse::<Action>().is_err());
        assert_eq!("mouse:back".parse::<Action>().unwrap(), Action::Mouse(MouseButton::Back));
        assert_eq!("dpi-cycle:800,1600".parse::<Action>().unwrap(), Action::DpiCycle(vec![800, 1600]));
        assert_eq!("host:2".parse::<Action>().unwrap(), Action::Host(2));
        assert_eq!("shell:echo hi:there".parse::<Action>().unwrap(), Action::Shell("echo hi:there".into()));
        let gimp: Action = "profile:gimp".parse().unwrap();
        assert_eq!(gimp, Action::Profile("gimp".into()));
        assert_eq!(gimp.to_string(), "profile:gimp");
        assert_eq!("profile:auto".parse::<Action>().unwrap().to_string(), "profile:auto");
        assert_eq!("profile: gimp ".parse::<Action>().unwrap(), gimp);
        assert!(!gimp.is_held() && !gimp.needs_output());
        for bad in [
            "key:",
            "key:notakey",
            "mouse:side",
            "host:4",
            "dpi:lots",
            "dpi-cycle:800",
            "frob:1",
            "shell:",
            "profile:",
            "profile: ",
        ] {
            assert!(bad.parse::<Action>().is_err(), "{bad} should not parse");
        }
    }

    #[test]
    fn parses_bindings() {
        #[derive(Deserialize)]
        struct T {
            buttons: std::collections::BTreeMap<String, Binding>,
        }
        let t: T = toml::from_str(
            r#"
            [buttons]
            back = "key:alt+left"
            haptic = { tap = "key:super", hold = "haptic:completed", up = "key:volumeup" }
            "#,
        )
        .unwrap();
        assert!(matches!(&t.buttons["back"], Binding::Direct(Action::Keys(k)) if k.len() == 2));
        let Binding::Gestures(g) = &t.buttons["haptic"] else { panic!("expected gestures") };
        assert!(g.has_directions() && !g.has_diagonals());
        assert!(t.buttons["haptic"].needs_motion());
        assert!(toml::from_str::<T>("[buttons]\nback = { tapp = \"none\" }").is_err());
        assert!(toml::from_str::<T>("[buttons]\nback = \"key:nope\"").is_err());
    }

    #[test]
    fn every_alias_stands_for_a_key_the_kernel_knows() {
        for (alias, key) in KEY_ALIASES {
            assert!(crate::keys::is_known(key), "{alias} stands for {key}");
        }
        for name in ["a", "z", "0", "9", "f1", "f24"] {
            assert!(key_name(name).is_some_and(|k| crate::keys::is_known(&k)), "{name}");
        }
    }

    #[test]
    fn bindings_that_can_do_nothing_load_and_say_why() {
        let direct = |s: &str| Binding::Direct(s.parse().unwrap());
        assert!(direct("key:ctrl+c").problems().is_empty());
        assert_eq!(direct("key:ctrl+KEY_NOPE").problems(), ["unknown key KEY_NOPE"]);
        assert_eq!(direct("press:BTN_BOGUS").problems(), ["unknown key BTN_BOGUS"]);
        assert_eq!(direct("dpi:0").problems(), ["a DPI of 0 cannot be set"]);
        assert_eq!(direct("dpi-cycle:0,800").problems().len(), 1);
        assert!(direct("dpi-shift:400").problems().is_empty(), "a button bound straight to it is held");

        let with = |name: &str, action: &str| {
            let mut g = Gestures::default();
            *g.slot_mut(name).unwrap() = Some(action.parse().unwrap());
            Binding::Gestures(Box::new(g)).problems()
        };
        assert!(with("hold", "dpi-shift:400").is_empty() && with("toggle", "dpi-shift:400").is_empty());
        for name in ["tap", "double", "up", "down-left"] {
            let found = with(name, "dpi-shift:400");
            assert!(found.len() == 1 && found[0].starts_with(&format!("{name}: dpi-shift")), "{found:?}");
        }
        assert_eq!(with("tap", "key:KEY_NOPE"), ["tap: unknown key KEY_NOPE"]);
        let list = Action::list(vec!["key:a".parse().unwrap(), "dpi-shift:400".parse().unwrap()]).unwrap();
        let tap = Gestures { tap: Some(list), ..Default::default() };
        assert_eq!(Binding::Gestures(Box::new(tap)).problems().len(), 1);
    }

    #[test]
    fn every_gesture_name_has_a_slot() {
        for name in Gestures::NAMES {
            let mut g = Gestures::default();
            *g.slot_mut(name).unwrap() = Some(Action::None);
            assert_eq!(g.set().map(|(n, _)| n).collect::<Vec<_>>(), vec![*name]);
        }
        assert!(Gestures::default().slot_mut("sideways").is_none());
    }

    #[test]
    fn parses_lists_of_actions() {
        #[derive(Deserialize)]
        struct T {
            buttons: std::collections::BTreeMap<String, Binding>,
        }
        let t: T = toml::from_str(
            r#"
            [buttons]
            back = ["key:alt+left", "haptic:sharp-collision"]
            haptic = { tap = "key:super", hold = ["key:super+tab", "haptic:knock"] }
            "#,
        )
        .unwrap();
        let Binding::Direct(back) = &t.buttons["back"] else { panic!("expected a direct binding") };
        let alt_left = Action::Keys(vec!["KEY_LEFTALT".into(), "KEY_LEFT".into()]);
        assert_eq!(back.parts(), [alt_left, Action::Haptic(Waveform::SharpCollision)]);
        assert!(back.is_held() && back.needs_output());
        let Binding::Gestures(g) = &t.buttons["haptic"] else { panic!("expected gestures") };
        assert_eq!(g.hold.as_ref().unwrap().parts()[1], Action::Haptic(Waveform::Knock));

        let quiet = Action::list(vec![Action::Haptic(Waveform::Knock), Action::Dpi(800)]).unwrap();
        assert!(!quiet.is_held() && !quiet.needs_output());
        assert_eq!(quiet.to_string(), r#"["haptic:knock", "dpi:800"]"#);
        assert_eq!(Action::Dpi(800).parts(), [Action::Dpi(800)]);
        assert!(Action::list(vec![quiet.clone(), Action::Dpi(400)]).is_err());

        for (bad, why) in [
            (r#"back = ["key:a"]"#, "at least two"),
            ("back = []", "at least two"),
            (r#"back = ["none", "key:a"]"#, "\"none\""),
            (r#"back = ["key:a", ["key:b", "key:c"]]"#, "another list"),
            (r#"back = { hold = ["key:a", "key:nope"] }"#, "unknown key"),
            ("back = { tap = \"frob:1\" }", "not an action"),
        ] {
            let err = toml::from_str::<T>(&format!("[buttons]\n{bad}\n")).err().expect(bad).to_string();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn knows_which_bindings_need_injected_input() {
        let direct = |s: &str| Binding::Direct(s.parse().unwrap());
        for s in ["key:f24", "press:alt+tab", "mouse:middle"] {
            assert!(direct(s).needs_output(), "{s}");
        }
        for s in ["shell:true", "haptic:completed", "dpi:800", "dpi-cycle:800,1600", "dpi-shift:400"] {
            assert!(!direct(s).needs_output(), "{s}");
        }
        for s in ["smartshift:toggle", "host:2", "none"] {
            assert!(!direct(s).needs_output(), "{s}");
        }
        let gestures = |g: Gestures| Binding::Gestures(Box::new(g));
        let quiet = Gestures { tap: Some(Action::Dpi(800)), hold: Some(Action::DpiShift(400)), ..Default::default() };
        assert!(!gestures(quiet.clone()).needs_output());
        assert!(gestures(Gestures { down_right: Some(Action::Mouse(MouseButton::Back)), ..quiet }).needs_output());
        assert!(
            gestures(Gestures { toggle: Some(Action::Mouse(MouseButton::Left)), ..Default::default() }).needs_output()
        );
    }
}
