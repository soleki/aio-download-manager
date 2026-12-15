//! Link grabber (#37): the links of a page (the browser's "Download all links"), of a list file
//! (Tasks → Import), dropped or pasted, gathered into packages to tick before they are added.
//! It grew out of the Import window and keeps its ways (IDM's "Download all links": every link
//! looked up for its name and size, Check all / Uncheck all, "Hide web pages", OK adds the
//! ticked ones to the queue); the packages come from JDownloader's link grabber: a split
//! archive's volumes are one package, the other links of one page another, the rest "Various
//! files". A package has its folder, an archive password and "Extract when done".

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Pos2, Rect, Ui, pos2, vec2};
use url::Url;

use crate::dialogs::{Outcome, window_resizable};
use crate::model::{Category, category_folder};
use crate::transfer::Imported;
use crate::winui::{self, ButtonKind, LIGHT_BG, LIGHT_TEXT, fill_l as fill, r, text};

const ROW: f32 = 18.0;
/// The grabber window's opening size (a remembered size replaces it).
pub(crate) const DEFAULT_SIZE: [f32; 2] = [720.0, 500.0];
/// Links looked up at once, and at once from one host.
const CHECKS: usize = 8;
const CHECKS_PER_HOST: usize = 4;

crate::theme::themed! {
    // The lists' header colour (winui::LIST_HEADER), as Add torrent's file list.
    LIST_HEAD => header;
    LIST_LINE => table_line;
}

/// What looking a link up found.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkState {
    Unchecked,
    Checking,
    Online,
    /// The server said it isn't there (404, 410).
    Offline(u16),
    /// 401 or 403: a login or the page's cookies are needed.
    NeedsLogin,
    /// The server asked to wait (429, 503).
    Busy,
    /// Anything else, in the interface language.
    Failed(String),
}

/// Which package a link goes in: a split archive's volumes together, else the links of one page,
/// else "Various files".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Volumes of one archive on one host (`movie.part1.rar`, `movie.part2.rar`).
    Volumes {
        host: String,
        base: String,
    },
    /// The page the links were on (its host and path).
    Page(String),
    Various,
    /// In the download list already.
    Known,
}

impl Origin {
    /// Where the link `url` named `name` (found on page `referer`) belongs.
    pub fn of(url: &Url, name: &str, referer: Option<&str>) -> Origin {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        if let Some(v) = aio_extract::volume_key(name) {
            return Origin::Volumes { host, base: v.base };
        }
        if let Some(page) = referer.and_then(|r| Url::parse(r).ok())
            && let Some(h) = page.host_str()
        {
            let path = page.path().trim_end_matches('/');
            return Origin::Page(format!("{}{path}", h.to_ascii_lowercase()));
        }
        Origin::Various
    }

    /// Volumes of one archive are one set whatever case their names are in.
    fn same(&self, other: &Origin) -> bool {
        match (self, other) {
            (Origin::Volumes { host: a, base: x }, Origin::Volumes { host: b, base: y }) => {
                a == b && x.to_lowercase() == y.to_lowercase()
            }
            _ => self == other,
        }
    }

    fn name(&self) -> String {
        match self {
            Origin::Volumes { base, .. } => base.clone(),
            Origin::Page(p) => p.clone(),
            // i18n: Link grabber: the package of links that belong to no other
            Origin::Various => crate::i18n::t("Various files").to_owned(),
            // i18n: Link grabber: the package of links the download list has already
            Origin::Known => crate::i18n::t("Already in the list").to_owned(),
        }
    }
}

/// A web page's name rather than a file's (IDM's "Hide HTML files").
pub fn web_page(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    matches!(
        ext,
        "htm" | "html" | "shtml" | "xhtml" | "php" | "asp" | "aspx" | "jsp" | "cgi"
    )
}

/// A link "Hide web pages" leaves out: a web page by name (`web_page`), or an
/// extension-less page path (`/follow`, `/forum/thread-…`): its name is the path's last
/// word, letters included. An extension-less file path whose last part is a bare number
/// (`/attachment/169841207004840`, a picture behind such an address) is a file, kept:
/// hiding it would hide exactly the pictures a page's links were asked for.
fn page_like(l: &Link) -> bool {
    if web_page(&l.name) {
        return true;
    }
    if l.name.contains('.') {
        return false;
    }
    let seg = l
        .url
        .path_segments()
        .and_then(|s| s.last())
        .unwrap_or_default();
    seg == l.name
        && !seg.is_empty()
        && seg.chars().any(|c| c.is_ascii_alphabetic())
        && !seg.chars().all(|c| c.is_ascii_digit())
}

pub struct Package {
    origin: Origin,
    pub name: String,
    /// Where its files go (as typed).
    pub folder: String,
    /// Typed by the user: no longer follows the files' category.
    folder_set: bool,
    pub password: String,
    pub extract: bool,
    extract_set: bool,
    pub delete: bool,
    open: bool,
}

pub struct Link {
    pub found: Imported,
    url: Url,
    pkg: usize,
    pub name: String,
    pub size: Option<u64>,
    pub state: LinkState,
    pub on: bool,
    known: bool,
    /// A picture located on the page (`Imported::located`).
    located: bool,
    check: Option<Check>,
}

type Check = Arc<Mutex<Option<Result<aio_engine::ProbeInfo, LinkState>>>>;

/// A page expansion in flight: the page's links (with its heading) or why not.
type PageCheck = Arc<Mutex<Option<Result<(Vec<Imported>, Option<String>), String>>>>;

/// A package's ticked links, as the window hands them over.
pub struct Picked {
    pub name: String,
    pub folder: PathBuf,
    pub password: Option<String>,
    pub extract: bool,
    pub delete: bool,
    /// Each link, the name to save it under (looked up, else the address's), and its size.
    pub links: Vec<(Imported, String, Option<u64>)>,
}

/// What a row of the list is.
#[derive(Clone, Copy, PartialEq)]
enum Row {
    Pkg(usize),
    Link(usize),
}

pub struct Grabber {
    pub packages: Vec<Package>,
    pub links: Vec<Link>,
    source: String,
    rows: winui::RowList,
    pub hide_pages: bool,
    /// The default folders (Options → Save to), as category_folder reads them.
    downloads: PathBuf,
    dirs: Vec<(String, String)>,
    /// Extract when done, and Delete archives after extracting, for a new package (Options).
    delete_default: bool,
    /// The package the box under the list edits.
    current: usize,
    /// One of that box's text boxes had the keys (last frame).
    editing: bool,
    /// Rows picked together (Ctrl / Shift clicks, Ctrl+A): Space and the row check box
    /// then tick or untick them all, and a right-click menu acts on them.
    sel: Vec<usize>,
    /// The row a Shift-click ranges from.
    anchor: Option<usize>,
    /// The right-click menu on a row: where it opened, and the row.
    menu: Option<(Pos2, usize)>,
    /// Hide the pictures located on the page (`Link::located`): ticked again whenever
    /// such a list arrives (Download all links), unticked to pick them with the links.
    hide_located: bool,
    /// The window's current client size (kept for the next opening).
    client: [f32; 2],
    /// Extensions to keep, as typed under the list ("jpg, png"); empty keeps all.
    ext_filter: String,
    /// A minimum size to keep, as typed, and its unit (`size_mb`: MB, else KB).
    min_size: String,
    size_mb: bool,
    /// The Batch tab is up (a `*` pattern expanded into the list, instead of the list).
    batch_tab: bool,
    batch_address: String,
    batch_letters: bool,
    batch_from: String,
    batch_to: String,
    batch_size: String,
    /// The Batch tab's pattern as last expanded and its addresses (or why none).
    batch_cached: Option<(
        (String, bool, String, String, String),
        Result<Vec<Url>, String>,
    )>,
    /// Queue names the picker offers (a snapshot when links arrive), and the chosen one.
    queues: Vec<String>,
    queue_idx: usize,
    /// Page addresses pasted without a referer, queued to expand into their links.
    expand_queue: Vec<Url>,
    /// Page expansions in flight, by page.
    expanding: Vec<(Url, PageCheck)>,
    /// Page addresses expanded or queued already (each expands once).
    expanded: HashSet<String>,
}

impl Grabber {
    pub fn new(
        downloads: PathBuf,
        dirs: Vec<(String, String)>,
        hide_pages: bool,
        delete_default: bool,
        size: [f32; 2],
        queues: Vec<String>,
        queue: &str,
    ) -> Self {
        let queue_idx = queues.iter().position(|q| q == queue).unwrap_or(0);
        Grabber {
            packages: Vec::new(),
            links: Vec::new(),
            source: String::new(),
            rows: Default::default(),
            hide_pages,
            downloads,
            dirs,
            delete_default,
            current: 0,
            editing: false,
            sel: Vec::new(),
            anchor: None,
            menu: None,
            hide_located: true,
            client: [
                if size[0] >= 560.0 {
                    size[0]
                } else {
                    DEFAULT_SIZE[0]
                },
                if size[1] >= 420.0 {
                    size[1]
                } else {
                    DEFAULT_SIZE[1]
                },
            ],
            ext_filter: String::new(),
            min_size: String::new(),
            size_mb: false,
            batch_tab: false,
            batch_address: String::new(),
            batch_letters: false,
            batch_from: "0".into(),
            batch_to: "10".into(),
            batch_size: "1".into(),
            batch_cached: None,
            queues,
            queue_idx,
            expand_queue: Vec::new(),
            expanding: Vec::new(),
            expanded: HashSet::new(),
        }
    }

