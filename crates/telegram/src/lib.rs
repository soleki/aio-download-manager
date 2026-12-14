//! Telegram media downloader using tdln binary (TDL Next).
//!
//! Provides functionality to extract media from Telegram channels/groups/messages
//! and download them using the tdln binary which uses tdlib (Telegram Database Library).
//! This provides proper Telegram API access with authentication, unlike web scrapers.
//!
//! Ported from soleki's Download Manager (`dm-telegram`, MIT; see `LICENSE-MIT`
//! in this crate) for AIO Download Manager; the tdln search now looks beside
//! the AIO program first (the installer bundles tdln there).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::Command as TokioCommand;
use tokio::sync::RwLock;
use url::Url;

#[derive(Debug, Error)]
pub enum TelegramError {
    #[error("tdln binary not found: {0}")]
    BinaryNotFound(String),
    #[error("tdln execution failed: {0}")]
    ExecutionFailed(String),
    #[error("JSON parse error: {0}")]
    JsonParse(#[from] serde_json::Error),
    #[error("Authentication required: {0}")]
    AuthRequired(String),
    #[error("Chat not found: {0}")]
    ChatNotFound(String),
    #[error("No media found in message")]
    NoMedia,
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Other: {0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, TelegramError>;

/// Called with the pid of every `tdln` child process that is spawned.
pub type PidCallback = Arc<dyn Fn(u32) + Send + Sync>;

/// Serializes tdln process *startups*: processes launched in the same instant on a
/// namespace invalidate each other's authorization while importing it
/// (`AUTH_BYTES_INVALID`), but once one is past startup, others run beside it safely
/// (tdln-gui launches one process per job and overlaps them the same way). The permit
/// is held only from spawn through `STARTUP_GRACE`, then released while the process
/// runs to completion.
fn spawn_gate() -> Arc<tokio::sync::Semaphore> {
    static GATE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1)))
        .clone()
}

