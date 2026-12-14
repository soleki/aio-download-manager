//! Telegram downloads running: tdln through aio-telegram on the app's runtime, one tdln
//! process per batch (every URL in one invocation, as tdln-gui launches it — tdln then
//! manages the transfers inside the process, on its one session). Progress per file comes
//! from tdln's own task rows in its SQLite state (total_size / completed_bytes, how
//! tdln-gui shows sizes), falling back to the preallocated destination file's length.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use url::Url;

use crate::model::{ToolProgress, ToolState};

/// One batch of Telegram downloads: a single tdln process for every file, started in
/// the priority order the dialog chose. Each list row holds a `TelegramJob` into it.
struct Batch {
    /// Per-message progress (the list's view of this batch's files).
    entries: Arc<Mutex<HashMap<i64, ToolProgress>>>,
    cancelled: Arc<AtomicBool>,
    pid: Arc<Mutex<Option<u32>>>,
    abort: Mutex<Option<tokio::task::AbortHandle>>,
}

impl Batch {
    fn progress(&self, message_id: i64) -> ToolProgress {
        self.entries
            .lock()
            .ok()
            .and_then(|m| m.get(&message_id).cloned())
            .unwrap_or_default()
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut map) = self.entries.lock() {
            for p in map.values_mut() {
                if p.state == ToolState::Running {
                    p.state = ToolState::Stopped;
                }
            }
        }
        if let Ok(g) = self.pid.lock()
            && let Some(child) = *g
        {
            kill(child);
        }
        if let Ok(g) = self.abort.lock()
            && let Some(abort) = g.as_ref()
        {
            abort.abort();
        }
    }
}

pub struct TelegramJob {
    pub url: Url,
    batch: Arc<Batch>,
    message_id: i64,
}

