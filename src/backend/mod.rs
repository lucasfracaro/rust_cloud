//! Cloud providers. Everything above this trait (local database, the future
//! FUSE mount, file states, Dolphin integration) is the same for every cloud.

pub mod gdrive;
pub mod localdir;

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

/// Shared by the FUSE threads and the sync thread, so every method takes `&self`.
pub trait Backend: Send + Sync {
    /// Short name of the provider ("gdrive").
    #[allow(dead_code)]
    fn kind(&self) -> &'static str;
    fn account(&self) -> Result<AccountInfo>;
    /// Id of the user's root folder.
    fn root_id(&self) -> Result<String>;
    /// A cursor that marks "now"; `changes` later returns what happened after it.
    fn start_cursor(&self) -> Result<String>;
    /// Every item the user can see, in batches.
    fn list_all(&self, sink: &mut dyn FnMut(Vec<RemoteItem>) -> Result<()>) -> Result<()>;
    /// Everything that changed since `cursor`, and the cursor to use next time.
    fn changes(&self, cursor: &str) -> Result<(Vec<Change>, String)>;
    /// `len` bytes of a file from `offset` (fewer at the end of the file).
    fn download(&self, id: &str, offset: u64, len: u64) -> Result<Vec<u8>>;
    /// Web address of an item, for documents that only exist online
    /// (Google Docs, Sheets…).
    fn web_link(&self, item: &RemoteItem) -> String;

    /// Creates an empty file or a folder.
    fn create(&self, parent: &str, name: &str, is_dir: bool) -> Result<RemoteItem>;
    /// Renames and/or moves an item. `parents` is (old parent, new parent).
    fn update(
        &self,
        id: &str,
        name: Option<&str>,
        parents: Option<(&str, &str)>,
    ) -> Result<RemoteItem>;
    /// Sends an item to the cloud's trash (recoverable).
    fn trash(&self, id: &str) -> Result<()>;
    /// Replaces a file's content with the local file at `src`.
    fn upload(&self, id: &str, src: &std::path::Path) -> Result<RemoteItem>;
    /// Current metadata of one item; `None` if it no longer exists.
    fn get(&self, id: &str) -> Result<Option<RemoteItem>>;
}

/// A document with no file behind it (Google Docs, Sheets, Slides…). It shows
/// as a `.desktop` link that opens it in the browser.
pub fn is_online_document(mime: &str, is_dir: bool) -> bool {
    !is_dir && mime.starts_with("application/vnd.google-apps.")
}
