//! Where rust_cloud keeps its files (XDG base directories).

use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// `RUST_CLOUD_HOME` puts everything under one folder (tests, trying things out).
fn xdg(var: &str, fallback: &str, short: &str) -> PathBuf {
    if let Some(root) = std::env::var_os("RUST_CLOUD_HOME") {
        return PathBuf::from(root).join(short);
    }
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v).join("rust_cloud"),
        _ => home().join(fallback).join("rust_cloud"),
    }
}

/// `~/.config/rust_cloud`: settings and the optional OAuth client file.
pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config", "config")
}

/// `~/.local/share/rust_cloud`: the local database of each account.
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share", "data")
}

pub fn db_path(account: &str) -> PathBuf {
    data_dir().join(account).join("state.db")
}
