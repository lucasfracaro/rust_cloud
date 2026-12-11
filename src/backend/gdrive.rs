//! Google Drive API v3.

use super::{AccountInfo, Backend, Change, RemoteItem};
use crate::auth::{self, ClientConfig};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

const API: &str = "https://www.googleapis.com/drive/v3";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";

fn with_query(url: &str, query: &[(&str, &str)]) -> String {
    let mut u = url::Url::parse(url).expect("API URL");
    if !query.is_empty() {
        u.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    u.to_string()
}

const FILE_FIELDS: &str = "id,name,mimeType,parents,size,modifiedTime,md5Checksum,trashed";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub parents: Vec<String>,
    /// Drive sends sizes as strings; Google Docs have none.
    pub size: Option<String>,
    pub modified_time: Option<String>,
    pub md5_checksum: Option<String>,
    #[serde(default)]
    pub trashed: bool,
}

impl From<DriveFile> for RemoteItem {
    fn from(f: DriveFile) -> Self {
        RemoteItem {
            is_dir: f.mime_type == FOLDER_MIME,
            size: f.size.and_then(|s| s.parse().ok()),
            parent: f.parents.into_iter().next(),
            id: f.id,
            name: f.name,
            mtime: f.modified_time,
            md5: f.md5_checksum,
            mime: f.mime_type,
            trashed: f.trashed,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<DriveFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveChange {
    #[serde(default)]
    change_type: Option<String>,
    #[serde(default)]
    removed: bool,
    file_id: Option<String>,
    file: Option<DriveFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<DriveChange>,
}

/// Turns one Drive change into ours. Shared-drive changes and changes without
/// a file id are ignored.
fn convert(c: DriveChange) -> Option<Change> {
    if c.change_type.as_deref().is_some_and(|t| t != "file") {
        return None;
    }
    if c.removed {
        return c.file_id.map(Change::Removed);
    }
    match c.file {
        Some(f) => Some(Change::Upsert(f.into())),
        None => c.file_id.map(Change::Removed),
    }
}

pub struct GDrive {
    cfg: ClientConfig,
    refresh_token: String,
    access: std::sync::Mutex<Option<(String, u64)>>,
    http: ureq::Agent,
}

impl GDrive {
    pub fn new(cfg: ClientConfig, refresh_token: String) -> Self {
        let http = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(120)))
                .build(),
        );
        Self {
            cfg,
            refresh_token,
            access: Default::default(),
            http,
        }
    }

    fn token(&self) -> Result<String> {
        let mut access = self.access.lock().unwrap();
        if let Some((tok, exp)) = &*access
            && auth::now() + 60 < *exp
        {
            return Ok(tok.clone());
        }
        let t = auth::refresh(&self.cfg, &self.refresh_token)?;
        let exp = auth::now() + t.expires_in.unwrap_or(3600);
        *access = Some((t.access_token.clone(), exp));
        Ok(t.access_token)
    }

    fn forget_token(&self) {
        *self.access.lock().unwrap() = None;
    }

