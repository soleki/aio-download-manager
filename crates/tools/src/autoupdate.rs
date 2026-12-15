//! Keeping AIO's own helpers up to date (#1544 upstream): yt-dlp, gallery-dl, ffmpeg and
//! Node.js, the copies AIO downloaded and checked itself. Sites change all the time, and a
//! newer yt-dlp (or gallery-dl) is usually what fixes a page that stopped working.
//!
//! - **When:** a check a few seconds after AIO starts, then again while it runs: yt-dlp and
//!   gallery-dl at most every 6 hours, Node.js once a day, ffmpeg once a week. When the next
//!   check is due is kept in `<tools>/updates.json`, so starting AIO many times asks GitHub
//!   nothing more. A check that failed is tried again an hour later; it is logged, never
//!   shown as an error.
//! - **How:** each tool's own install (`crate::install_latest` and the like), which never
//!   installs an older version and switches the version folder atomically (`current.json`),
//!   keeping the previous one to go back to (`previous.json`, [`go_back`]). A side-by-side
//!   folder means a download running the old copy is never disturbed by the switch.
//! - **Only AIO's own copies:** a program the person chose (`chosen`) or the system's is
//!   theirs to update.
//! - **Self-heal:** a download that fails with words that usually mean the helper is out of
//!   date ([`outdated`]) has AIO look for a newer one at once ([`check_one`]); the app then
//!   tries that download again once with it.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{Error, Installed, newer};

/// One of AIO's own helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tool {
    YtDlp,
    Ffmpeg,
    GalleryDl,
    Node,
}

/// How long after a failed check the next one is tried.
pub const RETRY_AFTER_FAILURE: i64 = 3600;

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::YtDlp, Tool::Ffmpeg, Tool::GalleryDl, Tool::Node];

    /// The helper's folder name under the tools folder (and its name for people where the
    /// folder's differs).
    pub fn folder(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::GalleryDl => "gallery-dl",
            Tool::Node => "node",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::GalleryDl => "gallery-dl",
            Tool::Node => "Node.js",
        }
    }

    /// The most often a check for this helper runs.
    pub fn interval(self) -> i64 {
        match self {
            Tool::YtDlp | Tool::GalleryDl => 6 * 3600,
            Tool::Node => 24 * 3600,
            Tool::Ffmpeg => 7 * 24 * 3600,
        }
    }

    fn key(self) -> &'static str {
        self.folder()
    }
}

/// The checks' state, kept in `<tools>/updates.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// When each helper was last checked (its folder key → unix seconds).
    pub checked: BTreeMap<String, i64>,
    /// When each helper's last check failed (tried again after [`RETRY_AFTER_FAILURE`]).
    pub failed: BTreeMap<String, i64>,
    /// The newer version each helper has, when a check found one its install doesn't have.
    pub available: BTreeMap<String, String>,
    /// A version gone back from: not offered again until a newer one than it exists.
    pub floor: BTreeMap<String, String>,
}

const FILE: &str = "updates.json";

