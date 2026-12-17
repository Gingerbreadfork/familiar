//! Detection of other programs that configure Logitech devices.

use std::fs;

const OTHERS: &[(&str, &str)] = &[("solaar", "Solaar"), ("logid", "logiops"), ("mouser", "Mouser")];

/// Names of running programs that also configure Logitech devices.
pub fn running() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else { return found };
    for entry in dir.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(cmdline) = fs::read(entry.path().join("cmdline")) else { continue };
        let args: Vec<String> = cmdline
            .split(|b| *b == 0)
            .take(3)
            .map(|a| String::from_utf8_lossy(a).rsplit('/').next().unwrap_or("").to_lowercase())
            .collect();
        for (needle, label) in OTHERS {
            // Python programs show up as the interpreter followed by the script.
            if args.iter().any(|a| a == needle) && !found.iter().any(|f| f == label) {
                found.push(label.to_string());
            }
        }
    }
    found.sort();
    found
}
