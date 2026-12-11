//! KDE integration that needs no plugin: Dolphin's Places panel, Baloo
//! (file indexer) and the systemd user service.

use crate::accounts::Account;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;

fn places_file() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    base.join("user-places.xbel")
}

/// `file://` URL with the path percent-encoded the way KDE writes it.
pub fn file_url(path: &Path) -> String {
    url::Url::from_file_path(path)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn icon_for(provider: &str) -> &'static str {
    match provider {
        "gdrive" => "folder-gdrive",
        "onedrive" => "folder-onedrive",
        "dropbox" => "folder-dropbox",
        _ => "folder-cloud",
    }
}

fn bookmark(acc: &Account) -> String {
    format!(
        " <bookmark href=\"{}\">\n  <title>{}</title>\n  <info>\n   <metadata owner=\"http://freedesktop.org\">\n    <bookmark:icon name=\"{}\"/>\n   </metadata>\n   <metadata owner=\"http://www.kde.org\">\n    <ID>rust_cloud-{}</ID>\n    <isSystemItem>false</isSystemItem>\n   </metadata>\n  </info>\n </bookmark>\n",
        xml_escape(&file_url(&acc.mount)),
        xml_escape(&acc.name),
        icon_for(&acc.provider),
        xml_escape(&acc.id)
    )
}

/// Adds the account folder to Dolphin's Places panel (once).
pub fn add_place(acc: &Account) -> Result<bool> {
    add_place_in(&places_file(), acc)
}

pub fn add_place_in(file: &Path, acc: &Account) -> Result<bool> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        // Dolphin creates the file on first run; without it there is nothing to add to.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let marker = format!("<ID>rust_cloud-{}</ID>", xml_escape(&acc.id));
    if text.contains(&marker)
        || text.contains(&format!("href=\"{}\"", xml_escape(&file_url(&acc.mount))))
    {
        return Ok(false);
    }
    let Some(end) = text.rfind("</xbel>") else {
        return Ok(false);
    };
    let new = format!("{}{}{}", &text[..end], bookmark(acc), &text[end..]);
    let tmp = file.with_extension("xbel.rust_cloud");
    std::fs::write(&tmp, new)?;
    std::fs::rename(tmp, file)?;
    Ok(true)
}

/// Removes the account's entry from the Places panel.
pub fn remove_place(acc: &Account) -> Result<()> {
    remove_place_in(&places_file(), acc)
}

pub fn remove_place_in(file: &Path, acc: &Account) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Ok(());
    };
    let marker = format!("<ID>rust_cloud-{}</ID>", xml_escape(&acc.id));
    let Some(at) = text.find(&marker) else {
        return Ok(());
    };
    let (Some(start), Some(end_rel)) = (
        text[..at].rfind(" <bookmark "),
        text[at..].find("</bookmark>"),
    ) else {
        return Ok(());
    };
    let mut end = at + end_rel + "</bookmark>".len();
    if text[end..].starts_with('\n') {
        end += 1;
    }
    let new = format!("{}{}", &text[..start], &text[end..]);
    let tmp = file.with_extension("xbel.rust_cloud");
    std::fs::write(&tmp, new)?;
    std::fs::rename(tmp, file)?;
    Ok(())
}

/// Keeps Baloo from indexing (and so downloading) the clouds folder.
pub fn exclude_from_indexer(dir: &Path) {
    if std::env::var_os("RUST_CLOUD_HOME").is_some() {
        return; // test setup: leave the user's Baloo settings alone
    }
    let dir = dir.display().to_string();
    let Ok(out) = Command::new("balooctl6")
        .args(["config", "ls", "excludeFolders"])
        .output()
    else {
        return;
    };
    if String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim().trim_end_matches('/') == dir)
    {
        return;
    }
    let _ = Command::new("balooctl6")
        .args(["config", "add", "excludeFolders", &dir])
        .output();
}

pub fn unit_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("systemd/user/rust_cloud.service")
}

pub fn unit_text(exe: &Path) -> String {
    format!(
        "[Unit]\nDescription=rust_cloud: clouds as folders\nAfter=graphical-session.target network-online.target\n\n[Service]\nExecStart={} daemon\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        exe.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_add_and_remove() {
        let dir = std::env::temp_dir().join(format!("rc-places-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("user-places.xbel");
        let original = "<?xml version=\"1.0\"?>\n<xbel>\n <bookmark href=\"file:///home/u\">\n  <title>Home</title>\n </bookmark>\n</xbel>\n";
        std::fs::write(&file, original).unwrap();
        let acc = Account {
            id: "google-drive".into(),
            name: "Google Drive & Cia".into(),
            provider: "gdrive".into(),
            mount: PathBuf::from("/home/u/Nuvens/Google Drive & Cia"),
            email: None,
            download: Default::default(),
            delete: Default::default(),
            source: None,
        };
        assert!(add_place_in(&file, &acc).unwrap());
        assert!(!add_place_in(&file, &acc).unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("href=\"file:///home/u/Nuvens/Google%20Drive%20&amp;%20Cia\""));
        assert!(text.contains("<title>Google Drive &amp; Cia</title>"));
        assert!(text.contains("folder-gdrive"));
        assert!(text.trim_end().ends_with("</xbel>"));
        remove_place_in(&file, &acc).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        let _ = std::fs::remove_dir_all(dir);
    }
}
