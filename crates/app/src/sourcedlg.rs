//! Add Mega and Add Telegram (ours, from soleki's Download Manager's dm-mega / dm-telegram,
//! MIT): paste a link, look its files up (MEGA's API, or tdln's export of the post), choose
//! which and where, then Download Now / Later — the Add torrent dialog's shape (torrentdlg.rs),
//! with the same async look-up slot and file list.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{Pos2, Rect, Ui, pos2, vec2};

use crate::dialogs::{Outcome, window};
use crate::model::category_folder;
use crate::winui::{self, ButtonKind, fill_l as fill, r, text};

const ROW: f32 = 17.0;

crate::theme::themed! {
    // The lists' header colour (winui::LIST_HEADER).
    LIST_HEAD => header;
    LIST_LINE => table_line;
}

/// A look-up's answer slot: the files, or (what went wrong, whether tdln sign-in is the fix).
type Slot<T> = Arc<Mutex<Option<Result<T, (String, bool)>>>>;

// ---- the file list both dialogs share -----------------------------------------------------

/// The resolved files: a checkbox, the type icon, name and size per row, scrolled.
/// A row's priority arrow: single chevron up (one step) or double (to the top). The
/// chosen order is the download order (Telegram's tdln runs one at a time in it).
#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveDir {
    UpOne,
    ToTop,
}

/// The priority arrows' width at a row's right edge (two 19 px halves).
const ARROW_W: f32 = 38.0;

struct LinkList {
    names: Vec<String>,
    /// `None` when the source does not say the size (tdln's export has none for photos).
    sizes: Vec<Option<u64>>,
    chosen: Vec<bool>,
    /// Each row's index into the dialog's resolved files, in the rows' current order:
    /// the priority arrows reorder this with the rows.
    ids: Vec<usize>,
    rows: winui::RowList,
}

impl LinkList {
    fn new(items: Vec<(String, Option<u64>)>) -> Self {
        let (names, sizes): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        let chosen = vec![true; names.len()];
        let ids: Vec<usize> = (0..names.len()).collect();
        LinkList {
            names,
            sizes,
            chosen,
            ids,
            rows: Default::default(),
        }
    }

    /// Move row `k` up one place, or to the top; returns its new row. The name, size,
    /// tick and file index move with it.
    fn move_row(&mut self, k: usize, dir: MoveDir) -> usize {
        if k == 0 {
            return 0;
        }
        let at = match dir {
            MoveDir::UpOne => k - 1,
            MoveDir::ToTop => 0,
        };
        let (name, size, chosen, id) = (
            self.names.remove(k),
            self.sizes.remove(k),
            self.chosen.remove(k),
            self.ids.remove(k),
        );
        self.names.insert(at, name);
        self.sizes.insert(at, size);
        self.chosen.insert(at, chosen);
        self.ids.insert(at, id);
        at
    }

    /// (Chosen count, their total size when every chosen size is known.)
    fn selection(&self) -> (usize, Option<u64>) {
        let mut total = Some(0u64);
        let mut count = 0;
        for (c, s) in self.chosen.iter().zip(&self.sizes) {
            if *c {
                count += 1;
                total = total.zip(*s).map(|(a, b)| a + b);
            }
        }
        (count, total)
    }

    fn select_all(&mut self, on: bool) {
        self.chosen.iter_mut().for_each(|c| *c = on);
    }

    /// The list box at `rect`, with its Name/Size head. `busy`: a spinner; `note`: the
    /// centred hint while nothing is loaded yet.
    fn show(&mut self, ui: &mut Ui, list: Rect, id: &'static str, note: &str, busy: bool) {
        let p = ui.painter().clone();
        winui::solid(&p, list, winui::FIELD_EDGE());
        let list = winui::rect(list);
        let inner = list.shrink(1.0);
        p.rect_filled(winui::rect(inner), 0.0, winui::FIELD());
        let head = Rect::from_min_size(inner.min, vec2(inner.width(), 20.0));
        p.rect_filled(winui::rect(head), 0.0, LIST_HEAD());
        fill(
            &p,
            head.left(),
            head.bottom() - 1.0,
            head.right() - 1.0,
            head.bottom() - 1.0,
            LIST_LINE(),
        );
        text(
            &p,
            head.left() + 25.0,
            head.top() + 14.0,
            // i18n: column title: file name
            crate::i18n::t("Name"),
            winui::TEXT(),
        );
        // The Size header sits directly above the rows' sizes: right-aligned with them,
        // just left of where the priority arrows are.
        winui::text_right(
            &p,
            head.right() - ARROW_W - 8.0,
            head.top() + 14.0,
            // i18n: column title: file size
            crate::i18n::t("Size"),
            winui::TEXT(),
        );
        let body = Rect::from_min_max(pos2(inner.left(), head.bottom()), inner.max);
        if busy {
            let c = body.center();
            crate::torrentdlg::spinner(ui, pos2(c.x, c.y - 14.0), 12.0);
            let w = winui::text_width(&p, note);
            text(&p, c.x - w / 2.0, c.y + 22.0, note, winui::MUTED());
            return;
        }
        if self.names.is_empty() {
            let w = winui::text_width(&p, note);
            text(
                &p,
                body.center().x - w / 2.0,
                body.center().y + 4.0,
                note,
                winui::MUTED(),
            );
            return;
        }
        self.rows.name = crate::i18n::t("Files");
        let (names, sizes, chosen) = (&self.names, &self.sizes, &self.chosen);
        let mut toggle = None;
        let mut arrow: Option<(usize, MoveDir)> = None;
        let page = (((body.height() - 2.0) / ROW).floor() as usize).max(1);
        let ev = winui::row_list(
            ui,
            id,
            winui::rect(body.expand(1.0)),
            names.len(),
            ROW,
            &mut self.rows,
            |ui, clip, k, row, look| {
                let glyph = pos2(row.left() + 6.0, row.top() + 2.0);
                let mut on = chosen[k];
                let size = sizes[k].map_or_else(|| "—".to_owned(), crate::dialogs::dialog_size);
                look.name = format!("{}, {size}", names[k]);
                if winui::row_check(ui, clip, glyph, &mut on, &names[k], (id, k)) {
                    toggle = Some(k);
                }
                crate::fileicons::paint_at(
                    ui,
                    clip,
                    crate::fileicons::Kind::File(&names[k]),
                    pos2(glyph.x + 19.0, row.top() + (ROW - 16.0) / 2.0),
                    16.0,
                );
                let left = glyph.x + 19.0 + crate::fileicons::INDENT;
                let size_w = winui::text_width(clip, &size);
                // The size is right-aligned just left of the priority arrows, under
                // the Size header; the name gives way to it when the row is narrow.
                let max = row.right() - ARROW_W - 8.0 - size_w - 12.0;
                winui::fit(
                    ui,
                    clip,
                    left,
                    row.top() + 12.0,
                    &crate::i18n::isolate(&names[k]),
                    look.ink,
                    max,
                    (id, k),
                );
                winui::text_right(
                    clip,
                    row.right() - ARROW_W - 8.0,
                    row.top() + 12.0,
                    &size,
                    look.ink,
                );
                // Priority arrows at the row's right edge: a single up chevron (move one
                // step up) and a double one (move to the top).
                let hot = ui.rect_contains_pointer(winui::rect(row));
                let ink = if look.selected {
                    winui::SELECTION_TEXT()
                } else if hot {
                    winui::TEXT()
                } else {
                    winui::TEXT().gamma_multiply(0.45)
                };
                let cy = row.center().y;
                let chev = |cx: f32, dy: f32| {
                    let a = pos2(winui::mx(cx - 4.5), cy + dy + 3.0);
                    let b = pos2(winui::mx(cx), cy + dy - 2.5);
                    let c = pos2(winui::mx(cx + 4.5), cy + dy + 3.0);
                    clip.add(egui::Shape::line_segment(
                        [a, b],
                        egui::Stroke::new(1.6, ink),
                    ));
                    clip.add(egui::Shape::line_segment(
                        [b, c],
                        egui::Stroke::new(1.6, ink),
                    ));
                };
                chev(row.right() - 28.5, 0.0);
                chev(row.right() - 9.5, -2.5);
                chev(row.right() - 9.5, 2.5);
                for (j, dir) in [(0, MoveDir::UpOne), (1, MoveDir::ToTop)] {
                    let btn = Rect::from_min_max(
                        pos2(row.right() - ARROW_W + 19.0 * j as f32, row.top()),
                        pos2(
                            row.right() - ARROW_W + 19.0 * (j as f32 + 1.0),
                            row.bottom(),
                        ),
                    );
                    let resp = ui.interact(
                        winui::rect(btn),
                        egui::Id::unique((id, k, j)),
                        egui::Sense::click(),
                    );
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        arrow = Some((k, dir));
                    }
                }
            },
        );
        if let Some(k) = toggle.or(ev.double_clicked).or(ev.space) {
            self.chosen[k] = !self.chosen[k];
        }
        if let Some((k, dir)) = arrow {
            let at = self.move_row(k, dir);
            self.rows.selected = Some(at);
            self.rows.show_row(at, page);
        }
    }
}

