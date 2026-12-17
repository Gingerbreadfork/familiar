//! Desktop notifications and detection of other device configuration tools.

use std::collections::HashMap;

pub use familiar_core::conflicts::running as conflicts;
use tracing::debug;
use zbus::Connection;
use zbus::Variant;

/// Shows a desktop notification. Failures are logged and otherwise ignored.
pub async fn notify(conn: &Connection, summary: &str, body: &str) {
    let hints: HashMap<&str, Variant<'_>> = HashMap::new();
    let r = conn
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &("Familiar", 0u32, "input-mouse", summary, body, Vec::<&str>::new(), hints, -1i32),
        )
        .await;
    if let Err(e) = r {
        debug!("notification not shown: {e}");
    }
}
