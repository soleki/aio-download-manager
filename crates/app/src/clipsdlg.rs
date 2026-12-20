//! The Twitch clips window (from the extension popup, on a channel's clips page): the
//! clips that page lists, with their thumbnails, ticked ones downloaded as videos (yt-dlp,
//! like a picked quality). The thumbnails are fetched as the browser fetched them (its
//! referrer and user agent, our own network settings) and decoded here, one texture each.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use egui::{Pos2, Rect, Ui, vec2};

use crate::dialogs::{Outcome, window, window_resizable};
use crate::winui::{self, ButtonKind, r, text};

/// A fetch's answer slot (here and the name dialog's first page).
type Slot<T> = Arc<Mutex<Option<T>>>;

/// How many clips one listing page brings (the first page, and each Load more).
const CLIPS_PAGE: usize = 30;
/// The most clips the window holds (Load more stops there): a channel's whole history
/// is more rows than a window should keep, thumbnails and all.
const ROWS_MAX: usize = 600;
/// One row's height in the virtualized list (its 54 px thumbnail and the title's line).
const ROW_H: f32 = 62.0;

/// Where more clips come from (a channel named in the app): yt-dlp and the channel's
/// clips page address. None from the browser popup (its page is already loaded; its
/// clips are the ones listed, and scrolling there loads more).
pub struct ClipsSource {
    pub exe: PathBuf,
    pub url: String,
}

/// A user agent for the thumbnail fetches when the browser sent none.
const THUMB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
/// The most a thumbnail may take: Twitch's are tens of KB.
const THUMB_MAX: usize = 1 << 20;
/// A row's thumbnail box: Twitch's are 16:9.
const THUMB_W: f32 = 96.0;
const THUMB_H: f32 = 54.0;

/// The window's qualities: a label (through i18n at the chooser) and yt-dlp's format
/// selector for it (the best at or under that height, picture and sound together; a
/// clip with nothing that low — Twitch's older clips are a single 720p file — falls
/// back to the best there is rather than failing).
const QUALITIES: [(&str, &str); 5] = [
    ("Best", "bv*+ba/b"),
    ("1080p", "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b"),
    ("720p", "bv*[height<=720]+ba/b[height<=720]/bv*+ba/b"),
    ("480p", "bv*[height<=480]+ba/b[height<=480]/bv*+ba/b"),
    ("360p", "bv*[height<=360]+ba/b[height<=360]/bv*+ba/b"),
];

/// Quality `index`'s selector (out of range: the best there is).
pub fn selector_of(index: usize) -> &'static str {
    QUALITIES.get(index).map(|q| q.1).unwrap_or(QUALITIES[0].1)
}

/// Add Twitch clips' filters: Twitch's own clip ranges, as its clips page offers them
/// (label through i18n at the chooser, the `range` value yt-dlp understands). There is
/// no Top 24H: yt-dlp's listing has no LAST_DAY, and Twitch's GraphQL takes only its
/// own persisted queries now.
const PERIODS: [(&str, &str); 3] = [("Top 7D", "7d"), ("Top 30D", "30d"), ("Top ALL", "all")];

/// Filter `index`'s range value (out of range: the default, Top 7D).
pub fn period_of(index: usize) -> &'static str {
    PERIODS.get(index).map(|q| q.1).unwrap_or(PERIODS[0].1)
}

/// One clip in the window: its entry, ticked or not, its thumbnail once fetched and decoded.
struct Row {
    clip: aio_ipc::TwitchClip,
    /// `title` when the page gave one, else its slug (Twitch's slugs read as words).
    shown_title: String,
    /// The channel its address names (empty for `clips.twitch.tv`).
    channel: String,
    checked: bool,
    texture: Option<egui::TextureHandle>,
    /// Its thumbnail's bytes arrived (and were decoded, or couldn't be): don't retry.
    tried: bool,
}

/// One clip as a row (title from the page, else its slug; ticked).
fn row_of(clip: aio_ipc::TwitchClip) -> Row {
    let (channel, slug) = clip_parts(&clip.url);
    let shown_title = clip
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| slug.to_owned());
    Row {
        clip,
        shown_title,
        channel,
        checked: true,
        texture: None,
        tried: false,
    }
}