// ---- shared chrome: link field, status, folder, buttons -----------------------------------

struct Chrome {
    source: String,
    folder: String,
    started: Option<Instant>,
    error: Option<String>,
    focused: bool,
    start_now: Option<bool>,
    asking: Option<(crate::dialogs::CreateFolder, ())>,
}

impl Chrome {
    fn new(source: String, downloads: PathBuf, category_dirs: Vec<(String, String)>) -> Self {
        let folder = category_folder(crate::model::Category::General, &downloads, &category_dirs);
        Chrome {
            source,
            folder: folder.display().to_string(),
            started: None,
            error: None,
            focused: false,
            start_now: None,
            asking: None,
        }
    }

    fn kind(on: bool, default: bool) -> ButtonKind {
        match (on, default) {
            (false, _) => ButtonKind::Disabled,
            (true, true) => ButtonKind::Default,
            (true, false) => ButtonKind::Normal,
        }
    }

    /// The link field and its Look up button (Stop while looking). Returns the button's click;
    /// Enter in the field clicks it too, as Add torrent's does.
    fn link_row(&mut self, ui: &mut Ui, o: Pos2, label: &str, busy: bool, has: bool) -> bool {
        let p = ui.painter().clone();
        let folder_label = crate::i18n::t("Save to");
        let fx = winui::label_column(&p, 11.0, &[label, folder_label], 70.0);
        text(&p, o.x + 11.0, o.y + 23.0, label, winui::TEXT());
        let edit = winui::edit(
            ui,
            r(o, fx, 9.0, 480.0 - fx, 21.0),
            &mut self.source,
            !busy,
            false,
        );
        if !self.focused {
            edit.request_focus();
            self.focused = true;
        }
        let can_look = !busy && !self.source.trim().is_empty();
        winui::button(
            ui,
            r(o, 486.0, 9.0, 103.0, 21.0),
            if busy {
                // i18n: button: stop looking the link up
                crate::i18n::mark("Stop")
            } else {
                crate::i18n::mark("Look up")
            },
            Self::kind(can_look || busy, !has),
            false,
            None,
        )
        .clicked()
            || (edit.has_focus()
                && can_look
                && winui::enter_pressed(ui)
                && winui::take_key(ui, egui::Key::Enter))
    }

    /// Folder row with its browse button; returns the label column (`fx`) for alignments.
    fn folder_row(&mut self, ui: &mut Ui, o: Pos2, fx: f32, pick_id: &'static str) {
        let p = ui.painter().clone();
        text(
            &p,
            o.x + 11.0,
            o.y + 305.0,
            crate::i18n::t("Save to"),
            winui::TEXT(),
        );
        winui::edit(
            ui,
            r(o, fx, 291.0, 561.0 - fx, 21.0),
            &mut self.folder,
            true,
            false,
        );
        if winui::button(
            ui,
            r(o, 567.0, 291.0, 22.0, 21.0),
            "...",
            ButtonKind::Normal,
            false,
            None,
        )
        .clicked()
        {
            let from = self.folder.clone();
            winui::start_pick(ui.ctx(), pick_id, move || {
                rfd::FileDialog::new().set_directory(from).pick_folder()
            });
        }
        if let Some(d) = winui::picked(ui.ctx(), pick_id) {
            self.folder = d.display().to_string();
        }
    }

    /// Select all / none and the chosen count, as Add torrent's.
    fn select_row(&mut self, ui: &mut Ui, o: Pos2, list: &mut LinkList, has: bool) {
        let p = ui.painter().clone();
        let [all_at, none_at] = winui::buttons_from_left(
            &p,
            11.0,
            6.0,
            &[("Select all", 90.0), ("Select none", 90.0)],
            160.0,
        )[..] else {
            unreachable!("two buttons")
        };
        if winui::button(
            ui,
            r(o, all_at.0, 262.0, all_at.1, 21.0),
            "Select all",
            Self::kind(has, false),
            false,
            None,
        )
        .clicked()
        {
            list.select_all(true);
        }
        if winui::button(
            ui,
            r(o, none_at.0, 262.0, none_at.1, 21.0),
            "Select none",
            Self::kind(has, false),
            false,
            None,
        )
        .clicked()
        {
            list.select_all(false);
        }
        if has {
            let (count, bytes) = list.selection();
            let files = crate::i18n::tn(count as u64, "{n} file", "{n} files");
            let text = match bytes {
                Some(bytes) => crate::i18n::fmt(
                    // i18n: the files chosen: {files} = "3 files", {size} = their total size
                    crate::i18n::t("Selected: {files}, {size}"),
                    &[
                        ("files", &files),
                        ("size", &crate::dialogs::dialog_size(bytes)),
                    ],
                ),
                // i18n: the files chosen, their sizes unknown (tdln's export has none)
                None => crate::i18n::fmt(
                    crate::i18n::t("Selected: {files} · size unknown"),
                    &[("files", &files)],
                ),
            };
            winui::text_right(&p, o.x + 589.0, o.y + 277.0, &text, winui::TEXT());
        }
    }

