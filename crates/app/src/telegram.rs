//! A Telegram download running: tdln through aio-telegram on the app's runtime. tdln
//! preallocates the destination file, so progress is the tdln process's write counter
//! over its first sample (its own app samples the same counters), capped at the size.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use url::Url;

use crate::model::{ToolProgress, ToolState};

pub struct TelegramJob {
    pub url: Url,
    progress: Arc<Mutex<ToolProgress>>,
    cancelled: Arc<AtomicBool>,
    pid: Arc<Mutex<Option<u32>>>,
    abort: Option<tokio::task::AbortHandle>,
}

impl TelegramJob {
    /// Download one already-resolved media file into `output_dir` with tdln.
    pub fn start(
        rt: &tokio::runtime::Handle,
        url: Url,
        downloader: aio_telegram::TelegramDownloader,
        media: aio_telegram::TelegramMediaFile,
        output_dir: PathBuf,
        namespace: String,
    ) -> Self {
        let total = (media.file_size > 0).then_some(media.file_size as u64);
        let progress = Arc::new(Mutex::new(ToolProgress {
            state: ToolState::Running,
            total,
            ..ToolProgress::default()
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));

        let message_id = media.id;
        let scan_dir = output_dir.clone();
        let want = format!("_{}_{}", media.id, media.file_name);
        let since_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let (p, c, pid_download) = (progress.clone(), cancelled.clone(), pid.clone());
        let handle = rt.spawn(async move {
            // One tdln at a time: every tdln process on a namespace shares its session
            // storage, and concurrent launches mostly die on it (an album's 10 photos
            // started together landed only 2). The single permit queues the rest;
            // cancelling while queued drops the acquire future, permit untouched.
            let _permit = tdln_gate().acquire_owned().await;
            let on_spawn: aio_telegram::PidCallback = {
                let pid = pid_download.clone();
                Arc::new(move |child| {
                    if let Ok(mut g) = pid.lock() {
                        *g = Some(child);
                    }
                })
            };
            let res = downloader
                .download_files(
                    vec![media],
                    aio_telegram::TelegramDownloadOptions {
                        output_dir,
                        selected_files: vec![message_id],
                        max_concurrent: 1,
                    },
                    Some(on_spawn),
                )
                .await;
            if let Ok(mut g) = p.lock() {
                match res {
                    Ok(mut done) => {
                        g.state = ToolState::Done;
                        if let Some(one) = done.pop()
                            && let Some(path) = &one.local_path
                        {
                            g.file = Some(path.clone());
                            // tdln's export may not know a photo's size (0): the saved
                            // file's length is the truth the list should show.
                            if let Ok(meta) = std::fs::metadata(path) {
                                g.downloaded = meta.len();
                                g.total = Some(meta.len());
                            }
                        }
                    }
                    Err(e) if c.load(Ordering::Relaxed) => {
                        let _ = e;
                        g.state = ToolState::Stopped;
                    }
                    Err(e) => {
                        g.state = ToolState::Failed;
                        g.error = Some(e.to_string());
                    }
                }
            }
        });

        // The sampler, every 650 ms while tdln runs: first tdln's own task rows in its
        // SQLite state (total_size and completed_bytes — how tdln-gui shows sizes), else
        // tdln's write counter and the file it preallocates to its full size.
        let (p, pid_sample) = (progress.clone(), pid.clone());
        rt.spawn(async move {
            let mut origin: Option<u64> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(650)).await;
                let (running, known) = p
                    .lock()
                    .map(|g| (g.state == ToolState::Running, g.total))
                    .unwrap_or((false, None));
                if !running {
                    break;
                }
                let db_now = db_progress(&namespace, &want, since_ms);
                let learned = if known.is_none() && db_now.is_none() {
                    std::fs::read_dir(&scan_dir).ok().and_then(|rd| {
                        rd.filter_map(|e| e.ok())
                            .find(|e| e.file_name().to_string_lossy().contains(&want))
                            .and_then(|e| e.metadata().ok())
                            .map(|m| m.len())
                            .filter(|len| *len > 0)
                    })
                } else {
                    None
                };
                let child = pid_sample.lock().ok().and_then(|g| *g);
                let written_now = child.and_then(written);
                if let Ok(mut g) = p.lock()
                    && g.state == ToolState::Running
                {
                    if let Some((total, completed)) = db_now {
                        g.total = Some(total);
                        if completed > g.downloaded {
                            g.downloaded = completed;
                        }
                    } else {
                        if g.total.is_none() {
                            g.total = learned;
                        }
                        if let Some(written) = written_now {
                            let base = *origin.get_or_insert(written);
                            let got = written
                                .saturating_sub(base)
                                .min(g.total.unwrap_or(u64::MAX));
                            if got > g.downloaded {
                                g.downloaded = got;
                            }
                        }
                    }
                }
            }
        });

        Self {
            url,
            progress,
            cancelled,
            pid,
            abort: Some(handle.abort_handle()),
        }
    }

    pub fn progress(&self) -> ToolProgress {
        self.progress.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut g) = self.progress.lock()
            && g.state == ToolState::Running
        {
            g.state = ToolState::Stopped;
        }
        if let Ok(g) = self.pid.lock()
            && let Some(child) = *g
        {
            kill(child);
        }
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

/// The one-at-a-time gate for tdln processes (see `TelegramJob::start`).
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

/// This download's (total, completed) from tdln's task rows in `namespace` since
/// `since_ms`, matched by the destination/staging name containing `want`
/// (`_<message>_<file>`): `None` until tdln creates the task (or no database).
fn db_progress(namespace: &str, want: &str, since_ms: i64) -> Option<(u64, u64)> {
    db_progress_at(&tdln_db_path()?, namespace, want, since_ms)
}

fn db_progress_at(db: &Path, namespace: &str, want: &str, since_ms: i64) -> Option<(u64, u64)> {
    if !db.is_file() {
        return None;
    }
    // Read-only, short busy timeout: tdln keeps the database in WAL mode while it writes.
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(150))
        .ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT t.total_size, COALESCE(c.completed_bytes, 0), t.destination, \
             t.staging_path FROM tasks t \
             LEFT JOIN chunk_bitmaps c ON c.task_id = t.id \
             WHERE t.namespace = ?1 AND t.updated_at_ms >= ?2 \
             ORDER BY t.updated_at_ms DESC LIMIT 50",
        )
        .ok()?;
    let rows: Vec<(i64, i64, Option<String>, Option<String>)> = stmt
        .query_map(rusqlite::params![namespace, since_ms], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    rows.into_iter().find_map(|(total, done, dest, staging)| {
        let hit = [dest, staging].iter().flatten().any(|p| p.contains(want));
        (hit && total > 0).then_some((total.max(0) as u64, done.max(0) as u64))
    })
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

    #[test]
    fn cancel_stops_a_running_job_without_a_pid() {
        let job = TelegramJob {
            url: "https://t.me/x/1".parse().unwrap(),
            progress: Arc::new(Mutex::new(ToolProgress {
                state: ToolState::Running,
                total: Some(10),
                ..ToolProgress::default()
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(Mutex::new(None)),
            abort: None,
        };
        job.cancel();
        assert_eq!(job.progress().state, ToolState::Stopped);
        assert!(job.cancelled.load(Ordering::Relaxed));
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
