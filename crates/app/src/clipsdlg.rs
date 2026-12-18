//! The Twitch clips window (from the extension popup, on a channel's clips page): the
//! clips that page lists, with their thumbnails, ticked ones downloaded as videos (yt-dlp,
//! like a picked quality). The thumbnails are fetched as the browser fetched them (its
//! referrer and user agent, our own network settings) and decoded here, one texture each.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::{Pos2, Rect, Ui, vec2};

use crate::dialogs::{Outcome, window_resizable};
use crate::winui::{self, ButtonKind, r, text};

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

/// The clips window: the clips, their thumbnails in flight, the window's remembered size.
pub struct ClipsDialog {
    rows: Vec<Row>,
    /// Fetched thumbnails by row, arriving one by one from the fetch task.
    fetched: Arc<Mutex<HashMap<usize, Arc<Vec<u8>>>>>,
    /// The fetch task is done (rows it couldn't fetch will never land).
    fetch_done: Arc<AtomicBool>,
    /// The browser's request context (referrer, cookies): each clip's download carries it.
    context: aio_ipc::Command,
    /// The chosen quality's place in [`QUALITIES`] (remembered in settings).
    quality: usize,
    client: [f32; 2],
}

impl ClipsDialog {
    pub fn new(
        clips: Vec<aio_ipc::TwitchClip>,
        context: &aio_ipc::Command,
        quality: usize,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Self {
        let rows: Vec<Row> = clips
            .into_iter()
            .map(|clip| {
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
            })
            .collect();
        let fetched: Arc<Mutex<HashMap<usize, Arc<Vec<u8>>>>> = Default::default();
        let fetch_done = Arc::new(AtomicBool::new(false));
        // The thumbnails, fetched in the page's order (the window fills in as they land).
        let wanted: Vec<(usize, String)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.clip.thumb.clone().map(|u| (i, u)))
            .collect();
        let any_thumbs = !wanted.is_empty();
        if any_thumbs {
            let (out, ctx2, done) = (fetched.clone(), ctx.clone(), fetch_done.clone());
            let (referer, ua) = (
                context
                    .referer
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| context.page_url.clone()),
                context
                    .user_agent
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| THUMB_UA.into()),
            );
            let net = crate::settings::own_net();
            rt.spawn(async move {
                for (i, url) in wanted {
                    if let Ok(bytes) = fetch_thumb(&url, referer.as_deref(), &ua, &net).await {
                        out.lock().unwrap().insert(i, Arc::new(bytes));
                        ctx2.request_repaint();
                    }
                }
                done.store(true, Ordering::Relaxed);
                ctx2.request_repaint();
            });
        }
        if !any_thumbs {
            fetch_done.store(true, Ordering::Relaxed);
        }
        ClipsDialog {
            rows,
            fetched,
            fetch_done,
            context: context.clone(),
            quality: quality.min(QUALITIES.len() - 1),
            client: [660.0, 540.0],
        }
    }

    /// Fetching still going (a thumbnail not yet tried): keep repainting.
    fn busy(&self) -> bool {
        self.rows.iter().any(|r| !r.tried && r.clip.thumb.is_some())
    }

    /// The thumbnails that landed since: decoded (small, on this thread) into textures.
    fn take_thumbs(&mut self, ctx: &egui::Context) {
        let landed: HashMap<usize, Arc<Vec<u8>>> =
            std::mem::take(&mut *self.fetched.lock().unwrap());
        for (i, bytes) in landed {
            if let Some(row) = self.rows.get_mut(i) {
                row.texture = thumb_texture(ctx, i, &bytes);
                row.tried = true;
            }
        }
        // Rows whose fetch failed never land: once the task is done, give up on them so
        // the window settles (their box stays empty).
        if self.fetch_done.load(Ordering::Relaxed) {
            for row in &mut self.rows {
                row.tried = true;
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
    ) -> Outcome<(Vec<aio_ipc::TwitchClip>, aio_ipc::Command, usize)> {
        self.take_thumbs(ctx);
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
        let head = crate::i18n::fmt(
            // i18n: the Twitch clips window's header: how many clips the page lists
            crate::i18n::t("{n} clips on this page"),
            &[("n", &self.rows.len().to_string())],
        );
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
        egui::ScrollArea::vertical()
            .id_salt("twitch-clips-scroll")
            .max_height(list_h)
            .show(&mut child, |ui| {
                let last = self.rows.len().saturating_sub(1);
                for (i, row) in self.rows.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut row.checked, "");
                        thumb_box(ui, row.texture.as_ref());
                        ui.vertical(|ui| {
                            ui.label(&row.shown_title);
                            let mut meta: Vec<String> = Vec::new();
                            if !row.channel.is_empty() {
                                meta.push(row.channel.clone());
                            }
                            if let Some(d) = &row.clip.duration {
                                meta.push(d.clone());
                            }
                            if !meta.is_empty() {
                                ui.label(
                                    egui::RichText::new(meta.join(" · ")).color(winui::MUTED()),
                                );
                            }
                        });
                    });
                    if i != last {
                        ui.separator();
                    }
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