    /// Refresh the queue picker's names (queues renamed or added since the window opened):
    /// the choice made in the window stays when its name is still there, else the remembered
    /// queue (`remembered`, a name) is chosen.
    pub fn set_queues(&mut self, names: Vec<String>, remembered: &str) {
        let chosen = self.queue_name();
        self.queues = names;
        self.queue_idx = self
            .queues
            .iter()
            .position(|q| q == &chosen)
            .or_else(|| self.queues.iter().position(|q| q == remembered))
            .unwrap_or(0);
    }

    /// The chosen queue's name (empty: none offered).
    pub fn queue_name(&self) -> String {
        self.queues.get(self.queue_idx).cloned().unwrap_or_default()
    }

    /// Page addresses queued to expand now (at most two at once); the caller fetches each
    /// and hands the slot back with [`expanding`](Self::expanding).
    pub fn pages_to_expand(&mut self) -> Vec<Url> {
        let room = 2usize.saturating_sub(self.expanding.len());
        self.expand_queue
            .drain(..room.min(self.expand_queue.len()))
            .collect()
    }

    /// Page `url` is being expanded; its answer comes in `slot`.
    pub fn expanding(&mut self, url: Url, slot: PageCheck) {
        self.expanding.push((url, slot));
    }

    /// Expansions that came back: the page and its links (and heading), or why not.
    pub fn take_expansions(
        &mut self,
    ) -> Vec<(Url, Result<(Vec<Imported>, Option<String>), String>)> {
        let mut done = Vec::new();
        let mut left = Vec::new();
        for (url, slot) in std::mem::take(&mut self.expanding) {
            let taken = slot.lock().unwrap().take();
            match taken {
                Some(res) => done.push((url, res)),
                None => left.push((url, slot)),
            }
        }
        self.expanding = left;
        done
    }

    /// The window's current client size, for the app to remember.
    pub fn client_size(&self) -> [f32; 2] {
        self.client
    }

    /// More links, from `source` ("Links from the browser", a file's name): each in its
    /// package; one the download list has (`known`) comes unticked under "Already in the list";
    /// a link here already is not added again.
    pub fn add(&mut self, found: Vec<Imported>, source: String, known: impl Fn(&Url) -> bool) {
        self.add_titled(found, source, known, None);
    }

    /// [`add`](Self::add) with the page they were taken from named: the packages this
    /// batch lands in take the page's `title` as their name and save into a folder of
    /// that name inside their settled folder (a thread's pictures together in
    /// `<folder>/<title>/`, page after page of it in the same folder).
    pub fn add_titled(
        &mut self,
        found: Vec<Imported>,
        source: String,
        known: impl Fn(&Url) -> bool,
        title: Option<&str>,
    ) {
        self.add_titled_x(found, source, known, title, true);
    }

