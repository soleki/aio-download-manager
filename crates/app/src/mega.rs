//! A MEGA download running: aio-mega's decrypting stream on the app's runtime, its progress
//! shared with the list as `ToolProgress` (model::ext_snapshot makes the engine's view of it).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use url::Url;

use crate::model::{ToolProgress, ToolState};

pub struct MegaJob {
    pub url: Url,
    progress: Arc<Mutex<ToolProgress>>,
    cancelled: Arc<AtomicBool>,
    abort: Option<tokio::task::AbortHandle>,
}

impl MegaJob {
    /// Start downloading `file` (already resolved) into `output_dir`, decrypting as it arrives.
    pub fn start(
        rt: &tokio::runtime::Handle,
        url: Url,
        file: aio_mega::MegaFile,
        output_dir: PathBuf,
    ) -> Self {
        let total = (file.size > 0).then_some(file.size);
        let progress = Arc::new(Mutex::new(ToolProgress {
            state: ToolState::Running,
            total,
            ..ToolProgress::default()
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (p, c) = (progress.clone(), cancelled.clone());
        let handle = rt.spawn(async move {
            let downloader = aio_mega::MegaDownloader::new();
            let on_progress = {
                let p = p.clone();
                move |n: u64| {
                    if let Ok(mut g) = p.lock() {
                        g.downloaded = n;
                    }
                }
            };
            let res = downloader
                .download_file_with_progress(&file, &output_dir, &on_progress, &c)
                .await;
            if let Ok(mut g) = p.lock() {
                match res {
                    Ok(path) => {
                        g.state = ToolState::Done;
                        g.file = Some(path);
                        if let Some(t) = g.total {
                            g.downloaded = t;
                        }
                    }
                    Err(aio_mega::MegaError::Cancelled) => g.state = ToolState::Stopped,
                    Err(e) => {
                        g.state = ToolState::Failed;
                        g.error = Some(e.to_string());
                    }
                }
            }
        });
        Self {
            url,
            progress,
            cancelled,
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
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: ToolState) -> MegaJob {
        MegaJob {
            url: "https://mega.nz/file/X#k".parse().unwrap(),
            progress: Arc::new(Mutex::new(ToolProgress {
                state,
                total: Some(10),
                ..ToolProgress::default()
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
            abort: None,
        }
    }

    #[test]
    fn cancel_stops_a_running_job() {
        let job = job(ToolState::Running);
        job.cancel();
        assert_eq!(job.progress().state, ToolState::Stopped);
        assert!(job.cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn cancel_leaves_a_finished_job_alone() {
        let job = job(ToolState::Done);
        job.cancel();
        assert_eq!(job.progress().state, ToolState::Done);
    }
}
