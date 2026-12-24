//! Follows whether the user's graphical session is locked, from logind, so
//! button actions can be paused on the lock screen.

use std::sync::mpsc::Sender;

use futures_util::StreamExt;
use tracing::{debug, info};
use zbus::{Connection, OwnedObjectPath, Proxy};

use crate::input::InputMsg;

const LOGIND: &str = "org.freedesktop.login1";

/// logind's object for the user this process runs as.
async fn this_user(conn: &Connection) -> zbus::Result<Proxy<'static>> {
    // SAFETY: getuid takes no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    let manager = Proxy::new(conn, LOGIND, "/org/freedesktop/login1", "org.freedesktop.login1.Manager").await?;
    let user: OwnedObjectPath = manager.call("GetUser", &(uid,)).await?;
    Proxy::new(conn, LOGIND, user, "org.freedesktop.login1.User").await
}

/// Whether sessions of these classes are a login screen's and nobody's own.
fn greeter_only(classes: &[String]) -> bool {
    classes.iter().any(|c| c == "greeter") && !classes.iter().any(|c| c == "user")
}

/// Whether this user is a display manager showing its login screen. The mouse
/// is for whoever logs in, so the daemon does not take it there. When logind
/// cannot be asked the answer is no.
pub async fn is_greeter() -> bool {
    async fn classes() -> zbus::Result<Vec<String>> {
        let conn = Connection::system().await?;
        let sessions: Vec<(String, OwnedObjectPath)> = this_user(&conn).await?.get_property("Sessions").await?;
        let mut classes = Vec::new();
        for (_, path) in sessions {
            let session = Proxy::new(&conn, LOGIND, path, "org.freedesktop.login1.Session").await?;
            classes.push(session.get_property("Class").await?);
        }
        Ok(classes)
    }
    // A logind that does not answer must not keep the mouse waiting.
    let asked = tokio::time::timeout(std::time::Duration::from_secs(2), classes()).await;
    asked.is_ok_and(|classes| classes.is_ok_and(|c| greeter_only(&c)))
}

/// Sends [`InputMsg::Locked`] now and whenever the lock state changes. Returns
/// when there is no graphical session to watch.
pub async fn watch_lock(tx: Sender<InputMsg>) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let user = this_user(&conn).await?;
    let (id, session): (String, OwnedObjectPath) = user.get_property("Display").await?;
    if session.as_str() == "/" {
        info!("no graphical session; button actions are not paused when locked");
        return Ok(());
    }
    debug!(session = %id, "watching lock state");
    let session = Proxy::new(&conn, LOGIND, session, "org.freedesktop.login1.Session").await?;
    let locked: bool = session.get_property("LockedHint").await?;
    let _ = tx.send(InputMsg::Locked(locked));
    let mut changes = session.receive_property_changed::<bool>("LockedHint").await;
    while let Some(change) = changes.next().await {
        if let Ok(locked) = change.get().await
            && tx.send(InputMsg::Locked(locked)).is_err()
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_login_screen_with_nobody_logged_in_counts_as_one() {
        let classes = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        assert!(greeter_only(&classes(&["manager", "greeter"])));
        assert!(!greeter_only(&classes(&["manager", "user"])));
        assert!(!greeter_only(&classes(&["greeter", "user"])));
        assert!(!greeter_only(&classes(&["manager"])) && !greeter_only(&[]));
    }
}