/// The clips window: the clips, their thumbnails in flight, the window's remembered size.
pub struct ClipsDialog {
    rows: Vec<Row>,
    /// Decoded thumbnails by row, arriving one by one from the fetch tasks (decoded
    /// there, off the UI thread: Twitch's are full-size images).
    landed: Arc<Mutex<Vec<(usize, egui::TextureHandle)>>>,
    /// Thumbnails still in flight (each batch counts its own down).
    pending: Arc<AtomicUsize>,
    /// The browser's request context (referrer, cookies): each clip's download carries it.
    context: aio_ipc::Command,
    /// The chosen quality's place in [`QUALITIES`] (remembered in settings).
    quality: usize,
    /// Where more clips come from (a channel named in the app); none from the popup.
    source: Option<ClipsSource>,
    /// The next listing page's start (clips already asked for, ticked or not).
    next_start: usize,
    /// A Load more fetch in flight, and what it last failed with.
    loading: Option<Slot<Result<Vec<aio_ipc::TwitchClip>, String>>>,
    load_error: Option<String>,
    /// The referrer and user agent the thumbnail fetches go out with.
    thumb_referer: Option<String>,
    thumb_ua: String,
    client: [f32; 2],
}

impl ClipsDialog {
    pub fn new(
        clips: Vec<aio_ipc::TwitchClip>,
        context: &aio_ipc::Command,
        quality: usize,
        source: Option<ClipsSource>,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Self {
        let loaded = clips.len();
        let rows: Vec<Row> = clips.into_iter().map(row_of).collect();
        let dlg = ClipsDialog {
            rows,
            landed: Default::default(),
            pending: Arc::new(AtomicUsize::new(0)),
            context: context.clone(),
            quality: quality.min(QUALITIES.len() - 1),
            source,
            next_start: loaded,
            loading: None,
            load_error: None,
            thumb_referer: context
                .referer
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| context.page_url.clone()),
            thumb_ua: context
                .user_agent
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| THUMB_UA.into()),
            client: [660.0, 540.0],
        };
        dlg.fetch_thumbs(0, rt, ctx);
        dlg
    }

    /// Fetch the thumbnails of the rows from `from` on (in their order; the window
    /// fills in as they land, failures leaving their box empty).
    fn fetch_thumbs(&self, from: usize, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let wanted: Vec<(usize, String)> = self.rows[from..]
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.clip.thumb.clone().map(|u| (from + i, u)))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.pending.fetch_add(wanted.len(), Ordering::Relaxed);
        let (out, ctx2, pending) = (self.landed.clone(), ctx.clone(), self.pending.clone());
        let (referer, ua) = (self.thumb_referer.clone(), self.thumb_ua.clone());
        let net = crate::settings::own_net();
        rt.spawn(async move {
            for (i, url) in wanted {
                // A stalled thumbnail must not hold the window busy forever.
                let got = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    fetch_thumb(&url, referer.as_deref(), &ua, &net),
                )
                .await;
                if let Ok(Ok(bytes)) = got
                    && let Some(tex) = thumb_texture(&ctx2, i, &bytes)
                {
                    out.lock().unwrap().push((i, tex));
                }
                pending.fetch_sub(1, Ordering::Relaxed);
                ctx2.request_repaint();
            }
        });
    }

    /// A Load more answer that landed: its clips appended (ticked, thumbnails on the
    /// way), or why not (said under the header; the button tries again).
    fn take_more(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let Some(slot) = &self.loading else { return };
        let Some(got) = slot.lock().unwrap().take() else {
            return;
        };
        self.loading = None;
        match got {
            Ok(more) => {
                self.next_start += CLIPS_PAGE;
                if more.is_empty() {
                    // The channel has no more (or the page came back short): no button.
                    self.source = None;
                } else {
                    let from = self.rows.len();
                    let seen: std::collections::HashSet<String> =
                        self.rows.iter().map(|r| r.clip.url.clone()).collect();
                    self.rows.extend(
                        more.into_iter()
                            .filter(|c| !seen.contains(c.url.as_str()))
                            .map(row_of),
                    );
                    if self.rows.len() >= ROWS_MAX {
                        self.source = None;
                    }
                    self.fetch_thumbs(from, rt, ctx);
                }
            }
            Err(e) => self.load_error = Some(e),
        }
    }

    /// Fetching still going (a thumbnail not yet tried): keep repainting.
    fn busy(&self) -> bool {
        self.pending.load(Ordering::Relaxed) > 0 || self.loading.is_some()
    }

    /// The thumbnails that landed since (decoded by the fetch tasks).
    fn take_thumbs(&mut self, _ctx: &egui::Context) {
        let landed: Vec<(usize, egui::TextureHandle)> =
            std::mem::take(&mut *self.landed.lock().unwrap());
        for (i, tex) in landed {
            if let Some(row) = self.rows.get_mut(i) {
                row.texture = Some(tex);
                row.tried = true;
            }
        }
        // Rows whose fetch failed never land: once the task is done, give up on them so
        // the window settles (their box stays empty).
        if self.pending.load(Ordering::Relaxed) == 0 {
            for row in &mut self.rows {
                row.tried = true;
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        rt: &tokio::runtime::Handle,
    ) -> Outcome<(Vec<aio_ipc::TwitchClip>, aio_ipc::Command, usize)> {
        self.take_thumbs(ctx);
        self.take_more(rt, ctx);
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        match window_resizable(
            ctx,
            "twitch-clips",
            // i18n: title of the window listing a Twitch clips page's clips (from the extension)
            "Twitch clips",
            self.client,
            true,
            winui::LIGHT_BG(),
            |ui, o| self.body(ui, o),
        ) {
            Outcome::Open => Outcome::Open,
            Outcome::Closed => Outcome::Closed,
            Outcome::Done(clips) => Outcome::Done((clips, self.context.clone(), self.quality)),
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2) -> Outcome<Vec<aio_ipc::TwitchClip>> {
        let w = ui.max_rect().width().max(560.0);
        let h = ui.max_rect().height().max(420.0);
        self.client = [w, h];
        let right = w - 11.0;
        let buttons_y = h - 30.0;
        let list_y = 74.0;
        let list_h = (buttons_y - 8.0 - list_y).max(80.0);
        let p = ui.painter().clone();

        // Header: how many clips, and ticking them all or none.
        let head = if self.source.is_some() {
            crate::i18n::fmt(
                // i18n: the Twitch clips window's header for a channel named in the app:
                // how many of its clips are listed so far
                crate::i18n::t("{n} clips"),
                &[("n", &self.rows.len().to_string())],
            )
        } else {
            crate::i18n::fmt(
                // i18n: the Twitch clips window's header: how many clips the page lists
                crate::i18n::t("{n} clips on this page"),
                &[("n", &self.rows.len().to_string())],
            )
        };
        text(&p, o.x + 11.0, o.y + 20.0, &head, winui::LIGHT_TEXT());
        let all = winui::button_light(
            ui,
            r(o, right - 196.0, 12.0, 96.0, 21.0),
            // i18n: button in the Twitch clips window: tick every clip
            crate::i18n::t("Check all"),
            ButtonKind::Normal,
            false,
        )
        .clicked();
        let none = winui::button_light(
            ui,
            r(o, right - 96.0, 12.0, 96.0, 21.0),
            // i18n: button in the Twitch clips window: untick every clip
            crate::i18n::t("Uncheck all"),
            ButtonKind::Normal,
            false,
        )
        .clicked();
        if all {
            for row in &mut self.rows {
                row.checked = true;
            }
        }
        if none {
            for row in &mut self.rows {
                row.checked = false;
            }
        }

        // More clips (a channel named in the app only): the next page of the listing,
        // appended ticked below. A page that comes back empty ends the channel.
        if let Some(source) = &self.source {
            let loading = self.loading.is_some();
            let more = winui::button_light(
                ui,
                r(o, right - 292.0, 12.0, 96.0, 21.0),
                // i18n: button in the Twitch clips window: list the next clips of the channel
                crate::i18n::t("Load more"),
                if loading {
                    ButtonKind::Disabled
                } else {
                    ButtonKind::Normal
                },
                false,
            )
            .clicked();
            if more {
                self.load_error = None;
                let slot: Slot<Result<Vec<aio_ipc::TwitchClip>, String>> = Default::default();
                let (out, exe, url, start) = (
                    slot.clone(),
                    source.exe.clone(),
                    source.url.clone(),
                    self.next_start,
                );
                std::thread::spawn(move || {
                    *out.lock().unwrap() = Some(fetch_clips_page(&exe, &url, start, CLIPS_PAGE));
                });
                self.loading = Some(slot);
            }
        }
        if let Some(e) = &self.load_error {
            winui::fit(
                ui,
                &p,
                o.x + 228.0,
                o.y + 50.0,
                e,
                winui::ERROR(),
                o.x + right,
                "twitch-clips-load-error",
            );
        }

        // The quality they download at (all of them alike): the best there is, or at
        // or under a height. Remembered for the next visit (settings.twitch_quality).
        text(
            &p,
            o.x + 11.0,
            o.y + 50.0,
            // i18n: label before the quality chooser in the Twitch clips window
            crate::i18n::t("Quality:"),
            winui::LIGHT_TEXT(),
        );
        let quality_rect = Rect::from_min_size(o + vec2(64.0, 40.0), vec2(150.0, 24.0));
        let mut quality_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(quality_rect)
                .id_salt("twitch-quality-box"),
        );
        egui::ComboBox::from_id_salt("twitch-quality")
            .selected_text(crate::i18n::t(QUALITIES[self.quality].0))
            .show_ui(&mut quality_ui, |ui| {
                for (i, (label, _)) in QUALITIES.iter().enumerate() {
                    // i18n: a Twitch clips quality (Best, or a height like 720p)
                    ui.selectable_value(&mut self.quality, i, crate::i18n::t(label));
                }
            });

        // The clips: tick box, thumbnail, title (and channel and length under it), scrolled.
        let list_rect = Rect::from_min_size(o + vec2(11.0, list_y), vec2(w - 22.0, list_h));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(list_rect)
                .id_salt("twitch-clips-list"),
        );
        // Only the rows on screen are built (Load more can bring hundreds): each
        // frame used to build every row and paint every thumbnail, which bogged
        // the window down as the list grew.
        egui::ScrollArea::vertical()
            .id_salt("twitch-clips-scroll")
            .max_height(list_h)
            .show_rows(&mut child, ROW_H, self.rows.len(), |ui, range| {
                for i in range {
                    let row = &mut self.rows[i];
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut row.checked, "");
                        thumb_box(ui, row.texture.as_ref());
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(&row.shown_title).truncate());
                            let mut meta: Vec<String> = Vec::new();
                            if !row.channel.is_empty() {
                                meta.push(row.channel.clone());
                            }
                            if let Some(d) = &row.clip.duration {
                                meta.push(d.clone());
                            }
                            if !meta.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(meta.join(" · ")).color(winui::MUTED()),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    });
                }
            });

        // Bottom: how many are ticked, then Download / Cancel.
        let picked = self.rows.iter().filter(|r| r.checked).count();
        let count = crate::i18n::fmt(
            // i18n: under the Twitch clips list: how many are ticked for download
            crate::i18n::t("Selected: {n}"),
            &[("n", &picked.to_string())],
        );
        text(
            &p,
            o.x + 11.0,
            o.y + buttons_y + 14.0,
            &count,
            winui::LIGHT_TEXT(),
        );
        let [dl_at, cancel_at] = winui::buttons_to_right(
            &p,
            right,
            6.0,
            // i18n: button in the Twitch clips window: download the ticked clips as videos
            &[("Download", 105.0), ("Cancel", 91.0)],
            160.0,
        )[..] else {
            unreachable!("two buttons")
        };
        let download = winui::button(
            ui,
            r(o, dl_at.0, buttons_y, dl_at.1, 21.0),
            "Download",
            if picked > 0 {
                ButtonKind::Default
            } else {
                ButtonKind::Disabled
            },
            false,
            None,
        )
        .clicked()
            || (picked > 0 && winui::enter_pressed(ui));
        let cancel = winui::button(
            ui,
            r(o, cancel_at.0, buttons_y, cancel_at.1, 21.0),
            "Cancel",
            ButtonKind::Normal,
            false,
            None,
        )
        .clicked();
        if cancel || winui::escape_pressed(ui) {
            return Outcome::Closed;
        }
        if download {
            return Outcome::Done(
                self.rows
                    .iter()
                    .filter(|r| r.checked)
                    .map(|r| r.clip.clone())
                    .collect(),
            );
        }
        Outcome::Open
    }
}