impl TelegramJob {
    /// Download every media file in `items` (priority order) with one tdln process.
    /// Returns one job per item, sharing the batch (its process, gate permit and
    /// per-file progress).
    pub fn start_batch(
        rt: &tokio::runtime::Handle,
        downloader: aio_telegram::TelegramDownloader,
        items: Vec<(Url, aio_telegram::TelegramMediaFile)>,
        output_dir: PathBuf,
        namespace: String,
    ) -> Vec<TelegramJob> {
        let entries: HashMap<i64, ToolProgress> = items
            .iter()
            .map(|(_, m)| {
                (
                    m.id,
                    ToolProgress {
                        state: ToolState::Running,
                        total: (m.file_size > 0).then_some(m.file_size as u64),
                        ..ToolProgress::default()
                    },
                )
            })
            .collect();
        let batch = Arc::new(Batch {
            entries: Arc::new(Mutex::new(entries)),
            cancelled: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(Mutex::new(None)),
            abort: Mutex::new(None),
        });
        let jobs: Vec<TelegramJob> = items
            .iter()
            .map(|(url, m)| TelegramJob {
                url: url.clone(),
                batch: batch.clone(),
                message_id: m.id,
            })
            .collect();
        let wants: Vec<(i64, String)> = items
            .iter()
            .map(|(_, m)| (m.id, format!("_{}_{}", m.id, m.file_name)))
            .collect();
        let urls: Vec<String> = items
            .iter()
            .map(|(_, m)| m.download_url.clone().unwrap_or_default())
            .collect();
        let since_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let wants_sample = wants.clone();
        let scan_dir = output_dir.clone();

        // The supervisor: one tdln for the batch, behind the one-at-a-time gate (a
        // second tdln process on the same namespace kills the first's authorization:
        // AUTH_BYTES_INVALID). Cancelling while queued drops the acquire future.
        let (sup, pid_sup) = (batch.clone(), batch.pid.clone());
        let handle = rt.spawn(async move {
            let _permit = tdln_gate().acquire_owned().await;
            let on_spawn: aio_telegram::PidCallback = {
                let pid = pid_sup.clone();
                Arc::new(move |child| {
                    if let Ok(mut g) = pid.lock() {
                        *g = Some(child);
                    }
                })
            };
            let res = downloader
                .download_urls(urls, &output_dir, Some(on_spawn))
                .await;
            let (done_paths, err_text) = match res {
                Ok(paths) => (paths, None),
                Err(e) => (Vec::new(), Some(e.to_string())),
            };
            let cancelled = sup.cancelled.load(Ordering::Relaxed);
            if let Ok(mut map) = sup.entries.lock() {
                for (mid, want) in &wants {
                    let found = done_paths
                        .iter()
                        .find(|p| p.to_string_lossy().contains(want))
                        .cloned()
                        .or_else(|| find_output(&output_dir, want));
                    if let Some(entry) = map.get_mut(mid) {
                        match found {
                            Some(path) => {
                                entry.state = ToolState::Done;
                                entry.file = Some(path.clone());
                                if let Ok(meta) = std::fs::metadata(&path) {
                                    entry.downloaded = meta.len();
                                    entry.total = Some(meta.len());
                                }
                            }
                            None if cancelled => entry.state = ToolState::Stopped,
                            None => {
                                entry.state = ToolState::Failed;
                                entry.error = Some(
                                    err_text
                                        .clone()
                                        .unwrap_or_else(|| "tdln did not report this file".into()),
                                );
                            }
                        }
                    }
                }
            }
        });
        if let Ok(mut g) = batch.abort.lock() {
            *g = Some(handle.abort_handle());
        }

        // The sampler: tdln's task rows, every 650 ms while any file runs. Without a
        // row for a file (no database), fall back to its preallocated length for the
        // total and, for a one-file batch, tdln's write counter for the progress.
        let (sup, pid_sample) = (batch.clone(), batch.pid.clone());
        rt.spawn(async move {
            let mut origin: Option<u64> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(650)).await;
                let any_running = sup
                    .entries
                    .lock()
                    .map(|m| m.values().any(|p| p.state == ToolState::Running))
                    .unwrap_or(false);
                if !any_running {
                    break;
                }
                let rows = db_rows(&namespace, since_ms);
                let child = pid_sample.lock().ok().and_then(|g| *g);
                let written_now = if wants_sample.len() == 1 {
                    child.and_then(written)
                } else {
                    None
                };
                if let Ok(mut map) = sup.entries.lock() {
                    for (mid, want) in &wants_sample {
                        let Some(entry) = map.get_mut(mid) else {
                            continue;
                        };
                        if entry.state != ToolState::Running {
                            continue;
                        }
                        if let Some((total, completed)) = rows.iter().find_map(|row| {
                            let hit = [&row.2, &row.3]
                                .iter()
                                .any(|p| p.as_deref().is_some_and(|s| s.contains(want.as_str())));
                            (hit && row.0 > 0).then_some((row.0.max(0) as u64, row.1.max(0) as u64))
                        }) {
                            entry.total = Some(total);
                            if completed > entry.downloaded {
                                entry.downloaded = completed;
                            }
                        } else {
                            if entry.total.is_none()
                                && let Some(len) = find_output_len(&scan_dir, want)
                            {
                                entry.total = Some(len);
                            }
                            if let Some(w) = written_now {
                                let base = *origin.get_or_insert(w);
                                let got =
                                    w.saturating_sub(base).min(entry.total.unwrap_or(u64::MAX));
                                if got > entry.downloaded {
                                    entry.downloaded = got;
                                }
                            }
                        }
                    }
                }
            }
        });
        jobs
    }

    pub fn progress(&self) -> ToolProgress {
        self.batch.progress(self.message_id)
    }

    /// Stop this file's batch (one tdln process downloads them all: stopping one
    /// stops the batch; tdln's tasks resume when started again).
    pub fn cancel(&self) {
        self.batch.cancel();
    }
}

/// The finished file for `want` (`_<message>_<name>`) in `dir`, not a `.part`.
fn find_output(dir: &Path, want: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok().and_then(|rd| {
        rd.filter_map(|e| e.ok())
            .find(|e| {
                let fname = e.file_name();
                let name = fname.to_string_lossy();
                name.contains(want) && !name.ends_with(".part")
            })
            .map(|e| e.path())
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0))
    })
}

/// The length of the destination (or its `.part`) for `want` in `dir`, if tdln has
/// created it: tdln preallocates it to the file's full size.
fn find_output_len(dir: &Path, want: &str) -> Option<u64> {
    std::fs::read_dir(dir).ok().and_then(|rd| {
        rd.filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().contains(want))
            .and_then(|e| e.metadata().ok())
            .map(|m| m.len())
            .filter(|len| *len > 0)
    })
}

/// The one-at-a-time gate for tdln processes (see `TelegramJob::start_batch`).
fn tdln_gate() -> Arc<tokio::sync::Semaphore> {
    static GATE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1)))
        .clone()
}

