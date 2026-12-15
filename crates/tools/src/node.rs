//! Node.js, the JavaScript runtime AIO installs for yt-dlp when the computer has none (#1570
//! upstream): YouTube makes yt-dlp solve a JavaScript challenge, and without a runtime a
//! look-up is slow, lists few qualities, or fails ("Requested format is not available"). Which
//! runtime is used, the computer's own first, is `jsruntime`'s choice; this is AIO's own copy.
//!
//! - **Which release:** the newest long-term support (LTS) release in nodejs.org's own list
//!   (`dist/index.json`) that has a build for this system and processor: 64-bit Windows (x64,
//!   ARM64), macOS (Intel, Apple silicon) and Linux (x64, ARM64) take the newest LTS; 32-bit
//!   Windows the newest LTS line that still builds for it (Node.js 22).
//! - **How it is checked:** the release's `SHASUMS256.txt` must carry a valid signature
//!   (`SHASUMS256.txt.sig`) by one of Node.js's releasers, whose keys are pinned in
//!   `keys/node/` (the active releasers of github.com/nodejs/release-keys); the archive must then
//!   match the SHA-256 that list gives for it, as yt-dlp's program matches its signed list.
//! - **Where it goes:** only the program (`node.exe`, `bin/node`) is taken out of the archive,
//!   into `tools/node/<version>/`, and switched to atomically beside the previous version
//!   (`crate::put`), which is kept to go back to. Never an older version.

use std::path::Path;

use crate::{Error, Installed, newer, sum_for};

/// nodejs.org's list of every release.
const INDEX: &str = "https://nodejs.org/dist/index.json";
/// Where a release's files are: `<DIST>v26.13.1/<file>`.
const DIST: &str = "https://nodejs.org/dist/";

/// The keys Node.js's active releasers sign `SHASUMS256.txt` with, from
/// github.com/nodejs/release-keys (README's "Active releasers keys", at its commit 481637f8 of
/// 2026-09-01), each named by its fingerprint. A release signed by a key not here is refused
/// until AIO pins it: a new releaser's key comes with an AIO release.
const KEYS: [&str; 8] = [
    // Antoine du Hamel (Ed25519)
    include_str!("../keys/node/5BE8A3F6C8A5C01D106C0AD820B1A390B168D356.asc"),
    // Juan José Arboleda (Ed25519)
    include_str!("../keys/node/DD792F5973C6DE52C432CBDAC77ABFA00DDBF2B7.asc"),
    // Marco Ippolito (RSA)
    include_str!("../keys/node/CC68F5A3106FF448322E48ED27F5E38D5B0A215F.asc"),
    // Rafael Gonzaga (RSA)
    include_str!("../keys/node/890C08DB8579162FEE0DF9DB8BEAB4DFCF555EF4.asc"),
    // Richard Lau (RSA)
    include_str!("../keys/node/C82FA3AE1CBEDC6BE46B9360C43CEC45C17AB93C.asc"),
    // Ruy Adorno (RSA)
    include_str!("../keys/node/108F52B48DB57BB0CC439B2997B01419BD92F80A.asc"),
    // Stewart X Addison (Ed25519)
    include_str!("../keys/node/655F3B5C1FB3FA8D1A0CA6BDE4A7D232B936D2FD.asc"),
    // Ulises Gascón (RSA)
    include_str!("../keys/node/A363A499291CBBC940DD62E41F10027AF002F8B0.asc"),
];

/// Whether `sums` (a release's `SHASUMS256.txt`) carries a valid signature `sig` (binary
/// OpenPGP) by one of Node.js's releasers ([`KEYS`]).
pub fn signed_by_node(sums: &[u8], sig: &[u8]) -> bool {
    KEYS.iter().any(|key| crate::signed_by(key, sums, sig))
}

/// A Node.js build for one system and processor: the name nodejs.org's list gives it in a
/// release's `files`, and its archive's platform part (`node-v<version>-<platform>.<ext>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    listed: &'static str,
    platform: &'static str,
    ext: &'static str,
    oldest: &'static str,
}

/// The oldest Node.js release AIO installs, whatever nodejs.org's list says (the list itself
/// isn't signed; each release's checksums are, older ones too): the newest LTS line when this
/// AIO was made (26, "Lithium"). 32-bit Windows: 22, the newest line still built for it
/// (supported until April 2027).
const OLDEST: &str = "26.0.0";
const OLDEST_WIN_X86: &str = "22.0.0";