/// A row's thumbnail box: its texture fitted into 96×54, or the empty box where the
/// picture is still coming (or never did).
fn thumb_box(ui: &mut Ui, texture: Option<&egui::TextureHandle>) {
    let (rect, _) = ui.allocate_exact_size(vec2(THUMB_W, THUMB_H), egui::Sense::hover());
    let p = ui.painter().clone();
    match texture {
        Some(tex) => {
            let [tw, th] = tex.size();
            let (tw, th) = (tw.max(1) as f32, th.max(1) as f32);
            let scale = (THUMB_W / tw).min(THUMB_H / th).min(1.0);
            let fitted = Rect::from_center_size(
                rect.center(),
                vec2((tw * scale).max(1.0), (th * scale).max(1.0)),
            );
            p.image(
                tex.id(),
                fitted,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            p.rect_stroke(
                rect,
                3.0,
                egui::Stroke::new(1.0, winui::MUTED()),
                egui::StrokeKind::Inside,
            );
        }
    }
}

/// A clip address's channel and slug (`www.twitch.tv/<channel>/clip/<slug>`,
/// `clips.twitch.tv/<slug>`): the slug (last segment) is the fallback title.
fn clip_parts(url: &str) -> (String, String) {
    // ["https:", "", host, …]
    let seg: Vec<&str> = url.split('/').collect();
    let slug = seg.last().copied().unwrap_or("").to_owned();
    let channel = match seg.get(2) {
        Some(host) if host.contains("twitch.tv") && !host.starts_with("clips.") => {
            seg.get(3).copied().unwrap_or("").to_owned()
        }
        _ => String::new(),
    };
    (channel, slug)
}

/// One thumbnail, fetched as the browser got it (the clips page as referrer).
async fn fetch_thumb(
    url: &str,
    referer: Option<&str>,
    ua: &str,
    net: &aio_engine::Options,
) -> Result<Vec<u8>, String> {
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let client = aio_engine::net::client_builder(&net.dns, &net.route, url)
        .map_err(|e| e.to_string())?
        .user_agent(ua)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(parsed);
    if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
        req = req.header("Referer", r);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    if bytes.len() > THUMB_MAX {
        return Err("the thumbnail is larger than 1 MB".into());
    }
    Ok(bytes)
}

/// A fetched thumbnail decoded to a texture (downscaled: the window shows it small).
fn thumb_texture(ctx: &egui::Context, row: usize, bytes: &[u8]) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(bytes).ok()?;
    let scale = (192.0 / img.width().max(1) as f32).min(1.0);
    let img = if scale < 1.0 {
        img.resize(
            (img.width() as f32 * scale) as u32,
            (img.height() as f32 * scale) as u32,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let (w, h) = (img.width() as usize, img.height() as usize);
    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &img.to_rgba8().into_raw());
    Some(ctx.load_texture(
        format!("twitch-thumb-{row}"),
        color,
        egui::TextureOptions::LINEAR,
    ))
}

/// One listing page of a channel's clips, by yt-dlp's flat listing of its clips page
/// (`--flat-playlist --dump-single-json` with the page's slice): each entry's address,
/// title, thumbnail and length (seconds, as the window writes them). Blocking; callers
/// run it on a thread of their own.
pub(crate) fn fetch_clips_page(
    exe: &std::path::Path,
    url: &str,
    start: usize,
    count: usize,
) -> Result<Vec<aio_ipc::TwitchClip>, String> {
    use std::io::Read as _;
    let mut child = std::process::Command::new(exe)
        .args([
            "--flat-playlist",
            "--dump-single-json",
            "--no-warnings",
            "--skip-download",
        ])
        .arg("--playlist-start")
        .arg((start + 1).to_string())
        .arg("--playlist-end")
        .arg((start + count).to_string())
        .arg(url)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // The listing must not hang the window forever: kill it after a while (Twitch
    // occasionally stalls; Load more then says why and can be tried again).
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    let (err_tx, err_rx) = std::sync::mpsc::channel();
    if let Some(mut pipe) = out_pipe.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = out_tx.send(buf);
        });
    }
    if let Some(mut pipe) = err_pipe.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = err_tx.send(buf);
        });
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "listing the clips took too long (Twitch didn't answer). Try again.".into(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };
    let stdout = out_rx.recv().unwrap_or_default();
    let stderr = err_rx.recv().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr);
        let line = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("yt-dlp couldn't list the clips");
        return Err(line.chars().take(200).collect());
    }
    parse_entries(&String::from_utf8_lossy(&stdout))
}

