//! Connected clouds. Each account has its own folder (by default
//! `~/Clouds/<name>`), its own database and its own secret in the keyring, so
//! several clouds, or two accounts of the same cloud, work side by side.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Providers rust_cloud knows. `native` ones have their own code; the others
/// will go through rclone (stage E5).
pub const PROVIDERS: &[(&str, &str, bool)] = &[
    ("gdrive", "Google Drive", true),
    ("mega", "MEGA", false),
    ("onedrive", "OneDrive", false),
    ("dropbox", "Dropbox", false),
    ("localdir", "Local folder", true),
];

pub fn provider_label(id: &str) -> Option<&'static str> {
    PROVIDERS.iter().find(|p| p.0 == id).map(|p| p.1)
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Download {
    #[default]
    OnDemand,
    All,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Delete {
    #[default]
    Cloud,
    Here,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    /// Stable id used for the database folder and the keyring entry.
    pub id: String,
    /// Name shown to the user and used for the folder.
    pub name: String,
    pub provider: String,
    pub mount: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// on-demand (default): files are downloaded when opened; all: every file
    /// is kept on this computer.
    #[serde(default)]
    pub download: Download,
    /// cloud (default): deleting in the folder sends to the cloud's trash;
    /// here: the item only leaves this computer.
    #[serde(default)]
    pub delete: Delete,
    /// `localdir` only: the folder that plays the cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
}

impl Account {
    pub fn secret_key(&self) -> String {
        format!("{}.refresh_token", self.id)
    }

    pub fn db_path(&self) -> PathBuf {
        crate::paths::db_path(&self.id)
    }

    pub fn cache_dir(&self) -> PathBuf {
        crate::paths::data_dir().join(&self.id).join("cache")
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Accounts {
    #[serde(default, rename = "account")]
    pub list: Vec<Account>,
}

fn file() -> PathBuf {
    crate::paths::config_dir().join("accounts.toml")
}

/// Lowercase ASCII letters, digits and dashes.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "cloud".into() } else { s }
}

/// Parent folder of the account folders: `~/Nuvens` on a Portuguese system,
/// `~/Clouds` otherwise.
pub fn clouds_dir() -> PathBuf {
    if let Some(root) = std::env::var_os("RUST_CLOUD_HOME") {
        return PathBuf::from(root).join("Clouds");
    }
    let dir = crate::tr("Clouds", "Nuvens");
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(dir)
}

impl Accounts {
    pub fn load() -> Result<Self> {
        match std::fs::read_to_string(file()) {
            Ok(text) => toml::from_str(&text).context("reading accounts.toml"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = file();
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    /// By name (case-insensitive) or id.
    pub fn find(&self, key: &str) -> Option<&Account> {
        self.list
            .iter()
            .find(|a| a.id == key || a.name.eq_ignore_ascii_case(key))
    }

    /// A new account with a name and id not yet in use. Without a name: the
    /// provider's name, then "<provider> (<email>)" if that is taken.
    pub fn new_account(
        &self,
        provider: &str,
        name: Option<&str>,
        email: Option<&str>,
    ) -> Result<Account> {
        let label =
            provider_label(provider).with_context(|| format!("unknown provider {provider}"))?;
        let name = match name {
            Some(n) => {
                if self.find(n).is_some() {
                    bail!("there is already an account named {n}");
                }
                n.to_string()
            }
            None => {
                let mut candidates = vec![label.to_string()];
                if let Some(e) = email {
                    candidates.push(format!("{label} ({e})"));
                }
                (2..)
                    .map(|i| format!("{label} {i}"))
                    .take(50)
                    .for_each(|c| candidates.push(c));
                candidates
                    .into_iter()
                    .find(|c| self.find(c).is_none())
                    .context("too many accounts")?
            }
        };
        if name.contains('/') || name.starts_with('.') {
            bail!("the account name cannot contain / or start with a dot");
        }
        let base = slug(&name);
        let id = std::iter::once(base.clone())
            .chain((2..).map(|i| format!("{base}-{i}")))
            .find(|id| !self.list.iter().any(|a| &a.id == id))
            .unwrap();
        Ok(Account {
            id,
            mount: clouds_dir().join(&name),
            name,
            provider: provider.to_string(),
            email: email.map(str::to_string),
            download: Download::default(),
            delete: Delete::default(),
            source: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(
            slug("Google Drive (lucas@x.com)"),
            "google-drive-lucas-x-com"
        );
        assert_eq!(slug("Nuvem ☁"), "nuvem");
        assert_eq!(slug("☁"), "cloud");
    }

    #[test]
    fn names_do_not_collide() {
        let mut acc = Accounts::default();
        let a = acc.new_account("gdrive", None, Some("a@x.com")).unwrap();
        assert_eq!(a.name, "Google Drive");
        acc.list.push(a);
        let b = acc.new_account("gdrive", None, Some("b@x.com")).unwrap();
        assert_eq!(b.name, "Google Drive (b@x.com)");
        assert_ne!(b.id, acc.list[0].id);
        acc.list.push(b);
        let m = acc.new_account("mega", Some("Meu MEGA"), None).unwrap();
        assert_eq!(m.id, "meu-mega");
        assert_eq!(m.mount.file_name().unwrap(), "Meu MEGA");
        assert!(
            acc.new_account("gdrive", Some("google drive"), None)
                .is_err()
        );
        assert!(acc.new_account("nope", None, None).is_err());
    }

    #[test]
    fn toml_round_trip() {
        let mut acc = Accounts::default();
        acc.list
            .push(acc.new_account("gdrive", None, Some("a@x.com")).unwrap());
        let text = toml::to_string_pretty(&acc).unwrap();
        assert!(text.contains("[[account]]"));
        let back: Accounts = toml::from_str(&text).unwrap();
        assert_eq!(back.list, acc.list);
    }
}