/// Node.js's build for this system and processor; None where nodejs.org has none AIO takes.
pub fn build() -> Option<Build> {
    build_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Whether AIO downloads a Node.js of its own on this system ([`build`]).
pub fn available() -> bool {
    build().is_some()
}

fn build_for(os: &str, arch: &str) -> Option<Build> {
    let (listed, platform, ext) = match (os, arch) {
        ("windows", "x86_64") => ("win-x64-zip", "win-x64", "zip"),
        ("windows", "aarch64") => ("win-arm64-zip", "win-arm64", "zip"),
        ("windows", "x86") => ("win-x86-zip", "win-x86", "zip"),
        ("macos", "x86_64") => ("osx-x64-tar", "darwin-x64", "tar.gz"),
        ("macos", "aarch64") => ("osx-arm64-tar", "darwin-arm64", "tar.gz"),
        ("linux", "x86_64") => ("linux-x64", "linux-x64", "tar.gz"),
        ("linux", "aarch64") => ("linux-arm64", "linux-arm64", "tar.gz"),
        _ => return None,
    };
    let oldest = if platform == "win-x86" {
        OLDEST_WIN_X86
    } else {
        OLDEST
    };
    Some(Build {
        listed,
        platform,
        ext,
        oldest,
    })
}

impl Build {
    fn archive(&self, version: &str) -> String {
        format!("node-v{version}-{}.{}", self.platform, self.ext)
    }

    fn program_in(&self, version: &str) -> String {
        let top = format!("node-v{version}-{}", self.platform);
        if self.ext == "zip" {
            format!("{top}/node.exe")
        } else {
            format!("{top}/bin/node")
        }
    }
}

/// One release in nodejs.org's list.
#[derive(serde::Deserialize)]
struct Listed {
    version: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    lts: serde_json::Value,
}

/// The newest LTS release in `index` (nodejs.org's `index.json`, newest first) with `build`:
/// its version, without the `v` (`26.13.1`). A version that isn't plain numbers is passed over,
/// and so is one older than the build's oldest ([`OLDEST`]): the list isn't signed, so it can't
/// steer AIO to an old (signed) release.
fn newest_lts(index: &[u8], build: &Build) -> Result<String, Error> {
    let list: Vec<Listed> =
        serde_json::from_slice(index).map_err(|e| Error::BadRelease(format!("index.json: {e}")))?;
    let mut best: Option<String> = None;
    for r in list {
        let lts = !matches!(
            r.lts,
            serde_json::Value::Bool(false) | serde_json::Value::Null
        );
        let Some(v) = r.version.strip_prefix('v') else {
            continue;
        };
        let recent = v == build.oldest || newer(v, build.oldest);
        if !lts || !plain_version(v) || !recent || !r.files.iter().any(|f| f == build.listed) {
            continue;
        }
        if best.as_deref().is_none_or(|b| newer(v, b)) {
            best = Some(v.to_owned());
        }
    }
    best.ok_or_else(|| Error::Missing(format!("Node.js LTS build {}", build.listed)))
}

/// `26.13.1`: three numbers, nothing else (no path can come of it).
fn plain_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `node.exe` on Windows, `node` elsewhere: the file put() installs it as.
fn program() -> String {
    format!("node{}", std::env::consts::EXE_SUFFIX)
}

/// AIO's own Node.js in the tools folder `dir` (`dir/node/current.json`), if any and still there.
pub fn installed(dir: &Path) -> Option<Installed> {
    own(dir)
}

fn own(dir: &Path) -> Option<Installed> {
    let text = std::fs::read(dir.join("node").join("current.json")).ok()?;
    let i: Installed = serde_json::from_slice(&text).ok()?;
    i.exe.is_file().then_some(i)
}

/// The newest LTS version this system could install ([`newest_lts`] on nodejs.org's list),
/// for the auto-update check.
pub async fn latest_version(net: &aio_engine::Options) -> Result<String, Error> {
    let build = build().ok_or_else(|| Error::Missing("Node.js build for this system".into()))?;
    let client = aio_engine::net::client_builder(&net.dns, &net.route, INDEX)?
        .user_agent(crate::USER_AGENT)
        .build()?;
    let index = crate::get_bytes(&client, INDEX).await?;
    newest_lts(&index, &build)
}

/// Install Node.js's newest LTS release into `dir` unless the installed one is as new, the archive
/// downloaded with AIO's engine (`net`), counted into `progress`. Returns what is installed
/// afterwards.
pub async fn install_latest(
    dir: &Path,
    net: &aio_engine::Options,
    progress: Option<&crate::update::Progress>,
) -> Result<Installed, Error> {
    let build = build().ok_or_else(|| Error::Missing("Node.js build for this system".into()))?;
    let client = aio_engine::net::client_builder(&net.dns, &net.route, INDEX)?
        .user_agent(crate::USER_AGENT)
        .build()?;
    let index = crate::get_bytes(&client, INDEX).await?;
    let version = newest_lts(&index, &build)?;
    if let Some(current) = own(dir)
        && !newer(&version, &current.version)
    {
        return Ok(current); // never the same again, never older
    }
    let folder = format!("{DIST}v{version}/");
    let client = aio_engine::net::client_builder(&net.dns, &net.route, &folder)?
        .user_agent(crate::USER_AGENT)
        .build()?;
    let sums = crate::signed_list(
        &client,
        &format!("{folder}SHASUMS256.txt"),
        &format!("{folder}SHASUMS256.txt.sig"),
        signed_by_node,
    )
    .await?;
    let archive = build.archive(&version);
    let expected = sum_for(&sums, &archive)
        .ok_or_else(|| Error::Missing(format!("checksum for {archive}")))?;
    let url = format!("{folder}{archive}");
    let root = dir.join("node");
    std::fs::create_dir_all(&root)?;
    // Named by its checksum: one release's cut-off download resumes, never another's.
    let path = root.join(format!(
        "node-{}.{}",
        hex::encode(&expected[..8]),
        build.ext
    ));
    crate::fetch_verified(&url, &path, expected, net, progress).await?;
    let bytes = take_program(&path, &version, &build);
    let _ = std::fs::remove_file(&path);
    let bytes = bytes?;
    crate::put(dir, "node", &version, &program(), &bytes, &url)
}

/// The one program inside the archive (`build.program_in`, matched by its exact name: no other
/// entry is ever taken): its bytes.
fn take_program(archive: &Path, version: &str, build: &Build) -> Result<Vec<u8>, Error> {
    if !plain_version(version) {
        return Err(Error::BadRelease(format!("version {version:?}")));
    }
    let inside = build.program_in(version);
    let missing = || Error::Missing(format!("{inside} in the release"));
    let mut out = Vec::new();
    if build.ext == "zip" {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)
            .map_err(|e| Error::BadRelease(e.to_string()))?;
        let mut entry = zip.by_name(&inside).map_err(|_| missing())?;
        if !entry.is_file() {
            return Err(missing());
        }
        std::io::Read::read_to_end(&mut entry, &mut out)?;
    } else {
        let gz = flate2::read::GzDecoder::new(std::fs::File::open(archive)?);
        let mut tar = tar::Archive::new(gz);
        let mut found = false;
        for entry in tar.entries()? {
            let mut entry = entry?;
            if entry.header().entry_type().is_file()
                && entry.path().ok().is_some_and(|p| p == Path::new(&inside))
            {
                std::io::Read::read_to_end(&mut entry, &mut out)?;
                found = true;
                break;
            }
        }
        if !found {
            return Err(missing());
        }
    }
    if out.is_empty() {
        return Err(missing());
    }
    Ok(out)
}

