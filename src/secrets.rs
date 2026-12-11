//! Keeps the OAuth refresh token in the desktop keyring (KWallet or GNOME
//! Keyring through the Secret Service, via `secret-tool`). Without a keyring it
//! falls back to a file readable only by the user.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::process::{Command, Stdio};

const SERVICE: &str = "rust_cloud";

fn fallback_file(key: &str) -> std::path::PathBuf {
    crate::paths::config_dir().join(format!("{key}.secret"))
}

fn use_keyring() -> bool {
    std::env::var_os("RUST_CLOUD_NO_KEYRING").is_none()
}

pub fn store(key: &str, value: &str) -> Result<()> {
    if use_keyring() {
        let child = Command::new("secret-tool")
            .args(["store", "--label", &format!("rust_cloud ({key})")])
            .args(["service", SERVICE, "account", key])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(value.as_bytes())?;
            }
            let out = child.wait_with_output()?;
            if out.status.success() {
                let _ = std::fs::remove_file(fallback_file(key));
                return Ok(());
            }
            eprintln!(
                "warning: keyring unavailable ({}), saving the token to a private file",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    let path = fallback_file(key);
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("writing {}", path.display()))?
    };
    f.write_all(value.as_bytes())?;
    Ok(())
}

pub fn lookup(key: &str) -> Result<Option<String>> {
    if use_keyring()
        && let Ok(out) = Command::new("secret-tool")
            .args(["lookup", "service", SERVICE, "account", key])
            .stderr(Stdio::null())
            .output()
        && out.status.success()
        && !out.stdout.is_empty()
    {
        return Ok(Some(String::from_utf8(out.stdout)?.trim().to_string()));
    }
    match std::fs::read_to_string(fallback_file(key)) {
        Ok(s) => Ok(Some(s.trim().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => bail!("reading the saved token: {e}"),
    }
}

pub fn clear(key: &str) -> Result<()> {
    if use_keyring() {
        let _ = Command::new("secret-tool")
            .args(["clear", "service", SERVICE, "account", key])
            .status();
    }
    let _ = std::fs::remove_file(fallback_file(key));
    Ok(())
}
