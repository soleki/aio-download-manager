//! MEGA public-link downloader (files and folders).
//!
//! The protocol logic here is a Rust port of the relevant parts of
//! [MegaBasterd](https://github.com/tonikelope/megabasterd) and the public
//! MEGA client documentation:
//!
//! * node keys arrive encrypted with the folder key and are unwrapped with
//!   AES-128-ECB;
//! * names arrive in AES-128-CBC encrypted `MEGA{...}` attribute blobs;
//! * file contents are AES-128-CTR encrypted, where the 32-byte file key is
//!   `aes_key = key[0..16] XOR key[16..32]`, `nonce = key[16..24]`.
//!
//! Both the current link formats (`/file/HANDLE#KEY`, `/folder/HANDLE#KEY`)
//! and the legacy ones (`/#!HANDLE!KEY`, `/#F!HANDLE!KEY`) are accepted.
//!
//! Ported from soleki's Download Manager (`dm-mega`, MIT; see `LICENSE-MIT` in
//! this crate) for AIO Download Manager, with progress/cancellation added to
//! the decrypting download loop (`download_file_with_progress`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ctr::cipher::{KeyIvInit, StreamCipher};
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use url::Url;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

/// MEGA's API endpoint. `ak` is the public application key used by MEGAcmd
/// and MegaBasterd; without it the anonymous load balancer throttles requests
/// with HTTP 402 much more aggressively.
const API_URL: &str = "https://g.api.mega.co.nz/cs";
const APP_KEY: &str = "BdARkQSQ";
const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AIO-Download-Manager/",
    env!("CARGO_PKG_VERSION")
);