/// The pinned keys parse (a bad key file would refuse every release): sanity for the embed.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_for_the_systems_we_take() {
        assert_eq!(build_for("windows", "x86_64").unwrap().platform, "win-x64");
        assert_eq!(build_for("windows", "x86").unwrap().oldest, OLDEST_WIN_X86);
        assert_eq!(build_for("linux", "aarch64").unwrap().listed, "linux-arm64");
        assert!(build_for("linux", "riscv64").is_none());
        assert!(build_for("freebsd", "x86_64").is_none());
    }

    #[test]
    fn the_newest_lts_with_our_build_wins() {
        let index = br#"[
            {"version":"v27.0.0","files":["win-x64-zip"],"lts":false},
            {"version":"v26.13.1","files":["win-x64-zip","linux-x64"],"lts":"Lithium"},
            {"version":"v26.13.0","files":["win-x64-zip"],"lts":"Lithium"},
            {"version":"v24.0.0","files":["win-x64-zip"],"lts":"Krypton"},
            {"version":"v26.13.2-nightly20260101","files":["win-x64-zip"],"lts":"Lithium"}
        ]"#;
        let build = build_for("windows", "x86_64").unwrap();
        assert_eq!(newest_lts(index, &build).unwrap(), "26.13.1");
        // A list with no release at or after OLDEST for this build: refused.
        let old = br#"[{"version":"v24.1.0","files":["win-x64-zip"],"lts":"Krypton"}]"#;
        assert!(newest_lts(old, &build).is_err());
    }

    /// Live (network): `cargo test -p aio-tools live_install -- --ignored --nocapture`.
    /// Installs the newest LTS into a temp folder (signed checksums verified) and runs it.
    #[tokio::test]
    #[ignore]
    async fn live_install_newest_lts() {
        let dir = tempfile::tempdir().unwrap();
        let net = aio_engine::Options::default();
        let installed = install_latest(dir.path(), &net, None)
            .await
            .expect("installed");
        assert!(installed.exe.is_file(), "{}", installed.exe.display());
        let out = std::process::Command::new(&installed.exe)
            .arg("--version")
            .output()
            .expect("node runs");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.trim().starts_with('v'), "{text}");
        assert_eq!(text.trim().trim_start_matches('v'), installed.version);
    }

    #[test]
    fn pinned_keys_are_readable() {
        for key in KEYS {
            assert!(key.contains("BEGIN PGP PUBLIC KEY BLOCK"), "key header");
        }
    }
}
