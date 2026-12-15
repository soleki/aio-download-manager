//! A downloaded file handed to other programs, from the browser popup's list (#1496): put on
//! the clipboard as a file, to paste into a folder, a chat, an e-mail or a web page's upload
//! box (browsers read pasted files), or offered through the system's share sheet. A popup can't
//! drag a real file out of the browser, so these do that job, with Show in folder.
//!
//! - Windows: the clipboard gets the file as Explorer's Copy puts it (`CF_HDROP`, and
//!   `Preferred DropEffect` = copy); the share sheet is Windows' own (DataTransferManager),
//!   for a window of ours at the pointer (win32.rs).
//! - macOS: the pasteboard gets the file's URL, as Finder's Copy does. No share sheet here
//!   (upstream's AppKit picker is not ported).
//! - Linux/Android: no file clipboard/share sheet AIO can reach today: refused as unsupported.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Why a file wasn't handed over.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// This system can't (no share sheet on Linux; no X11 display to own the clipboard on).
    Unsupported,
    /// The system said no (another program holds the clipboard; the share sheet failed).
    Failed(String),
}

/// MDM can open this system's share sheet ([`share`]): Windows here (macOS's picker is
/// upstream's, not ported; Linux has none standard).
pub const CAN_SHARE: bool = cfg!(windows);

/// One clipboard use at a time in this process for file copies (ours take milliseconds; one
/// that waits on a program that owns the clipboard and hangs is given up on). `None`: timeout.
fn clipboard_lock() -> Option<MutexGuard<'static, ()>> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = LOCK.get_or_init(|| Mutex::new(()));
    let until = Instant::now() + Duration::from_millis(500);
    loop {
        match lock.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// Put the file at `path` on the clipboard, as the file manager's Copy does.
pub fn copy_file(path: &Path) -> Result<(), Refused> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    if crate::offscreen() {
        tracing::info!(
            "clipboard (off-screen, not copied): the file {}",
            path.display()
        );
        return Ok(());
    }
    let Some(_lock) = clipboard_lock() else {
        return Err(Refused::Failed("the clipboard is in use in AIO".into()));
    };
    #[cfg(windows)]
    let done = crate::win32::copy_files(&[&path]).map_err(Refused::Failed);
    #[cfg(target_os = "macos")]
    let done = arboard::Clipboard::new()
        .and_then(|mut c| c.set().file_list(&[&path]))
        .map_err(|e| Refused::Failed(e.to_string()));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let done: Result<(), Refused> = Err(Refused::Unsupported);
    if let Err(e) = &done {
        tracing::warn!("clipboard: {} not copied ({e:?})", path.display());
    } else {
        tracing::info!("clipboard: the file {} copied", path.display());
    }
    done
}

/// Offer the file at `path` through the system's share sheet (Windows), near the pointer.
/// Returns once the sheet is asked for: what the user does there is theirs.
pub fn share(path: &Path) -> Result<(), Refused> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    if !CAN_SHARE {
        return Err(Refused::Unsupported);
    }
    if crate::offscreen() {
        tracing::info!("share (off-screen, not shown): {}", path.display());
        return Ok(());
    }
    #[cfg(windows)]
    let done = crate::win32::share_file(&path).map_err(Refused::Failed);
    #[cfg(not(windows))]
    let done: Result<(), Refused> = Err(Refused::Unsupported);
    match &done {
        Ok(()) => tracing::info!("share: the sheet for {} asked for", path.display()),
        Err(e) => tracing::warn!("share: {} not shared ({e:?})", path.display()),
    }
    done
}