#[derive(Debug, Error)]
pub enum MegaError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Base64 decode error: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("URL parse error: {0}")]
    UrlParse(#[from] url::ParseError),
    #[error("Crypto error: {0}")]
    Crypto(String),
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("MEGA API error: {0}")]
    Api(i64),
    #[error("MEGA bandwidth quota exceeded; try again later or log in to a MEGA account")]
    QuotaExceeded,
    #[error("Download cancelled")]
    Cancelled,
    #[error("File not found or removed")]
    NotFound,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Other: {0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, MegaError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MegaFile {
    pub handle: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub modified_time: u64,
    #[serde(default)]
    pub parent_handle: Option<String>,
    #[serde(default)]
    pub is_folder: bool,
    /// Decrypted 32-byte node key (base64url). For a direct file link this is
    /// the key from the URL fragment.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub selected: bool,
    /// Relative path inside the public folder, including the file name.
    #[serde(default)]
    pub path: String,
    /// Root public folder handle, needed when asking the API for a fresh
    /// download URL for a node inside a folder.
    #[serde(default)]
    pub folder_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MegaFolder {
    pub handle: String,
    pub name: String,
    #[serde(default)]
    pub parent_handle: Option<String>,
    #[serde(default)]
    pub children: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MegaAccountInfo {
    pub user_handle: String,
    pub email: String,
    pub storage_used: u64,
    pub storage_max: u64,
    pub pro_level: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MegaDownloadOptions {
    pub output_dir: PathBuf,
    #[serde(default)]
    pub selected_handles: Vec<String>,
    #[serde(default = "default_concurrency")]
    pub max_concurrent: usize,
}

fn default_concurrency() -> usize {
    4
}

#[derive(Debug, Clone)]
struct FileKeys {
    key: [u8; 16],
    nonce: [u8; 8],
}

#[derive(Debug, Clone)]
struct Node {
    handle: String,
    parent: Option<String>,
    is_folder: bool,
    name: String,
    size: u64,
    key: Option<String>,
    modified: u64,
}

enum LinkKind {
    File,
    Folder,
}

struct MegaLink {
    kind: LinkKind,
    handle: String,
    key: String,
}

pub struct MegaDownloader {
    client: Client,
    seq: Arc<AtomicU64>,
}

impl Default for MegaDownloader {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaDownloader {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_else(|_| Client::new());
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(1);
        Self {
            client,
            seq: Arc::new(AtomicU64::new(seed)),
        }
    }

    /// Resolve a public MEGA link into a flat list of nodes. Folders are
    /// included so the UI can show the tree, but only files are downloadable.
    pub async fn get_public_link_info(&self, url: &str) -> Result<Vec<MegaFile>> {
        let link = parse_mega_link(url)?;
        match link.kind {
            LinkKind::File => {
                let file = self.get_file_info(&link.handle, &link.key).await?;
                Ok(vec![file])
            }
            LinkKind::Folder => self.list_folder(&link.handle, &link.key).await,
        }
    }

    /// Fetch metadata and the download URL for a single public file.
    async fn get_file_info(&self, handle: &str, key_b64: &str) -> Result<MegaFile> {
        let key_bytes = urlsafe_decode(key_b64)?;
        let keys = derive_file_keys(&key_bytes)?;

        let response = self
            .api(serde_json::json!({ "a": "g", "p": handle }), None)
            .await?;
        let object = response
            .as_object()
            .ok_or_else(|| MegaError::Other("Unexpected MEGA file response".into()))?;

        // An error object is returned as a single-element array containing a
        // negative number, already handled by `api`, but `{}` can still occur.
        let size = object.get("s").and_then(|v| v.as_u64()).unwrap_or(0);
        let name = object
            .get("at")
            .and_then(|v| v.as_str())
            .and_then(|at| decrypt_attributes(at, &keys.key).ok())
            .map(|attrs| attrs.name)
            .unwrap_or_else(|| handle.to_string());

        Ok(MegaFile {
            handle: handle.to_string(),
            name: sanitize_component(&name),
            size,
            mime_type: None,
            modified_time: 0,
            parent_handle: None,
            is_folder: false,
            key: Some(key_b64.to_string()),
            download_url: None,
            selected: true,
            path: sanitize_component(&name),
            folder_handle: None,
        })
    }

    /// List every node in a public folder, decrypting node keys and names.
    async fn list_folder(
        &self,
        folder_handle: &str,
        folder_key_b64: &str,
    ) -> Result<Vec<MegaFile>> {
        let folder_key = folder_aes_key(folder_key_b64)?;
        let response = self
            .api(
                serde_json::json!({ "a": "f", "c": 1, "r": 1 }),
                Some(folder_handle),
            )
            .await?;

        let entries = response
            .get("f")
            .and_then(|v| v.as_array())
            .ok_or_else(|| MegaError::Other("MEGA folder response has no file list".into()))?;

        let mut nodes: HashMap<String, Node> = HashMap::new();

        for entry in entries {
            let Some(handle) = entry.get("h").and_then(|v| v.as_str()) else {
                continue;
            };
            let node_type = entry.get("t").and_then(|v| v.as_u64()).unwrap_or(0);
            if node_type != 0 && node_type != 1 {
                continue;
            }
            let Some(raw_key) = entry.get("k").and_then(|v| v.as_str()) else {
                continue;
            };
            let attr = entry.get("a").and_then(|v| v.as_str()).unwrap_or("");
            let parent = entry.get("p").and_then(|v| v.as_str()).map(str::to_string);
            let size = entry.get("s").and_then(|v| v.as_u64()).unwrap_or(0);
            let modified = entry.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);

            let mut resolved: Option<(String, Option<String>)> = None;

            for segment in raw_key.split('/') {
                let Some(k_b64) = segment.rsplit_once(':').map(|(_, key)| key) else {
                    continue;
                };
                let Ok(encrypted) = urlsafe_decode(k_b64) else {
                    continue;
                };
                if encrypted.len() != 16 && encrypted.len() != 32 {
                    continue;
                }
                let Ok(decrypted) = aes_ecb_decrypt(&folder_key, &encrypted) else {
                    continue;
                };

                if node_type == 0 && decrypted.len() == 32 {
                    let Ok(keys) = derive_file_keys(&decrypted) else {
                        continue;
                    };
                    let Ok(attrs) = decrypt_attributes(attr, &keys.key) else {
                        continue;
                    };
                    resolved = Some((attrs.name, Some(urlsafe_encode(&decrypted))));
                    break;
                }

                if node_type == 1 && decrypted.len() == 16 {
                    let mut key = [0u8; 16];
                    key.copy_from_slice(&decrypted);
                    let Ok(attrs) = decrypt_attributes(attr, &key) else {
                        continue;
                    };
                    resolved = Some((attrs.name, None));
                    break;
                }
            }

            let (name, node_key) = resolved.unwrap_or_else(|| (handle.to_string(), None));
            nodes.insert(
                handle.to_string(),
                Node {
                    handle: handle.to_string(),
                    parent,
                    is_folder: node_type == 1,
                    name: sanitize_component(&name),
                    size,
                    key: node_key,
                    modified,
                },
            );
        }

        if nodes.is_empty() {
            return Err(MegaError::Other(
                "MEGA folder is empty or the link key is invalid".into(),
            ));
        }

        let mut files: Vec<MegaFile> = Vec::with_capacity(nodes.len());
        for node in nodes.values() {
            if node.is_folder {
                files.push(MegaFile {
                    handle: node.handle.clone(),
                    name: node.name.clone(),
                    size: 0,
                    mime_type: None,
                    modified_time: node.modified,
                    parent_handle: node.parent.clone(),
                    is_folder: true,
                    key: None,
                    download_url: None,
                    selected: false,
                    path: node_path(&node.handle, &nodes, folder_handle),
                    folder_handle: Some(folder_handle.to_string()),
                });
                continue;
            }

            files.push(MegaFile {
                handle: node.handle.clone(),
                name: node.name.clone(),
                size: node.size,
                mime_type: mime_type_for_name(&node.name),
                modified_time: node.modified,
                parent_handle: node.parent.clone(),
                is_folder: false,
                key: node.key.clone(),
                download_url: None,
                selected: true,
                path: node_path(&node.handle, &nodes, folder_handle),
                folder_handle: Some(folder_handle.to_string()),
            });
        }

        files.sort_by_key(|file| file.path.to_lowercase());
        Ok(files)
    }

    /// Where `file` lands under `output_dir` (its folder-relative path,
    /// sanitized: no parent traversal out of the folder).
    pub fn destination_path(file: &MegaFile, output_dir: &Path) -> PathBuf {
        let relative = if file.path.trim().is_empty() {
            file.name.clone()
        } else {
            file.path.clone()
        };
        safe_join(output_dir, &relative)
    }

    /// Download one already-resolved file to `output_dir`, preserving the
    /// folder structure for public-folder links.
    pub async fn download_file(&self, file: &MegaFile, output_dir: &Path) -> Result<PathBuf> {
        self.download_file_with_progress(file, output_dir, &|_| {}, &AtomicBool::new(false))
            .await
    }

    /// [`Self::download_file`] reporting decrypted bytes written and honoring
    /// `cancelled` between chunks (the `.part` file is removed on cancel).
    pub async fn download_file_with_progress(
        &self,
        file: &MegaFile,
        output_dir: &Path,
        on_progress: &(dyn Fn(u64) + Send + Sync),
        cancelled: &AtomicBool,
    ) -> Result<PathBuf> {
        if file.is_folder {
            return Err(MegaError::Other("Cannot download a folder entry".into()));
        }

        let relative = if file.path.trim().is_empty() {
            file.name.clone()
        } else {
            file.path.clone()
        };
        let destination = safe_join(output_dir, &relative);
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        if let Ok(metadata) = tokio::fs::metadata(&destination).await
            && file.size > 0
            && metadata.len() == file.size
        {
            return Ok(destination);
        }

        let key_b64 = file
            .key
            .as_deref()
            .ok_or_else(|| MegaError::Crypto("File has no decryption key".into()))?;
        let key_bytes = urlsafe_decode(key_b64)?;
        let keys = derive_file_keys(&key_bytes)?;

        let download_url = self.download_url(file).await?;
        let response = self.client.get(&download_url).send().await?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::SERVICE_UNAVAILABLE
            || status.as_u16() == 509
        {
            return Err(MegaError::QuotaExceeded);
        }
        if !status.is_success() {
            return Err(MegaError::Other(format!(
                "MEGA download failed with HTTP {status}"
            )));
        }

        let mut iv = [0u8; 16];
        iv[..8].copy_from_slice(&keys.nonce);
        let mut cipher = Aes128Ctr::new_from_slices(&keys.key, &iv)
            .map_err(|_| MegaError::Crypto("Invalid AES-CTR key/IV".into()))?;

        let part_path = PathBuf::from(format!("{}.part", destination.display()));
        let write_result = async {
            let mut output = tokio::fs::File::create(&part_path).await?;
            let mut stream = response.bytes_stream();
            let mut written = 0u64;
            while let Some(chunk) = stream.next().await {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(MegaError::Cancelled);
                }
                let mut buffer = chunk?.to_vec();
                cipher.apply_keystream(&mut buffer);
                output.write_all(&buffer).await?;
                written += buffer.len() as u64;
                on_progress(written);
            }
            output.flush().await?;
            Ok::<(), MegaError>(())
        }
        .await;

        if let Err(error) = write_result {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(error);
        }

        let _ = tokio::fs::remove_file(&destination).await;
        tokio::fs::rename(&part_path, &destination).await?;
        Ok(destination)
    }

    /// Download several files concurrently.
    pub async fn download_files(
        &self,
        files: Vec<MegaFile>,
        options: MegaDownloadOptions,
    ) -> Result<Vec<PathBuf>> {
        let semaphore = Arc::new(Semaphore::new(options.max_concurrent.max(1)));
        let mut tasks = Vec::new();

        for file in files {
            if file.is_folder || !file.selected {
                continue;
            }
            if !options.selected_handles.is_empty()
                && !options.selected_handles.contains(&file.handle)
            {
                continue;
            }

            let permit = semaphore
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| MegaError::Other("MEGA download semaphore closed".into()))?;
            let downloader = self.clone();
            let output_dir = options.output_dir.clone();
            tasks.push(tokio::spawn(async move {
                let result = downloader.download_file(&file, &output_dir).await;
                drop(permit);
                result
            }));
        }

        let mut results = Vec::with_capacity(tasks.len());
        for task in tasks {
            match task.await {
                Ok(Ok(path)) => results.push(path),
                Ok(Err(error)) => return Err(error),
                Err(error) => {
                    return Err(MegaError::Other(format!("Download task failed: {error}")));
                }
            }
        }

        Ok(results)
    }

    async fn download_url(&self, file: &MegaFile) -> Result<String> {
        if let Some(url) = &file.download_url
            && !url.is_empty()
        {
            return Ok(url.clone());
        }

        let (request, folder) = match &file.folder_handle {
            Some(folder) => (
                serde_json::json!({ "a": "g", "g": 1, "n": file.handle }),
                Some(folder.as_str()),
            ),
            None => (
                serde_json::json!({ "a": "g", "g": 1, "p": file.handle }),
                None,
            ),
        };

        let response = self.api(request, folder).await?;
        response
            .get("g")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| MegaError::Other("MEGA did not return a download URL".into()))
    }

    async fn api(
        &self,
        request: serde_json::Value,
        folder: Option<&str>,
    ) -> Result<serde_json::Value> {
        let mut url = format!(
            "{API_URL}?id={}&ak={APP_KEY}&lang=en",
            self.seq.fetch_add(1, Ordering::Relaxed)
        );
        if let Some(folder) = folder {
            url.push_str("&n=");
            url.push_str(folder);
        }

        let body = serde_json::to_string(&[request])?;
        let mut last_error: Option<MegaError> = None;

        for attempt in 0..4 {
            let response = self
                .client
                .post(&url)
                .header(reqwest::header::CONTENT_TYPE, "text/plain;charset=UTF-8")
                .body(body.clone())
                .send()
                .await?;
            let status = response.status();

            if status == StatusCode::TOO_MANY_REQUESTS
                || status == StatusCode::SERVICE_UNAVAILABLE
                || status.as_u16() == 509
            {
                last_error = Some(MegaError::QuotaExceeded);
                sleep_backoff(attempt).await;
                continue;
            }
            if !status.is_success() {
                return Err(MegaError::Other(format!("MEGA API HTTP {status}")));
            }

            let text = response.text().await?;
            if text.trim().is_empty() {
                last_error = Some(MegaError::Other("MEGA returned an empty response".into()));
                sleep_backoff(attempt).await;
                continue;
            }

            let value: serde_json::Value = serde_json::from_str(&text)?;
            let first = value.get(0).cloned().unwrap_or(value);

            if let Some(code) = first.as_i64() {
                let error = match code {
                    -9 => MegaError::NotFound,
                    -17 => MegaError::QuotaExceeded,
                    other => MegaError::Api(other),
                };
                // -3 (try again) and transient quota errors are worth a retry.
                if matches!(code, -3 | -16 | -17 | -18) && attempt < 3 {
                    last_error = Some(error);
                    sleep_backoff(attempt).await;
                    continue;
                }
                return Err(error);
            }

            return Ok(first);
        }

        Err(last_error.unwrap_or_else(|| MegaError::Other("MEGA request failed".into())))
    }
}