    /// [`add_titled`](Self::add_titled) with page expansion on or off: a Batch pattern's
    /// addresses are files by construction, never pages to fetch (a pattern without an
    /// extension would queue a fetch for every file).
    fn add_titled_x(
        &mut self,
        found: Vec<Imported>,
        source: String,
        known: impl Fn(&Url) -> bool,
        title: Option<&str>,
        expand_pages: bool,
    ) {
        let mut touched: Vec<usize> = Vec::new();
        let mut located_any = false;
        // Addresses already here, keyed once (a folder listing's 20,000 links are not
        // compared against every earlier one).
        let mut present: std::collections::HashSet<String> =
            self.links.iter().map(|l| address_key(&l.url)).collect();
        for d in found {
            let Ok(url) = Url::parse(&d.url) else {
                continue;
            };
            if !present.insert(address_key(&url)) {
                continue;
            }
            let name = magnet_name(&url).unwrap_or_else(|| {
                aio_engine::naming::sanitize(&aio_engine::naming::file_name(None, &url))
            });
            let located = d.located;
            if located {
                located_any = true;
            }
            let known = known(&url);
            let origin = if known {
                Origin::Known
            } else {
                Origin::of(&url, &name, d.referer.as_deref())
            };
            let pkg = self.package_for(origin);
            if !touched.contains(&pkg) {
                touched.push(pkg);
            }
            let state = if url.scheme() == "magnet" {
                // A magnet link is itself the download: nothing to look up.
                LinkState::Online
            } else {
                LinkState::Unchecked
            };
            // A page address pasted bare (no referer: not a link a page gave): fetched for
            // its links, as a folder index is for its files. The address itself stays too.
            if expand_pages
                && d.referer.is_none()
                && looks_like_page(&url)
                && self.expanded.insert(url.to_string())
            {
                self.expand_queue.push(url.clone());
            }
            self.links.push(Link {
                found: d,
                url,
                pkg,
                name,
                size: None,
                state,
                on: !known,
                known,
                located,
                check: None,
            });
        }
        // Each touched package settles once, with all its links in (not per link: a
        // folder listing's 20,000 links would settle its package 20,000 times).
        for &k in &touched {
            self.settle(k);
        }
        if located_any {
            // A list with located pictures hides them again (Download all links).
            self.hide_located = true;
        }
        if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
            let folder_name = aio_engine::naming::sanitize(title);
            if !folder_name.is_empty() {
                let shown = title.split_whitespace().collect::<Vec<_>>().join(" ");
                for k in touched {
                    let p = &mut self.packages[k];
                    if matches!(p.origin, Origin::Known) {
                        continue;
                    }
                    p.name = shown.clone();
                    let base = if p.folder.trim().is_empty() {
                        self.downloads.clone()
                    } else {
                        PathBuf::from(p.folder.trim())
                    };
                    p.folder = base.join(&folder_name).display().to_string();
                    // Theirs now: settle (later checks renaming files) keeps it.
                    p.folder_set = true;
                }
            }
        }
        if !source.is_empty() && !self.source.split(", ").any(|s| s == source) {
            self.source = if self.source.is_empty() {
                source
            } else {
                format!("{}, {source}", self.source)
            };
        }
    }

    /// `/show grabber`: a page's links as looked up (the docs' screenshots), nothing asked of
    /// the network.
    pub fn sample(&mut self) {
        let page = Some("https://example.com/files/".to_owned());
        let links = [
            (
                "https://dl.example.com/holiday.part1.rar",
                Some(1_610_612_736),
            ),
            (
                "https://dl.example.com/holiday.part2.rar",
                Some(1_610_612_736),
            ),
            ("https://dl.example.com/holiday.part3.rar", None),
            ("https://example.com/files/manual.pdf", Some(2_516_582)),
            ("https://example.com/files/setup.exe", Some(48_234_496)),
            ("https://example.com/files/index.html", Some(18_432)),
        ];
        let found = links
            .iter()
            .map(|(u, _)| Imported {
                url: (*u).to_owned(),
                referer: page.clone(),
                ..Default::default()
            })
            .collect();
        // i18n: in Link grabber, where the addresses came from: a page in the browser
        let from = crate::i18n::t("Links from the browser").to_owned();
        self.add(found, from, |_| false);
        for (l, (_, size)) in self.links.iter_mut().zip(links) {
            l.size = size;
            l.state = if size.is_some() {
                LinkState::Online
            } else {
                l.on = false;
                LinkState::Offline(404)
            };
        }
    }

    fn package_for(&mut self, origin: Origin) -> usize {
        if let Some(k) = self.packages.iter().position(|p| p.origin.same(&origin)) {
            return k;
        }
        self.packages.push(Package {
            name: origin.name(),
            origin,
            folder: String::new(),
            folder_set: false,
            password: String::new(),
            extract: false,
            extract_set: false,
            delete: self.delete_default,
            open: true,
        });
        self.packages.len() - 1
    }

    /// A package's defaults after its links changed: the folder of its files' category when
    /// they have one; else none, each file going to its own category's folder (as Import always
    /// did); "Extract when done" when it holds an archive.
    fn settle(&mut self, k: usize) {
        let links: Vec<&Link> = self.links.iter().filter(|l| l.pkg == k).collect();
        let mut cats = links.iter().map(|l| Category::of(&l.name));
        let first = cats.next().unwrap_or(Category::General);
        let folder = if cats.all(|c| c == first) {
            category_folder(first, &self.downloads, &self.dirs)
                .display()
                .to_string()
        } else {
            String::new()
        };
        let archives = links.iter().any(|l| crate::extractq::archive_name(&l.name));
        let p = &mut self.packages[k];
        if !p.folder_set {
            p.folder = folder;
        }
        if !p.extract_set {
            p.extract = archives;
        }
    }

    /// Extensions typed in the filter box: each without its dot, lower-case.
    fn exts_wanted(&self) -> Vec<String> {
        self.ext_filter
            .split(|c: char| c.is_whitespace() || c == ',')
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// The minimum size typed, in bytes: a number (decimals allowed) in KB or MB.
    fn min_bytes(&self) -> Option<u64> {
        let v: f64 = self.min_size.trim().parse().ok()?;
        if v <= 0.0 {
            return None;
        }
        let unit = if self.size_mb {
            1024.0 * 1024.0
        } else {
            1024.0
        };
        Some((v * unit) as u64)
    }

    /// Whether a typed filter is at work (an extension list, or a minimum size).
    fn filters_active(&self) -> bool {
        !self.exts_wanted().is_empty() || self.min_bytes().is_some()
    }

    /// Whether `name`'s extension is one of `exts` (all kept when `exts` is empty).
    fn ext_matches(exts: &[String], name: &str) -> bool {
        exts.is_empty()
            || name
                .rsplit_once('.')
                .is_some_and(|(_, e)| exts.iter().any(|w| w == &e.to_ascii_lowercase()))
    }

    /// The typed filters applied to the ticks: matching links ticked, others not
    /// (already-in-list links stay unticked). Called as they are typed.
    pub fn apply_filters(&mut self) {
        let all: Vec<usize> = (0..self.links.len()).collect();
        self.apply_filters_to(&all);
    }

    /// [`apply_filters`](Self::apply_filters) on just `idxs`: a look-up's answer filters
    /// the link it renamed and sized, and leaves the rest alone — a link the person
    /// unticked by hand stays unticked while other links are still being looked up.
    fn apply_filters_to(&mut self, idxs: &[usize]) {
        let exts = self.exts_wanted();
        let min = self.min_bytes();
        if exts.is_empty() && min.is_none() {
            return;
        }
        for &i in idxs {
            let Some(l) = self.links.get_mut(i) else {
                continue;
            };
            if l.known {
                l.on = false;
            } else if !Self::ext_matches(&exts, &l.name) {
                l.on = false;
            } else if let (Some(min), Some(size)) = (min, l.size) {
                l.on = size >= min;
            } else {
                l.on = true;
            }
        }
    }

    /// Shown (not a hidden web page, and matching the typed filters when they are set)?
    fn shows(&self, l: &Link) -> bool {
        if self.hide_located && l.located {
            return false;
        }
        if self.hide_pages && page_like(l) {
            return false;
        }
        let exts = self.exts_wanted();
        if !Self::ext_matches(&exts, &l.name) {
            return false;
        }
        // A size not known yet (still looking up) stays shown; a known too-small goes.
        if let (Some(min), Some(size)) = (self.min_bytes(), l.size) {
            return size >= min;
        }
        true
    }

    fn visible_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (k, p) in self.packages.iter().enumerate() {
            let mut links = self
                .links
                .iter()
                .enumerate()
                .filter(|(_, l)| l.pkg == k && self.shows(l))
                .peekable();
            if links.peek().is_none() {
                continue;
            }
            rows.push(Row::Pkg(k));
            if p.open {
                rows.extend(links.map(|(i, _)| Row::Link(i)));
            }
        }
        rows
    }

    /// Links to look up now (at most `CHECKS` at once, `CHECKS_PER_HOST` from one host): the
    /// caller starts each ([`Grabber::checking`]) with the link's request.
    pub fn to_check(&self) -> Vec<(usize, Url, Imported)> {
        let busy: Vec<&str> = self
            .links
            .iter()
            .filter(|l| l.state == LinkState::Checking)
            .map(|l| l.url.host_str().unwrap_or_default())
            .collect();
        let mut room = CHECKS.saturating_sub(busy.len());
        let mut hosts = busy.clone();
        let mut out = Vec::new();
        for (i, l) in self.links.iter().enumerate() {
            if room == 0 {
                break;
            }
            let host = l.url.host_str().unwrap_or_default();
            if l.state != LinkState::Unchecked
                || l.url.scheme() == "magnet"
                || l.known
                || hosts.iter().filter(|h| **h == host).count() >= CHECKS_PER_HOST
            {
                continue;
            }
            hosts.push(host);
            room -= 1;
            out.push((i, l.url.clone(), l.found.clone()));
        }
        out
    }

    /// Link `i` is being looked up; its answer comes in `slot`.
    pub fn checking(&mut self, i: usize, slot: Check) {
        if let Some(l) = self.links.get_mut(i) {
            l.state = LinkState::Checking;
            l.check = Some(slot);
        }
    }

    /// Answers that came: the server's name and size, or why the link is no good.
    fn take_answers(&mut self) {
        let mut moved = Vec::new();
        let mut answered = Vec::new();
        for (i, l) in self.links.iter_mut().enumerate() {
            let Some(slot) = &l.check else { continue };
            let Some(answer) = slot.lock().unwrap().take() else {
                continue;
            };
            l.check = None;
            match answer {
                Ok(info) => {
                    l.state = LinkState::Online;
                    l.size = info.size;
                    let named = aio_engine::naming::sanitize(&info.file_name);
                    if !named.is_empty() && named != l.name {
                        l.name = named;
                        moved.push(l.pkg);
                    }
                    answered.push(i);
                }
                Err(state) => {
                    // Not there: unticked, as IDM leaves a broken link out.
                    if matches!(state, LinkState::Offline(_)) {
                        l.on = false;
                    }
                    l.state = state;
                }
            }
        }
        // Each renamed, sized link starts or stops matching the typed filters; the
        // rest keep the ticks they have (a hand-unticked matching link stays unticked).
        self.apply_filters_to(&answered);
        for k in moved {
            self.settle(k);
        }
    }

    /// The package `k`'s links shown: all ticked, some, or none.
    fn ticks(&self, k: usize) -> (usize, usize) {
        let shown = self.links.iter().filter(|l| l.pkg == k && self.shows(l));
        shown.fold((0, 0), |(on, n), l| (on + l.on as usize, n + 1))
    }

    fn tick_package(&mut self, k: usize) {
        let (on, n) = self.ticks(k);
        let to = on < n;
        let hide = self.hide_pages;
        for l in self.links.iter_mut().filter(|l| l.pkg == k) {
            if !(hide && page_like(l)) {
                l.on = to;
            }
        }
    }

    fn picked(&self) -> Vec<Picked> {
        self.packages
            .iter()
            .enumerate()
            .filter_map(|(k, p)| {
                let links: Vec<(Imported, String, Option<u64>)> = self
                    .links
                    .iter()
                    .filter(|l| l.pkg == k && l.on && self.shows(l))
                    .map(|l| (l.found.clone(), l.name.clone(), l.size))
                    .collect();
                (!links.is_empty()).then(|| Picked {
                    name: p.name.clone(),
                    folder: PathBuf::from(p.folder.trim()),
                    password: Some(p.password.clone()).filter(|s| !s.is_empty()),
                    extract: p.extract,
                    delete: p.extract && p.delete,
                    links,
                })
            })
            .collect()
    }

    /// `Done((start, packages))`: Start (`true`) or Add to queue (`false`) with the ticked
    /// links of each package.
    pub fn show(&mut self, ctx: &egui::Context) -> Outcome<(bool, Vec<Picked>, String)> {
        self.take_answers();
        if self.links.iter().any(|l| l.state == LinkState::Checking) || !self.expanding.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        let out = window_resizable(
            ctx,
            "grabber",
            "Link grabber",
            self.client,
            true,
            LIGHT_BG(),
            |ui, o| self.body(ui, o),
        );
        match out {
            Outcome::Open => Outcome::Open,
            Outcome::Closed => Outcome::Closed,
            Outcome::Done(start) => Outcome::Done((start, self.picked(), self.queue_name())),
        }
    }

    fn body(&mut self, ui: &mut Ui, o: Pos2) -> Outcome<bool> {
        // The window's size now (it can be resized): the list takes the room it gains,
        // the package box and buttons stay at the bottom, the filter row above them.
        let w = ui.max_rect().width().max(560.0);
        let h = ui.max_rect().height().max(420.0);
        self.client = [w, h];
        let right = w - 11.0;
        let buttons_y = h - 30.0;
        let package_y = buttons_y - 116.0;
        let filter_y = package_y - 58.0;
        let list_h = (filter_y - 54.0).max(80.0);
        let p = ui.painter().clone();
        // Ctrl+V: the addresses in the pasted text, as Import finds them in a file.
        let pasted: Option<String> = ui.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Paste(t) => Some(t.clone()),
                _ => None,
            })
        });
        // Not while a box of the package (or a filter box) has the keys: the text goes
        // there. The focus check covers a box focused since the last frame's flag.
        let editing = self.editing || ui.ctx().memory(|m| m.focused().is_some());
        if let Some(t) = pasted.filter(|_| !editing) {
            let found = crate::transfer::import(&t);
            // i18n: Link grabber: where links came from: the clipboard (pasted with Ctrl+V)
            let from = crate::i18n::t("Pasted").to_owned();
            self.add(found, from, |_| false);
        }
        let line = crate::i18n::fmt(
            // i18n: Link grabber: {source} is where the links came from ("Links from the browser", a file's name, "Pasted")
            crate::i18n::t("Source: {source}"),
            &[("source", &self.source)],
        );
        winui::fit(
            ui,
            &p,
            o.x + 11.0,
            o.y + 20.0,
            &line,
            LIGHT_TEXT(),
            o.x + right,
            "grabber-source",
        );
        // Tabs over the list area: Links (the list) and Batch (a pattern expanded into it).
        let tab = |ui: &mut Ui, x: f32, label: &str, active: bool| {
            winui::button_light(
                ui,
                r(o, x, 28.0, 76.0, 21.0),
                label,
                if active {
                    ButtonKind::Default
                } else {
                    ButtonKind::Normal
                },
                false,
            )
            .clicked()
        };
        // i18n: Link grabber tab: the gathered links themselves
        if tab(ui, 11.0, crate::i18n::t("Links"), !self.batch_tab) {
            self.batch_tab = false;
        }
        // i18n: Link grabber tab: a *-pattern (Batch download's) expanded into links
        if tab(ui, 91.0, crate::i18n::t("Batch"), self.batch_tab) {
            self.batch_tab = true;
        }
        let list_rect = Rect::from_min_size(o + vec2(11.0, 54.0), vec2(w - 22.0, list_h));
        if self.batch_tab {
            self.batch_body(ui, o, list_rect);
        } else {
            self.list(ui, list_rect);
            self.row_menu(ui);
        }

        // Under the list: Hide web pages, the extension and minimum-size filters beside
        // it, the count, Check all / Uncheck all.
        let mut hide = self.hide_pages;
        // i18n: Link grabber check box (IDM's "Hide HTML files"): links to web pages are not shown
        winui::checkbox_light(
            ui,
            o + vec2(11.0, filter_y + 3.0),
            &mut hide,
            "Hide web pages",
            true,
        );
        self.hide_pages = hide;
        // After the check box's caption, however long it is in this language.
        let mut fx = 11.0 + 18.0 + winui::text_width(&p, crate::i18n::t("Hide web pages")) + 16.0;
        // i18n: Link grabber: label of the box filtering links by file extension
        let ext_label = crate::i18n::t("Extension:");
        text(
            &p,
            o.x + fx,
            o.y + filter_y + 14.0,
            &ext_label,
            LIGHT_TEXT(),
        );
        fx += winui::text_width(&p, &ext_label) + 6.0;
        let ext_edit = winui::edit_light(
            ui,
            r(o, fx, filter_y, 104.0, 23.0),
            &mut self.ext_filter,
            true,
            false,
        );
        if ext_edit.changed() {
            self.apply_filters();
        }
        fx += 104.0 + 12.0;
        // i18n: Link grabber: label of the box filtering links by a minimum size
        let min_label = crate::i18n::t("Min size:");
        text(
            &p,
            o.x + fx,
            o.y + filter_y + 14.0,
            &min_label,
            LIGHT_TEXT(),
        );
        fx += winui::text_width(&p, &min_label) + 6.0;
        let size_edit = winui::edit_light(
            ui,
            r(o, fx, filter_y, 48.0, 23.0),
            &mut self.min_size,
            true,
            false,
        );
        if size_edit.changed() {
            self.apply_filters();
        }
        fx += 48.0 + 6.0;
        let kb = winui::button_light(
            ui,
            r(o, fx, filter_y + 1.0, 30.0, 21.0),
            "KB",
            if self.size_mb {
                ButtonKind::Normal
            } else {
                ButtonKind::Default
            },
            false,
        )
        .clicked();
        let mb = winui::button_light(
            ui,
            r(o, fx + 34.0, filter_y + 1.0, 30.0, 21.0),
            "MB",
            if self.size_mb {
                ButtonKind::Default
            } else {
                ButtonKind::Normal
            },
            false,
        )
        .clicked();
        if kb && self.size_mb {
            self.size_mb = false;
            self.apply_filters();
        }
        if mb && !self.size_mb {
            self.size_mb = true;
            self.apply_filters();
        }
        let filter_focus = ext_edit.has_focus() || size_edit.has_focus();
        let shown: Vec<&Link> = self.links.iter().filter(|l| self.shows(l)).collect();
        let ticked = shown.iter().filter(|l| l.on).count();
        let count = crate::i18n::fmt(
            crate::i18n::t("{n} of {total} selected"),
            &[
                ("n", &crate::i18n::integer(ticked as u64)),
                ("total", &crate::i18n::integer(shown.len() as u64)),
            ],
        );
        text(
            &p,
            o.x + fx + 72.0,
            o.y + filter_y + 14.0,
            &count,
            LIGHT_TEXT(),
        );
        let picks = winui::buttons_light_right(
            ui,
            o,
            right,
            filter_y,
            &[
                // i18n: Link grabber button (IDM's): tick every link
                (crate::i18n::mark("Check all"), ButtonKind::Normal),
                // i18n: Link grabber button (IDM's): untick every link
                (crate::i18n::mark("Uncheck all"), ButtonKind::Normal),
            ],
        );
        if picks[0].clicked() {
            if self.filters_active() {
                // With a filter typed, Check all ticks what matches it.
                self.apply_filters();
            } else {
                let hide = self.hide_pages;
                for l in &mut self.links {
                    l.on = !(hide && page_like(l));
                }
            }
        }
        if picks[1].clicked() {
            self.links.iter_mut().for_each(|l| l.on = false);
        }
        let mut hide_located = self.hide_located;
        // i18n: Link grabber check box: pictures located on the page (not links to them) are not shown
        winui::checkbox_light(
            ui,
            o + vec2(11.0, filter_y + 28.0),
            &mut hide_located,
            "Hide images located on this web page",
            true,
        );
        self.hide_located = hide_located;

        self.package_box(ui, o, package_y - 354.0, w);
        // The filter boxes hold no paste-import while they have the keys either.
        self.editing = self.editing || filter_focus;

        // The queue the ticked links join (remembered between openings).
        let queue_label = crate::i18n::t("Queue:");
        let qw = winui::text_width(&p, &queue_label);
        text(
            &p,
            o.x + 11.0,
            o.y + buttons_y + 14.0,
            &queue_label,
            LIGHT_TEXT(),
        );
        let queue_names: Vec<&str> = self.queues.iter().map(String::as_str).collect();
        if !queue_names.is_empty()
            && let Some(i) = winui::combo_light(
                ui,
                r(o, 17.0 + qw, buttons_y, 180.0, 21.0),
                &queue_names,
                self.queue_idx.min(queue_names.len() - 1),
                true,
                "grabber-queue",
            )
        {
            self.queue_idx = i;
        }
        if !self.expanding.is_empty() || !self.expand_queue.is_empty() {
            // i18n: Link grabber: a pasted page address is being fetched for its links
            let fetching = crate::i18n::t("Reading the page's links…");
            text(
                &p,
                o.x + 17.0 + qw + 188.0,
                o.y + buttons_y + 14.0,
                &fetching,
                LIGHT_TEXT(),
            );
        }

        let any = ticked > 0;
        let kind = |default: bool| match (any, default) {
            (false, _) => ButtonKind::Disabled,
            (true, true) => ButtonKind::Default,
            (true, false) => ButtonKind::Normal,
        };
        let row = winui::buttons_light_right(
            ui,
            o,
            right,
            buttons_y,
            &[
                // i18n: Link grabber button: add the ticked links to the download queue without starting them (IDM's OK)
                (crate::i18n::mark("Add to queue"), kind(false)),
                // i18n: Link grabber button: download the ticked links now
                (crate::i18n::mark("Start"), kind(true)),
                (crate::i18n::mark("Cancel"), ButtonKind::Normal),
            ],
        );
        let (later, start, cancel) = (row[0].clicked(), row[1].clicked(), row[2].clicked());
        if cancel || winui::escape_pressed(ui) {
            Outcome::Closed
        } else if any && (start || winui::enter_pressed(ui)) {
            Outcome::Done(true)
        } else if any && later {
            Outcome::Done(false)
        } else {
            Outcome::Open
        }
    }

    /// The Batch tab: an address with a `*`, its numbers or letters, expanded into the
    /// list (Batch download's pattern, `crate::batch`), previewed as it is typed.
    fn batch_body(&mut self, ui: &mut Ui, o: Pos2, area: Rect) {
        let p = ui.painter().clone();
        winui::solid(&p, winui::rect(area), winui::FIELD_EDGE());
        p.rect_filled(winui::rect(area.shrink(1.0)), 0.0, winui::FIELD());
        let x = area.left() + 12.0;
        let mut y = area.top() + 30.0;
        // i18n: noun: the web address (URL) pattern, as Batch download calls it
        text(&p, x, y, crate::i18n::t("Address"), LIGHT_TEXT());
        let edit = winui::edit_light(
            ui,
            Rect::from_min_size(
                pos2(x + 70.0, y - 18.0),
                vec2((area.width() - 94.0).max(80.0), 23.0),
            ),
            &mut self.batch_address,
            true,
            false,
        );
        self.editing = self.editing || edit.has_focus();
        y += 30.0;
        winui::checkbox_light(
            ui,
            pos2(x, y - 16.0),
            &mut self.batch_letters,
            "Letters",
            true,
        );
        y += 26.0;
        for (label, value, _letters_only) in [
            // i18n: label before the first value of a range (an input box follows)
            (crate::i18n::t("From:"), &mut self.batch_from, false),
            // i18n: label before the last value of a range (an input box follows)
            (crate::i18n::t("To:"), &mut self.batch_to, false),
            // i18n: label of the box giving the *'s digits (its value follows), as Batch download
            (crate::i18n::t("Wildcard size"), &mut self.batch_size, false),
        ] {
            text(&p, x, y, label, LIGHT_TEXT());
            winui::edit_light(
                ui,
                Rect::from_min_size(pos2(x + 120.0, y - 18.0), vec2(90.0, 23.0)),
                value,
                true,
                false,
            );
            y += 28.0;
        }
        // The pattern as it stands (cached: 100,000 addresses are not rebuilt each frame).
        let key = (
            self.batch_address.clone(),
            self.batch_letters,
            self.batch_from.clone(),
            self.batch_to.clone(),
            self.batch_size.clone(),
        );
        if self.batch_cached.as_ref().is_none_or(|(k, _)| *k != key) {
            let made = crate::batch::Batch::expand_pattern(&key.0, key.1, &key.2, &key.3, &key.4)
                .map_err(|e| e.to_owned());
            self.batch_cached = Some((key, made));
        }
        let (urls, why): (&[Url], Option<String>) = match &self.batch_cached.as_ref().unwrap().1 {
            Ok(u) => (u.as_slice(), None),
            Err(e) => (&[], Some(e.clone())),
        };
        let name = |i: Option<&Url>| {
            i.map(|u| aio_engine::naming::file_name(None, u))
                .unwrap_or_default()
        };
        for (label, value) in [
            (crate::i18n::t("First file:"), name(urls.first())),
            (crate::i18n::t("Second file:"), name(urls.get(1))),
            (
                crate::i18n::t("Last file:"),
                if urls.len() > 1 {
                    name(urls.last())
                } else {
                    String::new()
                },
            ),
        ] {
            text(&p, x, y, &label, LIGHT_TEXT());
            winui::readonly_file(
                ui,
                Rect::from_min_size(
                    pos2(x + 120.0, y - 14.0),
                    vec2((area.width() - 150.0).max(80.0), 18.0),
                ),
                &value,
                ("grabber-batch-preview", y as i32),
            );
            y += 24.0;
        }
        if urls.len() > 2 {
            let more = crate::i18n::tn(urls.len() as u64, "{n} file", "{n} files");
            text(&p, x, y, &more, LIGHT_TEXT());
            y += 22.0;
        }
        if let Some(why) = &why {
            winui::fit(
                ui,
                &p,
                x,
                y,
                why,
                winui::ERROR(),
                area.right() - 12.0,
                "grabber-batch-error",
            );
            y += 22.0;
        }
        let valid = !urls.is_empty();
        let add = winui::button_light(
            ui,
            Rect::from_min_size(pos2(x, y - 16.0), vec2(150.0, 23.0)),
            // i18n: Link grabber Batch tab button: put the pattern's files in the list
            crate::i18n::mark("Add batch links"),
            if valid {
                ButtonKind::Default
            } else {
                ButtonKind::Disabled
            },
            false,
        );
        let add = winui::why_disabled(add, !valid, why.as_deref().unwrap_or("")).clicked();
        if add && valid {
            let found: Vec<Imported> = urls
                .iter()
                .map(|u| Imported {
                    url: u.to_string(),
                    ..Default::default()
                })
                .collect();
            // i18n: where Batch-tab links came from in the Source line
            let from = crate::i18n::t("Batch").to_owned();
            self.add_titled_x(found, from, |_| false, None, false);
            self.batch_tab = false;
            ui.ctx().request_repaint();
        }
        let _ = o;
    }

    /// The packages and their links, as a tree: a package's box ticks all its links (mixed
    /// when only some are), its arrow, a double-click, Right / Left open and close it; a link's
    /// name, size and what looking it up found.
    fn list(&mut self, ui: &mut Ui, list: Rect) {
        let p = ui.painter().clone();
        winui::solid(&p, winui::rect(list), winui::FIELD_EDGE());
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
        let (size_x, state_x) = (head.right() - 132.0, head.right() - 124.0);
        // i18n: column title: file name
        text(
            &p,
            head.left() + 25.0,
            head.top() + 14.0,
            crate::i18n::t("Name"),
            winui::TEXT(),
        );
        // i18n: column title: file size
        winui::text_right(
            &p,
            size_x,
            head.top() + 14.0,
            crate::i18n::t("Size"),
            winui::TEXT(),
        );
        // i18n: column title: Link grabber: what looking the link up found (Online, Offline…)
        text(
            &p,
            state_x,
            head.top() + 14.0,
            crate::i18n::t("Status"),
            winui::TEXT(),
        );
        let body = Rect::from_min_max(pos2(inner.left(), head.bottom()), inner.max);
        if self.links.is_empty() {
            // i18n: Link grabber, while it is empty
            let note = crate::i18n::t(
                "Paste links here (Ctrl+V), or send a page's links from the browser.",
            );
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
        let rows = self.visible_rows();
        // i18n: what a screen reader calls Link grabber's list
        self.rows.name = crate::i18n::t("Links");
        let mut toggle_link = None;
        let mut toggle_pkg = None;
        let mut flip = None;
        let this = &*self;
        let ev = {
            let (packages, links) = (&this.packages, &this.links);
            let mut st = this.rows;
            let ev = winui::row_list(
                ui,
                "grabber-list",
                winui::rect(body.expand(1.0)),
                rows.len(),
                ROW,
                &mut st,
                |ui, clip, k, row, look| {
                    let top = row.top();
                    match rows[k] {
                        Row::Pkg(n) => {
                            let pk = &packages[n];
                            let x = row.left() + 6.0;
                            let arrow = Rect::from_min_size(pos2(x, top), vec2(14.0, ROW));
                            if ui
                                .interact(
                                    winui::rect(arrow),
                                    egui::Id::unique(("grabber-arrow", n)),
                                    winui::pointer_only(),
                                )
                                .clicked()
                            {
                                flip = Some(n);
                            }
                            winui::tree_expander(clip, pos2(x + 4.0, top + 5.0), pk.open);
                            let (on_n, all) = this.ticks(n);
                            let glyph = pos2(x + 16.0, top + 2.0);
                            let mut on = on_n == all;
                            // i18n: Link grabber: a package's row: {n} is its number of links
                            let files = crate::i18n::tn(all as u64, "{n} file", "{n} files");
                            look.name = format!("{}, {files}", pk.name);
                            if winui::row_check(
                                ui,
                                clip,
                                glyph,
                                &mut on,
                                &pk.name,
                                ("grabber-pkg", n),
                            ) {
                                toggle_pkg = Some(n);
                            }
                            if on_n > 0 && on_n < all {
                                winui::row_check_mixed(clip, glyph);
                            }
                            crate::fileicons::paint_at(
                                ui,
                                clip,
                                crate::fileicons::Kind::Folder,
                                pos2(glyph.x + 19.0, top + 1.0),
                                16.0,
                            );
                            let left = glyph.x + 19.0 + crate::fileicons::INDENT;
                            let name = crate::i18n::isolate(&pk.name);
                            // The name's English extent (fit's rect is on screen: mirrored in RTL).
                            let shown_w =
                                winui::text_width(clip, &name).min(state_x - 140.0 - left);
                            winui::fit(
                                ui,
                                clip,
                                left,
                                top + 13.0,
                                &name,
                                look.ink,
                                state_x - 140.0,
                                ("grabber-pkg-name", n),
                            );
                            let tint = if look.selected {
                                look.ink
                            } else {
                                winui::MUTED()
                            };
                            let total: Option<u64> = links
                                .iter()
                                .filter(|l| l.pkg == n && this.shows(l))
                                .map(|l| l.size)
                                .sum();
                            let what = match total {
                                Some(b) => format!("({files}, {})", crate::dialogs::dialog_size(b)),
                                None => format!("({files})"),
                            };
                            winui::fit(
                                ui,
                                clip,
                                left + shown_w + 8.0,
                                top + 13.0,
                                &what,
                                tint,
                                row.right() - 8.0,
                                ("grabber-pkg-what", n),
                            );
                        }
                        Row::Link(i) => {
                            // Picked with the others (Ctrl / Shift): tinted behind the row's
                            // own selection (the one row the list itself highlights).
                            if this.sel.contains(&k) && !look.selected {
                                clip.rect_filled(
                                    row,
                                    0.0,
                                    winui::SELECTED_INACTIVE().gamma_multiply(0.55),
                                );
                            }
                            let l = &links[i];
                            let glyph = pos2(row.left() + 40.0, top + 2.0);
                            let mut on = l.on;
                            let size = l.size.map(crate::dialogs::dialog_size).unwrap_or_default();
                            let state = state_text(&l.state);
                            look.name = [l.name.as_str(), &size, &state]
                                .iter()
                                .filter(|s| !s.is_empty())
                                .copied()
                                .collect::<Vec<_>>()
                                .join(", ");
                            if winui::row_check(
                                ui,
                                clip,
                                glyph,
                                &mut on,
                                &l.name,
                                ("grabber-link", i),
                            ) {
                                toggle_link = Some(i);
                            }
                            crate::fileicons::paint_at(
                                ui,
                                clip,
                                crate::fileicons::Kind::File(&l.name),
                                pos2(glyph.x + 19.0, top + 1.0),
                                16.0,
                            );
                            let left = glyph.x + 19.0 + crate::fileicons::INDENT;
                            let name = crate::i18n::isolate(&l.name);
                            winui::fit(
                                ui,
                                clip,
                                left,
                                top + 13.0,
                                &name,
                                look.ink,
                                size_x - 70.0,
                                ("grabber-name", i),
                            );
                            winui::text_right(clip, size_x, top + 13.0, &size, look.ink);
                            let ink = if look.selected {
                                look.ink
                            } else {
                                match l.state {
                                    LinkState::Online => winui::SUCCESS(),
                                    LinkState::Offline(_) | LinkState::Failed(_) => winui::ERROR(),
                                    _ => winui::MUTED(),
                                }
                            };
                            winui::fit(
                                ui,
                                clip,
                                state_x,
                                top + 13.0,
                                &state,
                                ink,
                                row.right() - 6.0,
                                ("grabber-state", i),
                            );
                        }
                    }
                },
            );
            (ev, st)
        };
        let (ev, st) = ev;
        self.rows = st;
        // Picking several rows: Ctrl toggles one, Shift ranges from the anchor row,
        // Ctrl+A picks every row; a plain pick replaces (Explorer-like).
        self.sel.retain(|k| *k < rows.len());
        let mods = ui.input(|i| i.modifiers);
        if ev.focused && (mods.ctrl || mods.command) && winui::take_key(ui, egui::Key::A) {
            self.sel = (0..rows.len()).collect();
            self.anchor = None;
            ui.ctx().request_repaint();
        } else if let Some(k) = ev.picked {
            if mods.ctrl || mods.command {
                match self.sel.iter().position(|r| *r == k) {
                    Some(at) => {
                        self.sel.remove(at);
                    }
                    None => self.sel.push(k),
                }
                self.anchor = Some(k);
            } else if mods.shift {
                let a = self.anchor.unwrap_or(k);
                self.sel = (a.min(k)..=a.max(k)).collect();
            } else {
                self.sel = vec![k];
                self.anchor = Some(k);
            }
            ui.ctx().request_repaint();
        }
        if let Some(k) = ev.space {
            if self.sel.len() > 1 && self.sel.contains(&k) {
                // Space on one of several picked rows: tick or untick them together.
                let targets: Vec<usize> = self
                    .sel
                    .iter()
                    .filter_map(|r| match rows[*r] {
                        Row::Link(i) => Some(i),
                        _ => None,
                    })
                    .collect();
                if !targets.is_empty() {
                    let any_off = targets.iter().any(|i| !self.links[*i].on);
                    for i in targets {
                        self.links[i].on = any_off;
                    }
                }
            } else {
                match rows[k] {
                    Row::Pkg(n) => toggle_pkg = Some(n),
                    Row::Link(i) => toggle_link = Some(i),
                }
            }
        } else if let Some(k) = ev.double_clicked {
            match rows[k] {
                Row::Pkg(n) => flip = Some(n),
                Row::Link(i) => toggle_link = Some(i),
            }
        }
        if let Some(k) = self.rows.selected.filter(|k| *k < rows.len()) {
            self.current = match rows[k] {
                Row::Pkg(n) => n,
                Row::Link(i) => self.links[i].pkg,
            };
            if ev.focused
                && let Row::Pkg(n) = rows[k]
            {
                let open = self.packages[n].open;
                if (winui::take_key(ui, egui::Key::ArrowRight) && !open)
                    || (winui::take_key(ui, egui::Key::ArrowLeft) && open)
                {
                    flip = Some(n);
                }
            }
        }
        if ev.focused {
            let names: Vec<String> = rows
                .iter()
                .map(|r| match *r {
                    Row::Pkg(n) => self.packages[n].name.clone(),
                    Row::Link(i) => self.links[i].name.clone(),
                })
                .collect();
            self.rows
                .type_to(ui, "grabber-list", rows.len(), |k| names[k].clone());
        }
        if let Some(n) = flip {
            self.packages[n].open = !self.packages[n].open;
        }
        if let Some(n) = toggle_pkg {
            self.tick_package(n);
        }
        if let Some(i) = toggle_link {
            // A picked link's own box ticks or unticks the picked rows together.
            let row_k = rows.iter().position(|r| *r == Row::Link(i));
            if self.sel.len() > 1 && row_k.is_some_and(|k| self.sel.contains(&k)) {
                let to = !self.links[i].on;
                for r in &self.sel {
                    if let Row::Link(j) = rows[*r] {
                        self.links[j].on = to;
                    }
                }
            } else {
                self.links[i].on = !self.links[i].on;
            }
        }
        if let Some((k, at)) = ev.context {
            if !self.sel.contains(&k) {
                self.sel = vec![k];
                self.anchor = Some(k);
            }
            self.menu = Some((at, k));
        }
    }

    /// The right-click menu on a row: Check / Uncheck the picked rows together.
    fn row_menu(&mut self, ui: &mut Ui) {
        let Some((at, row)) = self.menu else { return };
        let mut act: Option<bool> = None;
        let area = egui::Area::new(egui::Id::unique("grabber-row-menu"))
            .fixed_pos(at)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(150.0);
                    // i18n: Link grabber row menu: tick the picked links
                    if ui.button(crate::i18n::t("Check")).clicked() {
                        act = Some(true);
                    }
                    // i18n: Link grabber row menu: untick the picked links
                    if ui.button(crate::i18n::t("Uncheck")).clicked() {
                        act = Some(false);
                    }
                });
            });
        let outside = ui.input(|i| {
            i.pointer.primary_clicked()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p))
        });
        if let Some(on) = act {
            let rows = self.visible_rows();
            let mut any = false;
            for r in &self.sel {
                if let Some(Row::Link(i)) = rows.get(*r) {
                    self.links[*i].on = on;
                    any = true;
                }
            }
            if !any && let Some(Row::Link(i)) = rows.get(row) {
                self.links[*i].on = on;
            }
        }
        if act.is_some() || outside {
            self.menu = None;
        }
    }

    /// The selected package's name, folder, password and what happens to its archives.
    fn package_box(&mut self, ui: &mut Ui, o: Pos2, dy: f32, w: f32) {
        let p = ui.painter().clone();
        let shown = self.visible_rows();
        let has = |k: usize| shown.contains(&Row::Pkg(k));
        if !has(self.current) {
            self.current = (0..self.packages.len()).find(|k| has(*k)).unwrap_or(0);
        }
        let enabled = has(self.current);
        // i18n: Link grabber: the box that edits the selected package
        let caption = crate::i18n::t("Package");
        let cw = winui::text_width(&p, caption);
        winui::group_box(
            &p,
            r(o, 11.0, 354.0 + dy, w - 22.0, 106.0),
            Some((o.x + 18.0, o.x + 22.0 + cw)),
        );
        text(&p, o.x + 20.0, o.y + 358.0 + dy, caption, LIGHT_TEXT());
        let mut blank = (String::new(), String::new(), String::new(), false, false);
        let pk = self.packages.get_mut(self.current).filter(|_| enabled);
        let (name, folder, password, extract, delete) = match pk {
            Some(pk) => (
                &mut pk.name,
                &mut pk.folder,
                &mut pk.password,
                &mut pk.extract,
                &mut pk.delete,
            ),
            None => (
                &mut blank.0,
                &mut blank.1,
                &mut blank.2,
                &mut blank.3,
                &mut blank.4,
            ),
        };
        let ink = if enabled {
            LIGHT_TEXT()
        } else {
            winui::LIGHT_DISABLED()
        };
        // Labels before their boxes: a column as wide as this language's longest (up to 160 px).
        // i18n: Link grabber: the package's name (a label before its box)
        let name_label = crate::i18n::t("Name:");
        // i18n: Link grabber: the folder the package's files go to (a label before its box)
        let folder_label = crate::i18n::t("Save to:");
        // i18n: Link grabber: the package's archives' password (a label before its box)
        let pw_label = crate::i18n::t("Password:");
        let wide = |s: &str| winui::text_width(&p, s);
        let bx = (21.0 + wide(name_label).max(wide(folder_label)) + 8.0).clamp(80.0, 160.0);
        let label = |ui: &Ui, x: f32, y: f32, s: &str, right: f32| {
            winui::fit(
                ui,
                &p,
                o.x + x,
                o.y + y,
                s,
                ink,
                o.x + right,
                ("grabber-label", y as i32, x as i32),
            );
        };
        // Row 1: the name, then the password.
        label(ui, 21.0, 360.0, name_label, bx - 4.0);
        let pw_x = 340.0;
        let pbx = (pw_x + wide(pw_label) + 8.0).min(470.0);
        let named = winui::edit_light(
            ui,
            r(o, bx, 345.0, pw_x - 12.0 - bx, 23.0),
            name,
            enabled,
            false,
        );
        label(ui, pw_x, 360.0, pw_label, pbx - 4.0);
        let pw = winui::password_light(
            ui,
            r(o, pbx, 345.0, w - 19.0 - pbx, 23.0),
            password,
            enabled,
        );
        // i18n: what a screen reader calls Link grabber's password box
        let pw_name = crate::i18n::t("Archive password");
        ui.ctx().accesskit_node_builder(pw.id, |n| {
            n.set_label(pw_name);
            // UI Automation's id: tools tell the one password box apart by it (its name is
            // not read out to them).
            n.set_author_id("grabber-password");
        });
        // Row 2: the folder, and Browse.
        label(ui, 21.0, 391.0, folder_label, bx - 4.0);
        // i18n: verb: choose a folder
        let bw = winui::button_width(&p, "Browse", 73.0);
        let typed = winui::edit_light(
            ui,
            r(o, bx, 376.0, w - 19.0 - bw - 8.0 - bx, 23.0),
            folder,
            enabled,
            false,
        );
        if enabled && folder.is_empty() && !typed.has_focus() {
            // i18n: Link grabber, in the empty "Save to" box: each file goes to its category's folder (Options → Save to)
            let each = crate::i18n::t("Each file's category folder");
            winui::fit(
                ui,
                &p,
                o.x + bx + 5.0,
                o.y + 415.0 + dy,
                each,
                winui::MUTED(),
                o.x + w - 19.0 - bw - 12.0,
                "grabber-each",
            );
        }
        let browse = winui::button_light(
            ui,
            r(o, w - 19.0 - bw, 377.0, bw, 21.0),
            "Browse",
            if enabled {
                ButtonKind::Normal
            } else {
                ButtonKind::Disabled
            },
            false,
        )
        .clicked();
        if browse {
            let from = folder.clone();
            winui::start_pick(ui.ctx(), "grabber-folder", move || {
                rfd::FileDialog::new().set_directory(from).pick_folder()
            });
        }
        let mut chose = false;
        if let Some(dir) = winui::picked(ui.ctx(), "grabber-folder") {
            *folder = dir.display().to_string();
            chose = true;
        }
        self.editing = named.has_focus() || typed.has_focus() || pw.has_focus();
        // Row 3: what becomes of its archives.
        let was = *extract;
        // i18n: Link grabber check box: extract the package's archives once they are downloaded
        let extract_label = crate::i18n::mark("Extract when done");
        winui::checkbox_light(ui, o + vec2(21.0, 411.0), extract, extract_label, enabled);
        let extract_now = *extract;
        let next = 21.0 + 18.0 + wide(crate::i18n::t(extract_label)) + 24.0;
        // i18n: Link grabber check box: after extracting, the archives go to the Recycle Bin
        winui::checkbox_light(
            ui,
            o + vec2(next, 411.0),
            delete,
            "Delete archives after extracting",
            enabled && extract_now,
        );
        if enabled {
            let pk = &mut self.packages[self.current];
            pk.folder_set |= typed.changed() || chose;
            pk.extract_set |= was != extract_now;
        }
    }
}