/// How long a spawned tdln holds the startup gate (its authorization import).
const STARTUP_GRACE: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramMediaFile {
    pub id: i64,
    pub message_id: i64,
    pub file_name: String,
    pub file_size: i64,
    pub mime_type: String,
    pub date: i64,
    pub caption: String,
    pub download_url: Option<String>,
    pub local_path: Option<PathBuf>,
    #[serde(default)]
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramChat {
    pub id: i64,
    pub title: String,
    pub username: Option<String>,
    pub type_: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramDownloadOptions {
    pub output_dir: PathBuf,
    pub selected_files: Vec<i64>, // message IDs to download
    pub max_concurrent: usize,
}

/// TDLN output structures for JSON parsing
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnDownloadResult {
    #[serde(default)]
    completed: Vec<TdlnCompletedFile>,
    #[serde(default)]
    skipped_existing: u64,
    #[serde(default)]
    skipped_filtered: u64,
    #[serde(default)]
    skipped_deleted: u64,
    #[serde(default)]
    deleted_ids: Vec<String>,
    #[serde(default)]
    failed: Vec<TdlnFailedFile>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnCompletedFile {
    task_id: String,
    destination: String,
    total_bytes: u64,
    resumed_bytes: u64,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnFailedFile {
    task_id: String,
    error: String,
}

/// Export file structure from tdln chat export. The `file` field is usually a
/// plain filename string, but older/raw exports may use an object.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnExportFile {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    messages: Vec<TdlnExportMessage>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnExportMessage {
    id: i64,
    #[serde(default)]
    date: i64,
    #[serde(default, rename = "type")]
    type_: String,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    file: Option<serde_json::Value>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default)]
    raw: Option<serde_json::Value>,
}

/// Chat list item
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct TdlnChat {
    id: i64,
    title: String,
    username: Option<String>,
    #[serde(rename = "type")]
    type_: String,
}

#[allow(dead_code)]
pub struct TelegramDownloader {
    tdln_path: PathBuf,
    api_id: i32,
    api_hash: String,
    phone_number: Option<String>,
    namespace: Arc<RwLock<String>>,
    chats_cache: Arc<RwLock<HashMap<i64, TelegramChat>>>,
    media_cache: Arc<RwLock<HashMap<i64, Vec<TelegramMediaFile>>>>,
}

impl TelegramDownloader {
    pub fn new() -> Result<Self> {
        Self::new_with_namespace("default")
    }

    /// Construct the downloader with the configured tdln namespace already in
    /// place. The app creates this before any command can touch it, so a
    /// command can never race the startup task with a stale `default`.
    pub fn new_with_namespace(namespace: impl Into<String>) -> Result<Self> {
        // Find tdln binary - check PATH first, then common locations
        let tdln_path = Self::find_tdln_binary()?;
        let namespace = namespace.into();
        let namespace = namespace.trim();
        let namespace = if namespace.is_empty() {
            "default".to_string()
        } else {
            namespace.to_string()
        };

        Ok(Self {
            tdln_path,
            api_id: 0,
            api_hash: String::new(),
            phone_number: None,
            namespace: Arc::new(RwLock::new(namespace)),
            chats_cache: Arc::new(RwLock::new(HashMap::new())),
            media_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// The tdln executable being used. The Tauri layer needs it to run
    /// interactive login commands with streamed output.
    pub fn tdln_path(&self) -> &Path {
        &self.tdln_path
    }

    /// Account namespace used for exports and downloads.
    pub async fn namespace(&self) -> String {
        self.namespace.read().await.clone()
    }

    pub async fn set_namespace(&self, namespace: impl Into<String>) {
        let namespace = namespace.into();
        let namespace = namespace.trim();
        *self.namespace.write().await = if namespace.is_empty() {
            "default".to_string()
        } else {
            namespace.to_string()
        };
    }

    fn command(&self) -> TokioCommand {
        let mut cmd = TokioCommand::new(&self.tdln_path);
        hide_console(&mut cmd);
        cmd
    }

    async fn apply_namespace(&self, cmd: &mut TokioCommand) {
        let namespace = self.namespace.read().await.clone();
        if !namespace.trim().is_empty() {
            cmd.arg("-n").arg(namespace);
        }
        cmd.arg("--no-color");
    }

    /// Spawn `cmd` behind the startup gate, report its pid, hold the gate through
    /// tdln's startup grace, then run it to completion (see `spawn_gate`).
    async fn spawn_and_finish(
        &self,
        mut cmd: TokioCommand,
        on_spawn: Option<&PidCallback>,
    ) -> Result<std::process::Output> {
        let _permit = spawn_gate()
            .acquire_owned()
            .await
            .map_err(|_| TelegramError::ExecutionFailed("tdln spawn gate closed".into()))?;
        let child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| TelegramError::ExecutionFailed(format!("Failed to run tdln: {e}")))?;
        if let Some(callback) = on_spawn
            && let Some(pid) = child.id()
        {
            callback(pid);
        }
        tokio::time::sleep(STARTUP_GRACE).await;
        drop(_permit);
        child
            .wait_with_output()
            .await
            .map_err(|e| TelegramError::ExecutionFailed(format!("Failed to run tdln: {e}")))
    }

    pub fn with_credentials(
        mut self,
        api_id: i32,
        api_hash: String,
        phone: Option<String>,
    ) -> Self {
        self.api_id = api_id;
        self.api_hash = api_hash;
        self.phone_number = phone;
        self
    }

    fn find_tdln_binary() -> Result<PathBuf> {
        // `AIO_TDLN_PATH` overrides the search (a tdln built or unpacked elsewhere).
        if let Some(p) = std::env::var_os("AIO_TDLN_PATH") {
            let p = PathBuf::from(p);
            if p.is_file() {
                return Ok(p);
            }
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut push = |dir: &Path| {
            for name in ["tdln.exe", "tdln"] {
                candidates.push(dir.join(name));
            }
            for folder in ["resources", "bin", "telegram download"] {
                for name in ["tdln.exe", "tdln"] {
                    candidates.push(dir.join(folder).join(name));
                }
            }
        };
        // Beside the program first: the installer and the portable zips put tdln there.
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            push(dir);
        }
        if let Ok(current_dir) = std::env::current_dir() {
            push(&current_dir);
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                push(&dir);
            }
        }
        // Where AIO's helpers live (a tdln unpacked there by hand works too).
        for base in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(base) {
                push(&PathBuf::from(dir).join("aio-download-manager").join("bin"));
            }
        }
        for path in candidates {
            if path.is_file() {
                return Ok(path);
            }
        }
        Err(TelegramError::BinaryNotFound(
            "tdln binary not found. Put tdln.exe next to AIO Download Manager (the installer bundles it), or on PATH".into()
        ))
    }

    async fn run_export(
        &self,
        chat_identifier: &str,
        range: &str,
        export_path: &Path,
    ) -> Result<std::process::Output> {
        const MAX_ATTEMPTS: u32 = 3;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut cmd = self.command();
            self.apply_namespace(&mut cmd).await;
            cmd.args([
                "chat",
                "export",
                "-c",
                chat_identifier,
                "-T",
                "id",
                "-i",
                range,
            ])
            .arg("-o")
            .arg(export_path)
            .args(["--with-content", "--raw"]);
            let output = self.spawn_and_finish(cmd, None).await?;

            if output.status.success() || attempt >= MAX_ATTEMPTS {
                return Ok(output);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !is_transient_network_error(&stderr) {
                return Ok(output);
            }
            tokio::time::sleep(Duration::from_secs(u64::from(attempt) * 2)).await;
        }
    }

    async fn run_download(
        &self,
        url: &str,
        output_dir: &str,
        on_spawn: Option<&PidCallback>,
    ) -> Result<std::process::Output> {
        self.run_download_urls(&[url.to_string()], output_dir, on_spawn)
            .await
    }

    /// One tdln invocation for every URL (`--url` repeated, as tdln-gui launches it):
    /// tdln manages the transfers inside the one process, so the session is driven by
    /// a single process — separate concurrent tdln processes on one namespace kill
    /// each other's authorization (`AUTH_BYTES_INVALID`).
    async fn run_download_urls(
        &self,
        urls: &[String],
        output_dir: &str,
        on_spawn: Option<&PidCallback>,
    ) -> Result<std::process::Output> {
        const MAX_ATTEMPTS: u32 = 3;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut cmd = self.command();
            self.apply_namespace(&mut cmd).await;
            cmd.args(["download", "--dir", output_dir, "--json", "--overwrite"]);
            for url in urls {
                cmd.arg("--url").arg(url);
            }
            // The pid is reported at spawn: progress comes from tdln's task rows
            // (and, for one file, its write counters — see aio-telegram's callers).
            let output = self.spawn_and_finish(cmd, on_spawn).await?;

            if output.status.success() || attempt >= MAX_ATTEMPTS {
                return Ok(output);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !is_transient_network_error(&stderr) {
                return Ok(output);
            }
            tokio::time::sleep(Duration::from_secs(u64::from(attempt) * 2)).await;
        }
    }

    /// List the media in a Telegram post by exporting just that message.
    pub async fn extract_media_from_url(&self, url: &str) -> Result<Vec<TelegramMediaFile>> {
        let (chat_identifier, message_id) = Self::parse_telegram_url(url)?;

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let export_path =
            std::env::temp_dir().join(format!("aio-telegram-{}-{stamp}.json", std::process::id()));
        // A Telegram post can be one item of an album. `tdln` stores every
        // album item as its own message with a shared `grouped_id`, so export a
        // small window around the linked message and keep the whole group.
        let start = message_id.saturating_sub(9).max(1);
        let end = message_id.saturating_add(9);
        let range = format!("{start},{end}");

        let output = self
            .run_export(&chat_identifier, &range, &export_path)
            .await?;

        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            let _ = tokio::fs::remove_file(&export_path).await;
            return Err(TelegramError::ExecutionFailed(format!(
                "tdln export failed: {}",
                stderr.trim()
            )));
        }

        let text = tokio::fs::read_to_string(&export_path).await.map_err(|e| {
            TelegramError::ExecutionFailed(format!("tdln export failed: {e}. {stderr}"))
        })?;
        let _ = tokio::fs::remove_file(&export_path).await;

        let text = text.trim_start_matches('\u{feff}');
        let export = serde_json::from_str::<TdlnExportFile>(text)?;

        let target = export
            .messages
            .iter()
            .find(|message| message.id == message_id)
            .ok_or(TelegramError::NoMedia)?;
        let grouped_id = message_grouped_id(target);

        let mut media_files = Vec::new();
        for message in &export.messages {
            // Only the linked post, or the other members of its album.
            if message.id != message_id
                && (grouped_id.is_none() || message_grouped_id(message) != grouped_id)
            {
                continue;
            }

            if let Some(value) = message.file.as_ref() {
                let Some((file_name, file_size, mime_type)) = export_file_info(value) else {
                    continue;
                };
                let mime_type = mime_type.unwrap_or_else(|| mime_for_name(&file_name).to_string());
                media_files.push(TelegramMediaFile {
                    id: message.id,
                    message_id: message.id,
                    file_name,
                    file_size,
                    mime_type,
                    date: message.date,
                    caption: message
                        .caption
                        .clone()
                        .or_else(|| message.text.clone())
                        .unwrap_or_default(),
                    // Every album item has its own message URL, so selecting
                    // several items downloads each one instead of deduplicating
                    // them into the linked post.
                    download_url: Some(message_url(&chat_identifier, message.id)),
                    local_path: None,
                    selected: true,
                });
            }
        }

        if media_files.is_empty() {
            return Err(TelegramError::NoMedia);
        }

        Ok(media_files)
    }

    pub fn parse_telegram_url(url: &str) -> Result<(String, i64)> {
        let parsed = Url::parse(url).map_err(|_| TelegramError::InvalidUrl(url.to_string()))?;

        let host = parsed.host_str().unwrap_or("");
        let path = parsed.path();

        if host.ends_with("t.me") || host.ends_with("telegram.me") {
            let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

            // Private supergroup links: /c/<chat-id>/<message-id>
            if segments.len() >= 3 && segments[0] == "c" {
                let chat_identifier = format!("c/{}", segments[1]);
                let message_id = segments[2]
                    .parse::<i64>()
                    .map_err(|_| TelegramError::InvalidUrl("Invalid message ID".into()))?;
                return Ok((chat_identifier, message_id));
            }

            if segments.len() >= 2 {
                let chat_identifier = segments[0].to_string();
                let message_id = segments[1]
                    .parse::<i64>()
                    .map_err(|_| TelegramError::InvalidUrl("Invalid message ID".into()))?;

                return Ok((chat_identifier, message_id));
            }
        }

        Err(TelegramError::InvalidUrl(
            "Unsupported Telegram URL format".into(),
        ))
    }

    /// Download the selected posts. Files that share a URL are downloaded
    /// once. `--group` is intentionally not passed: it would download every
    /// message in an album instead of just the linked post.
    pub async fn download_files(
        &self,
        files: Vec<TelegramMediaFile>,
        options: TelegramDownloadOptions,
        on_spawn: Option<PidCallback>,
    ) -> Result<Vec<TelegramMediaFile>> {
        std::fs::create_dir_all(&options.output_dir)?;
        let output_dir = options.output_dir.to_string_lossy().into_owned();

        let mut downloaded = Vec::new();
        let mut seen_urls = HashSet::new();

        for file in files {
            if !file.selected {
                continue;
            }

            let url = file.download_url.clone().unwrap_or_default();
            if url.is_empty() || !seen_urls.insert(url.clone()) {
                continue;
            }

            let output = self
                .run_download(&url, &output_dir, on_spawn.as_ref())
                .await?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);

            if !output.status.success() {
                return Err(TelegramError::ExecutionFailed(format!(
                    "tdln download failed: {}",
                    stderr.trim()
                )));
            }

            let mut completed_any = false;
            let results = parse_download_results(&stdout);
            for result in results {
                for completed in result.completed {
                    completed_any = true;
                    let path = windows_path(&completed.destination);
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("telegram-file")
                        .to_string();
                    downloaded.push(TelegramMediaFile {
                        id: file.id,
                        message_id: file.message_id,
                        file_name: name.clone(),
                        file_size: completed.total_bytes as i64,
                        mime_type: mime_for_name(&name).to_string(),
                        date: file.date,
                        caption: file.caption.clone(),
                        download_url: Some(url.clone()),
                        local_path: Some(path),
                        selected: true,
                    });
                }
            }

            if !completed_any {
                return Err(TelegramError::ExecutionFailed(format!(
                    "tdln did not report a downloaded file. {}",
                    stderr.trim()
                )));
            }
        }

        Ok(downloaded)
    }

    /// Download several posts with ONE tdln process (see `run_download_urls`): returns
    /// the completed destination paths (some may be missing when tdln failed part-way;
    /// an empty result is an error).
    pub async fn download_urls(
        &self,
        urls: Vec<String>,
        output_dir: &Path,
        on_spawn: Option<PidCallback>,
    ) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(output_dir)?;
        let mut seen = HashSet::new();
        let urls: Vec<String> = urls
            .into_iter()
            .filter(|u| !u.is_empty() && seen.insert(u.clone()))
            .collect();
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        let output_dir = output_dir.to_string_lossy().into_owned();
        let output = self
            .run_download_urls(&urls, &output_dir, on_spawn.as_ref())
            .await?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut paths = Vec::new();
        for result in parse_download_results(&stdout) {
            for completed in result.completed {
                paths.push(windows_path(&completed.destination));
            }
        }
        if paths.is_empty() {
            return Err(TelegramError::ExecutionFailed(format!(
                "tdln did not report a downloaded file. {}",
                stderr.trim()
            )));
        }
        Ok(paths)
    }

    /// The sizes of the media behind `urls`, without downloading them: starts
    /// `tdln download --serve` for them, reads its index page (each line names the
    /// file and its exact byte size), and stops the server. Keyed by message id.
    /// tdln's chat export carries no size for photos, so this is the only way to
    /// know one before downloading.
    pub async fn probe_sizes(
        &self,
        urls: &[String],
    ) -> Result<std::collections::HashMap<i64, u64>> {
        let mut seen = HashSet::new();
        let urls: Vec<String> = urls
            .iter()
            .filter(|u| !u.is_empty() && seen.insert((*u).clone()))
            .cloned()
            .collect();
        if urls.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(TelegramError::Io)?
            .local_addr()
            .map(|a| a.port())
            .map_err(TelegramError::Io)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("aio-telegram-serve-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let result = self.probe_sizes_inner(&urls, port, &dir).await;
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    async fn probe_sizes_inner(
        &self,
        urls: &[String],
        port: u16,
        dir: &Path,
    ) -> Result<std::collections::HashMap<i64, u64>> {
        let mut cmd = self.command();
        self.apply_namespace(&mut cmd).await;
        cmd.args(["download", "--serve", "--port", &port.to_string()]);
        for url in urls {
            cmd.arg("--url").arg(url);
        }
        cmd.current_dir(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        // Behind the startup gate until tdln has authorized and printed its token
        // (it resolves the media before serving), so no other tdln starts inside
        // that window (see `spawn_gate`).
        let _permit = spawn_gate()
            .acquire_owned()
            .await
            .map_err(|_| TelegramError::ExecutionFailed("tdln spawn gate closed".into()))?;
        let mut child = cmd
            .spawn()
            .map_err(|e| TelegramError::ExecutionFailed(format!("Failed to run tdln: {e}")))?;
        let token = {
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| TelegramError::ExecutionFailed("tdln serve: no stdout".into()))?;
            use tokio::io::AsyncBufReadExt as _;
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            let reading = async {
                let mut found = None;
                while let Some(line) = lines.next_line().await? {
                    if let Some(tok) = line.trim().strip_prefix("Authorization: Bearer ") {
                        found = Some(tok.trim().to_owned());
                        break;
                    }
                }
                Ok::<_, TelegramError>(found)
            };
            match tokio::time::timeout(Duration::from_secs(60), reading).await {
                Ok(Ok(Some(tok))) => tok,
                _ => {
                    let _ = child.kill().await;
                    return Err(TelegramError::ExecutionFailed(
                        "tdln serve did not start".into(),
                    ));
                }
            }
        };
        drop(_permit);
        let fetched = self.serve_index(port, &token).await;
        let _ = child.kill().await;
        let _ = child.wait().await;
        let body = fetched?;
        Ok(parse_serve_index(&body).into_iter().collect())
    }

    /// `GET /` on a tdln serve server (its media index page), bearer-authenticated.
    async fn serve_index(&self, port: u16, token: &str) -> Result<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        .map_err(|_| TelegramError::ExecutionFailed("tdln serve: connect timed out".into()))?
        .map_err(TelegramError::Io)?;
        stream
            .write_all(
                format!(
                    "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        let mut raw = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), stream.read_to_end(&mut raw))
            .await
            .map_err(|_| TelegramError::ExecutionFailed("tdln serve: read timed out".into()))?
            .map_err(TelegramError::Io)?;
        let text = String::from_utf8_lossy(&raw);
        Ok(text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned())
    }

    /// Get media files from multiple URLs (for chat export with multiple messages)
    pub async fn extract_media_from_multiple_urls(
        &self,
        urls: Vec<String>,
    ) -> Result<Vec<TelegramMediaFile>> {
        let mut all_media = Vec::new();
        for url in urls {
            match self.extract_media_from_url(&url).await {
                Ok(media) => all_media.extend(media),
                Err(e) => {
                    eprintln!("Failed to extract media from {}: {}", url, e);
                }
            }
        }
        Ok(all_media)
    }

    /// Get list of chats (requires authentication)
    pub async fn get_chats(&self) -> Result<Vec<TelegramChat>> {
        // This would require authenticated session
        // For now, return empty
        Ok(vec![])
    }

    /// List the Telegram accounts currently signed in through tdln.
    pub async fn account_list(&self) -> std::result::Result<serde_json::Value, TelegramError> {
        let mut cmd = self.command();
        cmd.args(["account", "ls", "--json"]);
        let output = self.spawn_and_finish(cmd, None).await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(TelegramError::ExecutionFailed(format!(
                "tdln account ls failed: {}",
                stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Ok(serde_json::Value::Array(Vec::new()));
        }
        Ok(serde_json::from_str(trimmed)?)
    }

    /// Logout from the current namespace.
    pub async fn tdln_logout(&self) -> std::result::Result<String, TelegramError> {
        let mut cmd = self.command();
        self.apply_namespace(&mut cmd).await;
        cmd.arg("logout");
        let output = self.spawn_and_finish(cmd, None).await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(TelegramError::ExecutionFailed(format!(
                "tdln logout failed: {}",
                stderr.trim()
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

/// Telegram groups album items with a shared numeric `grouped_id` in the raw
/// message metadata.
fn message_grouped_id(message: &TdlnExportMessage) -> Option<i64> {
    message
        .raw
        .as_ref()
        .and_then(|raw| raw.get("grouped_id"))
        .and_then(|value| value.as_i64())
}

/// Build the canonical public URL for one message in a chat.
fn message_url(chat_identifier: &str, message_id: i64) -> String {
    if let Some(private_id) = chat_identifier.strip_prefix("c/") {
        format!("https://t.me/c/{private_id}/{message_id}")
    } else {
        format!("https://t.me/{chat_identifier}/{message_id}")
    }
}

/// Windows: prevent a console window from flashing when tdln is launched from
/// a GUI process.
fn hide_console(cmd: &mut TokioCommand) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Sizes from tdln serve's index page: each line is
/// `<a href="/<chat>/<message>">…</a> — <name> (NNN bytes)`.
fn parse_serve_index(body: &str) -> Vec<(i64, u64)> {
    let mut out = Vec::new();
    for part in body.split("<a href=\"").skip(1) {
        let Some(close) = part.find("\">") else {
            continue;
        };
        let Some(msg) = part[..close]
            .rsplit('/')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
        else {
            continue;
        };
        let rest = &part[close..];
        let Some(open) = rest.find('(') else {
            continue;
        };
        let digits: String = rest[open + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(size) = digits.parse::<u64>() {
            out.push((msg, size));
        }
    }
    out
}

/// tdln emits a pretty-printed JSON result (not JSONL). Some versions prefix
/// it with log lines, so try the whole body first and then the outermost
/// object before falling back to line-by-line parsing.
fn parse_download_results(stdout: &str) -> Vec<TdlnDownloadResult> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(result) = serde_json::from_str::<TdlnDownloadResult>(trimmed) {
        return vec![result];
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start < end
        && let Ok(result) = serde_json::from_str::<TdlnDownloadResult>(&trimmed[start..=end])
    {
        return vec![result];
    }
    trimmed
        .lines()
        .filter_map(|line| serde_json::from_str::<TdlnDownloadResult>(line.trim()).ok())
        .collect()
}

/// Read the `file` value of an exported message. tdln normally emits a plain
/// filename string; raw exports may emit `{ "name": ..., "size": ... }`.
fn export_file_info(value: &serde_json::Value) -> Option<(String, i64, Option<String>)> {
    if let Some(name) = value.as_str() {
        return Some((name.to_string(), 0, None));
    }
    let object = value.as_object()?;
    let name = object
        .get("name")
        .or_else(|| object.get("file_name"))
        .and_then(|value| value.as_str())?
        .to_string();
    let size = object
        .get("size")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as i64;
    let mime = object
        .get("mime_type")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    Some((name, size, mime))
}

/// tdln reports Windows extended-length paths (`\\?\C:\...`). Store the
/// normal path so Explorer, `open_file`, and history display behave.
/// Telegram sometimes drops the first connection. Retry only these errors;
/// authentication, missing chat, and other failures are surfaced immediately.
fn is_transient_network_error(stderr: &str) -> bool {
    let stderr = stderr.to_lowercase();
    [
        // A concurrent tdln startup invalidated this one's authorization import:
        // transient by construction (the other process is past startup by the retry).
        "auth_bytes_invalid",
        "transient disconnect",
        "network/protocol error",
        "connection attempt failed",
        "connection reset",
        "timed out",
        "os error 10060",
        "temporarily unavailable",
    ]
    .iter()
    .any(|needle| stderr.contains(needle))
}

fn windows_path(destination: &str) -> PathBuf {
    let trimmed = destination.strip_prefix(r"\\?\").unwrap_or(destination);
    PathBuf::from(trimmed)
}

fn mime_for_name(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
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
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_telegram_url() {
        let (chat, msg) =
            TelegramDownloader::parse_telegram_url("https://t.me/channel/12345").unwrap();
        assert_eq!(chat, "channel");
        assert_eq!(msg, 12345);

        let (chat, msg) =
            TelegramDownloader::parse_telegram_url("https://t.me/c/123456789/98765").unwrap();
        assert_eq!(chat, "c/123456789");
        assert_eq!(msg, 98765);
    }

    #[test]
    fn detects_transient_network_errors() {
        assert!(is_transient_network_error(
            "network/protocol error: transient disconnect: connection attempt failed"
        ));
        assert!(is_transient_network_error(
            "A connection attempt failed because the connected party did not properly respond (os error 10060)"
        ));
        assert!(!is_transient_network_error("AUTH_KEY_UNREGISTERED"));
        assert!(!is_transient_network_error("chat not found"));
        assert!(is_transient_network_error(
            "rpc error 400: AUTH_BYTES_INVALID caused by auth.importAuthorization"
        ));
    }

    #[test]
    fn parses_serve_index_sizes() {
        let body = "<!DOCTYPE html><html><body><h1>Allowed Media</h1><ul>\
            <li><a href=\"/1964276504/35603\">1964276504/35603</a> &mdash; \
            photo_5793243006759538944.jpg (141591 bytes)</li>\
            <li><a href=\"/1964276504/35612\">1964276504/35612</a> &mdash; \
            photo_5792925299438719167.jpg (200952 bytes)</li></ul></body></html>";
        assert_eq!(
            parse_serve_index(body),
            vec![(35603, 141591), (35612, 200952)]
        );
        assert!(parse_serve_index("<p>nothing here</p>").is_empty());
    }
}