/// yt-dlp's flat listing (`--dump-single-json`) as clips: each entry's address, title,
/// thumbnail and length (its seconds written `m:ss`, as a clips page shows them).
pub(crate) fn parse_entries(json: &str) -> Result<Vec<aio_ipc::TwitchClip>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let entries = v
        .get("entries")
        .and_then(|e| e.as_array())
        .ok_or_else(|| "no clips found".to_owned())?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in entries {
        let url = [
            e.get("url").and_then(|u| u.as_str()),
            e.get("webpage_url").and_then(|u| u.as_str()),
        ]
        .into_iter()
        .flatten()
        .next()
        .unwrap_or("");
        if url.is_empty() || !seen.insert(url.to_owned()) {
            continue;
        }
        out.push(aio_ipc::TwitchClip {
            url: url.to_owned(),
            title: e
                .get("title")
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| t.chars().take(300).collect()),
            thumb: e
                .get("thumbnail")
                .and_then(|t| t.as_str())
                .filter(|t| t.starts_with("https://"))
                .map(str::to_owned),
            duration: e
                .get("duration")
                .and_then(|d| d.as_f64())
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(fmt_duration),
        });
    }
    Ok(out)
}

/// Seconds as a clips page writes a length (`0:37`, an hour or more `1:02:03`).
fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// What was typed in the name box as a clips page address: a username, a channel link
/// or a clips (or single-clip) link, on Twitch. None for anything else.
pub(crate) fn clips_page_url(input: &str) -> Option<String> {
    let s = input.trim().trim_matches('"');
    if let Ok(u) = url::Url::parse(s) {
        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        if (host == "twitch.tv" || host == "www.twitch.tv")
            && let Some(channel) = u.path_segments().and_then(|mut seg| seg.next())
            && valid_name(channel)
        {
            return Some(format!(
                "https://www.twitch.tv/{}/clips",
                channel.to_ascii_lowercase()
            ));
        }
        return None;
    }
    let bare = s.trim_start_matches('@');
    if bare.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let name = bare.split('/').next()?;
    if valid_name(name) {
        Some(format!(
            "https://www.twitch.tv/{}/clips",
            name.to_ascii_lowercase()
        ))
    } else {
        None
    }
}

