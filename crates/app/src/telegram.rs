//! A Telegram download running: tdln through aio-telegram on the app's runtime. tdln
//! preallocates the destination file, so progress is the tdln process's write counter
//! over its first sample (its own app samples the same counters), capped at the size.

use std::path::PathBuf;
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

        // The sampler: tdln's write counter, every 650 ms while it runs; and, while the
        // total is still unknown, the destination file tdln preallocates to its full size
        // (`<chat>_<message>_<name>`, `.part` while it writes) — its length is the size.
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
                let learned = if known.is_none() {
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