/// tdln's task-state database (`~/.tdl-next/tdln.sqlite`, where its tasks carry their
/// total size and completed bytes — how tdln-gui shows a running download's size).
fn tdln_db_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".tdl-next/tdln.sqlite"))
}

/// One download's (total, completed) from tdln's task rows (see `db_rows_at`).
#[cfg(test)]
fn db_progress_at(db: &Path, namespace: &str, want: &str, since_ms: i64) -> Option<(u64, u64)> {
    db_rows_at(db, namespace, since_ms)
        .into_iter()
        .find_map(|(total, done, dest, staging)| {
            let hit = [dest, staging].iter().flatten().any(|p| p.contains(want));
            (hit && total > 0).then_some((total.max(0) as u64, done.max(0) as u64))
        })
}

fn db_rows(namespace: &str, since_ms: i64) -> Vec<(i64, i64, Option<String>, Option<String>)> {
    match tdln_db_path() {
        Some(db) => db_rows_at(&db, namespace, since_ms),
        None => Vec::new(),
    }
}

/// Recent task rows (total, completed, destination, staging) in `namespace` since
/// `since_ms`, newest first. Empty without a database.
fn db_rows_at(
    db: &Path,
    namespace: &str,
    since_ms: i64,
) -> Vec<(i64, i64, Option<String>, Option<String>)> {
    if !db.is_file() {
        return Vec::new();
    }
    // Read-only, short busy timeout: tdln keeps the database in WAL mode while it writes.
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(150));
    let Ok(mut stmt) = conn.prepare(
        "SELECT t.total_size, COALESCE(c.completed_bytes, 0), t.destination, \
         t.staging_path FROM tasks t \
         LEFT JOIN chunk_bitmaps c ON c.task_id = t.id \
         WHERE t.namespace = ?1 AND t.updated_at_ms >= ?2 \
         ORDER BY t.updated_at_ms DESC LIMIT 50",
    ) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![namespace, since_ms], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .map(|rows| rows.filter_map(|r| r.ok()).collect())
    .unwrap_or_default()
}

/// Bytes the process has written so far (its download volume, roughly: tdln also writes
/// its session files, hence the caller's baseline subtraction).
fn written(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    return crate::win32::process_written_bytes(pid);
    #[cfg(unix)]
    return crate::unix::process_written_bytes(pid);
    #[cfg(not(any(windows, unix)))]
    return None;
    #[allow(unreachable_code)]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: ToolState) -> TelegramJob {
        let entries: HashMap<i64, ToolProgress> = [(
            1,
            ToolProgress {
                state,
                total: Some(10),
                ..ToolProgress::default()
            },
        )]
        .into_iter()
        .collect();
        TelegramJob {
            url: "https://t.me/x/1".parse().unwrap(),
            batch: Arc::new(Batch {
                entries: Arc::new(Mutex::new(entries)),
                cancelled: Arc::new(AtomicBool::new(false)),
                pid: Arc::new(Mutex::new(None)),
                abort: Mutex::new(None),
            }),
            message_id: 1,
        }
    }

    #[test]
    fn cancel_stops_a_running_job_without_a_pid() {
        let job = job(ToolState::Running);
        job.cancel();
        assert_eq!(job.progress().state, ToolState::Stopped);
    }

    #[test]
    fn cancel_leaves_a_finished_job_alone() {
        let job = job(ToolState::Done);
        job.cancel();
        assert_eq!(job.progress().state, ToolState::Done);
    }

    #[test]
    fn db_progress_reads_tdln_task_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("tdln.sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "CREATE TABLE tasks (id TEXT, namespace TEXT, total_size INTEGER, \
             destination TEXT, staging_path TEXT, updated_at_ms INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE chunk_bitmaps (task_id TEXT, completed_bytes INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tasks VALUES ('t1', 'default', 200952, \
             '\\\\?\\C:\\dl\\1964276504_35612_photo_x.jpg', '', 1797244317231)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO chunk_bitmaps VALUES ('t1', 12345)", [])
            .unwrap();
        assert_eq!(
            db_progress_at(&db, "default", "_35612_photo_x.jpg", 0),
            Some((200952, 12345))
        );
        assert_eq!(db_progress_at(&db, "default", "_99999_nope.jpg", 0), None);
        assert_eq!(db_progress_at(&db, "other", "_35612_photo_x.jpg", 0), None);
        assert_eq!(
            db_progress_at(&db, "default", "_35612_photo_x.jpg", 1797244317232),
            None
        );
    }
}

fn kill(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(any(windows, unix)))]
    let _ = pid;
}
