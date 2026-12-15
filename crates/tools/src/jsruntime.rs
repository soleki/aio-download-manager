//! The JavaScript runtime yt-dlp solves YouTube's challenges with (#1570, #852): without one, a
//! YouTube look-up is slow, lists few qualities, or fails ("Requested format is not
//! available"). yt-dlp supports Deno, Node.js, QuickJS and Bun, in that order of priority, and
//! is told exactly which one to use (`--no-js-runtimes --js-runtimes <name>:<path>`).
//!
//! Which one, first found wins ([`current`]):
//! 1. the one the person chose in Helpers (`chosen`);
//! 2. one already on the computer, in yt-dlp's order, once it has answered with a version
//!    yt-dlp can use (Deno 2.3, Node.js 22, Bun 1.2.11 or newer; QuickJS once it runs) and,
//!    for Node.js, one its project still supports ([`node_end_of_life`]: past its end of life
//!    AIO's own, kept up to date, is used instead);
//! 3. AIO's own Node.js (`node`), downloaded and checked against Node.js's signed checksums.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::{Error, Installed};

/// A JavaScript runtime yt-dlp supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Deno,
    Node,
    QuickJs,
    Bun,
}

impl Kind {
    /// yt-dlp's order of priority, highest first.
    pub const ALL: [Kind; 4] = [Kind::Deno, Kind::Node, Kind::QuickJs, Kind::Bun];

    /// Its name to yt-dlp (`--js-runtimes <name>:<path>`).
    pub fn ytdlp_name(self) -> &'static str {
        match self {
            Kind::Deno => "deno",
            Kind::Node => "node",
            Kind::QuickJs => "quickjs",
            Kind::Bun => "bun",
        }
    }

    /// Its name for people (a program's name: never translated).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Deno => "Deno",
            Kind::Node => "Node.js",
            Kind::QuickJs => "QuickJS",
            Kind::Bun => "Bun",
        }
    }

    /// The oldest version yt-dlp can use (its EJS guide); None: not asked (QuickJS has no
    /// version option in every build).
    pub fn oldest(self) -> Option<&'static str> {
        match self {
            Kind::Deno => Some("2.3.0"),
            Kind::Node => Some("22.0.0"),
            Kind::Bun => Some("1.2.11"),
            Kind::QuickJs => None,
        }
    }

    fn of_name(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.ytdlp_name() == name)
    }

    /// Which runtime a program is, by its file's name (`node.exe`, `deno`, `qjs`, `bun`, or a
    /// name that has one of them in it: `node22.exe`).
    pub fn of_program(exe: &Path) -> Option<Kind> {
        let stem = exe.file_stem()?.to_string_lossy().to_ascii_lowercase();
        if stem.contains("deno") {
            Some(Kind::Deno)
        } else if stem.contains("node") {
            Some(Kind::Node)
        } else if stem.contains("qjs") || stem.contains("quickjs") {
            Some(Kind::QuickJs)
        } else if stem.contains("bun") {
            Some(Kind::Bun)
        } else {
            None
        }
    }

    /// The file name to look for (`deno.exe` on Windows, `node` elsewhere; QuickJS answers
    /// to both its names).
    fn programs(self) -> &'static [&'static str] {
        match self {
            Kind::Deno => &["deno"],
            Kind::Node => &["node"],
            Kind::QuickJs => &["qjs", "quickjs"],
            Kind::Bun => &["bun"],
        }
    }
}

/// The version a runtime prints when asked (`--version`): Deno `deno 2.5.6 (stable, …)`,
/// Node.js `v26.13.1`, Bun `1.3.2`; None for anything else.
pub fn parse_version(kind: Kind, out: &str) -> Option<String> {
    let first = out.lines().map(str::trim).find(|l| !l.is_empty())?;
    let v = match kind {
        Kind::Deno => first.strip_prefix("deno ")?.split_whitespace().next()?,
        Kind::Node => first.strip_prefix('v')?,
        Kind::Bun => first.split(['+', '-']).next()?,
        Kind::QuickJs => return None,
    };
    let numbers = v.split('.').count() >= 2
        && v.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    (numbers && v.len() <= 32).then(|| v.to_owned())
}

/// Whether `version` of `kind` is one yt-dlp can use ([`Kind::oldest`]).
pub fn old_enough(kind: Kind, version: &str) -> bool {
    kind.oldest()
        .is_none_or(|oldest| oldest == version || crate::newer(version, oldest))
}

/// Where a runtime comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The person chose it in Helpers.
    Chosen,
    /// It was on the computer already.
    System,
    /// AIO's own copy (Node.js).
    Own,
}

/// A JavaScript runtime to tell yt-dlp of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    pub kind: Kind,
    pub exe: PathBuf,
    /// As it answered (None: QuickJS, which isn't asked).
    pub version: Option<String>,
    pub from: Origin,
}

impl Runtime {
    /// What yt-dlp is told: only this one, whatever else it would find itself. The path is
    /// passed as it is, not as text (a name that isn't valid Unicode stays whole).
    pub fn args(&self) -> Vec<OsString> {
        let mut named = OsString::from(format!("{}:", self.kind.ytdlp_name()));
        named.push(self.exe.as_os_str());
        vec!["--no-js-runtimes".into(), "--js-runtimes".into(), named]
    }
}

