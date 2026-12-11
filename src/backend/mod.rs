//! Cloud providers. Everything above this trait (local database, the future
//! FUSE mount, file states, Dolphin integration) is the same for every cloud.

pub mod gdrive;

use anyhow::Result;

/// One file or folder as the provider describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    pub id: String,
    pub name: String,
    /// `None` for the root and for items outside the user's tree
    /// (for example files shared with the user).
    pub parent: Option<String>,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// RFC 3339 modification time, as the provider gives it.
    pub mtime: Option<String>,
    pub md5: Option<String>,
    pub mime: String,
    pub trashed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Created, changed, moved or trashed (`trashed` tells which).
    Upsert(RemoteItem),
    /// Deleted for good, or no longer visible to the user.
    Removed(String),
}

// Quota and display name are for the tray and settings window (E3/E4).
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct AccountInfo {
    pub email: String,
    pub display_name: String,
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
}

pub trait Backend {
    /// Short name of the provider ("gdrive").
    #[allow(dead_code)]
    fn kind(&self) -> &'static str;
    fn account(&mut self) -> Result<AccountInfo>;
    /// Id of the user's root folder.
    fn root_id(&mut self) -> Result<String>;
    /// A cursor that marks "now"; `changes` later returns what happened after it.
    fn start_cursor(&mut self) -> Result<String>;
    /// Every item the user can see, in batches.
    fn list_all(&mut self, sink: &mut dyn FnMut(Vec<RemoteItem>) -> Result<()>) -> Result<()>;
    /// Everything that changed since `cursor`, and the cursor to use next time.
    fn changes(&mut self, cursor: &str) -> Result<(Vec<Change>, String)>;
}