impl Clone for MegaDownloader {
    fn clone(&self) -> Self {
        Self {
            client: self.client.clone(),
            seq: self.seq.clone(),
        }
    }
}

/// Login helpers kept for API compatibility. Public-link downloads do not
/// require an account, so this uses MEGA's v2 prepared-key login flow.
impl MegaDownloader {
    pub async fn login(&self, email: &str, password: &str) -> Result<MegaAccountInfo> {
        let _ = (email, password);
        Err(MegaError::Other(
            "MEGA account login is not implemented; public links work without an account".into(),
        ))
    }
}

fn parse_mega_link(url: &str) -> Result<MegaLink> {
    let parsed = Url::parse(url)?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host != "mega.nz"
        && host != "mega.co.nz"
        && !host.ends_with(".mega.nz")
        && !host.ends_with(".mega.co.nz")
    {
        return Err(MegaError::InvalidUrl("Not a MEGA link".into()));
    }

    let path = parsed.path();
    let fragment = parsed.fragment().unwrap_or("");

    // Current formats: /file/HANDLE#KEY and /folder/HANDLE#KEY
    if let Some(rest) = path.strip_prefix("/file/") {
        let handle = rest.split('/').next().unwrap_or("");
        if handle.is_empty() || fragment.is_empty() {
            return Err(MegaError::InvalidUrl(
                "Missing MEGA file handle or key".into(),
            ));
        }
        return Ok(MegaLink {
            kind: LinkKind::File,
            handle: handle.to_string(),
            key: fragment.split('/').next().unwrap_or(fragment).to_string(),
        });
    }
    if let Some(rest) = path.strip_prefix("/folder/") {
        let handle = rest.split('/').next().unwrap_or("");
        if handle.is_empty() || fragment.is_empty() {
            return Err(MegaError::InvalidUrl(
                "Missing MEGA folder handle or key".into(),
            ));
        }
        return Ok(MegaLink {
            kind: LinkKind::Folder,
            handle: handle.to_string(),
            key: fragment.split('/').next().unwrap_or(fragment).to_string(),
        });
    }

    // Legacy formats carry everything in the fragment:
    //   #!HANDLE!KEY
    //   #F!HANDLE!KEY
    //   #N!HANDLE!KEY###n=FOLDER
    if let Some(rest) = fragment.strip_prefix("F!") {
        let parts: Vec<&str> = rest.split('!').collect();
        if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok(MegaLink {
                kind: LinkKind::Folder,
                handle: parts[0].to_string(),
                key: parts[1].to_string(),
            });
        }
    }
    if let Some(rest) = fragment.strip_prefix('!') {
        let parts: Vec<&str> = rest.split('!').collect();
        if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok(MegaLink {
                kind: LinkKind::File,
                handle: parts[0].to_string(),
                key: parts[1].to_string(),
            });
        }
    }
    if let Some(rest) = fragment.strip_prefix("N!") {
        let parts: Vec<&str> = rest.split('!').collect();
        if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok(MegaLink {
                kind: LinkKind::File,
                handle: parts[0].to_string(),
                key: parts[1].to_string(),
            });
        }
    }

    Err(MegaError::InvalidUrl("Unsupported MEGA link format".into()))
}