/// The state in `dir` (defaults when there is none or it won't read).
pub fn read(dir: &Path) -> State {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Keep `state` in `dir`.
pub fn write(dir: &Path, state: &State) -> Result<(), Error> {
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
    craft_atomic::atomic_write(&dir.join(FILE), &json)?;
    Ok(())
}

/// Whether `tool` is due a check at `now` (unix seconds).
pub fn due(tool: Tool, state: &State, now: i64) -> bool {
    let key = tool.key();
    if let Some(failed) = state.failed.get(key)
        && now - *failed < RETRY_AFTER_FAILURE
    {
        return false;
    }
    match state.checked.get(key) {
        Some(at) => now - *at >= tool.interval(),
        None => true,
    }
}

/// This second, as the state keeps it.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Whether `version` (a release's) is newer than `installed`.
pub fn is_newer(version: &str, installed: &str) -> bool {
    newer(version, installed)
}

/// AIO's own copy of `tool` in `dir` (`dir/<tool>/current.json`), if any and still there.
pub fn current_in(root: &Path) -> Option<Installed> {
    let text = std::fs::read(root.join("current.json")).ok()?;
    let i: Installed = serde_json::from_slice(&text).ok()?;
    i.exe.is_file().then_some(i)
}

/// The version of AIO's own copy of `tool`, when it has one.
pub fn own_version(dir: &Path, tool: Tool) -> Option<String> {
    current_in(&dir.join(tool.folder())).map(|i| i.version)
}

/// The version before the current one of `tool`, kept for [`go_back`].
pub fn previous(dir: &Path, tool: Tool) -> Option<Installed> {
    let text = std::fs::read(dir.join(tool.folder()).join("previous.json")).ok()?;
    let i: Installed = serde_json::from_slice(&text).ok()?;
    i.exe.is_file().then_some(i)
}

/// Back to the version before the current one of `tool` (which becomes the one kept in
/// `previous.json`, so going back and forth works). The version left is remembered as a
/// floor: checks don't offer it again as new.
pub fn go_back(dir: &Path, tool: Tool) -> Result<Installed, Error> {
    let root = dir.join(tool.folder());
    let prev = previous(dir, tool)
        .ok_or_else(|| Error::Missing(format!("an earlier {} to go back to", tool.name())))?;
    let leaving = current_in(&root).map(|i| i.version);
    let now = crate::make_current(&root, prev)?;
    if let Some(v) = leaving
        && v != now.version
    {
        let mut state = read(dir);
        state.floor.insert(tool.key().to_owned(), v);
        state.available.remove(tool.key());
        let _ = write(dir, &state);
    }
    Ok(now)
}

/// The newest version `tool`'s publisher offers (downloads nothing but release metadata).
async fn latest(tool: Tool, net: &aio_engine::Options) -> Result<String, Error> {
    match tool {
        Tool::YtDlp => crate::latest_version(net).await,
        Tool::Ffmpeg => crate::ffmpeg::latest_version(net).await,
        Tool::GalleryDl => crate::gallery::latest_version(net).await,
        Tool::Node => crate::node::latest_version(net).await,
    }
}

/// Check `tool` for a newer version now: records the check (or the failure) in `state` and
/// the newer version when there is one. `Ok(version)` is what's available, when it is newer
/// than AIO's own copy (and than any version gone back from).
pub async fn check_one(
    dir: &Path,
    tool: Tool,
    net: &aio_engine::Options,
    state: &mut State,
    now: i64,
) -> Result<Option<String>, Error> {
    let latest = match latest(tool, net).await {
        Ok(v) => v,
        Err(e) => {
            state.failed.insert(tool.key().to_owned(), now);
            let _ = write(dir, state);
            return Err(e);
        }
    };
    state.failed.remove(tool.key());
    state.checked.insert(tool.key().to_owned(), now);
    let mine = own_version(dir, tool);
    let offered = mine.as_deref().is_none_or(|cur| is_newer(&latest, cur))
        && state
            .floor
            .get(tool.key())
            .is_none_or(|floor| is_newer(&latest, floor));
    if offered {
        state
            .available
            .insert(tool.key().to_owned(), latest.clone());
        tracing::info!(
            "{} {} is available (installed: {})",
            tool.name(),
            latest,
            mine.as_deref().unwrap_or("-")
        );
        let _ = write(dir, state);
        Ok(Some(latest))
    } else {
        state.available.remove(tool.key());
        let _ = write(dir, state);
        Ok(None)
    }
}

/// Check every helper that is due (`due`), saving the state. A failure is recorded and
/// logged, never returned: the next check is in an hour.
pub async fn check_due(dir: &Path, net: &aio_engine::Options, now: i64) -> State {
    let mut state = read(dir);
    for tool in Tool::ALL {
        if !due(tool, &state, now) {
            continue;
        }
        if let Err(e) = check_one(dir, tool, net, &mut state, now).await {
            tracing::warn!("update check for {} failed: {e}", tool.name());
        }
    }
    state
}

/// Install the newest of `tool` (its own installer: checked, and never older than the copy
/// in use), and forget it as available. Progress counted into `progress`.
pub async fn install(
    dir: &Path,
    tool: Tool,
    net: &aio_engine::Options,
    progress: &crate::update::Progress,
) -> Result<Installed, Error> {
    let installed = match tool {
        Tool::YtDlp => crate::install_latest(dir, net, Some(progress)).await?,
        Tool::Ffmpeg => crate::ffmpeg::install_latest(dir, net, Some(progress)).await?,
        Tool::GalleryDl => crate::gallery::install_latest(dir, net, Some(progress)).await?,
        Tool::Node => crate::node::install_latest(dir, net, Some(progress)).await?,
    };
    let mut state = read(dir);
    state.available.remove(tool.key());
    state.checked.insert(tool.key().to_owned(), unix_now());
    let _ = write(dir, &state);
    Ok(installed)
}

/// Whether a failure's words usually mean the helper is out of date (a newer yt-dlp or
/// gallery-dl is what fixes the page): the self-heal look.
pub fn outdated(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "please update yt-dlp",
        "yt-dlp is outdated",
        "outdated version of yt-dlp",
        "this yt-dlp version is outdated",
        "please update gallery-dl",
        "gallery-dl is outdated",
        "outdated version of gallery-dl",
    ]
    .iter()
    .any(|p| text.contains(p))
}