/// Days since 1970 of a date.
const fn days(y: i64, m: i64, d: i64) -> u64 {
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as u64
}

/// When each Node.js major line reaches its end of life (nodejs.org's release schedule, as of
/// this AIO release): even lines are long-term supported for 30 months, odd ones for 8. Past
/// it, a computer's Node.js of that line is passed over (AIO's own, kept to a supported
/// release, is used); the line to move to is returned, for the message. A line not listed
/// (newer than this AIO) is taken as supported.
fn node_end_of_life(version: &str, day: u64) -> Option<&'static str> {
    let major: u64 = version.split('.').next()?.parse().ok()?;
    let (end, next) = match major {
        0..22 => return None, // too old for yt-dlp already (Kind::oldest)
        22 => (days(2027, 4, 30), "24.0.0"),
        23 => (days(2025, 6, 1), "24.0.0"),
        24 => (days(2028, 4, 30), "26.0.0"),
        25 => (days(2026, 6, 1), "26.0.0"),
        26 => (days(2029, 4, 30), "28.0.0"),
        27 => (days(2027, 6, 1), "28.0.0"),
        _ => return None,
    };
    (day >= end).then_some(next)
}

fn today_days() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
}

/// A program asked (`ask_now`), as what, and its answer: asked once a session.
type Asked = (PathBuf, Kind, Option<Option<String>>);
static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());

/// [`ask_now`], remembered: a runtime's version doesn't change while AIO runs.
fn ask(kind: Kind, exe: &Path) -> Option<Option<String>> {
    {
        let asked = ASKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, _, answer)) = asked.iter().find(|(p, k, _)| p == exe && *k == kind) {
            return answer.clone();
        }
    }
    let answer = ask_now(kind, exe);
    ASKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((exe.to_owned(), kind, answer.clone()));
    answer
}

/// A program asked, not remembered: `Some(version)` when it answered as `kind` (QuickJS: when
/// it ran a line of JavaScript, its version not known).
fn ask_now(kind: Kind, exe: &Path) -> Option<Option<String>> {
    let mut cmd = std::process::Command::new(exe);
    match kind {
        Kind::QuickJs => {
            cmd.args(["-e", "print('aio-js-ok')"]);
        }
        _ => {
            cmd.arg("--version");
        }
    }
    let out = crate::proc::output(cmd, kind.ytdlp_name(), Duration::from_secs(20)).ok()?;
    let out = String::from_utf8_lossy(&out);
    match kind {
        Kind::QuickJs => out.contains("aio-js-ok").then_some(None),
        _ => parse_version(kind, &out).map(Some),
    }
}

/// Whether `exe` answering `version` as `kind` is one AIO tells yt-dlp of (old enough, and
/// for Node.js not past its end of life).
fn usable(kind: Kind, version: &Option<String>) -> bool {
    match version {
        None => kind == Kind::QuickJs,
        Some(v) => {
            old_enough(kind, v)
                && (kind != Kind::Node || node_end_of_life(v, today_days()).is_none())
        }
    }
}

/// The file named `name` (`name.exe` on Windows) in one of `dirs`.
fn program_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Node.js from nvm (`~/.nvm/versions/node/<version>/bin`), the newest name first: a program
/// started from the desktop doesn't have nvm's folders on its PATH.
fn nvm_dirs(home: &Path) -> Vec<PathBuf> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("bin"))
        .collect();
    versions.sort();
    versions.reverse();
    versions
}

/// The folders a system runtime is looked for in: the PATH, the home folders the runtimes'
/// own installers use, and beside AIO's own yt-dlp (a runtime there counts; only AIO's own
/// yt-dlp's folder, never a chosen program's).
fn search_dirs(tools: Option<&Path>, ytdlp: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let (Some(tools), Some(exe)) = (tools, ytdlp)
        && exe.starts_with(tools)
        && let Some(beside) = exe.parent()
    {
        dirs.push(beside.to_path_buf());
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".deno/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.extend(nvm_dirs(&home));
    }
    dirs
}

/// The computer's own runtime in `dirs`, in yt-dlp's priority order, that answered as one
/// yt-dlp can use.
pub(crate) fn system_in(dirs: &[PathBuf]) -> Option<Runtime> {
    for kind in Kind::ALL {
        for name in kind.programs() {
            let Some(exe) = program_in(dirs, name) else {
                continue;
            };
            let answered = ask(kind, &exe);
            let version = answered.clone().flatten();
            if answered.is_none() || !usable(kind, &version) {
                continue;
            }
            return Some(Runtime {
                kind,
                exe,
                version,
                from: Origin::System,
            });
        }
    }
    None
}

/// The runtime the person chose in Helpers, if any and still there.
pub fn chosen(dir: &Path) -> Option<Runtime> {
    let c = crate::chosen::chosen_runtime(dir)?;
    Some(Runtime {
        kind: Kind::of_name(&c.kind)?,
        exe: c.exe,
        version: (!c.version.is_empty()).then_some(c.version),
        from: Origin::Chosen,
    })
}