/// What was typed, as that channel's clips page under filter `period` (its `range`).
pub(crate) fn clips_page_url_for(input: &str, period: usize) -> Option<String> {
    Some(format!(
        "{}?range={}",
        clips_page_url(input)?,
        period_of(period)
    ))
}

/// A Twitch channel name as typed (letters, digits, underscore; Twitch's own limits).
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 25
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// ---- Add Twitch clips: name a channel ------------------------------------------------------

/// The name box's answer: the first listing page and where the rest come from.
type ListingSlot = Slot<Result<(Vec<aio_ipc::TwitchClip>, ClipsSource), String>>;

pub struct TwitchNameDialog {
    name: String,
    /// The chosen filter's place in [`PERIODS`] (remembered in settings).
    period: usize,
    slot: Option<ListingSlot>,
    error: Option<String>,
    focused: bool,
}

impl TwitchNameDialog {
    pub fn new(period: usize) -> Self {
        TwitchNameDialog {
            name: String::new(),
            period: period.min(PERIODS.len() - 1),
            slot: None,
            error: None,
            focused: false,
        }
    }

    fn grab(&mut self, ctx: &egui::Context) {
        let Some(url) = clips_page_url_for(&self.name, self.period) else {
            self.error = Some(
                crate::i18n::t("Enter a Twitch username, or a channel or clips link.").to_owned(),
            );
            return;
        };
        let dir = aio_tools::tools_dir();
        let Some(tool) = dir.as_deref().and_then(aio_tools::installed) else {
            self.error = Some(
                crate::i18n::t(
                    "yt-dlp isn't installed yet, so AIO can't list a channel's clips. \
                     Install it from Helpers, then try again.",
                )
                .to_owned(),
            );
            return;
        };
        let slot: ListingSlot = Default::default();
        let (out, ctx2) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let got = fetch_clips_page(&tool.exe, &url, 0, CLIPS_PAGE).map(|clips| {
                (
                    clips,
                    ClipsSource {
                        exe: tool.exe.clone(),
                        url: url.clone(),
                    },
                )
            });
            *out.lock().unwrap() = Some(got);
            ctx2.request_repaint();
        });
        self.slot = Some(slot);
        self.error = None;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        _rt: &tokio::runtime::Handle,
    ) -> Outcome<(Vec<aio_ipc::TwitchClip>, ClipsSource, usize)> {
        if let Some(res) = self.slot.as_ref().and_then(|s| s.lock().unwrap().take()) {
            self.slot = None;
            match res {
                Ok(got) => return Outcome::Done((got.0, got.1, self.period)),
                Err(e) => self.error = Some(e),
            }
        }
        if self.slot.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        match window(
            ctx,
            "add-twitch-clips",
            // i18n: title of the Add Twitch clips window (toolbar, beside Add Telegram)
            "Add Twitch clips",
            [520.0, 232.0],
            false,
            winui::BG(),
            |ui, o| self.body(ui, o, ctx),
        ) {
            Outcome::Open => Outcome::Open,
            Outcome::Closed | Outcome::Done(()) => Outcome::Closed,
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2, ctx: &egui::Context) -> Outcome<()> {
        let p = ui.painter().clone();
        text(
            &p,
            o.x + 11.0,
            o.y + 21.0,
            // i18n: label of the box in Add Twitch clips: a username or a link
            crate::i18n::t("Twitch channel"),
            winui::TEXT(),
        );
        let busy = self.slot.is_some();
        let edit = winui::edit(
            ui,
            r(o, 11.0, 28.0, 498.0, 21.0),
            &mut self.name,
            !busy,
            false,
        );
        if !self.focused {
            edit.request_focus();
            self.focused = true;
        }
        text(
            &p,
            o.x + 11.0,
            o.y + 62.0,
            // i18n: label before the filter chooser in Add Twitch clips
            crate::i18n::t("Filter:"),
            winui::TEXT(),
        );
        let filter_rect = Rect::from_min_size(o + vec2(64.0, 56.0), vec2(150.0, 24.0));
        let mut filter_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(filter_rect)
                .id_salt("twitch-filter-box"),
        );
        egui::ComboBox::from_id_salt("twitch-filter")
            .selected_text(crate::i18n::t(PERIODS[self.period].0))
            .show_ui(&mut filter_ui, |ui| {
                for (i, (label, _)) in PERIODS.iter().enumerate() {
                    // i18n: a Twitch clips filter (Top 7D, Top 30D, Top ALL)
                    ui.selectable_value(&mut self.period, i, crate::i18n::t(label));
                }
            });
        winui::paragraph(
            &p,
            o.x + 11.0,
            o.y + 88.0,
            // i18n: hint under the channel box in Add Twitch clips
            crate::i18n::t(
                "A username, a channel link or its clips link. AIO lists its clips here, \
                 with their thumbnails, to tick and download — your browser stays closed.",
            ),
            winui::MUTED(),
            o.x + 509.0,
            14.0,
        );
        let can_grab = clips_page_url(&self.name).is_some() && !busy;
        let grab = winui::button(
            ui,
            r(o, 509.0 - 111.0 - 91.0 - 6.0, 198.0, 111.0, 21.0),
            // i18n: button in Add Twitch clips: list the channel's clips
            crate::i18n::mark("List clips"),
            if can_grab {
                ButtonKind::Default
            } else {
                ButtonKind::Disabled
            },
            false,
            None,
        )
        .clicked()
            || (edit.has_focus()
                && can_grab
                && winui::enter_pressed(ui)
                && winui::take_key(ui, egui::Key::Enter));
        let cancel = winui::button(
            ui,
            r(o, 509.0 - 91.0, 198.0, 91.0, 21.0),
            "Cancel",
            ButtonKind::Normal,
            false,
            None,
        )
        .clicked();
        if busy {
            crate::torrentdlg::spinner(ui, egui::pos2(o.x + 18.0, o.y + 130.0), 6.0);
            text(
                &p,
                o.x + 31.0,
                o.y + 134.0,
                // i18n: shown in Add Twitch clips while the channel's clips are listed
                crate::i18n::t("Listing clips..."),
                winui::TEXT(),
            );
        } else if let Some(e) = &self.error {
            winui::fit(
                ui,
                &p,
                o.x + 11.0,
                o.y + 134.0,
                e,
                winui::ERROR(),
                o.x + 509.0,
                "twitch-name-error",
            );
        }
        if cancel || winui::escape_pressed(ui) {
            return Outcome::Closed;
        }
        if grab {
            self.grab(ctx);
        }
        Outcome::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fetched thumbnail (Twitch's are JPEG) decodes to a texture; junk doesn't.
    #[test]
    fn thumbnails_decode() {
        let ctx = egui::Context::default();
        let mut jpeg = Vec::new();
        let img = image::RgbaImage::from_pixel(8, 4, image::Rgba([200, 60, 60, 255]));
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&img)
            .unwrap();
        assert!(thumb_texture(&ctx, 0, &jpeg).is_some());
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert!(thumb_texture(&ctx, 1, &png).is_some());
        assert!(thumb_texture(&ctx, 2, b"not a picture").is_none());
    }

    #[test]
    fn qualities_are_the_best_at_or_under_their_height() {
        assert_eq!(selector_of(0), "bv*+ba/b");
        assert_eq!(
            selector_of(1),
            "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b"
        );
        assert_eq!(
            selector_of(2),
            "bv*[height<=720]+ba/b[height<=720]/bv*+ba/b"
        );
        assert_eq!(
            selector_of(3),
            "bv*[height<=480]+ba/b[height<=480]/bv*+ba/b"
        );
        assert_eq!(
            selector_of(4),
            "bv*[height<=360]+ba/b[height<=360]/bv*+ba/b"
        );
        assert_eq!(selector_of(99), "bv*+ba/b", "out of range: the best");
    }

    /// yt-dlp's flat listing (trimmed from a real one): each entry's address, title,
    /// thumbnail and length in seconds, written as a clips page writes them.
    #[test]
    fn flat_listing_parses_to_clips() {
        let json = r#"{"id":"shroud","_type":"playlist","entries":[
            {"_type":"url_transparent","url":"https://www.twitch.tv/shroud/clip/AgreeableOnerousButterCurseLit-y2omuy9MyuHi7q6e","title":"shroud nerfed","thumbnail":"https://static-cdn.jtvnw.net/x/thumb-1920x1080.jpg","duration":24.0,"view_count":3347},
            {"_type":"url_transparent","webpage_url":"https://www.twitch.tv/shroud/clip/Bright-2","title":"","thumbnail":null,"duration":3661.5},
            {"_type":"url_transparent","url":"https://www.twitch.tv/shroud/clip/AgreeableOnerousButterCurseLit-y2omuy9MyuHi7q6e","title":"again"}
        ]}"#;
        assert_eq!(
            parse_entries(json).unwrap(),
            [
                aio_ipc::TwitchClip {
                    url: "https://www.twitch.tv/shroud/clip/AgreeableOnerousButterCurseLit-y2omuy9MyuHi7q6e".into(),
                    title: Some("shroud nerfed".into()),
                    thumb: Some("https://static-cdn.jtvnw.net/x/thumb-1920x1080.jpg".into()),
                    duration: Some("0:24".into()),
                },
                aio_ipc::TwitchClip {
                    url: "https://www.twitch.tv/shroud/clip/Bright-2".into(),
                    title: None,
                    thumb: None,
                    duration: Some("1:01:02".into()),
                },
            ]
        );
        assert!(parse_entries("{}").is_err());
        assert!(parse_entries("not json").is_err());
    }

    #[test]
    fn typed_names_become_clips_pages() {
        let page = Some("https://www.twitch.tv/shroud/clips".to_string());
        assert_eq!(clips_page_url("shroud"), page);
        assert_eq!(clips_page_url("@Shroud"), page);
        assert_eq!(
            clips_page_url("https://www.twitch.tv/someone/clips?range=7d"),
            Some("https://www.twitch.tv/someone/clips".into())
        );
        assert_eq!(
            clips_page_url("https://www.twitch.tv/someone/clip/SomeSlug-x"),
            Some("https://www.twitch.tv/someone/clips".into())
        );
        assert_eq!(
            clips_page_url("twitch.tv/someone"),
            None,
            "a bare host is not a name"
        );
        assert_eq!(clips_page_url(""), None);
        assert_eq!(clips_page_url("not a name!"), None);
        assert_eq!(clips_page_url("https://example.com/shroud/clips"), None);
    }

    #[test]
    fn filters_are_top_7d_30d_all() {
        assert_eq!(period_of(0), "7d");
        assert_eq!(period_of(1), "30d");
        assert_eq!(period_of(2), "all");
        assert_eq!(period_of(99), "7d", "out of range: the default");
        assert_eq!(
            clips_page_url_for("shroud", 2).as_deref(),
            Some("https://www.twitch.tv/shroud/clips?range=all")
        );
        assert_eq!(
            clips_page_url_for("https://www.twitch.tv/shroud/clips?range=7d", 1).as_deref(),
            Some("https://www.twitch.tv/shroud/clips?range=30d")
        );
    }

    #[test]
    fn clip_parts_reads_channel_and_slug() {
        assert_eq!(
            clip_parts("https://www.twitch.tv/someone/clip/AbundantClip-abc"),
            ("someone".into(), "AbundantClip-abc".into())
        );
        assert_eq!(
            clip_parts("https://clips.twitch.tv/AbundantClip"),
            ("".into(), "AbundantClip".into())
        );
    }
}
