//! Telling the desktop about changes: the file manager (so it redraws a
//! file's state) and the user (notifications).

use std::path::Path;
use std::sync::OnceLock;

fn session() -> Option<&'static zbus::blocking::Connection> {
    static CONN: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
    CONN.get_or_init(|| zbus::blocking::Connection::session().ok())
        .as_ref()
}

/// Asks Dolphin (and every KIO program) to look at these files again, so the
/// state icons follow downloads, uploads and "free up space".
pub fn files_changed<P: AsRef<Path>>(paths: &[P]) {
    if paths.is_empty() {
        return;
    }
    let Some(conn) = session() else {
        return;
    };
    for chunk in paths.chunks(500) {
        let urls: Vec<String> = chunk
            .iter()
            .map(|p| crate::desktop::file_url(p.as_ref()))
            .collect();
        let _ = conn.emit_signal(
            None::<&str>,
            "/",
            "org.kde.KDirNotify",
            "FilesChanged",
            &(urls,),
        );
    }
}

/// A desktop notification (KDE's, through notify-send).
pub fn notice(title: &str, body: &str, icon: &str) {
    if std::env::var_os("RUST_CLOUD_HOME").is_some() {
        eprintln!("notice: {title}: {body}");
        return;
    }
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "rust_cloud", "-i", icon, title, body])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut c| std::thread::spawn(move || c.wait()));
}