/// Use `exe` as the runtime from now on, once it has answered as one yt-dlp can use.
pub fn choose(dir: &Path, exe: &Path) -> Result<Runtime, Error> {
    const ANY: &str = "a JavaScript runtime (Deno, Node.js, QuickJS or Bun)";
    let kind = Kind::of_program(exe).ok_or(Error::NotTheProgram(ANY))?;
    let version = ask_now(kind, exe).ok_or(Error::NotTheProgram(kind.label()))?;
    if let Some(v) = &version
        && !old_enough(kind, v)
    {
        return Err(Error::TooOld {
            name: kind.label(),
            version: v.clone(),
            oldest: kind.oldest().unwrap_or_default(),
        });
    }
    crate::chosen::choose_runtime(
        dir,
        kind.ytdlp_name(),
        exe,
        version.as_deref().unwrap_or(""),
    )?;
    // The choice just asked is the answer from now on.
    ASKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((exe.to_owned(), kind, Some(version.clone())));
    Ok(Runtime {
        kind,
        exe: exe.to_owned(),
        version,
        from: Origin::Chosen,
    })
}

/// Back to no choice (the computer's own or AIO's own copy is used).
pub fn forget(dir: &Path) -> Result<(), Error> {
    crate::chosen::forget_runtime(dir)
}

/// The JavaScript runtime to tell yt-dlp of (`chooser`'s order in the module doc): the
/// person's choice, else the computer's own, else AIO's own Node.js. `ytdlp` is the yt-dlp
/// being run (its folder counts for a runtime beside it).
pub fn current(dir: Option<&Path>, ytdlp: Option<&Path>) -> Option<Runtime> {
    let dir = dir?;
    if let Some(r) = chosen(dir) {
        return Some(r);
    }
    if let Some(r) = system_in(&search_dirs(Some(dir), ytdlp)) {
        return Some(r);
    }
    own(dir)
}

/// [`current`], only what is known without asking the computer's programs (the person's
/// choice and AIO's own copy): for command building in tests.
pub fn current_now(dir: Option<&Path>, _ytdlp: Option<&Path>) -> Option<Runtime> {
    let dir = dir?;
    chosen(dir).or_else(|| own(dir))
}

/// AIO's own Node.js as a runtime, if installed.
pub fn own(dir: &Path) -> Option<Runtime> {
    let installed: Installed = crate::node::installed(dir)?;
    Some(Runtime {
        kind: Kind::Node,
        exe: installed.exe,
        version: Some(installed.version),
        from: Origin::Own,
    })
}

/// A short version of the EOL table (for the message): the line a past-end-of-life Node.js
/// on this computer should move to, when it is past it.
pub fn node_past_eol(version: &str, day: u64) -> Option<&'static str> {
    node_end_of_life(version, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_as_each_runtime_prints_them() {
        assert_eq!(
            parse_version(
                Kind::Deno,
                "deno 2.5.6 (stable, release, aarch64-apple-darwin)\n"
            ),
            Some("2.5.6".into())
        );
        assert_eq!(
            parse_version(Kind::Node, "v26.13.1\n"),
            Some("26.13.1".into())
        );
        assert_eq!(parse_version(Kind::Bun, "1.3.2\n"), Some("1.3.2".into()));
        assert_eq!(
            parse_version(Kind::Bun, "1.3.2+abc\n"),
            Some("1.3.2".into())
        );
        assert_eq!(parse_version(Kind::Node, "hello\n"), None);
        assert_eq!(parse_version(Kind::QuickJs, "2024.01.01\n"), None);
    }

    #[test]
    fn too_old_is_not_usable() {
        assert!(old_enough(Kind::Node, "22.0.0"));
        assert!(old_enough(Kind::Node, "26.13.1"));
        assert!(!old_enough(Kind::Node, "20.11.0"));
        assert!(!old_enough(Kind::Deno, "2.2.9"));
        assert!(old_enough(Kind::Bun, "1.2.11"));
        assert!(old_enough(Kind::QuickJs, "anything"));
    }

    #[test]
    fn a_program_is_its_file_name() {
        assert_eq!(
            Kind::of_program(Path::new("C:\\tools\\node.exe")),
            Some(Kind::Node)
        );
        assert_eq!(
            Kind::of_program(Path::new("/usr/bin/qjs")),
            Some(Kind::QuickJs)
        );
        assert_eq!(Kind::of_program(Path::new("/usr/bin/python3")), None);
    }

    #[test]
    fn node_lines_end_on_their_dates() {
        assert_eq!(node_end_of_life("22.5.0", days(2027, 4, 29)), None);
        assert_eq!(
            node_end_of_life("22.5.0", days(2027, 4, 30)),
            Some("24.0.0")
        );
        assert_eq!(
            node_end_of_life("26.1.0", days(2029, 4, 30)),
            Some("28.0.0")
        );
        assert_eq!(node_end_of_life("99.0.0", days(2099, 1, 1)), None);
    }
}
