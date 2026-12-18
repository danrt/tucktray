//! Messages the user must see even when no Tucktray window is open.

use std::collections::HashMap;

use gtk::prelude::*;

/// A blocking error dialog, for failures that stop Tucktray from starting.
/// Must run on the main (GTK) thread, which is where Tauri's setup runs.
pub fn show_fatal_error(message: &str) {
    let dialog = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Error,
        gtk::ButtonsType::Close,
        "Tucktray cannot start",
    );
    dialog.set_title("Tucktray");
    dialog.set_secondary_text(Some(message));
    dialog.run();
    dialog.close();
}

/// A desktop notification (org.freedesktop.Notifications). Best effort:
/// sent in the background, and failures only go to stderr.
pub fn notify_error(summary: &str, body: &str) {
    let (summary, body) = (summary.to_owned(), body.to_owned());
    tauri::async_runtime::spawn(async move {
        let sent: zbus::Result<()> = async {
            let conn = zbus::Connection::session().await?;
            conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Tucktray",
                    0u32,
                    "dialog-error",
                    summary.as_str(),
                    body.as_str(),
                    Vec::<&str>::new(),
                    HashMap::<&str, zbus::zvariant::Value<'_>>::new(),
                    -1i32,
                ),
            )
            .await?;
            Ok(())
        }
        .await;
        if let Err(e) = sent {
            eprintln!("tucktray: cannot show a notification: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    /// Shows a real notification: `cargo test -- --ignored live_notification`.
    #[test]
    #[ignore]
    fn live_notification() {
        super::notify_error(
            "Tucktray could not paste",
            "Test notification from Tucktray's test suite",
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}