/// A bare address that is a page (or a folder index) rather than a file: an http(s)
/// address whose path ends in `/` or whose last part has no extension. A pasted page's
/// links are fetched for it; an address a page gave (`d.referer` set) never is.
fn looks_like_page(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https" | "ftp" | "ftps" | "ftpes") {
        return false;
    }
    let path = url.path();
    if path.ends_with('/') {
        return true;
    }
    let last = path.rsplit('/').next().unwrap_or_default();
    !last.contains('.')
}

/// A magnet link's display name: its `dn` (the torrent's name), else a short form of its
/// info hash. `None` for anything else (a magnet link has no path name of its own).
fn magnet_name(url: &Url) -> Option<String> {
    if url.scheme() != "magnet" {
        return None;
    }
    let dn = url
        .query_pairs()
        .find(|(k, _)| k == "dn")
        .map(|(_, v)| aio_engine::naming::sanitize(&v).to_owned())
        .filter(|s| !s.is_empty());
    if dn.is_some() {
        return dn;
    }
    let hash = url
        .query_pairs()
        .find(|(k, _)| k == "xt")
        .and_then(|(_, v)| v.strip_prefix("urn:btih:").map(str::to_owned))
        .filter(|s| !s.is_empty())?;
    Some(format!("magnet {}", &hash[..hash.len().min(12)]))
}