    /// Download Now / Later / Cancel. `Open` while nothing was clicked.
    fn bottom_row(&mut self, ui: &mut Ui, o: Pos2, ready: bool) -> Outcome<()> {
        let p = ui.painter().clone();
        let [now_at, later_at, cancel_at] = winui::buttons_to_right(
            &p,
            589.0,
            6.0,
            &[("Download Now", 105.0), ("Later", 91.0), ("Cancel", 91.0)],
            160.0,
        )[..] else {
            unreachable!("three buttons")
        };
        let now = winui::button(
            ui,
            r(o, now_at.0, 358.0, now_at.1, 21.0),
            "Download Now",
            Self::kind(ready, true),
            false,
            None,
        )
        .clicked()
            || (ready && winui::enter_pressed(ui));
        let later = winui::button(
            ui,
            r(o, later_at.0, 358.0, later_at.1, 21.0),
            // i18n: button: add it now, start downloading later
            "Later",
            Self::kind(ready, false),
            false,
            None,
        )
        .clicked();
        let cancel = winui::button(
            ui,
            r(o, cancel_at.0, 358.0, cancel_at.1, 21.0),
            "Cancel",
            ButtonKind::Normal,
            false,
            None,
        )
        .clicked();
        if cancel || winui::escape_pressed(ui) {
            return Outcome::Closed;
        }
        if ready && (now || later) {
            self.start_now = Some(now);
            return Outcome::Done(());
        }
        Outcome::Open
    }

    fn ready(&self, chosen: usize, busy: bool) -> bool {
        chosen > 0 && !self.folder.trim().is_empty() && !busy
    }

    fn folder_path(&self) -> PathBuf {
        crate::dialogs::resolve_path(&self.folder)
    }
}

// ---- Add Mega -----------------------------------------------------------------------------

/// What Download Now / Later adds: the chosen MEGA files and where.
pub struct MegaAdd {
    pub files: Vec<aio_mega::MegaFile>,
    pub dir: PathBuf,
    pub start_now: bool,
    /// The link as entered (the items' address).
    pub source: String,
}

pub struct MegaDialog {
    chrome: Chrome,
    slot: Option<Slot<Vec<aio_mega::MegaFile>>>,
    task: Option<tokio::task::JoinHandle<()>>,
    files: Vec<aio_mega::MegaFile>,
    list: LinkList,
}

