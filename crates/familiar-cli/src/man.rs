//! The manual page: one page for the whole tool, listing every command.

use std::io::{self, Write};

use clap::Command;
use clap_mangen::Man;
use clap_mangen::roff::{Roff, bold, roman};

pub fn render(cmd: Command, w: &mut dyn Write) -> io::Result<()> {
    let mut cmd = cmd.disable_help_subcommand(true);
    cmd.build();
    let man = Man::new(cmd.clone());
    man.render_title(w)?;
    man.render_name_section(w)?;
    man.render_synopsis_section(w)?;
    man.render_description_section(w)?;
    man.render_options_section(w)?;

    let mut commands = Roff::new();
    commands.control("SH", ["COMMANDS"]);
    for sub in cmd.get_subcommands_mut().filter(|s| !s.is_hide_set()) {
        let usage = sub.render_usage().to_string();
        commands.control("TP", []);
        commands.text([bold(usage.trim_start_matches("Usage: "))]);
        if let Some(about) = sub.get_about() {
            commands.text([roman(about.to_string())]);
        }
    }
    commands.control("PP", []);
    commands.text([roman("Run "), bold("familiar COMMAND --help"), roman(" for the options of each command.")]);
    commands.to_writer(w)?;
    man.render_version_section(w)
}