    /// A request with a JSON body (or none), with the same retries as `get`.
    /// `Ok(None)` for 404.
    fn send_json<T: DeserializeOwned>(
        &self,
        method: &str,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<Option<T>> {
        let mut wait = Duration::from_millis(500);
        for attempt in 0..6 {
            let token = self.token()?;
            let req = ureq::http::Request::builder()
                .method(method)
                .uri(with_query(url, query))
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json");
            let body = body.map(|b| b.to_string()).unwrap_or_default();
            let mut resp = self.http.run(req.body(body)?)?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().read_to_string()?;
            match status {
                200..=299 => {
                    if text.trim().is_empty() {
                        return Ok(Some(serde_json::from_str("null")?));
                    }
                    return Ok(Some(serde_json::from_str(&text)?));
                }
                404 => return Ok(None),
                401 if attempt == 0 => self.forget_token(),
                403 if text.contains("ateLimitExceeded") => {
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                429 | 500..=599 => {
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                _ => bail!("Drive API {method} {url}: HTTP {status}: {text}"),
            }
        }
        bail!("Drive API {method} {url}: gave up after several retries")
    }

    fn file_call(
        &self,
        method: &str,
        id: &str,
        query: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<RemoteItem> {
        let mut q = vec![("fields", FILE_FIELDS)];
        q.extend_from_slice(query);
        let url = if id.is_empty() {
            format!("{API}/files")
        } else {
            format!("{API}/files/{id}")
        };
        let f: DriveFile = self
            .send_json(method, &url, &q, body)?
            .with_context(|| format!("Drive file {id} not found"))?;
        Ok(f.into())
    }

    /// GET with retries: a new token on 401, waits on 429 and 5xx.
    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        let mut wait = Duration::from_millis(500);
        for attempt in 0..6 {
            let token = self.token()?;
            let mut req = self
                .http
                .get(format!("{API}/{path}"))
                .header("Authorization", format!("Bearer {token}"));
            for (k, v) in query {
                req = req.query(*k, *v);
            }
            let mut resp = req.call()?;
            let status = resp.status().as_u16();
            let body = resp
                .body_mut()
                .with_config()
                .limit(64 << 20)
                .read_to_string()?;
            match status {
                200..=299 => return Ok(serde_json::from_str(&body)?),
                401 if attempt == 0 => self.forget_token(),
                403 if body.contains("rateLimitExceeded")
                    || body.contains("userRateLimitExceeded") =>
                {
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                429 | 500..=599 => {
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                _ => bail!("Drive API {path}: HTTP {status}: {body}"),
            }
        }
        bail!("Drive API {path}: gave up after several retries")
    }
}

impl Backend for GDrive {
    fn kind(&self) -> &'static str {
        "gdrive"
    }

    fn account(&self) -> Result<AccountInfo> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct User {
            email_address: Option<String>,
            display_name: Option<String>,
        }
        #[derive(Deserialize)]
        struct Quota {
            limit: Option<String>,
            usage: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct About {
            user: User,
            storage_quota: Option<Quota>,
        }
        let a: About = self.get(
            "about",
            &[(
                "fields",
                "user(emailAddress,displayName),storageQuota(limit,usage)",
            )],
        )?;
        Ok(AccountInfo {
            email: a.user.email_address.unwrap_or_default(),
            display_name: a.user.display_name.unwrap_or_default(),
            used_bytes: a
                .storage_quota
                .as_ref()
                .and_then(|q| q.usage.as_ref()?.parse().ok()),
            limit_bytes: a
                .storage_quota
                .as_ref()
                .and_then(|q| q.limit.as_ref()?.parse().ok()),
        })
    }

    fn root_id(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Id {
            id: String,
        }
        Ok(self.get::<Id>("files/root", &[("fields", "id")])?.id)
    }

    fn start_cursor(&self) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Start {
            start_page_token: String,
        }
        Ok(self
            .get::<Start>("changes/startPageToken", &[])?
            .start_page_token)
    }

    fn list_all(&self, sink: &mut dyn FnMut(Vec<RemoteItem>) -> Result<()>) -> Result<()> {
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let mut page: Option<String> = None;
        loop {
            let mut q = vec![
                ("q", "trashed = false"),
                ("spaces", "drive"),
                ("corpora", "user"),
                ("pageSize", "1000"),
                ("fields", fields.as_str()),
            ];
            if let Some(p) = &page {
                q.push(("pageToken", p.as_str()));
            }
            let list: FileList = self.get("files", &q)?;
            sink(list.files.into_iter().map(RemoteItem::from).collect())?;
            match list.next_page_token {
                Some(p) => page = Some(p),
                None => return Ok(()),
            }
        }
    }

    fn changes(&self, cursor: &str) -> Result<(Vec<Change>, String)> {
        let fields = format!(
            "nextPageToken,newStartPageToken,changes(changeType,removed,fileId,file({FILE_FIELDS}))"
        );
        let mut out = Vec::new();
        let mut page = cursor.to_string();
        loop {
            let list: ChangeList = self.get(
                "changes",
                &[
                    ("pageToken", page.as_str()),
                    ("pageSize", "1000"),
                    ("spaces", "drive"),
                    ("includeRemoved", "true"),
                    ("fields", fields.as_str()),
                ],
            )?;
            out.extend(list.changes.into_iter().filter_map(convert));
            if let Some(next) = list.new_start_page_token {
                return Ok((out, next));
            }
            match list.next_page_token {
                Some(p) => page = p,
                None => bail!("Drive changes: answer without a next page or a new start token"),
            }
        }
    }

    fn download(&self, id: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut wait = Duration::from_millis(500);
        for attempt in 0..6 {
            let token = self.token()?;
            let mut resp = self
                .http
                .get(format!("{API}/files/{id}"))
                .query("alt", "media")
                .header("Authorization", format!("Bearer {token}"))
                .header("Range", format!("bytes={}-{}", offset, offset + len - 1))
                .call()?;
            let status = resp.status().as_u16();
            match status {
                200 | 206 => {
                    let limit = if status == 206 { len + 1 } else { u64::MAX };
                    let mut data = Vec::with_capacity(len as usize);
                    std::io::Read::read_to_end(
                        &mut resp.body_mut().with_config().limit(limit).reader(),
                        &mut data,
                    )?;
                    if status == 200 {
                        // Range ignored: the whole file came back.
                        let start = (offset as usize).min(data.len());
                        let end = (start + len as usize).min(data.len());
                        data = data[start..end].to_vec();
                    }
                    return Ok(data);
                }
                416 => return Ok(Vec::new()),
                401 if attempt == 0 => self.forget_token(),
                403 | 429 | 500..=599 => {
                    let body = resp.body_mut().read_to_string().unwrap_or_default();
                    if status == 403 && !body.contains("ateLimitExceeded") {
                        bail!("Drive download {id}: HTTP 403: {body}");
                    }
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                _ => {
                    let body = resp.body_mut().read_to_string().unwrap_or_default();
                    bail!("Drive download {id}: HTTP {status}: {body}");
                }
            }
        }
        bail!("Drive download {id}: gave up after several retries")
    }

    fn web_link(&self, item: &RemoteItem) -> String {
        format!("https://drive.google.com/open?id={}", item.id)
    }

    fn create(&self, parent: &str, name: &str, is_dir: bool) -> Result<RemoteItem> {
        let mut body = serde_json::json!({ "name": name, "parents": [parent] });
        if is_dir {
            body["mimeType"] = FOLDER_MIME.into();
        }
        self.file_call("POST", "", &[], Some(&body))
    }

    fn update(
        &self,
        id: &str,
        name: Option<&str>,
        parents: Option<(&str, &str)>,
    ) -> Result<RemoteItem> {
        let body = match name {
            Some(n) => serde_json::json!({ "name": n }),
            None => serde_json::json!({}),
        };
        let mut q = Vec::new();
        if let Some((old, new)) = parents
            && old != new
        {
            q.push(("removeParents", old));
            q.push(("addParents", new));
        }
        self.file_call("PATCH", id, &q, Some(&body))
    }

    fn trash(&self, id: &str) -> Result<()> {
        self.file_call(
            "PATCH",
            id,
            &[],
            Some(&serde_json::json!({ "trashed": true })),
        )?;
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<RemoteItem>> {
        let q = [("fields", FILE_FIELDS)];
        let f: Option<DriveFile> = self.send_json("GET", &format!("{API}/files/{id}"), &q, None)?;
        Ok(f.map(Into::into))
    }

    /// Resumable upload: one session, the whole file in one PUT.
    fn upload(&self, id: &str, src: &std::path::Path) -> Result<RemoteItem> {
        let len = std::fs::metadata(src)?.len();
        let mut wait = Duration::from_millis(500);
        for attempt in 0..6 {
            let token = self.token()?;
            let start = ureq::http::Request::builder()
                .method("PATCH")
                .uri(with_query(
                    &format!("{UPLOAD_API}/files/{id}"),
                    &[("uploadType", "resumable"), ("fields", FILE_FIELDS)],
                ))
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json; charset=UTF-8")
                .header("X-Upload-Content-Length", len.to_string())
                .body("{}".to_string())?;
            let mut resp = self.http.run(start)?;
            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                self.forget_token();
                continue;
            }
            if !(200..300).contains(&status) {
                let text = resp.body_mut().read_to_string().unwrap_or_default();
                if status == 429 || status >= 500 {
                    std::thread::sleep(wait);
                    wait *= 2;
                    continue;
                }
                bail!("Drive upload {id}: HTTP {status}: {text}");
            }
            let session = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .context("Drive upload: no session URL")?
                .to_string();
            let file = std::fs::File::open(src)?;
            let put = ureq::http::Request::builder()
                .method("PUT")
                .uri(session)
                .header("Content-Length", len.to_string())
                .body(file)?;
            let mut resp = self.http.run(put)?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            match status {
                200 | 201 => {
                    let f: DriveFile = serde_json::from_str(&text)?;
                    return Ok(f.into());
                }
                429 | 500..=599 => {
                    std::thread::sleep(wait);
                    wait *= 2;
                }
                _ => bail!("Drive upload {id}: HTTP {status}: {text}"),
            }
        }
        bail!("Drive upload {id}: gave up after several retries")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_drive_files_and_changes() {
        let list: ChangeList = serde_json::from_str(
            r#"{"newStartPageToken":"42","changes":[
                {"changeType":"file","removed":false,"fileId":"a","file":{"id":"a","name":"Notas.txt","mimeType":"text/plain","parents":["root1"],"size":"12","modifiedTime":"2026-12-01T10:00:00.000Z","md5Checksum":"x"}},
                {"changeType":"file","removed":true,"fileId":"b"},
                {"changeType":"drive","driveId":"d"},
                {"changeType":"file","removed":false,"fileId":"c","file":{"id":"c","name":"Fotos","mimeType":"application/vnd.google-apps.folder","parents":["root1"],"trashed":true}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(list.new_start_page_token.as_deref(), Some("42"));
        let changes: Vec<Change> = list.changes.into_iter().filter_map(convert).collect();
        assert_eq!(changes.len(), 3);
        match &changes[0] {
            Change::Upsert(i) => {
                assert_eq!(i.size, Some(12));
                assert_eq!(i.parent.as_deref(), Some("root1"));
                assert!(!i.is_dir);
            }
            c => panic!("{c:?}"),
        }
        assert_eq!(changes[1], Change::Removed("b".into()));
        match &changes[2] {
            Change::Upsert(i) => assert!(i.is_dir && i.trashed),
            c => panic!("{c:?}"),
        }
    }
}
