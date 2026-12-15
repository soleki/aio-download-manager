//! The first start's offer of the video helpers (user request 2026-11-01): yt-dlp finds a page's
//! video, ffmpeg joins its picture and sound. Both are asked for once, explained, and downloaded
//! on Yes (through AIO's own engine, checked against their publishers' signed checksums: see
//! aio_tools); Not now leaves them to Tasks → Download video from a page, which offers them again.

use std::sync::Arc;
use std::sync::Mutex;

use egui::{Pos2, Ui};

use crate::dialogs::{Outcome, window};
use crate::icons::Icon;
use crate::winui::{self, ButtonKind, r};

/// The helpers' download, one after the other (user decision 2026-11-01: one at a time, one
/// progress bar for both).
#[derive(Default)]
struct State {
    /// The helper downloading now: its name, its place (1-based) and how many there are.
    current: Option<(&'static str, usize, usize)>,
    /// The helpers done: name and version.
    ready: Vec<(&'static str, String)>,
    /// The helper that failed, and why (the ones after it are not tried).
    error: Option<(&'static str, String)>,
    done: bool,
}

struct Job {
    /// The current helper's bytes.
    progress: Arc<aio_tools::update::Progress>,
    state: Arc<Mutex<State>>,
}

pub struct Helpers {
    dir: Option<std::path::PathBuf>,
    /// Once Yes was pressed.
    job: Option<Job>,
}

/// Whether to offer the helpers at this start: never asked, and one of them is missing (ffmpeg
/// counts only where AIO installs it; elsewhere the system's is used).
pub fn worth_asking() -> bool {
    let Some(dir) = aio_tools::tools_dir() else {
        return false;
    };
    aio_tools::installed(&dir).is_none()
        || (cfg!(windows) && aio_tools::ffmpeg::installed(&dir).is_none())
}

impl Helpers {
    pub fn new() -> Self {
        Helpers {
            dir: aio_tools::tools_dir(),
            job: None,
        }
    }

    /// Download the missing helpers one after the other, in the background: they go on when
    /// the window is closed. Try again starts over with the ones still missing.
    fn start(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let mut list = Vec::new();
        if aio_tools::installed(&dir).is_none() {
            list.push("yt-dlp");
        }
        // ffmpeg: AIO's own on Windows; elsewhere the system's.
        if cfg!(windows) && aio_tools::ffmpeg::installed(&dir).is_none() {
            list.push("ffmpeg");
        }
        let job = Job {
            progress: Arc::default(),
            state: Arc::default(),
        };
        let (progress, state, ctx) = (job.progress.clone(), job.state.clone(), ctx.clone());
        let net = crate::settings::own_net();
        rt.spawn(async move {
            let total = list.len();
            for (k, name) in list.into_iter().enumerate() {
                {
                    use std::sync::atomic::Ordering::Relaxed;
                    progress.got.store(0, Relaxed);
                    progress.total.store(0, Relaxed);
                }
                state.lock().unwrap().current = Some((name, k + 1, total));
                let res = if name == "ffmpeg" {
                    aio_tools::ffmpeg::install_latest(&dir, &net, Some(&progress)).await
                } else {
                    aio_tools::install_latest(&dir, &net, Some(&progress)).await
                };
                let mut s = state.lock().unwrap();
                match res {
                    Ok(installed) => s.ready.push((name, installed.version)),
                    Err(e) => {
                        tracing::warn!("helper download failed: {name}: {e}");
                        s.error = Some((name, crate::errors::tools(&e)));
                        break;
                    }
                }
            }
            let mut s = state.lock().unwrap();
            s.current = None;
            s.done = true;
            drop(s);
            ctx.request_repaint();
        });
        self.job = Some(job);
    }

    /// Open while shown (after Yes too, with the downloads' progress); Closed on Not now, Close
    /// or the window's X.
    pub fn show(&mut self, ctx: &egui::Context, rt: &tokio::runtime::Handle) -> Outcome<()> {
        let (running, failed) = match &self.job {
            Some(job) => {
                let s = job.state.lock().unwrap();
                (!s.done, s.error.is_some())
            }
            None => (false, false),
        };
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let mut answer = None;
        // A long translation's subline makes the banner taller (winui::banner).
        let extra = crate::dialogs::grow_extra(ctx, "helpers-banner");
        window(
            ctx,
            "helpers",
            // i18n: title of the first start's window that offers yt-dlp and ffmpeg
            "Get ready for video downloads",
            // Taller once Yes is pressed: the progress under the last section.
            [
                520.0,
                if self.job.is_some() { 418.0 } else { 382.0 } + extra,
            ],
            false,
            winui::BG(),
            |ui, o| {
                self.body(ui, o, running, failed, &mut answer);
                match answer.take() {
                    Some(true) => {
                        self.start(rt, ui.ctx());
                        Outcome::Open
                    }
                    Some(false) => Outcome::Closed,
                    None if winui::escape_pressed(ui) => Outcome::Closed,
                    None => Outcome::Open,
                }
            },
        )
    }

    fn body(
        &mut self,
        ui: &mut Ui,
        o: Pos2,
        running: bool,
        failed: bool,
        answer: &mut Option<bool>,
    ) {
        let p = ui.painter().clone();
        let (ink, muted) = (winui::TEXT(), winui::MUTED());
        let w = 520.0;
        // The banner: AIO's own logo, what this is for, in one line, and why now.
        let extra = winui::banner(
            ui,
            &p,
            o,
            w,
            "helpers-banner",
            // i18n: the headline of the first start's helpers window
            crate::i18n::t("Download videos from YouTube and 1,000+ sites"),
            crate::i18n::t(
                "Two free helpers make it work. Get them now, and saving a video is one click away when you find one.",
            ),
        );
        // Everything below it moves down with a taller banner.
        let o = o + egui::vec2(0.0, extra);

        let ffmpeg_here = !cfg!(windows)
            && self
                .dir
                .as_deref()
                .and_then(aio_tools::ffmpeg::installed)
                .is_some();
        let rows: [(Icon, &str, String); 3] = [
            (
                Icon::HelperVideo,
                // i18n: helper name and what it does (yt-dlp is a program's name)
                "yt-dlp: finds the video",
                crate::i18n::t(
                    "Reads a page and lists every quality the site offers, up to 4K, from YouTube, Vimeo and over a thousand other sites.",
                )
                .to_owned(),
            ),
            (
                Icon::HelperMerge,
                // i18n: helper name and what it does (ffmpeg is a program's name)
                "ffmpeg: joins picture and sound",
                if cfg!(windows) || ffmpeg_here {
                    crate::i18n::t(
                        "Sites send their best quality as separate video and audio. ffmpeg puts them together into one file that plays anywhere.",
                    )
                    .to_owned()
                } else {
                    crate::i18n::t(
                        "Sites send their best quality as separate video and audio, and ffmpeg joins them. On this system AIO uses yours: install ffmpeg with your package manager.",
                    )
                    .to_owned()
                },
            ),
            (
                Icon::HelperChecked,
                // i18n: a promise in the helpers window: the helpers are free, official and checked
                "Free, official and checked",
                crate::i18n::t(
                    "Both are open source. AIO gets them from their official releases with its own downloader and checks each file's signature before it runs. About 100 MB, once.",
                )
                .to_owned(),
            ),
        ];
        for (k, (icon, name, what)) in rows.iter().enumerate() {
            let y = 100.0 + k as f32 * 72.0;
            icon.image(true)
                .paint_at(ui, r(o, 22.0, y + 2.0, 32.0, 32.0));
            winui::text_font(
                &p,
                winui::tahoma_bold(),
                o.x + 68.0,
                o.y + y + 11.0,
                crate::i18n::t(name),
                ink,
            );
            winui::paragraph(
                &p,
                o.x + 68.0,
                o.y + y + 29.0,
                what,
                muted,
                o.x + w - 18.0,
                14.0,
            );
        }

        // After Yes: one bar for both, centred under the last section, and what it is doing.
        let mut y = 322.0;
        if let Some(job) = &self.job {
            let st = job.state.lock().unwrap();
            let f = job.progress.fraction().unwrap_or(0.0);
            let (fraction, line, color) = if let Some((name, error)) = &st.error {
                (
                    st.ready.len() as f32 / (st.ready.len() + 1) as f32,
                    crate::i18n::fmt(
                        // i18n: {name} = yt-dlp or ffmpeg; {error} = why
                        crate::i18n::t("{name} could not be downloaded: {error}"),
                        &[("name", name), ("error", error)],
                    ),
                    winui::ERROR(),
                )
            } else if st.done {
                let list = st
                    .ready
                    .iter()
                    .map(|(n, v)| format!("{n} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    1.0,
                    crate::i18n::fmt(
                        // i18n: the helpers are downloaded, checked and ready; {list} = names and versions, e.g. "yt-dlp 2026.10.26, ffmpeg 9.0"
                        crate::i18n::t("Ready: {list}"),
                        &[("list", &list)],
                    ),
                    winui::SUCCESS(),
                )
            } else if let Some((name, k, total)) = st.current
                && f >= 1.0
            {
                (
                    k as f32 / total as f32,
                    crate::i18n::fmt(
                        // i18n: a downloaded helper's signature and checksum are being checked; {name} = yt-dlp or ffmpeg
                        crate::i18n::t("Checking {name} ({n} of {total})..."),
                        &[
                            ("name", name),
                            ("n", &crate::i18n::integer(k as u64)),
                            ("total", &crate::i18n::integer(total as u64)),
                        ],
                    ),
                    ink,
                )
            } else if let Some((name, k, total)) = st.current {
                (
                    ((k - 1) as f32 + f) / total as f32,
                    crate::i18n::fmt(
                        // i18n: {name} = yt-dlp or ffmpeg; {n} of {total} = which helper of how many; {percent} = how far, e.g. 45%
                        crate::i18n::t("Downloading {name} ({n} of {total})... {percent}"),
                        &[
                            ("name", name),
                            ("n", &crate::i18n::integer(k as u64)),
                            ("total", &crate::i18n::integer(total as u64)),
                            ("percent", &format!("{}%", (f * 100.0).floor())),
                        ],
                    ),
                    ink,
                )
            } else {
                (0.0, crate::i18n::t("Starting...").to_owned(), ink)
            };
            drop(st);
            let bar_w = 320.0;
            winui::meter(&p, r(o, (w - bar_w) / 2.0, 312.0, bar_w, 8.0), fraction);
            // Centred on screen (the same place in both directions); cut to the window.
            let room = w - 40.0;
            let shown = winui::ellipsize(&p, &winui::tahoma(), &line, room);
            let tw = winui::text_width(&p, &shown);
            let rc = winui::text_at(
                &p,
                winui::tahoma(),
                (o.x + (w - tw) / 2.0).round(),
                o.y + 340.0,
                &shown,
                color,
            );
            if shown != line {
                winui::full_on_hover(ui, rc, "helpers-status", &line);
            }
            y += 36.0;
        }

        // The way back later, then the answer.
        winui::etched_h(&p, o.x + 16.0, o.y + y, w - 32.0);
        let later = if self.job.is_some() && running {
            crate::i18n::t("They keep downloading if you close this window.")
        } else if self.job.is_some() && !failed {
            crate::i18n::t(
                "All set: on a page with a video, use Tasks → Download video from a page.",
            )
        } else if self.job.is_some() {
            crate::i18n::t(
                "Check your connection, then try again, or get them later from the video window.",
            )
        } else {
            crate::i18n::t("Not now? Get them later from Tasks → Download video from a page.")
        };
        winui::text(&p, o.x + 16.0, o.y + y + 20.0, later, muted);
        let y = y + 28.0;
        if self.job.is_none() {
            // As wide as their labels in this language (#192), the row ending where it ends in
            // English.
            let [not_now_at, yes_at] = winui::button_row(
                &p,
                &[
                    ("Not now", 196.0, 90.0),
                    ("Yes, download them (recommended)", 292.0, 212.0),
                ],
                6.0,
                16.0,
                360.0,
            )[..] else {
                unreachable!("two buttons")
            };
            let not_now = winui::button(
                ui,
                r(o, not_now_at.0, y, not_now_at.1, 25.0),
                "Not now",
                ButtonKind::Normal,
                false,
                None,
            );
            // i18n: the first start's helpers window: download yt-dlp and ffmpeg (the recommended answer)
            let yes = winui::button(
                ui,
                r(o, yes_at.0, y, yes_at.1, 25.0),
                "Yes, download them (recommended)",
                ButtonKind::Accent,
                false,
                None,
            );
            if yes.clicked() || winui::enter_pressed(ui) {
                *answer = Some(true);
            } else if not_now.clicked() {
                *answer = Some(false);
            }
        } else {
            let [again_at, close_at] = winui::button_row(
                &p,
                &[("Try again", 318.0, 90.0), ("Close", 414.0, 90.0)],
                6.0,
                16.0,
                200.0,
            )[..] else {
                unreachable!("two buttons")
            };
            if failed && !running {
                let again = winui::button(
                    ui,
                    r(o, again_at.0, y, again_at.1, 25.0),
                    "Try again",
                    ButtonKind::Normal,
                    false,
                    None,
                );
                if again.clicked() {
                    *answer = Some(true);
                }
            }
            let close = winui::button(
                ui,
                r(o, close_at.0, y, close_at.1, 25.0),
                "Close",
                ButtonKind::Default,
                false,
                None,
            );
            if close.clicked() || winui::enter_pressed(ui) {
                *answer = Some(false);
            }
        }
    }
}

// ---- Video helpers: AIO's own copies or the person's (#51) ------------------------------------

use aio_tools::chosen::Helper;

/// Helpers (Download video from a page or a gallery → Helpers...): for yt-dlp, ffmpeg and
/// gallery-dl (#58), where AIO takes it from (its own copy, or a program of the person's), and the
/// way to choose another: one copy of each for every program that uses them (#51).
pub struct Programs {
    dir: Option<std::path::PathBuf>,
    /// The helpers as found (read again after each change, not every frame: it reads files).
    found: [Option<aio_tools::Installed>; 3],
    /// A chosen program being checked (`--version`), and what it answered.
    checking: Option<(Helper, Answer)>,
    /// An update, a go-back, a Node.js install or a runtime choice running: its label, its
    /// progress and its answer.
    working: Option<(
        String,
        Arc<aio_tools::update::Progress>,
        Arc<Mutex<Option<Result<String, String>>>>,
    )>,
    /// What the update checks found (`updates.json`).
    updates: aio_tools::autoupdate::State,
    /// The JavaScript runtime yt-dlp is told of, as found when the window (re)looked.
    runtime: Option<aio_tools::jsruntime::Runtime>,
    /// Whether each helper has an earlier version kept to go back to (read in `look`).
    previous: [bool; 3],
    /// Keep the helpers up to date (settings.helpers_autoupdate as the window opened).
    autoupdate: bool,
    autoupdate_at_open: bool,
    error: Option<String>,
}

const HELPERS: [Helper; 3] = [Helper::YtDlp, Helper::Ffmpeg, Helper::GalleryDl];

/// A check's answer, once it has one (Err: why the program wasn't taken, in words).
type Answer = Arc<Mutex<Option<Result<(), String>>>>;

impl Programs {
    pub fn new() -> Self {
        Self::with_autoupdate(true)
    }

    /// With the auto-update switch as the app has it (settings.helpers_autoupdate).
    pub fn with_autoupdate(autoupdate: bool) -> Self {
        let mut p = Programs {
            dir: aio_tools::tools_dir(),
            found: [None, None, None],
            checking: None,
            working: None,
            updates: Default::default(),
            previous: [false, false, false],
            runtime: None,
            autoupdate,
            autoupdate_at_open: autoupdate,
            error: None,
        };
        p.look();
        p
    }

    /// Whether the auto-update switch was flipped while the window was open.
    pub fn autoupdate_changed(&self) -> Option<bool> {
        (self.autoupdate != self.autoupdate_at_open).then_some(self.autoupdate)
    }

    /// Run `f` on a thread with its progress counting into this window (an update, a
    /// go-back, a Node.js install, a runtime choice): the answer is taken in `show`.
    fn work(
        &mut self,
        label: &str,
        f: impl FnOnce(&aio_tools::update::Progress) -> Result<String, String> + Send + 'static,
    ) {
        let slot = Arc::new(Mutex::new(None));
        let progress = Arc::new(aio_tools::update::Progress::default());
        let (out, prog) = (slot.clone(), progress.clone());
        std::thread::spawn(move || {
            let res = f(&prog);
            *out.lock().unwrap() = Some(res);
        });
        self.working = Some((label.to_owned(), progress, slot));
    }

    fn look(&mut self) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        self.found = [
            aio_tools::installed(dir),
            aio_tools::ffmpeg::installed(dir),
            aio_tools::gallery::installed(dir),
        ];
        self.updates = aio_tools::autoupdate::read(dir);
        self.previous = HELPERS.map(|h| aio_tools::autoupdate::previous(dir, tool_of(h)).is_some());
        let ytdlp_exe = self.found[0].as_ref().map(|i| i.exe.clone());
        self.runtime = aio_tools::jsruntime::current(Some(dir), ytdlp_exe.as_deref());
    }

    /// Open until Close.
    pub fn show(&mut self, ctx: &egui::Context) -> Outcome<()> {
        if self.working.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let done = self
            .working
            .as_ref()
            .and_then(|(_, _, slot)| slot.lock().unwrap().take());
        if let Some(res) = done {
            self.working = None;
            match res {
                Ok(_) => self.look(),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(path) = winui::picked(ctx, "helper-js-runtime")
            && let Some(dir) = self.dir.clone()
        {
            self.work("Checking the program", move |_| {
                aio_tools::jsruntime::choose(&dir, &path)
                    .map(|r| r.version.clone().unwrap_or_default())
                    .map_err(|e| crate::errors::tools(&e))
            });
            self.error = None;
        }
        let answered = self
            .checking
            .as_ref()
            .and_then(|(_, slot)| slot.lock().unwrap().take());
        if let Some(res) = answered {
            self.error = res.err();
            self.checking = None;
            self.look();
        }
        for h in HELPERS {
            if let Some(path) = winui::picked(ctx, &format!("helper-{}", h.name()))
                && let Some(dir) = self.dir.clone()
            {
                let slot = Arc::new(Mutex::new(None));
                let (out, wake) = (slot.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let res = aio_tools::chosen::choose(&dir, h, &path)
                        .map(|_| ())
                        .map_err(|e| crate::errors::tools(&e));
                    *out.lock().unwrap() = Some(res);
                    wake.request_repaint();
                });
                self.checking = Some((h, slot));
                self.error = None;
            }
        }
        window(
            ctx,
            "video-helpers",
            // i18n: window title: where AIO takes its helper programs (yt-dlp, ffmpeg, gallery-dl) from
            "Helpers",
            [500.0, 384.0],
            false,
            winui::BG(),
            |ui, o| self.body(ui, o),
        )
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2) -> Outcome<()> {
        let p = ui.painter().clone();
        for (k, h) in HELPERS.into_iter().enumerate() {
            let y = o.y + 8.0 + k as f32 * 78.0;
            winui::text_font(
                &p,
                winui::tahoma_bold(),
                o.x + 14.0,
                y + 16.0,
                h.name(),
                winui::TEXT(),
            );
            let found = self.found[k].as_ref();
            let chosen = self
                .dir
                .as_deref()
                .and_then(|d| aio_tools::chosen::chosen(d, h));
            // One of the person's, maybe passed over (a gallery-dl too old, #236).
            let mine = chosen.is_some();
            let too_old = chosen
                .as_ref()
                .filter(|c| h == Helper::GalleryDl && aio_tools::gallery::too_old(&c.version));
            let checking = self.checking.as_ref().is_some_and(|(c, _)| *c == h);
            let mut status = match (too_old, found) {
                _ if checking => {
                    // i18n: Video helpers: a program just chosen is being checked
                    crate::i18n::t("Checking the program...").to_owned()
                }
                (Some(old), _) => crate::i18n::fmt(
                    // i18n: Video helpers: the person's own gallery-dl is too old and not used; {version} = its version, {oldest} = the oldest AIO can use
                    crate::i18n::t(
                        "Your own program ({version}) is too old: AIO needs {oldest} or newer",
                    ),
                    &[
                        ("version", &old.version),
                        ("oldest", aio_tools::gallery::OLDEST),
                    ],
                ),
                (None, Some(i)) if mine => crate::i18n::fmt(
                    // i18n: Video helpers: {path} = the program the person chose, {version} = its version
                    crate::i18n::t("Your own program: {path} ({version})"),
                    &[
                        ("path", &crate::i18n::ltr(&i.exe.display().to_string())),
                        ("version", &i.version),
                    ],
                ),
                (None, Some(i)) if i.version == "system" => crate::i18n::fmt(
                    // i18n: Video helpers (macOS, Linux): {path} = the system's ffmpeg
                    crate::i18n::t("Your system's: {path}"),
                    &[("path", &crate::i18n::ltr(&i.exe.display().to_string()))],
                ),
                (None, Some(i)) => crate::i18n::fmt(
                    // i18n: Video helpers: {version} = the version of AIO's own copy
                    crate::i18n::t("AIO Download Manager's own copy, version {version}"),
                    &[("version", &i.version)],
                ),
                // i18n: Video helpers: no copy of this helper yet
                (None, None) => crate::i18n::t("Not installed yet").to_owned(),
            };
            let own_copy =
                found.is_some() && !mine && found.map(|i| i.version.as_str()) != Some("system");
            let available = if own_copy {
                self.updates.available.get(tool_of(h).folder()).cloned()
            } else {
                None
            };
            if let Some(v) = &available {
                status = crate::i18n::fmt(
                    // i18n: Video helpers: an update of AIO's own copy is available; {status} = the copy's line above, {version} = the new version
                    crate::i18n::t("{status} — update available: {version}"),
                    &[("status", &status), ("version", v)],
                );
            }
            winui::fit(
                ui,
                &p,
                o.x + 14.0,
                y + 36.0,
                &status,
                winui::MUTED(),
                o.x + 486.0,
                ("helper", k),
            );
            // Update / Go back at the row's right, for AIO's own copy only.
            let busy_now = checking || self.working.is_some();
            if own_copy && self.previous[k] && !busy_now {
                if winui::button(
                    ui,
                    r(o, 392.0, y - o.y + 4.0, 94.0, 21.0),
                    // i18n: Video helpers button: go back to the previous version of AIO's own copy
                    "Go back",
                    ButtonKind::Normal,
                    false,
                    None,
                )
                .clicked()
                    && let Some(dir) = self.dir.clone()
                {
                    let tool = h;
                    self.work("Going back", move |_| {
                        aio_tools::autoupdate::go_back(&dir, tool_of(tool))
                            .map(|i| i.version)
                            .map_err(|e| crate::errors::tools(&e))
                    });
                }
            }
            if own_copy && available.is_some() && !busy_now {
                if winui::button(
                    ui,
                    r(o, 292.0, y - o.y + 4.0, 94.0, 21.0),
                    // i18n: Video helpers button: install the newer version of AIO's own copy
                    "Update",
                    ButtonKind::Normal,
                    false,
                    None,
                )
                .clicked()
                    && let Some(dir) = self.dir.clone()
                {
                    let tool = h;
                    self.work("Updating", move |progress| {
                        let net = crate::settings::own_net();
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|e| e.to_string())?;
                        rt.block_on(aio_tools::autoupdate::install(
                            &dir,
                            tool_of(tool),
                            &net,
                            progress,
                        ))
                        .map(|i| i.version)
                        .map_err(|e| crate::errors::tools(&e))
                    });
                }
            }
            let busy = self.checking.is_some() || self.working.is_some();
            // As wide as their labels in this language (#192), side by side from the left.
            let [other_at, own_at] = winui::button_row_from_left(
                &p,
                &[
                    ("Use another program...", 14.0, 180.0),
                    ("Use AIO's own copy", 202.0, 180.0),
                ],
                8.0,
                486.0,
                260.0,
            )[..] else {
                unreachable!("two buttons")
            };
            if winui::button(
                ui,
                r(o, other_at.0, y - o.y + 46.0, other_at.1, 21.0),
                // i18n: Video helpers: button: pick a program (yt-dlp or ffmpeg) already on the computer
                "Use another program...",
                if busy {
                    ButtonKind::Disabled
                } else {
                    ButtonKind::Normal
                },
                false,
                None,
            )
            .clicked()
            {
                // i18n: file picker title; {name} = yt-dlp or ffmpeg
                let title =
                    crate::i18n::fmt(crate::i18n::t("Choose {name}"), &[("name", h.name())]);
                winui::start_pick(ui.ctx(), &format!("helper-{}", h.name()), move || {
                    rfd::FileDialog::new().set_title(title).pick_file()
                });
            }
            if winui::button(
                ui,
                r(o, own_at.0, y - o.y + 46.0, own_at.1, 21.0),
                // i18n: Video helpers: button: go back to the copy AIO downloads and checks itself
                "Use AIO's own copy",
                if mine && !busy {
                    ButtonKind::Normal
                } else {
                    ButtonKind::Disabled
                },
                false,
                None,
            )
            .clicked()
                && let Some(dir) = self.dir.as_deref()
            {
                self.error = aio_tools::chosen::forget(dir, h)
                    .err()
                    .map(|e| crate::errors::tools(&e));
                self.look();
            }
            if k + 1 < HELPERS.len() {
                winui::etched_h(&p, o.x + 14.0, o.y + 82.0 + k as f32 * 78.0, 472.0);
            }
        }
        self.runtime_row(ui, o);
        winui::checkbox(
            ui,
            egui::pos2(o.x + 14.0, o.y + 326.0),
            &mut self.autoupdate,
            // i18n: Video helpers check box: AIO looks for newer copies of its helpers by itself (yt-dlp, gallery-dl, ffmpeg, Node.js)
            "Keep the helper programs up to date",
            true,
        );
        if let Some((label, progress, _)) = &self.working {
            use std::sync::atomic::Ordering::Relaxed;
            let got = progress.got.load(Relaxed);
            let total = progress.total.load(Relaxed);
            let text = if total > 0 {
                crate::i18n::fmt(
                    // i18n: Video helpers: {label} = what is happening (Updating…), {done} and {total} = bytes so far and in all (the download's own counter)
                    crate::i18n::t("{label}… {done} of {total}"),
                    &[
                        ("label", label),
                        ("done", &crate::i18n::integer(got)),
                        ("total", &crate::i18n::integer(total)),
                    ],
                )
            } else {
                crate::i18n::fmt(
                    // i18n: Video helpers: {label} = what is happening (Updating, Going back, Installing Node.js)
                    crate::i18n::t("{label}…"),
                    &[("label", label)],
                )
            };
            winui::fit(
                ui,
                &p,
                o.x + 14.0,
                o.y + 348.0,
                &text,
                winui::MUTED(),
                o.x + 400.0,
                "helper-working",
            );
        } else if let Some(e) = &self.error {
            winui::fit(
                ui,
                &p,
                o.x + 14.0,
                o.y + 348.0,
                e,
                winui::ERROR(),
                o.x + 400.0,
                "helper-error",
            );
        }
        let close = winui::button(
            ui,
            r(o, 413.0, 352.0, 77.0, 21.0),
            "Close",
            ButtonKind::Default,
            false,
            None,
        );
        if close.clicked() || winui::escape_pressed(ui) || winui::enter_pressed(ui) {
            Outcome::Done(())
        } else {
            Outcome::Open
        }
    }

    /// The JavaScript runtime's row (#1570): what yt-dlp will be told of, and the way to
    /// install AIO's own Node.js or choose another program.
    fn runtime_row(&mut self, ui: &mut Ui, o: Pos2) {
        let p = ui.painter().clone();
        let y = o.y + 242.0;
        winui::etched_h(&p, o.x + 14.0, y - 4.0, 472.0);
        winui::text_font(
            &p,
            winui::tahoma_bold(),
            o.x + 14.0,
            y + 16.0,
            // i18n: Video helpers: the row of the JavaScript runtime (Node.js, Deno...) yt-dlp needs for YouTube's videos
            crate::i18n::t("JavaScript runtime (for YouTube)"),
            winui::TEXT(),
        );
        use aio_tools::jsruntime::Origin;
        let status = match &self.runtime {
            None => {
                // i18n: Video helpers: no JavaScript runtime was found for yt-dlp
                crate::i18n::t(
                    "Not found on this computer: YouTube needs one to list every quality",
                )
                .to_owned()
            }
            Some(r) if r.from == Origin::Chosen => crate::i18n::fmt(
                // i18n: Video helpers: {path} = the runtime the person chose, {runtime} = its name and version ("Node.js 24.11.0")
                crate::i18n::t("Your own program: {path} ({runtime})"),
                &[
                    ("path", &crate::i18n::ltr(&r.exe.display().to_string())),
                    ("runtime", &runtime_words(r)),
                ],
            ),
            Some(r) if r.from == Origin::System => crate::i18n::fmt(
                // i18n: Video helpers: {path} = the runtime found on this computer, {runtime} = its name and version
                crate::i18n::t("This computer's: {runtime} ({path})"),
                &[
                    ("path", &crate::i18n::ltr(&r.exe.display().to_string())),
                    ("runtime", &runtime_words(r)),
                ],
            ),
            Some(r) => crate::i18n::fmt(
                // i18n: Video helpers: {version} = AIO's own Node.js version
                crate::i18n::t("AIO Download Manager's own Node.js {version}"),
                &[("version", r.version.as_deref().unwrap_or_default())],
            ),
        };
        winui::fit(
            ui,
            &p,
            o.x + 14.0,
            y + 36.0,
            &status,
            winui::MUTED(),
            o.x + 486.0,
            "helper-runtime",
        );
        let busy = self.working.is_some();
        let mut actions: Vec<(&'static str, String)> = Vec::new();
        let node_newer = self
            .runtime
            .as_ref()
            .is_some_and(|r| r.from == Origin::Own && self.updates.available.get("node").is_some());
        let install_label = if node_newer {
            // i18n: Video helpers button: install the newer Node.js (the JavaScript runtime for YouTube)
            "Update Node.js".to_owned()
        } else {
            // i18n: Video helpers button: download and install Node.js, the JavaScript runtime YouTube needs (Node.js is a program's name)
            "Install Node.js".to_owned()
        };
        let show_install = aio_tools::node::available() && (self.runtime.is_none() || node_newer);
        if show_install {
            actions.push(("install-node", install_label));
        }
        actions.push((
            "another",
            // i18n: Video helpers button: pick a JavaScript runtime program (Node.js, Deno...) already on the computer
            crate::i18n::t("Use another program...").to_owned(),
        ));
        if self
            .runtime
            .as_ref()
            .is_some_and(|r| r.from == Origin::Chosen)
        {
            actions.push((
                "forget",
                // i18n: Video helpers button: go back to the runtime found on this computer (or AIO's own Node.js)
                crate::i18n::t("Use the computer's runtime").to_owned(),
            ));
        }
        let mut x = 14.0f32;
        let mut specs: Vec<(&str, f32, f32)> = Vec::new();
        for (_, label) in &actions {
            specs.push((label.as_str(), x, 190.0));
            x += winui::text_width(&p, label) + 34.0;
        }
        let rects = winui::button_row_from_left(&p, &specs, 8.0, 486.0, 300.0);
        for ((id, label), rect) in actions.iter().zip(rects.iter()) {
            let clicked = winui::button(
                ui,
                r(o, rect.0, y - o.y + 46.0, rect.1, 21.0),
                label.as_str(),
                if busy {
                    ButtonKind::Disabled
                } else {
                    ButtonKind::Normal
                },
                false,
                None,
            )
            .clicked();
            if !clicked || busy {
                continue;
            }
            match *id {
                "install-node" => {
                    if let Some(dir) = self.dir.clone() {
                        self.work("Installing Node.js", move |progress| {
                            let net = crate::settings::own_net();
                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())?;
                            rt.block_on(aio_tools::autoupdate::install(
                                &dir,
                                aio_tools::autoupdate::Tool::Node,
                                &net,
                                progress,
                            ))
                            .map(|i| i.version)
                            .map_err(|e| crate::errors::tools(&e))
                        });
                    }
                }
                "another" => {
                    winui::start_pick(ui.ctx(), "helper-js-runtime", move || {
                        rfd::FileDialog::new()
                            // i18n: file picker title: choose a JavaScript runtime program for yt-dlp
                            .set_title(crate::i18n::t("Choose a JavaScript runtime"))
                            .pick_file()
                    });
                }
                _ => {
                    if let Some(dir) = self.dir.as_deref() {
                        self.error = aio_tools::jsruntime::forget(dir)
                            .err()
                            .map(|e| crate::errors::tools(&e));
                        self.look();
                    }
                }
            }
        }
    }
}

/// A runtime as people read it: `Node.js 26.13.1` (its version when it answered with one).
fn runtime_words(r: &aio_tools::jsruntime::Runtime) -> String {
    match &r.version {
        Some(v) => format!("{} {}", r.kind.label(), v),
        None => r.kind.label().to_owned(),
    }
}

/// The auto-update tool a Helpers row stands for.
fn tool_of(h: Helper) -> aio_tools::autoupdate::Tool {
    match h {
        Helper::YtDlp => aio_tools::autoupdate::Tool::YtDlp,
        Helper::Ffmpeg => aio_tools::autoupdate::Tool::Ffmpeg,
        Helper::GalleryDl => aio_tools::autoupdate::Tool::GalleryDl,
    }
}