impl MegaDialog {
    pub fn new(
        downloads: PathBuf,
        category_dirs: Vec<(String, String)>,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Self {
        let source = crate::clipboard_text()
            .filter(|t| t.contains("mega.nz"))
            .map(|t| t.trim().to_owned())
            .unwrap_or_default();
        let chrome = Chrome::new(source.clone(), downloads, category_dirs);
        let mut d = MegaDialog {
            chrome,
            slot: None,
            task: None,
            files: Vec::new(),
            list: LinkList::new(vec![]),
        };
        if !source.is_empty() {
            d.look_up(rt, ctx);
        }
        d
    }

    fn look_up(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let text = self.chrome.source.trim().to_owned();
        let slot: Slot<Vec<aio_mega::MegaFile>> = Arc::new(Mutex::new(None));
        let (out, ctx2) = (slot.clone(), ctx.clone());
        let task = rt.spawn(async move {
            let res = aio_mega::MegaDownloader::new()
                .get_public_link_info(&text)
                .await
                .map(|files| {
                    files
                        .into_iter()
                        .filter(|f| !f.is_folder)
                        .collect::<Vec<_>>()
                })
                .map_err(|e| (e.to_string(), false));
            let res = match res {
                Ok(files) if files.is_empty() => Err((
                    crate::i18n::t("No files in this MEGA link").to_owned(),
                    false,
                )),
                other => other,
            };
            *out.lock().unwrap() = Some(res);
            ctx2.request_repaint();
        });
        self.slot = Some(slot);
        self.task = Some(task);
        self.chrome.started = Some(Instant::now());
        self.chrome.error = None;
        self.files.clear();
        self.list = LinkList::new(vec![]);
    }

    fn stop_task(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, rt: &tokio::runtime::Handle) -> Outcome<MegaAdd> {
        if let Some(res) = self.slot.as_ref().and_then(|s| s.lock().unwrap().take()) {
            self.slot = None;
            self.chrome.started = None;
            match res {
                Ok(files) => {
                    self.list = LinkList::new(
                        files
                            .iter()
                            .map(|f| (f.path.clone(), Some(f.size)))
                            .collect(),
                    );
                    self.files = files;
                }
                Err((e, _)) => self.chrome.error = Some(e),
            }
        }
        let out = window(
            ctx,
            "add-mega",
            "Add Mega",
            [600.0, 400.0],
            false,
            winui::BG(),
            |ui, o| self.body(ui, o, rt),
        );
        let folder = self.chrome.folder_path();
        let out = crate::dialogs::ensure_folder(ctx, &mut self.chrome.asking, out, &folder);
        match out {
            Outcome::Open => Outcome::Open,
            Outcome::Closed => {
                self.stop_task();
                Outcome::Closed
            }
            Outcome::Done(()) => {
                // In the rows' (priority) order, through the list's file indexes.
                let files = self
                    .list
                    .ids
                    .iter()
                    .zip(&self.list.chosen)
                    .filter(|(_, c)| **c)
                    .map(|(i, _)| self.files[*i].clone())
                    .collect();
                Outcome::Done(MegaAdd {
                    files,
                    dir: folder,
                    start_now: self.chrome.start_now.unwrap_or(true),
                    source: self.chrome.source.clone(),
                })
            }
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2, rt: &tokio::runtime::Handle) -> Outcome<()> {
        let p = ui.painter().clone();
        let busy = self.slot.is_some();
        let has = !self.files.is_empty();
        // i18n: noun: label before the MEGA link field
        let label = crate::i18n::t("MEGA link");
        if self.chrome.link_row(ui, o, label, busy, has) {
            if busy {
                self.stop_task();
                self.slot = None;
                self.chrome.started = None;
            } else {
                self.look_up(rt, ui.ctx());
            }
        }
        let line = o.y + 50.0;
        if busy {
            crate::torrentdlg::spinner(ui, pos2(o.x + 18.0, line - 4.0), 6.0);
            text(
                &p,
                o.x + 31.0,
                line,
                // i18n: while a MEGA link's file list is fetched
                crate::i18n::t("Getting the link info..."),
                winui::TEXT(),
            );
        } else if let Some(e) = &self.chrome.error {
            let (rect, cut) = winui::text_fit(&p, o.x + 11.0, line, e, winui::ERROR(), o.x + 589.0);
            if cut {
                winui::full_on_hover(ui, rect, "mega-error", e);
            }
        } else if has {
            let total: u64 = self.files.iter().map(|f| f.size).sum();
            let name = if self.files.len() == 1 {
                self.files[0].name.as_str()
            } else {
                // i18n: a MEGA folder link (several files)
                crate::i18n::mark("MEGA folder")
            };
            let summary = crate::i18n::fmt(
                // i18n: {name} = the file or folder, {files} = "3 files", {size} = the total size
                crate::i18n::t("{name}  ({files}, {size})"),
                &[
                    ("name", &crate::i18n::isolate(name)),
                    (
                        "files",
                        &crate::i18n::tn(self.files.len() as u64, "{n} file", "{n} files"),
                    ),
                    ("size", &crate::dialogs::dialog_size(total)),
                ],
            );
            let kind = if self.files.len() > 1 {
                crate::fileicons::Kind::Folder
            } else {
                crate::fileicons::Kind::File(name)
            };
            crate::fileicons::paint_at(ui, &p, kind, pos2(o.x + 11.0, line - 12.0), 16.0);
            let x = o.x + 11.0 + crate::fileicons::INDENT;
            let (rect, cut) = winui::text_fit(&p, x, line, &summary, winui::TEXT(), o.x + 589.0);
            if cut {
                winui::full_on_hover(ui, rect, "mega-name", &summary);
            }
        }
        self.list.show(
            ui,
            r(o, 11.0, 58.0, 578.0, 196.0),
            "mega-files",
            if busy {
                // i18n: while a MEGA link's file list is fetched
                crate::i18n::t("Getting the link info...")
            } else {
                // i18n: "Look up" is the button that reads the link: use its translation
                crate::i18n::t("Paste a MEGA link, then Look up.")
            },
            busy,
        );
        self.chrome.select_row(ui, o, &mut self.list, has);
        let fx = winui::label_column(&p, 11.0, &[label, crate::i18n::t("Save to")], 70.0);
        self.chrome.folder_row(ui, o, fx, "mega-folder");
        let (count, _) = self.list.selection();
        let ready = self.chrome.ready(count, busy);
        self.chrome.bottom_row(ui, o, ready)
    }
}

// ---- Add Telegram --------------------------------------------------------------------------

/// What Download Now / Later adds: the chosen Telegram media and where.
pub struct TelegramAdd {
    pub media: Vec<aio_telegram::TelegramMediaFile>,
    pub dir: PathBuf,
    pub start_now: bool,
}

pub struct TelegramDialog {
    chrome: Chrome,
    slot: Option<Slot<Vec<aio_telegram::TelegramMediaFile>>>,
    task: Option<tokio::task::JoinHandle<()>>,
    media: Vec<aio_telegram::TelegramMediaFile>,
    list: LinkList,
    namespace: String,
    tdln: Option<PathBuf>,
    tdln_error: Option<String>,
    auth: bool,
    note: Option<String>,
    /// The link was edited after opening (pasted): a valid post link then resolves
    /// and downloads at once, all files, instead of waiting for Download Now.
    auto_armed: bool,
    /// The link text the current/last look-up was for.
    looked_for: Option<String>,
}

/// tdln's own namespace for a setting left empty: `default` (new_with_namespace agrees).
fn telegram_ns(raw: &str) -> String {
    let ns = raw.trim();
    if ns.is_empty() {
        "default".to_owned()
    } else {
        ns.to_owned()
    }
}

impl TelegramDialog {
    pub fn new(
        downloads: PathBuf,
        category_dirs: Vec<(String, String)>,
        namespace: String,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Self {
        let source = crate::clipboard_text()
            .filter(|t| t.contains("t.me/") || t.contains("telegram.me/"))
            .map(|t| t.trim().to_owned())
            .unwrap_or_default();
        let chrome = Chrome::new(source.clone(), downloads, category_dirs);
        let (tdln, tdln_error) =
            match aio_telegram::TelegramDownloader::new_with_namespace(namespace.clone()) {
                Ok(d) => (Some(d.tdln_path().to_path_buf()), None),
                Err(e) => (None, Some(e.to_string())),
            };
        let mut d = TelegramDialog {
            chrome,
            slot: None,
            task: None,
            media: Vec::new(),
            list: LinkList::new(vec![]),
            namespace,
            tdln,
            tdln_error,
            auth: false,
            note: None,
            auto_armed: false,
            looked_for: None,
        };
        if !source.is_empty() {
            d.look_up(rt, ctx);
        }
        d
    }

    fn look_up(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        if let Some(e) = &self.tdln_error {
            self.chrome.error = Some(e.clone());
            self.auth = false;
            return;
        }
        let text = self.chrome.source.trim().to_owned();
        self.looked_for = Some(text.clone());
        let ns = telegram_ns(&self.namespace);
        let slot: Slot<Vec<aio_telegram::TelegramMediaFile>> = Arc::new(Mutex::new(None));
        let (out, ctx2) = (slot.clone(), ctx.clone());
        let task = rt.spawn(async move {
            let signed_out = || {
                (
                    crate::i18n::t(
                        "Telegram is not signed in in tdln. Log in, then look up again.",
                    )
                    .to_owned(),
                    true,
                )
            };
            let res: Result<Vec<aio_telegram::TelegramMediaFile>, (String, bool)> = async {
                let downloader = aio_telegram::TelegramDownloader::new_with_namespace(ns.clone())
                    .map_err(|e| (e.to_string(), false))?;
                let signed_in = downloader.account_list().await.map(|v| {
                    v.as_array().is_some_and(|items| {
                        items.iter().any(|i| {
                            i.get("namespace").and_then(|x| x.as_str()) == Some(ns.as_str())
                        })
                    })
                });
                if !matches!(signed_in, Ok(true)) {
                    return Err(signed_out());
                }
                let mut media = downloader
                    .extract_media_from_url(&text)
                    .await
                    .map_err(|e| {
                        let msg = e.to_string();
                        let low = msg.to_lowercase();
                        let auth = matches!(e, aio_telegram::TelegramError::AuthRequired(_))
                            || low.contains("not logged")
                            || low.contains("unauthorized")
                            || low.contains("auth");
                        if auth { signed_out() } else { (msg, false) }
                    })?;
                // tdln's export has no photo sizes: ask its serve index for the ones
                // it doesn't know (best effort: unknown stays unknown).
                if media.iter().any(|m| m.file_size <= 0) {
                    let urls: Vec<String> = media
                        .iter()
                        .filter_map(|m| m.download_url.clone())
                        .collect();
                    if let Ok(sizes) = downloader.probe_sizes(&urls).await {
                        for m in &mut media {
                            if let Some(sz) = sizes.get(&m.id) {
                                m.file_size = *sz as i64;
                            }
                        }
                    }
                }
                Ok(media)
            }
            .await;
            *out.lock().unwrap() = Some(res);
            ctx2.request_repaint();
        });
        self.slot = Some(slot);
        self.task = Some(task);
        self.chrome.started = Some(Instant::now());
        self.chrome.error = None;
        self.auth = false;
        self.note = None;
        self.media.clear();
        self.list = LinkList::new(vec![]);
    }

    fn stop_task(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }

    /// `tdln -n <namespace> login` in its own console window, where the sign-in prompts
    /// (phone, code, QR) are answered by hand.
    fn spawn_login(&mut self) {
        let Some(tdln) = &self.tdln else { return };
        let mut cmd = std::process::Command::new(tdln);
        cmd.args(["-n", &telegram_ns(&self.namespace), "login"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0000_0010); // CREATE_NEW_CONSOLE
        }
        if cmd.spawn().is_ok() {
            self.note = Some(
                crate::i18n::t("Complete the sign-in in the tdln window, then look up again.")
                    .to_owned(),
            );
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        rt: &tokio::runtime::Handle,
    ) -> Outcome<TelegramAdd> {
        if let Some(res) = self.slot.as_ref().and_then(|s| s.lock().unwrap().take()) {
            self.slot = None;
            self.chrome.started = None;
            match res {
                Ok(media) => {
                    self.list = LinkList::new(
                        media
                            .iter()
                            .map(|m| {
                                (
                                    m.file_name.clone(),
                                    (m.file_size > 0).then_some(m.file_size as u64),
                                )
                            })
                            .collect(),
                    );
                    self.media = media;
                }
                Err((e, auth)) => {
                    self.chrome.error = Some(e);
                    self.auth = auth;
                }
            }
            // A link pasted after opening: download it at once, every file (its sizes
            // then show in the list from tdln's task rows as it works).
            if self.auto_armed
                && !self.media.is_empty()
                && self.looked_for.as_deref() == Some(self.chrome.source.trim())
            {
                let media = self
                    .media
                    .iter()
                    .map(|m| {
                        let mut m = m.clone();
                        m.selected = true;
                        m
                    })
                    .collect();
                return Outcome::Done(TelegramAdd {
                    media,
                    dir: self.chrome.folder_path(),
                    start_now: true,
                });
            }
        }
        let out = window(
            ctx,
            "add-telegram",
            "Add Telegram",
            [600.0, 400.0],
            false,
            winui::BG(),
            |ui, o| self.body(ui, o, rt),
        );
        let folder = self.chrome.folder_path();
        let out = crate::dialogs::ensure_folder(ctx, &mut self.chrome.asking, out, &folder);
        match out {
            Outcome::Open => Outcome::Open,
            Outcome::Closed => {
                self.stop_task();
                Outcome::Closed
            }
            Outcome::Done(()) => {
                // In the rows' (priority) order, through the list's file indexes.
                let media = self
                    .list
                    .ids
                    .iter()
                    .zip(&self.list.chosen)
                    .filter(|(_, c)| **c)
                    .map(|(i, _)| {
                        let mut m = self.media[*i].clone();
                        m.selected = true;
                        m
                    })
                    .collect();
                Outcome::Done(TelegramAdd {
                    media,
                    dir: folder,
                    start_now: self.chrome.start_now.unwrap_or(true),
                })
            }
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2, rt: &tokio::runtime::Handle) -> Outcome<()> {
        let p = ui.painter().clone();
        let busy = self.slot.is_some();
        let has = !self.media.is_empty();
        // i18n: noun: label before the Telegram post link field
        let label = crate::i18n::t("Telegram link");
        let before = self.chrome.source.clone();
        if self.chrome.link_row(ui, o, label, busy, has) {
            if busy {
                self.stop_task();
                self.slot = None;
                self.chrome.started = None;
            } else {
                self.look_up(rt, ui.ctx());
            }
        }
        if self.chrome.source != before {
            self.auto_armed = true;
        }
        // A pasted/edited valid post link resolves at once (its answer then downloads
        // at once in `show`); the clipboard link the dialog opened with does not arm
        // this — it only pre-fills and resolves, as before.
        if self.auto_armed && self.slot.is_none() {
            let text = self.chrome.source.trim().to_owned();
            if self.looked_for.as_deref() != Some(text.as_str())
                && aio_telegram::TelegramDownloader::parse_telegram_url(&text).is_ok()
            {
                self.look_up(rt, ui.ctx());
            }
        }
        let line = o.y + 50.0;
        if busy {
            crate::torrentdlg::spinner(ui, pos2(o.x + 18.0, line - 4.0), 6.0);
            text(
                &p,
                o.x + 31.0,
                line,
                // i18n: while a Telegram post's media list is fetched through tdln
                crate::i18n::t("Getting the post's media..."),
                winui::TEXT(),
            );
        } else if let Some(e) = &self.chrome.error {
            let until = if self.auth { o.x + 460.0 } else { o.x + 589.0 };
            let (rect, cut) = winui::text_fit(&p, o.x + 11.0, line, e, winui::ERROR(), until);
            if cut {
                winui::full_on_hover(ui, rect, "telegram-error", e);
            }
            if self.auth
                && winui::button(
                    ui,
                    r(o, 470.0, 38.0, 119.0, 21.0),
                    // i18n: button: start tdln's Telegram sign-in in its own window
                    "Log in to Telegram",
                    ButtonKind::Normal,
                    false,
                    None,
                )
                .clicked()
            {
                self.spawn_login();
            }
        } else if let Some(n) = &self.note {
            text(&p, o.x + 11.0, line, n, winui::MUTED());
        } else if has {
            let total: u64 = self.media.iter().map(|m| m.file_size.max(0) as u64).sum();
            let name = if self.media.len() == 1 {
                self.media[0].file_name.as_str()
            } else {
                // i18n: a Telegram album (several media files in one post)
                crate::i18n::mark("Telegram album")
            };
            // tdln's export knows no photo size (0): then no size is shown at all, rather
            // than a wrong "0 Bytes"; the size appears once tdln is downloading.
            let files = crate::i18n::tn(self.media.len() as u64, "{n} file", "{n} files");
            let summary = if total > 0 {
                crate::i18n::fmt(
                    // i18n: {name} = the file or album, {files} = "3 files", {size} = the total size
                    crate::i18n::t("{name}  ({files}, {size})"),
                    &[
                        ("name", &crate::i18n::isolate(name)),
                        ("files", &files),
                        ("size", &crate::dialogs::dialog_size(total)),
                    ],
                )
            } else {
                crate::i18n::fmt(
                    // i18n: {name} = the file or album, {files} = "3 files"; no size is known
                    crate::i18n::t("{name}  ({files})"),
                    &[("name", &crate::i18n::isolate(name)), ("files", &files)],
                )
            };
            let kind = if self.media.len() > 1 {
                crate::fileicons::Kind::Folder
            } else {
                crate::fileicons::Kind::File(name)
            };
            crate::fileicons::paint_at(ui, &p, kind, pos2(o.x + 11.0, line - 12.0), 16.0);
            let x = o.x + 11.0 + crate::fileicons::INDENT;
            let (rect, cut) = winui::text_fit(&p, x, line, &summary, winui::TEXT(), o.x + 589.0);
            if cut {
                winui::full_on_hover(ui, rect, "telegram-name", &summary);
            }
        }
        self.list.show(
            ui,
            r(o, 11.0, 58.0, 578.0, 196.0),
            "telegram-files",
            if busy {
                // i18n: while a Telegram post's media list is fetched through tdln
                crate::i18n::t("Getting the post's media...")
            } else {
                // i18n: "Look up" is the button that reads the link: use its translation
                crate::i18n::t("Paste a Telegram post link, then Look up.")
            },
            busy,
        );
        self.chrome.select_row(ui, o, &mut self.list, has);
        let fx = winui::label_column(&p, 11.0, &[label, crate::i18n::t("Save to")], 70.0);
        self.chrome.folder_row(ui, o, fx, "telegram-folder");
        let (count, _) = self.list.selection();
        let ready = self.chrome.ready(count, busy);
        self.chrome.bottom_row(ui, o, ready)
    }
}

// ---- Add Pictures -----------------------------------------------------------------------------

/// What Add Pictures hands over: the page, its title (its heading, else its `<title>`),
/// and the pictures found on it.
pub struct PicturesAdd {
    pub page: String,
    pub urls: Vec<url::Url>,
    pub title: Option<String>,
}

/// A browser's user agent for the page fetch: picture pages answer a downloader's agent
/// with a shell more often than not (the saved list's own agent is AIO's, for downloads).
const PAGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

pub struct PicturesDialog {
    page: String,
    slot: Option<Slot<(Vec<url::Url>, Option<String>)>>,
    error: Option<String>,
    focused: bool,
}

impl PicturesDialog {
    pub fn new() -> Self {
        let page = crate::clipboard_text()
            .map(|t| t.trim().to_owned())
            .filter(|t| url::Url::parse(t).is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
            .unwrap_or_default();
        PicturesDialog {
            page,
            slot: None,
            error: None,
            focused: false,
        }
    }

    fn grab(&mut self, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let Ok(page) = url::Url::parse(self.page.trim()) else {
            return;
        };
        let slot: Slot<(Vec<url::Url>, Option<String>)> = Arc::new(Mutex::new(None));
        let (out, ctx2) = (slot.clone(), ctx.clone());
        let net = crate::settings::own_net();
        rt.spawn(async move {
            let res = fetch_pictures(&page, &net).await.map_err(|e| (e, false));
            *out.lock().unwrap() = Some(res);
            ctx2.request_repaint();
        });
        self.slot = Some(slot);
        self.error = None;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        rt: &tokio::runtime::Handle,
    ) -> Outcome<PicturesAdd> {
        if let Some(res) = self.slot.as_ref().and_then(|s| s.lock().unwrap().take()) {
            self.slot = None;
            match res {
                Ok((urls, title)) if !urls.is_empty() => {
                    return Outcome::Done(PicturesAdd {
                        page: self.page.trim().to_owned(),
                        urls,
                        title,
                    });
                }
                Ok(_) => {
                    self.error = Some(
                        crate::i18n::t(
                            "No pictures found on this page. If it loads them with JavaScript, \
                             open it in your browser and use the extension's Pictures button, or \
                             right-click → Download all links with AIO.",
                        )
                        .to_owned(),
                    );
                }
                Err((e, _)) => self.error = Some(e),
            }
        }
        // The body's `Done` never happens (a found page returns above); Grab only starts.
        match window(
            ctx,
            "add-pictures",
            // i18n: title of the Add Pictures window (toolbar, beside Add Telegram)
            "Add Pictures",
            [520.0, 208.0],
            false,
            winui::BG(),
            |ui, o| self.body(ui, o, rt),
        ) {
            Outcome::Open => Outcome::Open,
            Outcome::Closed | Outcome::Done(()) => Outcome::Closed,
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2, rt: &tokio::runtime::Handle) -> Outcome<()> {
        let p = ui.painter().clone();
        text(
            &p,
            o.x + 11.0,
            o.y + 21.0,
            crate::i18n::t("Page address"),
            winui::TEXT(),
        );
        let busy = self.slot.is_some();
        let edit = winui::edit(
            ui,
            r(o, 11.0, 28.0, 498.0, 21.0),
            &mut self.page,
            !busy,
            false,
        );
        if !self.focused {
            edit.request_focus();
            self.focused = true;
        }
        winui::paragraph(
            &p,
            o.x + 11.0,
            o.y + 60.0,
            crate::i18n::t(
                "The page's pictures open in the Link Grabber, web pages hidden. A page that \
                 loads its pictures with JavaScript needs your browser: open it there and use \
                 the extension's Pictures button.",
            ),
            winui::MUTED(),
            o.x + 509.0,
            14.0,
        );
        let page_ok =
            url::Url::parse(self.page.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
        let can_grab = page_ok && !busy;
        let grab = winui::button(
            ui,
            r(o, 509.0 - 111.0 - 91.0 - 6.0, 174.0, 111.0, 21.0),
            // i18n: button: fetch the page and collect its pictures
            crate::i18n::mark("Grab pictures"),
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
            r(o, 509.0 - 91.0, 174.0, 91.0, 21.0),
            "Cancel",
            ButtonKind::Normal,
            false,
            None,
        )
        .clicked();
        if busy {
            crate::torrentdlg::spinner(ui, pos2(o.x + 18.0, o.y + 106.0), 6.0);
            text(
                &p,
                o.x + 31.0,
                o.y + 110.0,
                crate::i18n::t("Looking for pictures..."),
                winui::TEXT(),
            );
            ctx_repaint(ui);
        } else if let Some(e) = &self.error {
            winui::fit(
                ui,
                &p,
                o.x + 11.0,
                o.y + 110.0,
                e,
                winui::ERROR(),
                o.x + 509.0,
                "pictures-error",
            );
        }
        if cancel || winui::escape_pressed(ui) {
            return Outcome::Closed;
        }
        if grab && can_grab {
            self.grab(rt, ui.ctx());
        }
        Outcome::Open
    }
}

fn ctx_repaint(ui: &Ui) {
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(150));
}

/// The page's HTML (through Options' proxy, as a browser's agent), and the pictures in it.
async fn fetch_pictures(
    page: &url::Url,
    net: &aio_engine::Options,
) -> Result<(Vec<url::Url>, Option<String>), String> {
    let client = aio_engine::net::client_builder(&net.dns, &net.route, page.as_str())
        .map_err(|e| e.to_string())?
        .user_agent(PAGE_UA)
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(page.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let base = resp.url().clone();
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let mut bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    // A page's pictures are in its head and body start; 8 MB of HTML is past any album.
    bytes.truncate(8 << 20);
    let html = String::from_utf8_lossy(&bytes);
    Ok((pictures_in(&html, &base), page_heading(&html)))
}

/// One browser-captured external subtitle track (`<track>` or a subtitle response the
/// extension saw), fetched as the browser fetched it: its own Referer/Origin when it sent
/// them, else the page's, with the page's cookies and user agent. At most 16 MB.
pub(crate) async fn fetch_external_subtitle(
    sub: &aio_ipc::ExternalSub,
    referer: Option<&str>,
    origin: Option<&str>,
    cookies: Option<&str>,
    user_agent: Option<&str>,
    net: &aio_engine::Options,
) -> Result<Vec<u8>, String> {
    let url = url::Url::parse(&sub.url).map_err(|e| e.to_string())?;
    let client = aio_engine::net::client_builder(&net.dns, &net.route, url.as_str())
        .map_err(|e| e.to_string())?
        .user_agent(
            user_agent
                .filter(|u| !u.trim().is_empty())
                .unwrap_or(PAGE_UA),
        )
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    if let Some(r) = sub
        .referer
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(referer.filter(|s| !s.trim().is_empty()))
    {
        req = req.header("Referer", r);
    }
    if let Some(o) = sub
        .origin
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(origin.filter(|s| !s.trim().is_empty()))
    {
        req = req.header("Origin", o);
    }
    if let Some(c) = cookies.filter(|s| !s.trim().is_empty()) {
        req = req.header("Cookie", c);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    if bytes.len() > (16 << 20) {
        return Err("the subtitle file is larger than 16 MB".into());
    }
    Ok(bytes)
}

/// A page address's links (Link grabber page expansion): every downloadable `<a href>` in
/// the page (a folder index's files included, so an http(s) folder address expands to its
/// files), plus the pictures located on it, each with the page as its referer, and the
/// page's heading. Order kept, duplicates out, at most 5000.
pub(crate) async fn fetch_page_links(
    page: &url::Url,
    net: &aio_engine::Options,
) -> Result<(Vec<crate::transfer::Imported>, Option<String>), String> {
    let client = aio_engine::net::client_builder(&net.dns, &net.route, page.as_str())
        .map_err(|e| e.to_string())?
        .user_agent(PAGE_UA)
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(page.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let base = resp.url().clone();
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let mut bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    bytes.truncate(8 << 20);
    let html = String::from_utf8_lossy(&bytes);
    Ok((links_in(&html, &base), page_heading(&html)))
}

/// A bare address pasted into Link grabber, expanded to its files: an http(s) page (or
/// folder index) to its links, an FTP folder to its files, a Google Drive folder to its
/// entries. The page's heading comes with http(s) pages and Drive folders.
pub(crate) async fn expand_address(
    page: &url::Url,
    net: &aio_engine::Options,
) -> Result<(Vec<crate::transfer::Imported>, Option<String>), String> {
    if aio_engine::ftp::is_ftp(page) {
        let files = aio_engine::ftp::list_folder(page, &Default::default(), net)
            .await
            .map_err(|e| e.to_string())?;
        return Ok((
            files
                .into_iter()
                .map(|(u, _)| crate::transfer::Imported {
                    url: u.to_string(),
                    referer: Some(page.to_string()),
                    ..Default::default()
                })
                .collect(),
            None,
        ));
    }
    if drive_folder_id(page).is_some() {
        return fetch_drive_folder(page, net).await;
    }
    fetch_page_links(page, net).await
}

/// The folder id of a Google Drive folder address (`/drive/folders/<id>`,
/// `/folders/<id>`, or `?id=<id>` on the embedded view), if it is one.
fn drive_folder_id(url: &url::Url) -> Option<String> {
    if !matches!(url.host_str(), Some("drive.google.com")) {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.collect();
    for w in segs.windows(2) {
        if w[0] == "folders" && !w[1].is_empty() {
            return Some(w[1].to_owned());
        }
    }
    url.query_pairs()
        .find(|(k, _)| k == "id")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// A Drive folder's entries (Link grabber folder expansion): the folder view's cards
/// (`data-id` per entry; its title beside it), as `uc?id=` download addresses the
/// engine's Drive handling resolves to the files. Subfolders come along as entries
/// too (their address resolves to nothing downloadable; untick them).
async fn fetch_drive_folder(
    page: &url::Url,
    net: &aio_engine::Options,
) -> Result<(Vec<crate::transfer::Imported>, Option<String>), String> {
    let id = drive_folder_id(page).ok_or_else(|| "not a Drive folder address".to_owned())?;
    let view = url::Url::parse(&format!(
        "https://drive.google.com/embeddedfolderview?id={id}#grid"
    ))
    .map_err(|e| e.to_string())?;
    let client = aio_engine::net::client_builder(&net.dns, &net.route, view.as_str())
        .map_err(|e| e.to_string())?
        .user_agent(PAGE_UA)
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(view).send().await.map_err(|e| e.to_string())?;
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let mut bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    bytes.truncate(8 << 20);
    let html = String::from_utf8_lossy(&bytes);
    let found = drive_entries(&html)
        .into_iter()
        .map(|(entry, _title)| crate::transfer::Imported {
            url: format!("https://drive.google.com/uc?id={entry}&export=download"),
            referer: Some(page.to_string()),
            ..Default::default()
        })
        .collect();
    Ok((found, page_heading(&html)))
}

/// A Drive folder view's entries: each card's `data-id` and the title in its title div
/// (when it follows within the card). Order kept, duplicates out.
fn drive_entries(html: &str) -> Vec<(String, String)> {
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while let Some(rel) = html[at..].find("data-id=") {
        let start = at + rel + "data-id=".len();
        let rest = html[start..].trim_start_matches(['"', '\'']);
        let Some(q) = rest.find(['"', '\'', ' ', '>', '\n', '\t']) else {
            break;
        };
        let id = &rest[..q];
        at = start + q;
        if id.len() < 10
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            || !seen.insert(id.to_owned())
        {
            continue;
        }
        // The card's title follows its id within a few hundred bytes.
        let window = &html[at..html.len().min(at + 800)];
        let title = (|| {
            let ti = window.find("drive-viewer-folder-card-title")?;
            let gt = ti + window[ti..].find('>')? + 1;
            let lt = gt + window[gt..].find('<')?;
            let raw = &window[gt..lt];
            Some(
                raw.replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&#39;", "'")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })()
        .unwrap_or_default();
        out.push((id.to_owned(), title));
        if out.len() >= 5000 {
            break;
        }
    }
    out
}

/// Every downloadable link a page's HTML names: `<a href>` addresses (resolved against the
/// page, magnet links kept whole) and the pictures located on it.
fn links_in(html: &str, base: &url::Url) -> Vec<crate::transfer::Imported> {
    let lower = html.to_ascii_lowercase();
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut out: Vec<crate::transfer::Imported> = Vec::new();
    let mut push = |url: String, located: bool, out: &mut Vec<crate::transfer::Imported>| {
        if out.len() >= 5000 || !seen.insert(url.clone()) {
            return;
        }
        out.push(crate::transfer::Imported {
            url,
            referer: Some(base.to_string()),
            located,
            ..Default::default()
        });
    };
    let mut at = 0;
    while let Some(rel) = lower[at..].find('<') {
        let start = at + rel + 1;
        let name_len = lower[start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        let name = &lower[start..start + name_len];
        at = start + name_len;
        if name != "a" {
            continue;
        }
        let Some(end) = lower[at..].find('>').map(|e| at + e) else {
            break;
        };
        let tag = &html[at..end];
        at = end + 1;
        let Some(href) = attr(tag, "href") else {
            continue;
        };
        let href = href.trim();
        if href.starts_with('#') {
            continue; // a fragment on this page itself, not a download
        }
        if href.to_ascii_lowercase().starts_with("magnet:") {
            if aio_torrent::Source::magnet(href).is_some() {
                let u = href.to_owned();
                push(u, false, &mut out);
            }
            continue;
        }
        let Ok(u) = base.join(href) else { continue };
        if aio_engine::supported(&u) {
            push(u.to_string(), false, &mut out);
        }
    }
    for u in pictures_in(html, base) {
        let s = u.to_string();
        push(s, true, &mut out);
    }
    out
}

/// A page's heading (`<h1>`), else its `<title>`: plain text (inner tags out, the common
/// entities decoded, whitespace folded), empty as `None`. A forum thread's heading is
/// the thread's name; a tab's title carries the site's suffix after it.
fn page_heading(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    for tag in ["<h1", "<title"] {
        let Some(open) = lower.find(tag) else {
            continue;
        };
        let Some(gt) = lower[open..].find('>').map(|i| open + i) else {
            continue;
        };
        let close = format!("</{}", tag.trim_start_matches('<'));
        let Some(end) = lower[gt..].find(&close).map(|i| gt + i) else {
            continue;
        };
        let inner = &html[gt + 1..end];
        // Inner tags out (a heading may carry a badge span).
        let mut text = String::with_capacity(inner.len());
        let mut in_tag = false;
        for c in inner.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => text.push(c),
                _ => {}
            }
        }
        let text = text
            .replace("&nbsp;", " ")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&apos;", "'")
            .replace("&amp;", "&");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// The pictures a page's HTML names: `<img>` and `<picture><source>` addresses (the
/// largest `srcset` candidate, else `src`, else a lazy `data-src`/`data-original`), and
/// anchors to picture files. Addresses resolve against the page; duplicates and
/// non-file schemes (a `data:` placeholder) drop out, order kept.
fn pictures_in(html: &str, base: &url::Url) -> Vec<url::Url> {
    const IMAGE_EXTS: [&str; 8] = [
        ".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".avif", ".tif",
    ];
    let lower = html.to_ascii_lowercase();
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut out: Vec<url::Url> = Vec::new();
    let mut push = |candidate: &str, out: &mut Vec<url::Url>| {
        if out.len() >= 5000 {
            return;
        }
        let Ok(u) = base.join(candidate.trim()) else {
            return;
        };
        if !matches!(u.scheme(), "http" | "https" | "ftp" | "ftps" | "ftpes") {
            return;
        }
        if seen.insert(u.to_string()) {
            out.push(u);
        }
    };
    // Tag and attribute names match case-insensitively (in `lower`, same byte positions);
    // values come from the page as written, so addresses keep their case.
    let mut at = 0;
    while let Some(rel) = lower[at..].find('<') {
        let start = at + rel + 1;
        let name_len = lower[start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        let name = &lower[start..start + name_len];
        at = start + name_len;
        if !matches!(name, "img" | "source" | "a") {
            continue;
        }
        let Some(end) = lower[at..].find('>').map(|e| at + e) else {
            break;
        };
        let tag = &html[at..end];
        at = end + 1;
        if name == "a" {
            if let Some(href) = attr(tag, "href")
                && let Ok(u) = base.join(&href)
                && IMAGE_EXTS
                    .iter()
                    .any(|e| u.path().to_ascii_lowercase().ends_with(e))
            {
                push(&href, &mut out);
            }
            continue;
        }
        // `<img>` / `<source>`: srcset's largest candidate first, then the lazy forms.
        let mut candidates: Vec<String> = Vec::new();
        for key in ["srcset", "data-srcset"] {
            if let Some(v) = attr(tag, key)
                && let Some(last) = v.split(',').next_back()
                && let Some(first) = last.split_whitespace().next()
            {
                candidates.push(first.to_owned());
            }
        }
        for key in ["src", "data-src", "data-original", "data-lazy-src"] {
            if let Some(v) = attr(tag, key) {
                candidates.push(v);
            }
        }
        for c in &candidates {
            let before = out.len();
            push(c, &mut out);
            if out.len() > before {
                break; // the first address that resolves to a file is the picture
            }
        }
    }
    out
}

/// The value of attribute `name` (`name` lower-case; the tag as written, matched without
/// regard to case) in a tag's text: double-quoted, single-quoted, or bare.
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut at = 0;
    while let Some(rel) = lower[at..].find(name) {
        let i = at + rel;
        let before_ok =
            i == 0 || matches!(tag.as_bytes()[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'/');
        let mut j = i + name.len();
        while matches!(tag.as_bytes().get(j), Some(b' ') | Some(b'\t')) {
            j += 1;
        }
        if before_ok && tag.as_bytes().get(j) == Some(&b'=') {
            j += 1;
            while matches!(tag.as_bytes().get(j), Some(b' ') | Some(b'\t')) {
                j += 1;
            }
            let rest = &tag[j..];
            if let Some(q) = rest.strip_prefix('"') {
                return q.split('"').next().map(str::to_owned);
            }
            if let Some(q) = rest.strip_prefix('\'') {
                return q.split('\'').next().map(str::to_owned);
            }
            let value: String = rest
                .bytes()
                .take_while(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'>'))
                .map(char::from)
                .collect();
            return Some(value);
        }
        at = i + name.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_the_imgs_and_picture_links() {
        let base = url::Url::parse("https://s.org/forum/thread-1.html").unwrap();
        let html = "<p><a href=\"pic.jpg\"><img src=\"thumb.jpg\"></a> \
            <IMG SRC='big.PNG'> \
            <img data-src=\"/lazy.webp\" src=\"data:image/gif;base64,x\"> \
            <img srcset=\"s.jpg 300w, l.jpg 1200w\" src=\"m.jpg\"> \
            <picture><source srcset=\"wide.avif 800w\"></picture> \
            <a href=\"page.html\">page</a> <a href=\"https://cdn.org/x.gif\">gif</a> \
            <img src=\"data:image/png;base64,y\"> \
            <img src=\"thumb.jpg\">";
        let got: Vec<String> = pictures_in(html, &base)
            .iter()
            .map(|u| u.to_string())
            .collect();
        assert_eq!(
            got,
            [
                "https://s.org/forum/pic.jpg",
                // The wrapped picture's own address (its thumbnail), anchors to files
                // and images in document order, the largest srcset candidate, the lazy
                // one behind its placeholder; the page link and data: URIs are out.
                "https://s.org/forum/thumb.jpg",
                "https://s.org/forum/big.PNG",
                "https://s.org/lazy.webp",
                "https://s.org/forum/l.jpg",
                "https://s.org/forum/wide.avif",
                "https://cdn.org/x.gif",
            ]
        );
    }

    #[test]
    fn the_heading_before_the_title() {
        // A thread's heading is its name; the tab title's site suffix stays out.
        assert_eq!(
            page_heading("<title>Thread name - Forum - Site</title><h1>Thread name</h1>")
                .as_deref(),
            Some("Thread name")
        );
        assert_eq!(
            page_heading("<title>Only &amp; the title</title>").as_deref(),
            Some("Only & the title")
        );
        assert_eq!(
            page_heading("<h1 class=\"t\">Some <span>inner</span>  heading</h1>").as_deref(),
            Some("Some inner heading")
        );
        assert_eq!(page_heading("<p>nothing</p>"), None);
    }

    #[test]
    fn a_pages_links_include_files_magnets_and_pictures() {
        let base = url::Url::parse("https://s.org/files/").unwrap();
        let html = "<a href=\"a.zip\">a</a> <a href=\"/b.rar\">b</a> \
            <a href=\"magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567\">m</a> \
            <a href=\"mailto:x@y.z\">mail</a> <a href=\"#frag\">frag</a> \
            <a href=\"a.zip\">again</a> <img src=\"pic.jpg\"> \
            <a href=\"sub/\">folder</a>";
        let got: Vec<(String, bool)> = links_in(html, &base)
            .into_iter()
            .map(|d| (d.url, d.located))
            .collect();
        assert_eq!(
            got,
            [
                ("https://s.org/files/a.zip".into(), false),
                ("https://s.org/b.rar".into(), false),
                (
                    "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
                    false
                ),
                // A folder index's subfolder link is a link like any other; the
                // pictures located on the page come last, marked located.
                ("https://s.org/files/sub/".into(), false),
                ("https://s.org/files/pic.jpg".into(), true),
            ]
        );
    }

    #[test]
    fn drive_folder_cards_give_their_entries() {
        let html = "<div class=drive-viewer-folder-card data-id=\"1AbCdefGhIjk\">            <div class=\"drive-viewer-folder-card-title\">clip &amp; cut.mp4</div></div>            <div class=drive-viewer-folder-card data-id=\"2ZyXwVuTsRq\">            <div class=\"drive-viewer-folder-card-title\">notes.txt</div></div>            <div data-id=\"tiny\">short ids are not entries</div>            <div class=drive-viewer-folder-card data-id=\"1AbCdefGhIjk\">dup</div>";
        assert_eq!(
            drive_entries(html),
            [
                ("1AbCdefGhIjk".into(), "clip & cut.mp4".into()),
                ("2ZyXwVuTsRq".into(), "notes.txt".into()),
            ]
        );
        assert_eq!(
            drive_folder_id(
                &url::Url::parse("https://drive.google.com/drive/folders/1AbCdefGhIjk?usp=sharing")
                    .unwrap()
            )
            .as_deref(),
            Some("1AbCdefGhIjk")
        );
        assert_eq!(
            drive_folder_id(
                &url::Url::parse("https://drive.google.com/file/d/1AbCdefGhIjk/view").unwrap()
            ),
            None
        );
    }
}
