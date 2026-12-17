//! Which profile the daemon applies: the one pinned by hand, or the one for
//! the last window someone reported as focused.

use familiar_core::config::Config;
use familiar_core::profiles::{AUTO, DEFAULT, Window};

#[derive(Debug)]
pub struct Selection {
    window: Option<Window>,
    pinned: Option<String>,
    active: String,
}

impl Default for Selection {
    fn default() -> Self {
        Selection { window: None, pinned: None, active: DEFAULT.to_string() }
    }
}

impl Selection {
    pub fn active(&self) -> &str {
        &self.active
    }

    pub fn pinned(&self) -> bool {
        self.pinned.is_some()
    }

    /// Remembers the focused window. Returns whether the active profile changed.
    pub fn report(&mut self, config: &Config, window: Window) -> bool {
        self.window = Some(window);
        self.update(config)
    }

    /// Pins a profile by name, or follows the focused window again for an
    /// empty name or `auto`. Returns whether the active profile changed.
    pub fn pin(&mut self, config: &Config, name: &str) -> Result<bool, String> {
        if name.is_empty() || name == AUTO {
            self.pinned = None;
        } else if config.has_profile(name) {
            self.pinned = Some(name.to_string());
        } else {
            let known = config.profile_names().join(", ");
            return Err(format!("unknown profile {name:?}; profiles are {known}"));
        }
        Ok(self.update(config))
    }

    /// Chooses again after the config changed, unpinning a profile that is
    /// gone. Returns whether the active profile changed.
    pub fn reload(&mut self, config: &Config) -> bool {
        if self.pinned.as_deref().is_some_and(|p| !config.has_profile(p)) {
            self.pinned = None;
        }
        self.update(config)
    }

    fn update(&mut self, config: &Config) -> bool {
        let next = match (&self.pinned, &self.window) {
            (Some(p), _) => p.clone(),
            (None, Some(w)) => config.profile_for(w).to_string(),
            (None, None) => DEFAULT.to_string(),
        };
        let changed = next != self.active;
        self.active = next;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    fn app(id: &str) -> Window {
        Window { app_id: Some(id.into()), ..Default::default() }
    }

    const TWO: &str = "[profile.gimp]\nmatch = { app-id = \"gimp\" }\n[profile.video]\nmatch = { app-id = \"mpv\" }\n";

    #[test]
    fn follows_the_reported_window() {
        let c = config(TWO);
        let mut s = Selection::default();
        assert_eq!((s.active(), s.pinned()), ("default", false));
        assert!(s.report(&c, app("gimp")));
        assert_eq!(s.active(), "gimp");
        assert!(!s.report(&c, app("GIMP")), "the same profile again is no change");
        assert!(s.report(&c, app("kate")));
        assert_eq!(s.active(), "default");
    }

    #[test]
    fn a_pin_holds_until_unpinned() {
        let c = config(TWO);
        let mut s = Selection::default();
        assert!(s.pin(&c, "video").unwrap());
        assert_eq!((s.active(), s.pinned()), ("video", true));
        assert!(!s.report(&c, app("gimp")), "reports are remembered but do not switch");
        assert_eq!(s.active(), "video");
        assert!(s.pin(&c, "auto").unwrap());
        assert_eq!((s.active(), s.pinned()), ("gimp", false), "back to the last reported window");
        s.pin(&c, "default").unwrap();
        assert_eq!((s.active(), s.pinned()), ("default", true), "default can be pinned too");
        assert!(s.pin(&c, "").unwrap());
        assert_eq!(s.active(), "gimp");
    }

    #[test]
    fn an_unknown_pin_is_refused() {
        let c = config(TWO);
        let mut s = Selection::default();
        let err = s.pin(&c, "blender").unwrap_err();
        assert_eq!(err, "unknown profile \"blender\"; profiles are default, gimp, video");
        assert_eq!((s.active(), s.pinned()), ("default", false));
    }

    #[test]
    fn a_reload_drops_profiles_that_are_gone() {
        let mut s = Selection::default();
        s.report(&config(TWO), app("gimp"));
        let without_gimp = config("[profile.video]\nmatch = { app-id = \"mpv\" }\n");
        assert!(s.reload(&without_gimp));
        assert_eq!(s.active(), "default");
        assert!(s.reload(&config(TWO)), "matched again once it is back");
        assert_eq!(s.active(), "gimp");

        s.pin(&config(TWO), "video").unwrap();
        assert!(s.reload(&config("[profile.gimp]\nmatch = { app-id = \"gimp\" }\n")));
        assert_eq!((s.active(), s.pinned()), ("gimp", false), "unpinned and following the window");
        assert!(!s.reload(&config(TWO)), "the pin does not come back");
    }

    #[test]
    fn a_reload_follows_changed_match_rules() {
        let mut s = Selection::default();
        s.report(&config(TWO), app("krita"));
        assert_eq!(s.active(), "default");
        assert!(s.reload(&config("[profile.paint]\nmatch = { app-id = \"krita\" }\n")));
        assert_eq!(s.active(), "paint");
    }
}