/// Two addresses for one file: the same but for case in the host, a default port or a
/// `#fragment`. Their key in the set of addresses Link grabber already has.
fn address_key(u: &Url) -> String {
    let mut u = u.clone();
    u.set_fragment(None);
    u.to_string()
}

/// What looking a link up found, as its row says it.
fn state_text(s: &LinkState) -> String {
    match s {
        LinkState::Unchecked => String::new(),
        LinkState::Checking => crate::i18n::t("Checking...").to_owned(),
        // i18n: Link grabber, a link's status: the server has the file
        LinkState::Online => crate::i18n::t("Online").to_owned(),
        LinkState::Offline(code) => crate::i18n::fmt(
            // i18n: Link grabber, a link's status: the server hasn't the file; {status} is the HTTP code (404)
            crate::i18n::t("Offline ({status})"),
            &[("status", &code.to_string())],
        ),
        // i18n: Link grabber, a link's status: the server wants a login (401, 403)
        LinkState::NeedsLogin => crate::i18n::t("Needs a login").to_owned(),
        // i18n: Link grabber, a link's status: the server asked to try later (429, 503)
        LinkState::Busy => crate::i18n::t("Busy, try later").to_owned(),
        LinkState::Failed(why) => why.clone(),
    }
}

/// A look-up's failure as a link's status.
pub fn state_of(e: &aio_engine::Error) -> LinkState {
    match e {
        aio_engine::Error::Status(s) => match s.as_u16() {
            404 | 410 => LinkState::Offline(s.as_u16()),
            401 | 403 => LinkState::NeedsLogin,
            429 | 503 => LinkState::Busy,
            _ => LinkState::Failed(crate::errors::describe(e)),
        },
        aio_engine::Error::Throttled(..) => LinkState::Busy,
        _ => LinkState::Failed(crate::errors::describe(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str, referer: Option<&str>) -> Imported {
        Imported {
            url: url.into(),
            referer: referer.map(str::to_owned),
            ..Default::default()
        }
    }

    fn grabber() -> Grabber {
        Grabber::new(
            PathBuf::from("D:\\dl"),
            Vec::new(),
            true,
            false,
            DEFAULT_SIZE,
            Vec::new(),
            "",
        )
    }

    #[test]
    fn packages_by_volumes_then_page_then_various() {
        let page = Some("https://site.org/files/?sort=1");
        let mut g = grabber();
        g.add(
            vec![
                link("https://cdn.site.org/Movie.2024.part1.rar", page),
                link("https://cdn.site.org/movie.2024.PART2.rar", page),
                link("https://cdn.site.org/movie.2024.part3.rar#x", page),
                link("https://site.org/notes.txt", page),
                link("https://site.org/setup.exe", page),
                link("https://other.org/x.7z.001", None),
                link("https://other.org/x.7z.002", None),
                link("https://other.org/alone.zip", None),
                link("https://site.org/a.zip", None),
                // Again: added once.
                link("https://cdn.site.org/Movie.2024.part1.rar#again", page),
                link("https://known.org/k.zip", page),
            ],
            "Links from the browser".into(),
            |u| u.host_str() == Some("known.org"),
        );
        let names: Vec<(&str, usize)> = g
            .packages
            .iter()
            .enumerate()
            .map(|(k, p)| {
                (
                    p.name.as_str(),
                    g.links.iter().filter(|l| l.pkg == k).count(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("Movie.2024", 3),
                ("site.org/files", 2),
                ("x", 2),
                ("Various files", 2),
                ("Already in the list", 1),
            ]
        );
        assert!(g.packages[0].extract, "a package of archives is extracted");
        assert!(!g.packages[1].extract);
        assert!(g.packages[3].extract, "Various holds two zips");
        let known = g.links.iter().find(|l| l.known).unwrap();
        assert!(!known.on);
        // The ticked links, each package to its folder.
        let picked = g.picked();
        assert_eq!(picked.len(), 4);
        assert_eq!(picked[0].links.len(), 3);
    }

    /// IDM's export file through Tasks → Import: every download keeps its referrer, cookies
    /// and User-Agent, and a list of several kinds of files goes each to its category's folder
    /// (the package has no folder of its own), as Import always did.
    #[test]
    fn an_idm_export_file_keeps_its_request_context() {
        let ef2 = "<\r\nhttps://files.example.org/setup.exe\r\nreferer: https://example.org/get\r\n\
                   cookie: sid=42; theme=dark\r\nUser-Agent: Mozilla/5.0 Test\r\n>\r\n\
                   <\r\nhttps://files.example.org/manual.pdf\r\nreferer: https://example.org/get\r\n\
                   cookie: sid=42\r\n>\r\n<\r\nhttps://other.org/song.mp3\r\n>\r\n";
        let found = crate::transfer::import(ef2);
        assert_eq!(found.len(), 3);
        let mut g = grabber();
        g.add(found, "list.ef2".into(), |_| false);
        let picked = g.picked();
        let all: Vec<&(Imported, String, Option<u64>)> =
            picked.iter().flat_map(|p| &p.links).collect();
        assert_eq!(all.len(), 3);
        let setup = &all.iter().find(|l| l.1 == "setup.exe").unwrap().0;
        assert_eq!(setup.referer.as_deref(), Some("https://example.org/get"));
        assert_eq!(setup.cookies.as_deref(), Some("sid=42; theme=dark"));
        assert_eq!(setup.user_agent.as_deref(), Some("Mozilla/5.0 Test"));
        let manual = &all.iter().find(|l| l.1 == "manual.pdf").unwrap().0;
        assert_eq!(manual.cookies.as_deref(), Some("sid=42"));
        // The page's package (a program and a document): no folder, each to its category's.
        let page = picked.iter().find(|p| p.name == "example.org/get").unwrap();
        assert_eq!(page.folder, PathBuf::new());
        assert!(!page.extract);
        // One kind of file: its category's folder.
        let various = picked.iter().find(|p| p.links[0].1 == "song.mp3").unwrap();
        assert_ne!(various.folder, PathBuf::new());
    }

    #[test]
    fn same_name_on_two_hosts_is_two_packages() {
        let a = Origin::of(
            &"https://a.org/x.part1.rar".parse().unwrap(),
            "x.part1.rar",
            None,
        );
        let b = Origin::of(
            &"https://b.org/x.part2.rar".parse().unwrap(),
            "x.part2.rar",
            None,
        );
        assert!(!a.same(&b));
        let c = Origin::of(
            &"https://A.org/X.part2.rar".parse().unwrap(),
            "X.part2.rar",
            None,
        );
        assert!(a.same(&c));
    }

    #[test]
    fn web_pages_hide_and_stay_out() {
        let mut g = grabber();
        g.add(
            vec![
                link("https://s.org/index.html", Some("https://s.org/")),
                link("https://s.org/a.zip", Some("https://s.org/")),
                // An extension-less page path hides by its word; an extension-less
                // picture behind a bare number (`/attachment/<id>`) stays.
                link("https://s.org/follow", Some("https://s.org/")),
                link(
                    "https://s.org/attachment/169841207004840",
                    Some("https://s.org/"),
                ),
            ],
            String::new(),
            |_| false,
        );
        assert!(web_page("index.HTML") && !web_page("a.zip") && web_page("view.php"));
        assert_eq!(g.picked()[0].links.len(), 2);
        g.hide_pages = false;
        assert_eq!(g.picked()[0].links.len(), 4);
        assert_eq!(g.packages[0].name, "s.org");
    }

    #[test]
    fn a_pages_title_names_its_package_and_folder() {
        let mut g = grabber();
        let page = Some("https://jkforum.net/thread-731025254605392-1-1.html".to_owned());
        g.add_titled(
            vec![
                link(
                    "https://jkforum.net/attachment/169841207004840",
                    page.as_deref(),
                ),
                link(
                    "https://jkforum.net/attachment/169841207004841",
                    page.as_deref(),
                ),
            ],
            "Links from the browser".to_owned(),
            |_| false,
            Some("  [中國]minhanna0914 - Burnice White "),
        );
        let picked = g.picked();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].name, "[中國]minhanna0914 - Burnice White");
        // Inside the settled folder (the downloads folder here: the links' category case
        // falls to it in this fixture), in a folder of the title's name.
        assert!(
            picked[0]
                .folder
                .ends_with("[中國]minhanna0914 - Burnice White"),
            "{}",
            picked[0].folder.display()
        );
        assert_eq!(picked[0].links.len(), 2);
        // A later batch without a title leaves the titled package as it is.
        g.add(
            vec![link(
                "https://jkforum.net/attachment/169841207004842",
                page.as_deref(),
            )],
            String::new(),
            |_| false,
        );
        assert_eq!(g.picked()[0].name, "[中國]minhanna0914 - Burnice White");
        assert_eq!(g.picked()[0].links.len(), 3);
    }

    #[test]
    fn filters_by_extension_then_by_size() {
        let mut g = grabber();
        let page = Some("https://s.org/");
        g.add(
            vec![
                link("https://s.org/a.jpg", page),
                link("https://s.org/b.png", page),
                link("https://s.org/c.zip", page),
            ],
            String::new(),
            |_| false,
        );
        g.links[0].size = Some(2000);
        g.links[1].size = Some(500);
        g.links[2].size = Some(9000);
        // The extension box: only the named extensions stay ticked (and picked).
        g.ext_filter = ".JPG, png".to_owned();
        g.apply_filters();
        assert_eq!(
            g.links.iter().map(|l| l.on).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert_eq!(g.picked()[0].links.len(), 2);
        // The size box (KB here): only at-least-that links stay.
        g.ext_filter.clear();
        g.min_size = "1".to_owned();
        g.apply_filters();
        assert_eq!(
            g.links.iter().map(|l| l.on).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(g.picked()[0].links.len(), 2);
        // In MB, 1 is past all three.
        g.size_mb = true;
        g.apply_filters();
        assert!(g.links.iter().all(|l| !l.on));
        assert!(g.picked().is_empty());
        // A hand untick sticks: another link's answer re-filters only that link.
        g.size_mb = false;
        g.min_size.clear();
        g.ext_filter = "jpg".to_owned();
        g.apply_filters();
        assert_eq!(
            g.links.iter().map(|l| l.on).collect::<Vec<_>>(),
            [true, false, false]
        );
        g.links[0].on = false; // the person unticks the jpg
        let slot: Check = Arc::new(Mutex::new(Some(Ok(aio_engine::ProbeInfo {
            final_url: Url::parse("https://s.org/c.jpg").unwrap(),
            size: Some(3000),
            file_name: "c.jpg".to_owned(),
            server: None,
        }))));
        g.checking(2, slot);
        g.take_answers();
        assert!(!g.links[0].on, "unticked by hand, stays unticked");
        assert!(
            g.links[2].on && g.links[2].name == "c.jpg",
            "the answered link matches now"
        );
    }

    #[test]
    fn checks_are_limited() {
        let mut g = grabber();
        let many: Vec<Imported> = (0..10)
            .map(|k| link(&format!("https://one.org/f{k}.bin"), None))
            .chain((0..10).map(|k| link(&format!("https://h{k}.org/f.bin"), None)))
            .collect();
        g.add(many, String::new(), |_| false);
        let first = g.to_check();
        assert_eq!(first.len(), CHECKS);
        assert_eq!(
            first
                .iter()
                .filter(|(_, u, _)| u.host_str() == Some("one.org"))
                .count(),
            CHECKS_PER_HOST
        );
        for (i, _, _) in first {
            g.checking(i, Arc::default());
        }
        assert!(g.to_check().is_empty());
    }

    #[test]
    fn magnets_are_online_never_checked_and_kept() {
        let mut g = grabber();
        g.add(
            vec![link(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Some+Movie",
                None,
            )],
            String::new(),
            |_| false,
        );
        assert_eq!(g.links.len(), 1);
        assert_eq!(g.links[0].name, "Some Movie");
        assert_eq!(g.links[0].state, LinkState::Online);
        assert!(g.links[0].on);
        assert!(
            g.to_check().is_empty(),
            "a magnet is never probed over http"
        );
        assert!(
            g.pages_to_expand().is_empty(),
            "and never fetched as a page"
        );
    }

    #[test]
    fn a_bare_page_address_queues_one_expansion() {
        let mut g = grabber();
        g.add(
            vec![
                link("https://site.org/thread/123", None),
                link("https://site.org/files/", None),
                link("https://site.org/a.jpg", None),
                // A link a page gave is never re-fetched, page-shaped or not.
                link(
                    "https://site.org/other",
                    Some("https://site.org/thread/123"),
                ),
            ],
            String::new(),
            |_| false,
        );
        let pages = g.pages_to_expand();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].path(), "/thread/123");
        assert_eq!(pages[1].path(), "/files/");
        // Adding the same page again does not queue it twice.
        g.add(
            vec![link("https://site.org/thread/123", None)],
            String::new(),
            |_| false,
        );
        assert!(g.pages_to_expand().is_empty());
    }

    #[test]
    fn the_queue_choice_is_remembered_by_name() {
        let mut g = Grabber::new(
            PathBuf::from("D:\\dl"),
            Vec::new(),
            true,
            false,
            DEFAULT_SIZE,
            vec!["Main".into(), "Later".into()],
            "Later",
        );
        assert_eq!(g.queue_name(), "Later");
        // A refreshed list keeps the window's choice; a vanished one falls back to remembered.
        g.set_queues(vec!["Main".into(), "Later".into(), "New".into()], "Main");
        assert_eq!(g.queue_name(), "Later");
        g.set_queues(vec!["Main".into(), "New".into()], "New");
        assert_eq!(g.queue_name(), "New");
        assert!(looks_like_page(&Url::parse("https://x.org/dir/").unwrap()));
        assert!(!looks_like_page(
            &Url::parse("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").unwrap()
        ));
    }
}
