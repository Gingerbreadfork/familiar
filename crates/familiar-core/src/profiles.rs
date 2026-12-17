//! Picking a profile for the focused window. See docs/profiles.md.

use crate::config::{Config, Match};

/// The profile used when nothing else is chosen. It always exists, even when
/// the config file does not mention it.
pub const DEFAULT: &str = "default";

/// Not a profile: `profile:auto` and `SetProfile("auto")` follow the focused
/// window again, so no profile may have this name.
pub const AUTO: &str = "auto";

/// The focused window, as someone reported it. Each field is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    pub app_id: Option<String>,
    pub title: Option<String>,
    /// The program's path or file name.
    pub exe: Option<String>,
}

impl Match {
    /// How many fields are set. A match with more is more specific.
    pub fn fields(&self) -> usize {
        [&self.app_id, &self.exe, &self.title].iter().filter(|f| f.is_some()).count()
    }

    /// Whether every field that is set matches the window. A match with no
    /// fields matches nothing.
    pub fn matches(&self, w: &Window) -> bool {
        if self.fields() == 0 {
            return false;
        }
        let app_id =
            self.app_id.as_ref().is_none_or(|want| w.app_id.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(want)));
        let exe = self.exe.as_ref().is_none_or(|want| w.exe.as_deref().is_some_and(|e| file_name(e) == want));
        let title = self
            .title
            .as_ref()
            .is_none_or(|want| w.title.as_ref().is_some_and(|t| t.to_lowercase().contains(&want.to_lowercase())));
        app_id && exe && title
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Config {
    /// Every profile name, `default` included, sorted.
    pub fn profile_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.profile.keys().cloned().collect();
        if !self.profile.contains_key(DEFAULT) {
            names.push(DEFAULT.to_string());
            names.sort();
        }
        names
    }

    pub fn has_profile(&self, name: &str) -> bool {
        name == DEFAULT || self.profile.contains_key(name)
    }

    /// The profile for a window: the matching one with the most match fields
    /// set, the first by name among equals, or `default` when none matches.
    pub fn profile_for(&self, w: &Window) -> &str {
        self.profile
            .iter()
            .filter_map(|(name, p)| p.matches.as_ref().filter(|m| m.matches(w)).map(|m| (m.fields(), name)))
            .min_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)))
            .map_or(DEFAULT, |(_, name)| name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    fn window(app_id: Option<&str>, title: Option<&str>, exe: Option<&str>) -> Window {
        Window { app_id: app_id.map(Into::into), title: title.map(Into::into), exe: exe.map(Into::into) }
    }

    #[test]
    fn app_id_matches_ignoring_case() {
        let c = config("[profile.gimp]\nmatch = { app-id = \"org.gimp.GIMP\" }\n");
        assert_eq!(c.profile_for(&window(Some("org.gimp.gimp"), None, None)), "gimp");
        assert_eq!(c.profile_for(&window(Some("org.gimp.GIMP.extra"), None, None)), "default");
        assert_eq!(c.profile_for(&window(None, Some("org.gimp.GIMP"), None)), "default");
    }

    #[test]
    fn exe_matches_the_file_name() {
        let c = config("[profile.blender]\nmatch = { exe = \"blender\" }\n");
        assert_eq!(c.profile_for(&window(None, None, Some("/usr/bin/blender"))), "blender");
        assert_eq!(c.profile_for(&window(None, None, Some("blender"))), "blender");
        assert_eq!(c.profile_for(&window(None, None, Some("/usr/bin/Blender"))), "default", "case matters");
        assert_eq!(c.profile_for(&window(None, None, Some("/opt/blender/blender-4"))), "default");
    }

    #[test]
    fn title_is_found_anywhere_ignoring_case() {
        let c = config("[profile.meet]\nmatch = { title = \"Google Meet\" }\n");
        assert_eq!(c.profile_for(&window(None, Some("Weekly - google meet - Firefox"), None)), "meet");
        assert_eq!(c.profile_for(&window(None, Some("Google"), None)), "default");
        let c = config("[profile.notes]\nmatch = { title = \"Übersicht\" }\n");
        assert_eq!(c.profile_for(&window(None, Some("meine übersicht"), None)), "notes");
    }

    #[test]
    fn every_field_that_is_set_must_match() {
        let c = config("[profile.docs]\nmatch = { app-id = \"firefox\", title = \"docs\" }\n");
        assert_eq!(c.profile_for(&window(Some("firefox"), Some("Rust docs"), None)), "docs");
        assert_eq!(c.profile_for(&window(Some("firefox"), Some("News"), None)), "default");
        assert_eq!(c.profile_for(&window(Some("firefox"), None, None)), "default");
    }

    #[test]
    fn the_most_specific_match_wins_and_names_break_ties() {
        let c = config(
            "[profile.web]\nmatch = { app-id = \"firefox\" }\n\
             [profile.docs]\nmatch = { app-id = \"firefox\", title = \"docs\" }\n\
             [profile.alpha]\nmatch = { title = \"docs\" }\n\
             [profile.beta]\nmatch = { title = \"docs\" }\n",
        );
        assert_eq!(c.profile_for(&window(Some("firefox"), Some("Rust docs"), None)), "docs");
        assert_eq!(c.profile_for(&window(Some("firefox"), Some("News"), None)), "web");
        assert_eq!(c.profile_for(&window(Some("kate"), Some("docs"), None)), "alpha");
    }

    #[test]
    fn an_empty_match_or_no_match_means_default() {
        let c = config("[profile.never]\nmatch = {}\n[profile.unmatched.buttons]\nback = \"none\"\n");
        assert_eq!(c.profile_for(&window(Some("a"), Some("b"), Some("c"))), "default");
        assert_eq!(c.profile_for(&Window::default()), "default");
        assert_eq!(Config::default().profile_for(&window(Some("a"), None, None)), "default");
    }

    #[test]
    fn names_always_include_default() {
        assert_eq!(Config::default().profile_names(), ["default"]);
        let c = config("[profile.zed.buttons]\nback = \"none\"\n[profile.blender.buttons]\nback = \"none\"\n");
        assert_eq!(c.profile_names(), ["blender", "default", "zed"]);
        assert!(c.has_profile("default") && c.has_profile("zed") && !c.has_profile("gimp"));
    }
}