/// Whether a failure's words say no JavaScript runtime was found (the runtime look).
pub fn wants_runtime(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("no supported javascript runtime")
        || text.contains("no javascript runtime")
        || text.contains("javascript runtime could not be found")
        || text.contains("js runtime") && text.contains("not found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dues_follow_each_tools_interval() {
        let mut state = State::default();
        let now = 1_800_000_000;
        for tool in Tool::ALL {
            assert!(due(tool, &state, now), "{tool:?} first check");
            state.checked.insert(tool.key().to_owned(), now);
            assert!(!due(tool, &state, now), "{tool:?} just checked");
            assert!(
                !due(tool, &state, now + tool.interval() - 1),
                "{tool:?} before its interval"
            );
            assert!(
                due(tool, &state, now + tool.interval()),
                "{tool:?} due again"
            );
        }
        // A failure holds the next check for an hour, even past the interval.
        state.failed.insert("yt-dlp".into(), now + 10 * 3600);
        assert!(!due(Tool::YtDlp, &state, now + 10 * 3600 + 100));
        assert!(due(Tool::YtDlp, &state, now + 10 * 3600 + 3700));
    }

    #[test]
    fn the_state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::default();
        state.checked.insert("yt-dlp".into(), 42);
        state.available.insert("node".into(), "26.13.1".into());
        write(dir.path(), &state).unwrap();
        assert_eq!(read(dir.path()), state);
        assert_eq!(read(&dir.path().join("missing")), State::default());
    }

    /// Live (network): `cargo test -p aio-tools live_check -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn live_check_finds_the_latest_versions() {
        let dir = tempfile::tempdir().unwrap();
        let net = aio_engine::Options::default();
        let mut state = State::default();
        let now = unix_now();
        for tool in [Tool::YtDlp, Tool::GalleryDl, Tool::Node] {
            let got = check_one(dir.path(), tool, &net, &mut state, now).await;
            println!("{tool:?}: {got:?}");
            assert!(
                got.expect("checked").is_some(),
                "{tool:?} offered (nothing installed)"
            );
        }
        assert!(!due(
            Tool::YtDlp,
            &read(dir.path()),
            now + TOOL_INTERVAL_FOR_TEST
        ));
        assert!(due(
            Tool::YtDlp,
            &read(dir.path()),
            now + Tool::YtDlp.interval()
        ));
    }

    const TOOL_INTERVAL_FOR_TEST: i64 = 6 * 3600 - 1;

    #[test]
    fn outdated_words_are_caught() {
        assert!(outdated("Please update yt-dlp to the latest version"));
        assert!(outdated("ERROR: Your yt-dlp is outdated"));
        assert!(outdated("gallery-dl is outdated, please update"));
        assert!(!outdated("HTTP Error 403: Forbidden"));
        assert!(wants_runtime(
            "No supported JavaScript runtime could be found. Only deno is enabled by default"
        ));
        assert!(!wants_runtime("Requested format is not available"));
    }
}