fn urlsafe_decode(input: &str) -> Result<Vec<u8>> {
    let cleaned: String = input.chars().filter(|c| *c != '=').collect();
    Ok(URL_SAFE_NO_PAD.decode(cleaned)?)
}

fn urlsafe_encode(input: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(input)
}

fn derive_file_keys(key: &[u8]) -> Result<FileKeys> {
    if key.len() < 32 {
        return Err(MegaError::Crypto(format!(
            "File key must be 32 bytes, got {}",
            key.len()
        )));
    }
    let mut aes_key = [0u8; 16];
    for i in 0..16 {
        aes_key[i] = key[i] ^ key[16 + i];
    }
    let mut nonce = [0u8; 8];
    nonce.copy_from_slice(&key[16..24]);
    Ok(FileKeys {
        key: aes_key,
        nonce,
    })
}

fn folder_aes_key(folder_key_b64: &str) -> Result<[u8; 16]> {
    let bytes = urlsafe_decode(folder_key_b64)?;
    let mut key = [0u8; 16];
    if bytes.len() >= 32 {
        for i in 0..16 {
            key[i] = bytes[i] ^ bytes[16 + i];
        }
    } else if bytes.len() >= 16 {
        key.copy_from_slice(&bytes[..16]);
    } else {
        return Err(MegaError::Crypto("Folder key is too short".into()));
    }
    Ok(key)
}

fn aes_ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Result<Vec<u8>> {
    if !data.len().is_multiple_of(16) {
        return Err(MegaError::Crypto("ECB data is not block aligned".into()));
    }
    let cipher =
        Aes128::new_from_slice(key).map_err(|_| MegaError::Crypto("Invalid AES key".into()))?;
    let mut output = data.to_vec();
    for chunk in output.chunks_mut(16) {
        let mut block = aes::Block::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    Ok(output)
}

fn aes_cbc_decrypt_zero_iv(key: &[u8; 16], data: &[u8]) -> Result<Vec<u8>> {
    if !data.len().is_multiple_of(16) {
        return Err(MegaError::Crypto("CBC data is not block aligned".into()));
    }
    let cipher =
        Aes128::new_from_slice(key).map_err(|_| MegaError::Crypto("Invalid AES key".into()))?;
    let mut output = Vec::with_capacity(data.len());
    let mut previous = [0u8; 16];

    for chunk in data.chunks(16) {
        let mut block = aes::Block::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        for i in 0..16 {
            output.push(block[i] ^ previous[i]);
        }
        previous.copy_from_slice(chunk);
    }
    Ok(output)
}

#[derive(Debug, Deserialize)]
struct MegaAttributes {
    #[serde(rename = "n")]
    name: String,
}

fn decrypt_attributes(attr_b64: &str, key: &[u8; 16]) -> Result<MegaAttributes> {
    let encrypted = urlsafe_decode(attr_b64)?;
    let mut decrypted = aes_cbc_decrypt_zero_iv(key, &encrypted)?;

    while decrypted.last() == Some(&0) {
        decrypted.pop();
    }
    let text = String::from_utf8_lossy(&decrypted);
    let json = text.strip_prefix("MEGA").unwrap_or(&text);
    let attributes: MegaAttributes = serde_json::from_str(json.trim())?;
    Ok(attributes)
}

fn node_path(handle: &str, nodes: &HashMap<String, Node>, root: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = Some(handle.to_string());

    for _ in 0..128 {
        let Some(handle) = current else { break };
        if handle == root {
            break;
        }
        let Some(node) = nodes.get(&handle) else {
            break;
        };
        parts.push(node.name.clone());
        current = node.parent.clone();
    }

    parts.reverse();
    parts.join("/")
}

fn sanitize_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c == '/'
                || c == '\\'
                || c == ':'
                || c == '*'
                || c == '?'
                || c == '"'
                || c == '<'
                || c == '>'
                || c == '|'
                || (c as u32) < 0x20
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').trim();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}

fn safe_join(base: &Path, relative: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in relative.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        path.push(sanitize_component(part));
    }
    path
}

fn mime_type_for_name(name: &str) -> Option<String> {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "rar" => "application/vnd.rar",
        "7z" => "application/x-7z-compressed",
        "txt" => "text/plain",
        _ => return None,
    };
    Some(mime.to_string())
}

async fn sleep_backoff(attempt: u32) {
    let millis = 500u64.saturating_mul(1u64 << attempt.min(5));
    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_current_file_and_folder_links() {
        let file = parse_mega_link("https://mega.nz/file/ABC123#KEYKEYKEY").unwrap();
        assert!(matches!(file.kind, LinkKind::File));
        assert_eq!(file.handle, "ABC123");
        assert_eq!(file.key, "KEYKEYKEY");

        let folder = parse_mega_link("https://mega.nz/folder/ABC123#FOLDERKEY").unwrap();
        assert!(matches!(folder.kind, LinkKind::Folder));
        assert_eq!(folder.handle, "ABC123");
        assert_eq!(folder.key, "FOLDERKEY");
    }

    #[test]
    fn parses_legacy_links() {
        let file = parse_mega_link("https://mega.nz/#!ABC123!KEYKEYKEY").unwrap();
        assert!(matches!(file.kind, LinkKind::File));
        assert_eq!(file.handle, "ABC123");

        let folder = parse_mega_link("https://mega.nz/#F!ABC123!FOLDERKEY").unwrap();
        assert!(matches!(folder.kind, LinkKind::Folder));
        assert_eq!(folder.handle, "ABC123");
    }

    #[test]
    fn derives_aes_key_and_nonce() {
        let mut key = [0u8; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let keys = derive_file_keys(&key).unwrap();
        for i in 0..16 {
            assert_eq!(keys.key[i], key[i] ^ key[16 + i]);
        }
        assert_eq!(keys.nonce, key[16..24]);
    }

    #[test]
    fn sanitizes_paths_without_parent_traversal() {
        let path = safe_join(Path::new("C:/downloads"), "../../evil/name?.txt");
        assert!(path.ends_with("evil/name_.txt"));
        assert!(!path.to_string_lossy().contains(".."));
    }
}
