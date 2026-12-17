use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, vec2, Align, Color32, CornerRadius, Key, Layout, RichText, Sense, Stroke, UiBuilder,
};
use egui_extras::{Column, TableBuilder};
use notify::Watcher;

use crate::icons::{self, Icon};
use crate::index::{self, IndexState};
use crate::listing::{self, fmt_count, Attrs, Entry, Kind, Query, SortKey};
use crate::preview::{self, Thumbs};
use crate::shell::{self, Drive, FileOp, MenuItem};
use crate::storage::{self, StorageState};
use crate::theme;
use crate::update;

const SEARCH_LIMIT: usize = 20_000;
const ROW_H: f32 = 28.0;

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
enum ThemeChoice {
    System,
    Light,
    Dark,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    show_hidden: bool,
    show_system: bool,
    show_attrs: bool,
    theme: ThemeChoice,
    sort: SortKey,
    asc: bool,
    last_folder: Option<PathBuf>,
    grid: bool,
    preview: bool,
    auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_hidden: true,
            show_system: true,
            show_attrs: false,
            theme: ThemeChoice::System,
            sort: SortKey::Name,
            asc: true,
            last_folder: None,
            grid: false,
            preview: false,
            auto_update: true,
        }
    }
}

impl Settings {
    fn visible(&self, a: &Attrs) -> bool {
        if !a.hidden {
            return true;
        }
        if a.system {
            self.show_system
        } else {
            self.show_hidden
        }
    }
}

#[derive(Clone, PartialEq)]
enum Loc {
    ThisPc,
    Storage,
    Folder(PathBuf),
}

impl Loc {
    fn folder(&self) -> Option<&Path> {
        match self {
            Loc::Folder(p) => Some(p),
            _ => None,
        }
    }
    fn title(&self) -> String {
        match self {
            Loc::ThisPc => "This PC".into(),
            Loc::Storage => "Storage".into(),
            Loc::Folder(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Here,
    Everywhere,
}

struct Tab {
    id: u64,
    loc: Loc,
    back: Vec<Loc>,
    fwd: Vec<Loc>,
    entries: Vec<Entry>,
    results: Vec<Entry>,
    total: usize,
    index_search: bool,
    searching: bool,
    search_gen: u64,
    view: Vec<usize>,
    loading: bool,
    error: Option<String>,
    gen: u64,
    selected: HashSet<PathBuf>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    query: String,
    scope: Scope,
    address: Option<String>,
    rename: Option<(PathBuf, String, bool)>,
    scroll_to: Option<usize>,
    focus_search: bool,
    kind: Kind,
    filters_open: bool,
}

impl Tab {
    fn new(id: u64, loc: Loc) -> Tab {
        Tab {
            id,
            loc,
            back: Vec::new(),
            fwd: Vec::new(),
            entries: Vec::new(),
            results: Vec::new(),
            total: 0,
            index_search: false,
            searching: false,
            search_gen: 0,
            view: Vec::new(),
            loading: false,
            error: None,
            gen: 0,
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            query: String::new(),
            scope: Scope::Here,
            address: None,
            rename: None,
            scroll_to: None,
            focus_search: false,
            kind: Kind::Any,
            filters_open: false,
        }
    }

    fn list(&self) -> &Vec<Entry> {
        if self.index_search {
            &self.results
        } else {
            &self.entries
        }
    }

    fn entry_at(&self, pos: usize) -> Option<&Entry> {
        self.view.get(pos).and_then(|&i| self.list().get(i))
    }

    fn selection(&self) -> Vec<Entry> {
        self.view
            .iter()
            .filter_map(|&i| self.list().get(i))
            .filter(|e| self.selected.contains(&e.path))
            .cloned()
            .collect()
    }

    fn rebuild_view(&mut self, s: &Settings) {
        let q = if self.index_search {
            Query::default()
        } else {
            Query::parse(&self.query, self.kind)
        };
        let list = self.list();
        let mut view: Vec<usize> = (0..list.len())
            .filter(|&i| {
                let e = &list[i];
                s.visible(&e.attrs) && (q.is_empty() || q.matches(&e.name.to_lowercase(), e.is_dir))
            })
            .collect();
        // Index results arrive ranked by relevance; keep that order unless the user picked a column.
        if !self.index_search || s.sort != SortKey::Name {
            listing::sort_entries(list, &mut view, s.sort, s.asc);
        }
        self.view = view;
        let list = self.list();
        let keep: HashSet<PathBuf> = self.view.iter().map(|&i| list[i].path.clone()).collect();
        self.selected.retain(|p| keep.contains(p));
        self.cursor = self.cursor.filter(|&c| c < self.view.len());
    }
}

enum Msg {
    Listing {
        tab: u64,
        gen: u64,
        result: Result<Vec<Entry>, String>,
    },
    Search {
        tab: u64,
        gen: u64,
        results: Option<Vec<Entry>>,
        total: usize,
    },
    Changed(PathBuf),
    IndexReady,
    Drives(Vec<Drive>),
    OpDone(Result<(), String>),
    Info(preview::Info),
    Sizes(Vec<(u64, u64)>),
    Cleaned(u64),
    Usage(storage::Usage),
    Update(Option<update::Release>, bool),
    UpdateFailed(String),
    MenuReady(Vec<PathBuf>, Vec<MenuItem>),
    DragDone,
}

enum UpdateState {
    Idle,
    Available(update::Release),
    Installing,
}

enum Action {
    Go(Loc),
    GoNewTab(PathBuf),
    Open(Entry),
    Back,
    Forward,
    Up,
    Refresh,
    NewTab,
    CloseTab(usize),
    SelectTab(usize),
    BuildMenu(Vec<PathBuf>),
    InvokeMenu(Vec<PathBuf>, Vec<String>),
    DeletePaths(Vec<PathBuf>),
    ClipPaths(Vec<PathBuf>, bool),
    PropertiesOf(PathBuf),
    CopyPathsText(Vec<PathBuf>),
    PrefetchMenu(Vec<PathBuf>),
    Repaint(Duration),
    BackgroundProperties,
    StartRename(PathBuf),
    CommitRename(PathBuf, String),
    Delete(bool),
    Copy(bool),
    Paste,
    NewFolder,
    Terminal,
    Search,
    Resort,
    CopyPath,
    RebuildIndex,
    Drop(Vec<PathBuf>),
    DragOut(Vec<PathBuf>),
    CheckUpdates,
    InstallUpdate,
    Storage(storage::Request),
}

pub struct QuiverApp {
    settings: Settings,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    index: Arc<IndexState>,
    hwnd: isize,
    quick: Vec<(String, PathBuf)>,
    drives: Vec<Drive>,
    drives_at: Instant,
    watcher: Option<notify::RecommendedWatcher>,
    watched: HashSet<PathBuf>,
    pending: HashMap<PathBuf, Instant>,
    toast: Option<(String, Instant)>,
    paste_was_down: bool,
    title: String,
    thumbs: Thumbs,
    info: Option<preview::Info>,
    info_for: Option<PathBuf>,
    storage: StorageState,
    update: UpdateState,
    update_at: Instant,
    dragged: Vec<PathBuf>,
    release_pointer: Option<egui::Pos2>,
    pending_install: bool,
    menu: shell::ShellMenu,
    menu_state: MenuState,
}

/// The right-click menu being shown: Explorer's items for these paths, once read.
#[derive(Default)]
struct MenuState {
    paths: Vec<PathBuf>,
    items: Option<Vec<MenuItem>>,
    asked: Option<Instant>,
    /// What is on screen: the exact menu, or the remembered one for this file type until it arrives.
    shown: Option<Vec<MenuItem>>,
    /// Menus read ahead of time (on hover), keyed by the items they are for.
    cache: HashMap<Vec<PathBuf>, Vec<MenuItem>>,
    requested: HashSet<Vec<PathBuf>>,
    hover: Option<(PathBuf, Instant)>,
    /// The last menu seen per file type, saved between sessions, so a right-click can
    /// show a menu at once while the exact one loads.
    types: HashMap<String, Vec<MenuItem>>,
}

/// What a right-click menu depends on: the kind of item(s), not the exact files.
fn type_key(paths: &[PathBuf]) -> String {
    let kinds: HashSet<String> = paths
        .iter()
        .map(|p| {
            if p.parent().is_none() {
                "drive".to_string()
            } else if p.is_dir() {
                "folder".to_string()
            } else {
                format!(
                    ".{}",
                    p.extension()
                        .map(|e| e.to_string_lossy().to_lowercase())
                        .unwrap_or_default()
                )
            }
        })
        .collect();
    let kind = if kinds.len() == 1 {
        kinds.into_iter().next().unwrap_or_default()
    } else {
        "mixed".into()
    };
    if paths.len() > 1 {
        format!("many {kind}")
    } else {
        kind
    }
}

impl QuiverApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        shell::init();
        theme::install(&cc.egui_ctx);
        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        let (tx, rx) = channel();
        let ctx = cc.egui_ctx.clone();

        let wtx = tx.clone();
        let wctx = ctx.clone();
        let watcher = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            if let Ok(ev) = ev {
                for p in ev.paths {
                    if let Some(dir) = p.parent() {
                        let _ = wtx.send(Msg::Changed(dir.to_path_buf()));
                    }
                }
                wctx.request_repaint();
            }
        })
        .ok();

        // A folder passed on the command line ("Open in Quiver") wins over the last one used.
        let start = std::env::args_os()
            .nth(1)
            .map(PathBuf::from)
            .or(settings.last_folder.clone())
            .filter(|p| p.is_dir())
            .map(Loc::Folder)
            .unwrap_or(Loc::ThisPc);

        let mut app = QuiverApp {
            settings,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            tx,
            rx,
            ctx,
            index: IndexState::new(),
            hwnd: 0,
            quick: shell::quick_folders(),
            drives: Vec::new(),
            drives_at: Instant::now() - Duration::from_secs(60),
            watcher,
            watched: HashSet::new(),
            pending: HashMap::new(),
            toast: None,
            paste_was_down: false,
            title: String::new(),
            thumbs: Thumbs::new(&cc.egui_ctx),
            info: None,
            info_for: None,
            storage: StorageState::new(),
            update: UpdateState::Idle,
            // First automatic check a few seconds after start.
            update_at: Instant::now() + Duration::from_secs(5),
            dragged: Vec::new(),
            release_pointer: None,
            pending_install: false,
            menu: shell::ShellMenu::new(),
            menu_state: MenuState {
                types: cc
                    .storage
                    .and_then(|s| eframe::get_value(s, "menus2"))
                    .unwrap_or_default(),
                ..Default::default()
            },
        };
        app.apply_theme();
        app.open_tab(start);
        app.rebuild_index();
        app
    }

    fn apply_theme(&self) {
        self.ctx.set_theme(match self.settings.theme {
            ThemeChoice::System => egui::ThemePreference::System,
            ThemeChoice::Light => egui::ThemePreference::Light,
            ThemeChoice::Dark => egui::ThemePreference::Dark,
        });
    }

    fn rebuild_index(&self) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        index::rebuild(self.index.clone(), move || {
            let _ = tx.send(Msg::IndexReady);
            ctx.request_repaint();
        });
    }

    fn refresh_drives(&mut self) {
        if self.drives_at.elapsed() < Duration::from_secs(15) {
            return;
        }
        self.drives_at = Instant::now();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        // Volume queries can stall on sleeping network drives, so keep them off the UI thread.
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Drives(shell::drives()));
            ctx.request_repaint();
        });
    }

    fn open_tab(&mut self, loc: Loc) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab::new(id, loc));
        self.active = self.tabs.len() - 1;
        self.load(self.active);
        self.sync_watches();
    }

    fn load(&mut self, t: usize) {
        let tab = &mut self.tabs[t];
        tab.gen += 1;
        let Loc::Folder(path) = tab.loc.clone() else {
            tab.entries.clear();
            tab.loading = false;
            tab.error = None;
            tab.rebuild_view(&self.settings);
            return;
        };
        tab.loading = true;
        let (id, gen) = (tab.id, tab.gen);
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = listing::read_folder(&path).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Listing {
                tab: id,
                gen,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn navigate(&mut self, t: usize, loc: Loc, record: bool) {
        let tab = &mut self.tabs[t];
        if tab.loc == loc && tab.query.is_empty() {
            return;
        }
        if record {
            let old = std::mem::replace(&mut tab.loc, loc);
            tab.back.push(old);
            tab.fwd.clear();
        } else {
            tab.loc = loc;
        }
        tab.selected.clear();
        tab.anchor = None;
        tab.cursor = None;
        tab.query.clear();
        tab.kind = Kind::Any;
        tab.filters_open = false;
        tab.index_search = false;
        tab.results.clear();
        tab.address = None;
        tab.rename = None;
        tab.entries.clear();
        tab.view.clear();
        tab.error = None;
        tab.scroll_to = Some(0);
        self.thumbs.clear_queue();
        self.load(t);
        self.sync_watches();
    }

    fn sync_watches(&mut self) {
        let want: HashSet<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|t| t.loc.folder().map(Path::to_path_buf))
            .collect();
        let Some(w) = self.watcher.as_mut() else {
            return;
        };
        for gone in self.watched.difference(&want) {
            let _ = w.unwatch(gone);
        }
        for new in want.difference(&self.watched) {
            let _ = w.watch(new, notify::RecursiveMode::NonRecursive);
        }
        self.watched = want;
    }

    fn start_search(&mut self, t: usize) {
        let s = &self.settings;
        let tab = &mut self.tabs[t];
        tab.search_gen += 1;
        let q = Query::parse(&tab.query, tab.kind);
        if q.is_empty() || !self.index.ready() {
            tab.index_search = false;
            tab.searching = false;
            tab.results.clear();
            tab.rebuild_view(s);
            return;
        }
        let within = match (&tab.scope, &tab.loc) {
            (Scope::Here, Loc::Folder(p)) => Some(p.clone()),
            _ => None,
        };
        tab.searching = true;
        let (id, gen, sh, sy) = (tab.id, tab.search_gen, s.show_hidden, s.show_system);
        let (tx, ctx, state) = (self.tx.clone(), self.ctx.clone(), self.index.clone());
        std::thread::spawn(move || {
            let Ok(guard) = state.index.read() else {
                return;
            };
            let Some(index) = guard.as_ref() else { return };
            let within_id = within.as_deref().map(|p| index.find(p));
            let msg = if let Some(None) = within_id {
                // Folder is not on an indexed drive (USB, network): filter the listing instead.
                Msg::Search {
                    tab: id,
                    gen,
                    results: None,
                    total: 0,
                }
            } else {
                let (ids, total) = index.search(&q, within_id.flatten(), sh, sy, SEARCH_LIMIT);
                let results = ids
                    .into_iter()
                    .map(|i| {
                        let f = index.flags(i);
                        let attrs = Attrs {
                            hidden: f & index::HIDDEN != 0,
                            system: f & index::SYSTEM != 0,
                            link: f & index::LINK != 0,
                            ..Default::default()
                        };
                        Entry::from_index(
                            index.path(i),
                            index.name(i).to_string(),
                            f & index::DIR != 0,
                            attrs,
                        )
                    })
                    .collect();
                Msg::Search {
                    tab: id,
                    gen,
                    results: Some(results),
                    total,
                }
            };
            drop(guard);
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn handle_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Listing { tab, gen, result } => {
                    let s = self.settings.clone();
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab && t.gen == gen) {
                        t.loading = false;
                        match result {
                            Ok(list) => {
                                t.entries = list;
                                t.error = None;
                            }
                            Err(e) => {
                                t.entries.clear();
                                t.error = Some(e);
                            }
                        }
                        t.rebuild_view(&s);
                    }
                }
                Msg::Search {
                    tab,
                    gen,
                    results,
                    total,
                } => {
                    let s = self.settings.clone();
                    if let Some(t) = self
                        .tabs
                        .iter_mut()
                        .find(|t| t.id == tab && t.search_gen == gen)
                    {
                        t.searching = false;
                        t.index_search = results.is_some();
                        t.results = results.unwrap_or_default();
                        t.total = total;
                        t.cursor = None;
                        t.scroll_to = Some(0);
                        t.rebuild_view(&s);
                    }
                }
                Msg::Changed(dir) => {
                    self.pending.insert(dir, Instant::now());
                }
                Msg::IndexReady => {
                    for t in 0..self.tabs.len() {
                        if !self.tabs[t].query.trim().is_empty() || self.tabs[t].kind != Kind::Any {
                            self.start_search(t);
                        }
                    }
                }
                Msg::Drives(d) => self.drives = d,
                Msg::OpDone(Err(e)) => self.toast(e),
                Msg::OpDone(Ok(())) => {}
                Msg::Info(i) => self.info = Some(i),
                Msg::Sizes(sizes) => {
                    self.storage.measuring = false;
                    for (c, sz) in self.storage.cats.iter_mut().zip(sizes) {
                        c.size = Some(sz);
                    }
                }
                Msg::Cleaned(freed) => {
                    self.storage.cleaning = false;
                    self.storage.freed = Some(freed);
                    self.apply(Action::Storage(storage::Request::Measure));
                    self.drives_at = Instant::now() - Duration::from_secs(60);
                }
                Msg::Usage(u) => {
                    self.storage.scanning = None;
                    self.storage.at.clear();
                    self.storage.usage = Some(u);
                }
                Msg::Update(rel, manual) => match rel {
                    Some(r) => self.update = UpdateState::Available(r),
                    None if manual => self.toast(format!(
                        "Quiver {} is up to date",
                        env!("CARGO_PKG_VERSION")
                    )),
                    None => {}
                },
                Msg::MenuReady(paths, items) => {
                    let m = &mut self.menu_state;
                    if m.paths == paths {
                        m.items = Some(items.clone());
                    }
                    if m.cache.len() > 32 {
                        m.cache.clear();
                        m.requested.clear();
                    }
                    if !items.is_empty() {
                        m.types.insert(type_key(&paths), items.clone());
                    }
                    m.cache.insert(paths, items);
                }
                // The OS drag loop swallowed the mouse release; tell egui it happened.
                Msg::DragDone => self.release_pointer = self.ctx.input(|i| i.pointer.latest_pos()),
                Msg::UpdateFailed(e) => {
                    self.update = UpdateState::Idle;
                    self.toast(e);
                }
            }
        }
        // Batch bursts of file changes into one reload per folder.
        let ready: Vec<PathBuf> = self
            .pending
            .iter()
            .filter(|(_, at)| at.elapsed() > Duration::from_millis(150))
            .map(|(p, _)| p.clone())
            .collect();
        for dir in ready {
            self.pending.remove(&dir);
            for t in 0..self.tabs.len() {
                if self.tabs[t].loc.folder() == Some(dir.as_path()) {
                    self.load(t);
                }
            }
        }
        if !self.pending.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(160));
        }
    }

    fn run(&self, op: FileOp) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        shell::run_op(self.hwnd, op, move |r| {
            let _ = tx.send(Msg::OpDone(r));
            ctx.request_repaint();
        });
    }

    fn apply(&mut self, action: Action) {
        let t = self.active;
        match action {
            Action::Go(loc) => self.navigate(t, loc, true),
            Action::GoNewTab(p) => self.open_tab(Loc::Folder(p)),
            Action::DragOut(paths) => {
                self.dragged = paths.clone();
                let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                shell::drag_out(self.hwnd, paths, move || {
                    let _ = tx.send(Msg::DragDone);
                    ctx.request_repaint();
                });
            }
            Action::CheckUpdates => self.spawn(|| Msg::Update(update::check(), true)),
            Action::InstallUpdate => {
                if let UpdateState::Available(rel) =
                    std::mem::replace(&mut self.update, UpdateState::Installing)
                {
                    let ctx = self.ctx.clone();
                    self.spawn(move || match update::install(&rel) {
                        Ok(()) => {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            Msg::OpDone(Ok(()))
                        }
                        Err(e) => Msg::UpdateFailed(e),
                    });
                }
            }
            Action::Storage(req) => match req {
                storage::Request::Measure => {
                    self.storage.measuring = true;
                    let cats = self.storage.cats.clone();
                    self.spawn(move || Msg::Sizes(cats.iter().map(storage::measure).collect()));
                }
                storage::Request::Clean(cats) => {
                    self.storage.cleaning = true;
                    self.storage.freed = None;
                    self.spawn(move || Msg::Cleaned(cats.iter().map(storage::clean).sum()));
                }
                storage::Request::Scan(root) => {
                    self.storage
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    self.storage.cancel = cancel.clone();
                    self.storage.progress = progress.clone();
                    self.storage.scanning = Some(root.clone());
                    self.spawn(move || Msg::Usage(storage::scan(&root, &progress, &cancel)));
                }
                storage::Request::OpenFolder(p) => self.navigate(t, Loc::Folder(p), true),
                storage::Request::Reveal(p) => {
                    if let Some(dir) = p.parent() {
                        self.navigate(t, Loc::Folder(dir.to_path_buf()), true);
                        self.tabs[t].selected = HashSet::from([p]);
                    }
                }
            },
            Action::Open(e) => {
                let target = e
                    .link_target
                    .clone()
                    .filter(|p| p.is_dir())
                    .unwrap_or(e.path.clone());
                if e.is_dir {
                    self.navigate(t, Loc::Folder(target), true);
                } else {
                    shell::open(self.hwnd, &e.path);
                }
            }
            Action::Back => {
                let tab = &mut self.tabs[t];
                if let Some(prev) = tab.back.pop() {
                    let cur = std::mem::replace(&mut tab.loc, prev.clone());
                    tab.fwd.push(cur);
                    tab.loc = Loc::ThisPc; // force navigate to see a change
                    self.navigate(t, prev, false);
                }
            }
            Action::Forward => {
                let tab = &mut self.tabs[t];
                if let Some(next) = tab.fwd.pop() {
                    let cur = std::mem::replace(&mut tab.loc, Loc::ThisPc);
                    tab.back.push(cur);
                    self.navigate(t, next, false);
                }
            }
            Action::Up => {
                if let Loc::Folder(p) = &self.tabs[t].loc {
                    let up = p
                        .parent()
                        .map(|p| Loc::Folder(p.to_path_buf()))
                        .unwrap_or(Loc::ThisPc);
                    self.navigate(t, up, true);
                }
            }
            Action::Refresh => {
                self.load(t);
                if !self.tabs[t].query.is_empty() {
                    self.start_search(t);
                }
            }
            Action::NewTab => {
                let loc = self.tabs[t].loc.clone();
                self.open_tab(loc);
            }
            Action::CloseTab(i) => {
                if self.tabs.len() > 1 {
                    self.tabs.remove(i);
                    if self.active >= i && self.active > 0 {
                        self.active -= 1;
                    }
                    self.sync_watches();
                }
            }
            Action::SelectTab(i) => self.active = i.min(self.tabs.len() - 1),
            Action::Repaint(after) => self.ctx.request_repaint_after(after),
            Action::PrefetchMenu(paths) => {
                if self.menu_state.requested.insert(paths.clone()) {
                    self.apply(Action::BuildMenu(paths));
                }
            }
            Action::BuildMenu(paths) => {
                let (tx, ctx, key) = (self.tx.clone(), self.ctx.clone(), paths.clone());
                self.menu.build(paths, move |items| {
                    let _ = tx.send(Msg::MenuReady(key.clone(), items));
                    ctx.request_repaint();
                });
            }
            Action::InvokeMenu(paths, trail) => {
                self.menu_state.cache.remove(&paths);
                self.menu_state.requested.remove(&paths);
                self.menu.invoke(paths, trail, self.hwnd);
                // The command may delete what Space usage lists; drop items once they're gone.
                self.storage.prune_until = Some(Instant::now() + Duration::from_secs(20));
            }
            Action::BackgroundProperties => {
                if let Some(p) = self.tabs[t].loc.folder() {
                    shell::properties(self.hwnd, p);
                }
            }
            Action::StartRename(p) => {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.tabs[t].rename = Some((p, name, false));
            }
            Action::CommitRename(p, name) => {
                self.tabs[t].rename = None;
                let old = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !name.trim().is_empty() && name != old {
                    self.run(FileOp::Rename(p, name.trim().to_string()));
                }
            }
            Action::Delete(permanent) => {
                let paths: Vec<PathBuf> = self.tabs[t]
                    .selection()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
                if !paths.is_empty() {
                    self.run(FileOp::Delete(paths, permanent));
                }
            }
            Action::DeletePaths(paths) => {
                self.run(FileOp::Delete(paths, false));
                self.storage.prune_until = Some(Instant::now() + Duration::from_secs(20));
            }
            Action::ClipPaths(paths, cut) => {
                shell::set_clipboard(&paths, cut);
                self.toast(format!(
                    "{} {} item{}",
                    if cut { "Cut" } else { "Copied" },
                    paths.len(),
                    plural(paths.len())
                ));
            }
            Action::PropertiesOf(p) => shell::properties(self.hwnd, &p),
            Action::CopyPathsText(paths) => {
                let text = paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.ctx.copy_text(text);
                self.toast("Path copied");
            }
            Action::Copy(cut) => {
                let paths: Vec<PathBuf> = self.tabs[t]
                    .selection()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
                if !paths.is_empty() {
                    shell::set_clipboard(&paths, cut);
                    self.toast(format!(
                        "{} {} item{}",
                        if cut { "Cut" } else { "Copied" },
                        paths.len(),
                        plural(paths.len())
                    ));
                }
            }
            Action::Paste => {
                let Some(dst) = self.tabs[t].loc.folder().map(Path::to_path_buf) else {
                    return;
                };
                if let Some((files, cut)) = shell::get_clipboard() {
                    self.run(if cut {
                        FileOp::Move(files, dst)
                    } else {
                        FileOp::Copy(files, dst)
                    });
                }
            }
            Action::Drop(files) => {
                // Our own drag landing back in the folder it came from: nothing to do.
                let dst = self.tabs[t].loc.folder().map(Path::to_path_buf);
                if files
                    .iter()
                    .all(|f| self.dragged.contains(f) && f.parent() == dst.as_deref())
                {
                    return;
                }
                if let Some(dst) = dst {
                    self.run(FileOp::Copy(files, dst));
                }
            }
            Action::NewFolder => {
                let Some(dir) = self.tabs[t].loc.folder().map(Path::to_path_buf) else {
                    return;
                };
                let path = (1..)
                    .map(|n| {
                        dir.join(if n == 1 {
                            "New folder".to_string()
                        } else {
                            format!("New folder ({n})")
                        })
                    })
                    .find(|p| !p.exists())
                    .unwrap();
                match std::fs::create_dir(&path) {
                    Ok(()) => {
                        let s = self.settings.clone();
                        let tab = &mut self.tabs[t];
                        if let Ok(md) = std::fs::metadata(&path) {
                            let name = path.file_name().unwrap().to_string_lossy().into_owned();
                            tab.entries
                                .push(Entry::from_meta(path.clone(), name.clone(), &md));
                            tab.rebuild_view(&s);
                            tab.selected = HashSet::from([path.clone()]);
                            tab.scroll_to =
                                tab.view.iter().position(|&i| tab.list()[i].path == path);
                            tab.cursor = tab.scroll_to;
                            tab.rename = Some((path, name, false));
                        }
                    }
                    Err(e) => self.toast(format!("Could not create folder: {e}")),
                }
            }
            Action::Terminal => {
                if let Some(p) = self.tabs[t].loc.folder() {
                    shell::open_terminal(p);
                }
            }
            Action::Search => self.start_search(t),
            Action::Resort => {
                let s = self.settings.clone();
                for tab in &mut self.tabs {
                    tab.rebuild_view(&s);
                }
            }
            Action::CopyPath => {
                let tab = &self.tabs[t];
                let sel = tab.selection();
                let text = if sel.is_empty() {
                    tab.loc
                        .folder()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                } else {
                    sel.iter()
                        .map(|e| e.path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                self.ctx.copy_text(text);
                self.toast("Path copied");
            }
            Action::RebuildIndex => self.rebuild_index(),
        }
    }

    // ---------- input ----------

    fn keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let typing = ctx.egui_wants_keyboard_input();
        let (events, m, dropped, back_btn, fwd_btn) = ctx.input(|i| {
            (
                i.events.clone(),
                i.modifiers,
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
                i.pointer.button_pressed(egui::PointerButton::Extra1),
                i.pointer.button_pressed(egui::PointerButton::Extra2),
            )
        });
        if !dropped.is_empty() {
            actions.push(Action::Drop(dropped));
        }
        if back_btn {
            actions.push(Action::Back);
        }
        if fwd_btn {
            actions.push(Action::Forward);
        }

        let paste_down = shell::paste_keys_down() && ctx.input(|i| i.focused);
        if paste_down && !self.paste_was_down && !typing {
            actions.push(Action::Paste);
        }
        self.paste_was_down = paste_down;

        for ev in &events {
            match ev {
                egui::Event::Copy if !typing => actions.push(Action::Copy(false)),
                egui::Event::Cut if !typing => actions.push(Action::Copy(true)),
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let cmd = modifiers.command;
                    match key {
                        Key::T if cmd => actions.push(Action::NewTab),
                        Key::W if cmd => actions.push(Action::CloseTab(self.active)),
                        Key::Tab if cmd => {
                            let n = self.tabs.len();
                            let next = if modifiers.shift {
                                (self.active + n - 1) % n
                            } else {
                                (self.active + 1) % n
                            };
                            actions.push(Action::SelectTab(next));
                        }
                        Key::L if cmd => {
                            let tab = &mut self.tabs[self.active];
                            tab.address = Some(
                                tab.loc
                                    .folder()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default(),
                            );
                        }
                        Key::F if cmd => self.tabs[self.active].focus_search = true,
                        Key::H if cmd => {
                            self.settings.show_hidden = !self.settings.show_hidden;
                            self.settings.show_system = self.settings.show_hidden;
                            actions.push(Action::Resort);
                            actions.push(Action::Search);
                        }
                        Key::N if cmd && modifiers.shift => actions.push(Action::NewFolder),
                        Key::F5 => actions.push(Action::Refresh),
                        Key::P if modifiers.alt => self.settings.preview = !self.settings.preview,
                        Key::ArrowLeft if modifiers.alt => actions.push(Action::Back),
                        Key::ArrowRight if modifiers.alt => actions.push(Action::Forward),
                        Key::ArrowUp if modifiers.alt => actions.push(Action::Up),
                        _ if typing => {}
                        Key::Backspace => actions.push(Action::Up),
                        Key::F2 => {
                            if let Some(e) = self.tabs[self.active].selection().first() {
                                actions.push(Action::StartRename(e.path.clone()));
                            }
                        }
                        Key::Delete => actions.push(Action::Delete(modifiers.shift)),
                        Key::A if cmd => {
                            let tab = &mut self.tabs[self.active];
                            tab.selected = tab
                                .view
                                .iter()
                                .map(|&i| tab.list()[i].path.clone())
                                .collect();
                        }
                        Key::Escape => {
                            let tab = &mut self.tabs[self.active];
                            if !tab.query.is_empty() {
                                tab.query.clear();
                                actions.push(Action::Search);
                            } else {
                                tab.selected.clear();
                            }
                        }
                        Key::Enter => {
                            let tab = &self.tabs[self.active];
                            let sel = tab.selection();
                            if sel.len() == 1 || (sel.len() > 1 && sel.iter().all(|e| !e.is_dir)) {
                                for e in sel {
                                    actions.push(Action::Open(e));
                                }
                            } else if let Some(e) = tab.cursor.and_then(|c| tab.entry_at(c)) {
                                actions.push(Action::Open(e.clone()));
                            }
                        }
                        Key::ArrowDown
                        | Key::ArrowUp
                        | Key::Home
                        | Key::End
                        | Key::PageDown
                        | Key::PageUp => {
                            let tab = &mut self.tabs[self.active];
                            let n = tab.view.len();
                            if n == 0 {
                                continue;
                            }
                            let cur = tab.cursor.unwrap_or(0) as isize;
                            let to = match key {
                                Key::ArrowDown => cur + 1,
                                Key::ArrowUp => cur - 1,
                                Key::PageDown => cur + 20,
                                Key::PageUp => cur - 20,
                                Key::Home => 0,
                                _ => n as isize - 1,
                            };
                            let to = if tab.cursor.is_none() {
                                0
                            } else {
                                to.clamp(0, n as isize - 1) as usize
                            };
                            select_to(tab, to, modifiers.shift, false);
                            tab.scroll_to = Some(to);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let _ = m;
    }

    // ---------- drawing ----------

    fn tab_strip(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (i, tab) in self.tabs.iter().enumerate() {
                let active = i == self.active;
                let title = tab.loc.title();
                let galley = ui.painter().layout_no_wrap(
                    title.clone(),
                    egui::FontId::proportional(13.0),
                    ui.visuals().text_color(),
                );
                let w = (galley.size().x + 64.0).clamp(120.0, 220.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
                let v = ui.visuals();
                let fill = if active {
                    v.panel_fill
                } else if resp.hovered() {
                    v.faint_bg_color
                } else {
                    Color32::TRANSPARENT
                };
                let r = CornerRadius {
                    nw: 6,
                    ne: 6,
                    sw: 0,
                    se: 0,
                };
                ui.painter().rect_filled(rect, r, fill);
                let icon_rect = egui::Rect::from_center_size(
                    rect.left_center() + vec2(18.0, 0.0),
                    vec2(14.0, 14.0),
                );
                let (ic, col) = match tab.loc {
                    Loc::ThisPc => (Icon::Pc, v.text_color()),
                    Loc::Storage => (Icon::Storage, v.text_color()),
                    Loc::Folder(_) => (Icon::Folder, theme::FOLDER),
                };
                icons::paint(ui.painter(), icon_rect, ic, col);
                let text_col = if active {
                    v.text_color()
                } else {
                    v.weak_text_color()
                };
                ui.painter()
                    .with_clip_rect(rect.shrink2(vec2(30.0, 0.0)).translate(vec2(4.0, 0.0)))
                    .text(
                        rect.left_center() + vec2(32.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        title,
                        egui::FontId::proportional(13.0),
                        text_col,
                    );
                if self.tabs.len() > 1 && (active || resp.hovered()) {
                    let close = egui::Rect::from_center_size(
                        rect.right_center() - vec2(16.0, 0.0),
                        vec2(20.0, 20.0),
                    );
                    let cr =
                        ui.interact(close, ui.scope_id().with(("close", tab.id)), Sense::click());
                    if cr.hovered() {
                        ui.painter().rect_filled(
                            close,
                            CornerRadius::same(4),
                            v.widgets.active.bg_fill,
                        );
                    }
                    icons::paint(
                        ui.painter(),
                        close.shrink(5.0),
                        Icon::Close,
                        v.weak_text_color(),
                    );
                    if cr.clicked() {
                        actions.push(Action::CloseTab(i));
                        continue;
                    }
                }
                if resp.clicked() {
                    actions.push(Action::SelectTab(i));
                }
                if resp.middle_clicked() {
                    actions.push(Action::CloseTab(i));
                }
            }
            if icons::button(ui, Icon::Plus, true, "New tab (Ctrl+T)").clicked() {
                actions.push(Action::NewTab);
            }
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let t = self.active;
        ui.horizontal(|ui| {
            let tab = &self.tabs[t];
            if icons::button(ui, Icon::Back, !tab.back.is_empty(), "Back (Alt+Left)").clicked() {
                actions.push(Action::Back);
            }
            if icons::button(
                ui,
                Icon::Forward,
                !tab.fwd.is_empty(),
                "Forward (Alt+Right)",
            )
            .clicked()
            {
                actions.push(Action::Forward);
            }
            if icons::button(ui, Icon::Up, tab.loc.folder().is_some(), "Up (Alt+Up)").clicked() {
                actions.push(Action::Up);
            }
            if icons::button(ui, Icon::Refresh, true, "Refresh (F5)").clicked() {
                actions.push(Action::Refresh);
            }
            ui.add_space(4.0);

            let search_w = 300.0;
            let crumb_w = (ui.available_width() - search_w - 170.0).max(120.0);
            self.address_bar(ui, crumb_w, actions);
            ui.add_space(6.0);
            self.search_box(ui, search_w, actions);
            ui.add_space(4.0);
            let s = &mut self.settings;
            if icons::toggle(ui, Icon::List, true, !s.grid, "Details view").clicked() {
                s.grid = false;
            }
            if icons::toggle(ui, Icon::Grid, true, s.grid, "Thumbnail view").clicked() {
                s.grid = true;
            }
            if icons::toggle(ui, Icon::Panel, true, s.preview, "Preview pane (Alt+P)").clicked() {
                s.preview = !s.preview;
            }
            self.more_menu(ui, actions);
        });
    }

    fn address_bar(&mut self, ui: &mut egui::Ui, width: f32, actions: &mut Vec<Action>) {
        let tab = &mut self.tabs[self.active];
        let (rect, bg) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
        let v = ui.visuals().clone();
        let editing = tab.address.is_some();
        ui.painter().rect(
            rect,
            CornerRadius::same(5),
            v.extreme_bg_color,
            Stroke::new(
                1.0,
                if editing {
                    theme::ACCENT
                } else {
                    v.widgets.noninteractive.bg_stroke.color
                },
            ),
            egui::StrokeKind::Inside,
        );
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(8.0, 2.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.set_clip_rect(rect.shrink(1.0));

        if let Some(text) = tab.address.as_mut() {
            let resp = child.add(
                egui::TextEdit::singleline(text)
                    .frame(egui::Frame::NONE)
                    .desired_width(f32::INFINITY)
                    .align(egui::Align2::LEFT_CENTER),
            );
            if !resp.has_focus() && !resp.lost_focus() {
                resp.request_focus();
            }
            if resp.lost_focus() {
                let entered = child.input(|i| i.key_pressed(Key::Enter));
                let typed = std::mem::take(text);
                tab.address = None;
                if entered {
                    let p = PathBuf::from(typed.trim().trim_matches('"'));
                    if typed.trim().eq_ignore_ascii_case("this pc") || typed.trim().is_empty() {
                        actions.push(Action::Go(Loc::ThisPc));
                    } else if p.is_dir() {
                        actions.push(Action::Go(Loc::Folder(p)));
                    } else if p.exists() {
                        shell::open(self.hwnd, &p);
                    } else {
                        self.toast =
                            Some((format!("Can't find \"{}\"", p.display()), Instant::now()));
                    }
                }
            }
            return;
        }

        if bg.clicked() {
            tab.address = Some(
                tab.loc
                    .folder()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            );
        }
        let weak = v.weak_text_color();
        let mut crumbs: Vec<(String, Loc)> = vec![("This PC".into(), Loc::ThisPc)];
        if tab.loc == Loc::Storage {
            crumbs.push(("Storage".into(), Loc::Storage));
        }
        if let Loc::Folder(p) = &tab.loc {
            let mut anc: Vec<&Path> = p.ancestors().collect();
            anc.reverse();
            for a in anc {
                let label = a
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| {
                        a.display()
                            .to_string()
                            .trim_end_matches(['\\', '/'])
                            .to_string()
                    });
                if !label.is_empty() || a == Path::new("/") {
                    let label = if label.is_empty() { "/".into() } else { label };
                    crumbs.push((label, Loc::Folder(a.to_path_buf())));
                }
            }
        }
        let skip = crumbs.len().saturating_sub(6);
        child.spacing_mut().item_spacing.x = 0.0;
        for (k, (label, loc)) in crumbs.into_iter().enumerate() {
            if k > 0 && k <= skip {
                if k == skip {
                    child.label(RichText::new("\u{2026}").color(weak));
                }
                continue;
            }
            if k > 0 {
                child.label(RichText::new("  \u{203A}  ").color(weak));
            }
            let r = child.add(
                egui::Button::new(label)
                    .frame(false)
                    .min_size(vec2(0.0, 22.0)),
            );
            if r.clicked() {
                actions.push(Action::Go(loc.clone()));
            }
            if r.middle_clicked() {
                if let Loc::Folder(p) = loc {
                    actions.push(Action::GoNewTab(p));
                }
            }
        }
    }

    fn search_box(&mut self, ui: &mut egui::Ui, width: f32, actions: &mut Vec<Action>) {
        let ready = self.index.ready();
        let tab = &mut self.tabs[self.active];
        let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
        let v = ui.visuals().clone();
        ui.painter().rect(
            rect,
            CornerRadius::same(5),
            v.extreme_bg_color,
            Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color),
            egui::StrokeKind::Inside,
        );
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(vec2(8.0, 2.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        icons::small(&mut child, Icon::Search, v.weak_text_color());
        child.add_space(4.0);

        let scope_w = 92.0;
        let hint = match (tab.scope, &tab.loc) {
            (Scope::Here, Loc::Folder(_)) => format!("Search {}", tab.loc.title()),
            _ => "Search all drives".to_string(),
        };
        let resp = child.add(
            egui::TextEdit::singleline(&mut tab.query)
                .hint_text(hint)
                .frame(egui::Frame::NONE)
                .desired_width(child.available_width() - scope_w)
                .align(egui::Align2::LEFT_CENTER),
        );
        if tab.focus_search {
            resp.request_focus();
            tab.focus_search = false;
        }
        if resp.has_focus() {
            tab.filters_open = true;
        }
        let resp =
            resp.on_hover_text("Type part of a name. Add ext:pdf or *.psd to match a file type.");
        if resp.changed() {
            actions.push(Action::Search);
        }
        if resp.has_focus() && child.input(|i| i.key_pressed(Key::Escape)) {
            tab.query.clear();
            actions.push(Action::Search);
        }

        // Scope switch: this folder or every drive.
        child.spacing_mut().item_spacing.x = 0.0;
        for (scope, label, tip) in [
            (
                Scope::Here,
                "Here",
                "Search this folder and everything under it",
            ),
            (Scope::Everywhere, "All", "Search every drive"),
        ] {
            let on = tab.scope == scope;
            let b = egui::Button::new(RichText::new(label).size(12.0).color(if on {
                v.text_color()
            } else {
                v.weak_text_color()
            }))
            .fill(if on {
                v.faint_bg_color
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(CornerRadius::same(4))
            .min_size(vec2(44.0, 22.0));
            if child.add(b).on_hover_text(tip).clicked() && !on {
                tab.scope = scope;
                actions.push(Action::Search);
            }
        }
        if !ready && !tab.query.is_empty() {
            child
                .ctx()
                .request_repaint_after(Duration::from_millis(500));
        }
    }

    fn more_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let resp = icons::button(ui, Icon::More, true, "View and settings");
        egui::Popup::menu(&resp).show(|ui| {
            ui.set_min_width(240.0);
            let s = &mut self.settings;
            let mut changed = false;
            changed |= ui
                .checkbox(&mut s.show_hidden, "Show hidden items   (Ctrl+H)")
                .changed();
            changed |= ui
                .checkbox(&mut s.show_system, "Show protected system files")
                .changed();
            ui.checkbox(&mut s.show_attrs, "Show attributes column");
            ui.checkbox(&mut s.auto_update, "Check for updates automatically");
            if changed {
                actions.push(Action::Resort);
                actions.push(Action::Search);
            }
            ui.separator();
            let before = s.theme;
            ui.horizontal(|ui| {
                ui.label("Theme");
                ui.selectable_value(&mut s.theme, ThemeChoice::System, "System");
                ui.selectable_value(&mut s.theme, ThemeChoice::Light, "Light");
                ui.selectable_value(&mut s.theme, ThemeChoice::Dark, "Dark");
            });
            if before != s.theme {
                self.ctx.set_theme(match s.theme {
                    ThemeChoice::System => egui::ThemePreference::System,
                    ThemeChoice::Light => egui::ThemePreference::Light,
                    ThemeChoice::Dark => egui::ThemePreference::Dark,
                });
            }
            ui.separator();
            if ui.button("New folder   (Ctrl+Shift+N)").clicked() {
                actions.push(Action::NewFolder);
            }
            if ui.button("Open terminal here").clicked() {
                actions.push(Action::Terminal);
            }
            if ui.button("Copy path").clicked() {
                actions.push(Action::CopyPath);
            }
            if ui.button("Rebuild search index").clicked() {
                actions.push(Action::RebuildIndex);
            }
            if let Some(p) = self.tabs[self.active].loc.folder() {
                if ui.button("Show what takes space here").clicked() {
                    let req = self.storage.start_scan(p.to_path_buf());
                    actions.push(Action::Go(Loc::Storage));
                    actions.push(Action::Storage(req));
                }
            }
            if ui.button("Check for updates").clicked() {
                actions.push(Action::CheckUpdates);
            }
            ui.separator();
            ui.label(
                RichText::new(format!("Quiver {}", env!("CARGO_PKG_VERSION")))
                    .small()
                    .weak(),
            );
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let cur = self.tabs[self.active].loc.clone();
        ui.add_space(8.0);
        section(ui, "Quick access");
        for (name, path) in &self.quick {
            let r = side_item(
                ui,
                Icon::Folder,
                theme::FOLDER,
                name,
                cur.folder() == Some(path.as_path()),
            );
            if r.clicked() {
                actions.push(Action::Go(Loc::Folder(path.clone())));
            }
            if r.middle_clicked() {
                actions.push(Action::GoNewTab(path.clone()));
            }
        }
        ui.add_space(10.0);
        section(ui, "This PC");
        let text = ui.visuals().text_color();
        if side_item(ui, Icon::Pc, text, "This PC", cur == Loc::ThisPc).clicked() {
            actions.push(Action::Go(Loc::ThisPc));
        }
        for d in &self.drives {
            let r = side_item(
                ui,
                Icon::Drive,
                text,
                &d.label,
                cur.folder() == Some(d.path.as_path()),
            );
            if r.clicked() {
                actions.push(Action::Go(Loc::Folder(d.path.clone())));
            }
            if r.middle_clicked() {
                actions.push(Action::GoNewTab(d.path.clone()));
            }
        }
        if side_item(ui, Icon::Storage, text, "Storage", cur == Loc::Storage).clicked() {
            actions.push(Action::Go(Loc::Storage));
        }
    }

    /// Type filter chips, shown while searching.
    fn filter_row(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let tab = &mut self.tabs[self.active];
        let weak = theme::weak(ui);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            for k in Kind::ALL {
                let on = tab.kind == k;
                let text = RichText::new(k.label()).size(12.0).color(if on {
                    ui.visuals().text_color()
                } else {
                    weak
                });
                let b = egui::Button::new(text)
                    .fill(if on {
                        ui.visuals().selection.bg_fill
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if on { theme::ACCENT } else { theme::border(ui) },
                    ))
                    .corner_radius(CornerRadius::same(4))
                    .min_size(vec2(0.0, 24.0));
                if ui.add(b).clicked() && !on {
                    tab.kind = k;
                    actions.push(Action::Search);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new(RichText::new("Clear").size(12.0)).frame(false))
                    .clicked()
                {
                    tab.query.clear();
                    tab.kind = Kind::Any;
                    tab.filters_open = false;
                    actions.push(Action::Search);
                }
            });
        });
    }

    fn this_pc(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new("Drives").size(15.0).strong());
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(16.0);
            ui.spacing_mut().item_spacing = vec2(12.0, 12.0);
            for d in &self.drives {
                let (rect, resp) = ui.allocate_exact_size(vec2(280.0, 72.0), Sense::click());
                let v = ui.visuals();
                let fill = if resp.hovered() {
                    v.faint_bg_color
                } else {
                    v.panel_fill
                };
                ui.painter().rect(
                    rect,
                    CornerRadius::same(8),
                    fill,
                    Stroke::new(1.0, theme::border(ui)),
                    egui::StrokeKind::Inside,
                );
                let p = ui.painter();
                icons::paint(
                    p,
                    egui::Rect::from_center_size(
                        rect.left_center() + vec2(28.0, 0.0),
                        vec2(26.0, 26.0),
                    ),
                    Icon::Drive,
                    v.text_color(),
                );
                let x = rect.left() + 56.0;
                p.text(
                    egui::pos2(x, rect.top() + 18.0),
                    egui::Align2::LEFT_CENTER,
                    &d.label,
                    egui::FontId::proportional(13.5),
                    v.text_color(),
                );
                if d.total > 0 {
                    let used = 1.0 - d.free as f32 / d.total as f32;
                    let bar = egui::Rect::from_min_size(
                        egui::pos2(x, rect.top() + 34.0),
                        vec2(rect.right() - x - 16.0, 6.0),
                    );
                    p.rect_filled(bar, CornerRadius::same(2), v.widgets.active.bg_fill);
                    let col = if used > 0.9 {
                        Color32::from_rgb(0xD9, 0x4F, 0x4F)
                    } else {
                        theme::ACCENT
                    };
                    p.rect_filled(
                        egui::Rect::from_min_size(bar.min, vec2(bar.width() * used, bar.height())),
                        CornerRadius::same(2),
                        col,
                    );
                    p.text(
                        egui::pos2(x, rect.top() + 54.0),
                        egui::Align2::LEFT_CENTER,
                        format!(
                            "{} free of {}",
                            listing::fmt_size(d.free),
                            listing::fmt_size(d.total)
                        ),
                        egui::FontId::proportional(12.0),
                        v.weak_text_color(),
                    );
                }
                if resp.clicked() {
                    actions.push(Action::Go(Loc::Folder(d.path.clone())));
                }
                if resp.middle_clicked() {
                    actions.push(Action::GoNewTab(d.path.clone()));
                }
            }
        });
    }

    fn file_table(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let s = self.settings.clone();
        let menu = &mut self.menu_state;
        let tab = &mut self.tabs[self.active];
        let mods = ui.input(|i| i.modifiers);

        background(ui, tab, actions);

        let show_folder = tab.index_search;
        let weak = theme::weak(ui);
        let mut sort_click: Option<SortKey> = None;
        let mut table = TableBuilder::new(ui)
            .id_salt(show_folder)
            .striped(false)
            .resizable(true)
            .sense(Sense::click_and_drag())
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(
                Column::initial(if show_folder { 280.0 } else { 340.0 })
                    .at_least(160.0)
                    .clip(true),
            );
        if show_folder {
            table = table.column(Column::initial(260.0).at_least(80.0).clip(true));
        }
        table = table
            .column(Column::initial(150.0).at_least(80.0).clip(true))
            .column(Column::initial(130.0).at_least(60.0).clip(true))
            .column(Column::initial(90.0).at_least(50.0).clip(true));
        if s.show_attrs {
            table = table.column(Column::initial(70.0).clip(true));
        }
        table = table.column(Column::remainder());
        if let Some(r) = tab.scroll_to.take() {
            table = table.scroll_to_row(r, None);
        }

        let mut cols: Vec<(&str, Option<SortKey>)> = vec![("Name", Some(SortKey::Name))];
        if show_folder {
            cols.push(("Folder", Some(SortKey::Folder)));
        }
        cols.extend([
            ("Date modified", Some(SortKey::Modified)),
            ("Type", Some(SortKey::Kind)),
            ("Size", Some(SortKey::Size)),
        ]);
        if s.show_attrs {
            cols.push(("Attributes", None));
        }
        cols.push(("", None));

        table
            .header(30.0, |mut h| {
                for (label, key) in &cols {
                    h.col(|ui| {
                        let mut text = RichText::new(*label).size(12.0).color(weak);
                        if key.is_some() && *key == Some(s.sort) {
                            text = RichText::new(format!(
                                "{label}  {}",
                                if s.asc { "\u{2191}" } else { "\u{2193}" }
                            ))
                            .size(12.0);
                        }
                        let r = ui.add(egui::Label::new(text).sense(if key.is_some() {
                            Sense::click()
                        } else {
                            Sense::hover()
                        }));
                        if r.clicked() {
                            sort_click = *key;
                        }
                    });
                }
            })
            .body(|body| {
                let n = tab.view.len();
                body.rows(ROW_H, n, |mut row| {
                    let pos = row.index();
                    let li = tab.view[pos];
                    let list = if tab.index_search {
                        &mut tab.results
                    } else {
                        &mut tab.entries
                    };
                    let e = &mut list[li];
                    if !e.meta_loaded {
                        e.load_meta();
                    }
                    let e = e.clone();
                    let selected = tab.selected.contains(&e.path);
                    row.set_selected(selected);
                    let fade = if e.attrs.hidden { 0.55 } else { 1.0 };

                    let mut rename_done: Option<Option<String>> = None;
                    row.col(|ui| {
                        ui.add_space(6.0);
                        let (icon, col) = if e.is_dir {
                            (Icon::Folder, theme::FOLDER)
                        } else {
                            (Icon::File, icons::file_color(e.extension().as_deref()))
                        };
                        icons::small(ui, icon, col.gamma_multiply(fade));
                        ui.add_space(6.0);
                        if let Some((rp, text, focused)) =
                            tab.rename.as_mut().filter(|(p, _, _)| *p == e.path)
                        {
                            let r = ui.add(
                                egui::TextEdit::singleline(text)
                                    .desired_width(ui.available_width() - 8.0),
                            );
                            if !*focused {
                                r.request_focus();
                                *focused = true;
                            }
                            if r.lost_focus() {
                                let cancel = ui.input(|i| i.key_pressed(Key::Escape));
                                rename_done = Some(if cancel { None } else { Some(text.clone()) });
                                let _ = rp;
                            }
                        } else {
                            let mut name = RichText::new(&e.name);
                            name = name.color(ui.visuals().text_color().gamma_multiply(fade));
                            let r = ui.add(egui::Label::new(name).truncate().selectable(false));
                            if let Some(t) = &e.link_target {
                                r.on_hover_text(format!("Points to {}", t.display()));
                            }
                        }
                    });
                    match rename_done {
                        Some(Some(new)) => actions.push(Action::CommitRename(e.path.clone(), new)),
                        Some(None) => tab.rename = None,
                        None => {}
                    }
                    if show_folder {
                        row.col(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(e.folder.clone().unwrap_or_default()).color(weak),
                                )
                                .truncate(),
                            );
                        });
                    }
                    row.col(|ui| {
                        ui.label(
                            RichText::new(e.modified.map(listing::fmt_time).unwrap_or_default())
                                .color(weak),
                        );
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(&e.kind).color(weak)).truncate());
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(e.size.map(listing::fmt_size).unwrap_or_default())
                                    .color(weak),
                            );
                        });
                    });
                    if s.show_attrs {
                        row.col(|ui| {
                            ui.label(
                                RichText::new(e.attrs.short())
                                    .monospace()
                                    .size(11.5)
                                    .color(weak),
                            );
                        });
                    }
                    row.col(|_| {});

                    let r = row.response();
                    if r.clicked() {
                        select_to(tab, pos, mods.shift, mods.command);
                    }
                    if r.double_clicked() {
                        actions.push(Action::Open(e.clone()));
                    }
                    if r.middle_clicked() && e.is_dir {
                        actions.push(Action::GoNewTab(e.path.clone()));
                    }
                    if r.secondary_clicked() && !selected {
                        select_to(tab, pos, false, false);
                    }
                    if r.hovered() {
                        prefetch_on_hover(menu, tab, &e.path, actions);
                    }
                    r.context_menu(|ui| {
                        shell_menu_ui(ui, menu_paths(tab, &e.path), menu, true, actions)
                    });
                    if r.drag_started() {
                        start_drag(tab, pos, selected, actions);
                    }
                });
            });

        if let Some(k) = sort_click {
            if self.settings.sort == k {
                self.settings.asc = !self.settings.asc;
            } else {
                self.settings.sort = k;
                self.settings.asc = !matches!(k, SortKey::Modified | SortKey::Size);
            }
            actions.push(Action::Resort);
        }
    }

    fn grid_view(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let menu = &mut self.menu_state;
        let tab = &mut self.tabs[self.active];
        let mods = ui.input(|i| i.modifiers);
        background(ui, tab, actions);
        let (tile_w, tile_h) = (124.0, 142.0);
        let cols = ((ui.available_width() - 8.0) / tile_w).floor().max(1.0) as usize;
        let rows = tab.view.len().div_ceil(cols);
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(("grid", tab.id))
            .auto_shrink(false);
        if let Some(r) = tab.scroll_to.take() {
            let y = (r / cols) as f32 * tile_h;
            scroll = scroll.vertical_scroll_offset((y - tile_h).max(0.0));
        }
        let thumbs = &mut self.thumbs;
        scroll.show_rows(ui, tile_h, rows, |ui, range| {
            for row in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for col in 0..cols {
                        let pos = row * cols + col;
                        let Some(&li) = tab.view.get(pos) else { break };
                        let list = if tab.index_search {
                            &mut tab.results
                        } else {
                            &mut tab.entries
                        };
                        let e = list[li].clone();
                        let selected = tab.selected.contains(&e.path);
                        let (rect, r) =
                            ui.allocate_exact_size(vec2(tile_w, tile_h), Sense::click_and_drag());
                        let v = ui.visuals();
                        let tile = rect.shrink(4.0);
                        if selected {
                            ui.painter().rect_filled(
                                tile,
                                CornerRadius::same(6),
                                v.selection.bg_fill,
                            );
                        } else if r.hovered() {
                            ui.painter()
                                .rect_filled(tile, CornerRadius::same(6), v.faint_bg_color);
                        }
                        let img = egui::Rect::from_min_size(
                            tile.min + vec2(8.0, 8.0),
                            vec2(tile.width() - 16.0, 92.0),
                        );
                        let fade = if e.attrs.hidden { 0.55 } else { 1.0 };
                        match thumbs.get(&e.path, 96) {
                            Some(tex) => {
                                let s = tex.resolution_vec2();
                                let k = (img.width() / s.x).min(img.height() / s.y).min(1.0);
                                let r = egui::Rect::from_center_size(img.center(), s * k);
                                ui.painter().image(
                                    tex.id(),
                                    r,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    Color32::WHITE.gamma_multiply(fade),
                                );
                            }
                            None => {
                                let (icon, c) = if e.is_dir {
                                    (Icon::Folder, theme::FOLDER)
                                } else {
                                    (Icon::File, icons::file_color(e.extension().as_deref()))
                                };
                                icons::paint(
                                    ui.painter(),
                                    egui::Rect::from_center_size(img.center(), vec2(56.0, 56.0)),
                                    icon,
                                    c.gamma_multiply(fade),
                                );
                            }
                        }
                        let text_rect = egui::Rect::from_min_max(
                            egui::pos2(tile.left() + 4.0, img.bottom() + 4.0),
                            tile.max - vec2(4.0, 2.0),
                        );
                        let mut job = egui::text::LayoutJob::simple(
                            e.name.clone(),
                            egui::FontId::proportional(12.5),
                            v.text_color().gamma_multiply(fade),
                            text_rect.width(),
                        );
                        job.halign = Align::Center;
                        job.wrap.max_rows = 2;
                        let galley = ui.painter().layout_job(job);
                        ui.painter().galley(
                            egui::pos2(text_rect.center().x, text_rect.top()),
                            galley,
                            v.text_color(),
                        );
                        if r.clicked() {
                            select_to(tab, pos, mods.shift, mods.command);
                        }
                        if r.double_clicked() {
                            actions.push(Action::Open(e.clone()));
                        }
                        if r.middle_clicked() && e.is_dir {
                            actions.push(Action::GoNewTab(e.path.clone()));
                        }
                        if r.secondary_clicked() && !selected {
                            select_to(tab, pos, false, false);
                        }
                        if r.hovered() {
                            prefetch_on_hover(menu, tab, &e.path, actions);
                        }
                        r.context_menu(|ui| {
                            shell_menu_ui(ui, menu_paths(tab, &e.path), menu, true, actions)
                        });
                        if r.drag_started() {
                            start_drag(tab, pos, selected, actions);
                        }
                        if let Some(t) = &e.link_target {
                            r.on_hover_text(format!("Points to {}", t.display()));
                        }
                    }
                });
            }
        });
    }

    fn empty_state(&self, ui: &mut egui::Ui) {
        let tab = &self.tabs[self.active];
        let msg = if let Some(e) = &tab.error {
            format!("Can't open this folder.\n{e}")
        } else if tab.loading || tab.searching {
            return;
        } else if !tab.query.trim().is_empty() {
            "No matches".to_string()
        } else {
            "This folder is empty".to_string()
        };
        ui.scope_builder(UiBuilder::new().max_rect(ui.max_rect()), |ui| {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(msg).color(theme::weak(ui)));
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let weak = theme::weak(ui);
        let tab = &self.tabs[self.active];
        ui.horizontal_centered(|ui| {
            ui.add_space(4.0);
            let left = if tab.index_search {
                let mut s = format!("{} result{}", fmt_count(tab.total), plural(tab.total));
                if tab.total > tab.results.len() {
                    s += &format!(", showing the best {}", fmt_count(tab.results.len()));
                }
                s
            } else if matches!(tab.loc, Loc::ThisPc) {
                format!("{} drive{}", self.drives.len(), plural(self.drives.len()))
            } else if tab.loc == Loc::Storage {
                String::new()
            } else {
                format!("{} item{}", fmt_count(tab.view.len()), plural(tab.view.len()))
            };
            ui.label(RichText::new(left).size(12.0).color(weak));
            let sel = tab.selection();
            if !sel.is_empty() {
                let bytes: u64 = sel.iter().filter_map(|e| e.size).sum();
                let mut s = format!("{} selected", fmt_count(sel.len()));
                if bytes > 0 {
                    s += &format!(", {}", listing::fmt_size(bytes));
                }
                ui.label(RichText::new(s).size(12.0).color(weak));
            }
            if let Some((msg, at)) = &self.toast {
                if at.elapsed() < Duration::from_secs(4) {
                    ui.add_space(12.0);
                    ui.label(RichText::new(msg).size(12.0));
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                let st = &self.index;
                let building = st.building.load(std::sync::atomic::Ordering::Relaxed);
                let text = if building {
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                    format!("Indexing, {} items so far", fmt_count(st.progress.load(std::sync::atomic::Ordering::Relaxed)))
                } else if let Some(n) = st.len() {
                    format!("{} items indexed", fmt_count(n))
                } else {
                    String::new()
                };
                let fast = st.fast.load(std::sync::atomic::Ordering::Relaxed);
                let r = ui.label(RichText::new(text).size(12.0).color(weak));
                if !building && !fast {
                    r.on_hover_text("Indexed with a normal folder scan. Run Quiver as administrator to read the NTFS file table directly, which is much faster.");
                }

                match &self.update {
                    UpdateState::Available(rel) => {
                        ui.add_space(12.0);
                        let b = egui::Button::new(RichText::new(format!("Update to {}", rel.version)).size(12.0).color(Color32::WHITE))
                            .fill(theme::ACCENT)
                            .min_size(vec2(0.0, 20.0));
                        if ui.add(b).on_hover_text("Downloads the new version, installs it and restarts Quiver").clicked() {
                            self.pending_install = true;
                        }
                    }
                    UpdateState::Installing => {
                        ui.add_space(12.0);
                        ui.label(RichText::new("Installing update").size(12.0));
                    }
                    UpdateState::Idle => {}
                }
            });
        });
    }
}

/// Items a right-click applies to: the selection in the clicked item's folder.
fn menu_paths(tab: &Tab, clicked: &Path) -> Vec<PathBuf> {
    let parent = clicked.parent();
    let mut paths: Vec<PathBuf> = tab
        .selection()
        .into_iter()
        .map(|e| e.path)
        .filter(|p| p.parent() == parent)
        .collect();
    if !paths.contains(&clicked.to_path_buf()) {
        paths = vec![clicked.to_path_buf()];
    }
    paths
}

/// Reads an item's right-click menu once the mouse has rested on it briefly,
/// so the menu is ready by the time it is right-clicked.
fn prefetch_on_hover(menu: &mut MenuState, tab: &Tab, path: &Path, actions: &mut Vec<Action>) {
    const DWELL: Duration = Duration::from_millis(120);
    match &menu.hover {
        Some((p, since)) if p == path => {
            if since.elapsed() >= DWELL {
                let paths = menu_paths(tab, path);
                if !menu.cache.contains_key(&paths) && !menu.requested.contains(&paths) {
                    actions.push(Action::PrefetchMenu(paths));
                }
                return;
            }
        }
        _ => menu.hover = Some((path.to_path_buf(), Instant::now())),
    }
    // Wake up when the dwell time has passed, even if the mouse stays still.
    actions.push(Action::Repaint(DWELL));
}

fn shell_menu_ui(
    ui: &mut egui::Ui,
    paths: Vec<PathBuf>,
    state: &mut MenuState,
    can_rename: bool,
    actions: &mut Vec<Action>,
) {
    ui.set_min_width(220.0);
    if state.paths != paths {
        state.paths = paths.clone();
        state.items = state.cache.get(&paths).cloned();
        state.shown = state
            .items
            .clone()
            .or_else(|| state.types.get(&type_key(&paths)).cloned());
        state.asked = Some(Instant::now());
        // Still ask: the worker answers from its own cache at once, and makes sure the
        // menu object needed to run a command exists.
        actions.push(Action::BuildMenu(paths.clone()));
    }
    if let Some(exact) = state.items.as_ref().filter(|i| !i.is_empty()) {
        state.shown = Some(exact.clone());
    }
    let pending = state.items.is_none();
    if pending {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
    match state.shown.as_ref().filter(|i| !i.is_empty()) {
        Some(items) => menu_items(ui, items, &paths, &[], can_rename, actions),
        // First time for this type, or the shell menu is unavailable: the basics, right away.
        None => {
            let basics: [(&str, Action); 5] = [
                ("Rename", Action::StartRename(paths[0].clone())),
                ("Copy", Action::ClipPaths(paths.clone(), false)),
                ("Cut", Action::ClipPaths(paths.clone(), true)),
                ("Delete", Action::DeletePaths(paths.clone())),
                ("Copy path", Action::CopyPathsText(paths.clone())),
            ];
            for (label, action) in basics {
                if label == "Rename" && !can_rename {
                    continue;
                }
                if ui.button(label).clicked() {
                    actions.push(action);
                    ui.close();
                }
            }
            if pending {
                ui.label(
                    RichText::new("Loading more")
                        .size(12.0)
                        .color(theme::weak(ui)),
                );
            }
        }
    }
}

fn menu_items(
    ui: &mut egui::Ui,
    items: &[MenuItem],
    paths: &[PathBuf],
    trail: &[String],
    can_rename: bool,
    actions: &mut Vec<Action>,
) {
    for item in items {
        if item.verb == "rename" && !can_rename {
            continue;
        }
        let mut here = trail.to_vec();
        here.push(item.text.clone());
        if item.separator {
            ui.separator();
        } else if !item.children.is_empty() {
            ui.menu_button(&item.text, |ui| {
                ui.set_min_width(200.0);
                menu_items(ui, &item.children, paths, &here, can_rename, actions);
            });
        } else {
            let b = egui::Button::new(&item.text).shortcut_text(item.hint.as_str());
            if ui.add_enabled(item.enabled, b).clicked() {
                // Core commands run in Quiver on exactly these items; the rest go to the shell.
                actions.push(match item.verb.as_str() {
                    "rename" => Action::StartRename(paths[0].clone()),
                    "delete" => Action::DeletePaths(paths.to_vec()),
                    "copy" => Action::ClipPaths(paths.to_vec(), false),
                    "cut" => Action::ClipPaths(paths.to_vec(), true),
                    "properties" => Action::PropertiesOf(paths[0].clone()),
                    _ => Action::InvokeMenu(paths.to_vec(), here),
                });
                ui.close();
            }
        }
    }
}

fn start_drag(tab: &mut Tab, pos: usize, selected: bool, actions: &mut Vec<Action>) {
    if !selected {
        select_to(tab, pos, false, false);
    }
    let paths: Vec<PathBuf> = tab.selection().into_iter().map(|e| e.path).collect();
    // The shell can only drag items that share a folder.
    let parent = paths
        .first()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let paths: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| p.parent().map(Path::to_path_buf) == parent)
        .collect();
    if !paths.is_empty() {
        actions.push(Action::DragOut(paths));
    }
}

/// Clicks on empty space: clear the selection, or open the folder menu.
fn background(ui: &mut egui::Ui, tab: &mut Tab, actions: &mut Vec<Action>) {
    let bg = ui.interact(
        ui.available_rect_before_wrap(),
        ui.scope_id().with("bg"),
        Sense::click(),
    );
    if bg.clicked() {
        tab.selected.clear();
    }
    let in_folder = tab.loc.folder().is_some();
    bg.context_menu(|ui| {
        ui.set_min_width(200.0);
        if ui
            .add_enabled(in_folder, egui::Button::new("New folder"))
            .clicked()
        {
            actions.push(Action::NewFolder);
        }
        if ui
            .add_enabled(in_folder, egui::Button::new("Paste"))
            .clicked()
        {
            actions.push(Action::Paste);
        }
        ui.separator();
        if ui.button("Refresh").clicked() {
            actions.push(Action::Refresh);
        }
        if ui
            .add_enabled(in_folder, egui::Button::new("Open terminal here"))
            .clicked()
        {
            actions.push(Action::Terminal);
        }
        if ui.button("Copy path").clicked() {
            actions.push(Action::CopyPath);
        }
        if ui
            .add_enabled(in_folder, egui::Button::new("Properties"))
            .clicked()
        {
            actions.push(Action::BackgroundProperties);
        }
    });
}

fn select_to(tab: &mut Tab, pos: usize, shift: bool, toggle: bool) {
    let Some(e) = tab.entry_at(pos) else { return };
    let path = e.path.clone();
    if shift {
        let a = tab.anchor.unwrap_or(pos);
        let (lo, hi) = (a.min(pos), a.max(pos));
        let list = tab.list();
        let range: Vec<PathBuf> = tab.view[lo..=hi]
            .iter()
            .map(|&i| list[i].path.clone())
            .collect();
        if !toggle {
            tab.selected.clear();
        }
        tab.selected.extend(range);
    } else if toggle {
        if !tab.selected.remove(&path) {
            tab.selected.insert(path);
        }
        tab.anchor = Some(pos);
    } else {
        tab.selected = HashSet::from([path]);
        tab.anchor = Some(pos);
    }
    tab.cursor = Some(pos);
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(RichText::new(title).size(11.5).color(theme::weak(ui)));
    });
    ui.add_space(2.0);
}

fn side_item(
    ui: &mut egui::Ui,
    icon: Icon,
    color: Color32,
    label: &str,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(
            rect.shrink2(vec2(4.0, 0.0)),
            CornerRadius::same(5),
            v.selection.bg_fill,
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(
            rect.shrink2(vec2(4.0, 0.0)),
            CornerRadius::same(5),
            v.faint_bg_color,
        );
    }
    icons::paint(
        ui.painter(),
        egui::Rect::from_center_size(rect.left_center() + vec2(22.0, 0.0), vec2(15.0, 15.0)),
        icon,
        color,
    );
    ui.painter().with_clip_rect(rect.shrink(2.0)).text(
        rect.left_center() + vec2(40.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        v.text_color(),
    );
    resp
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

impl eframe::App for QuiverApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(pos) = self.release_pointer.take() {
            raw.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            });
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.settings.last_folder = self.tabs[self.active].loc.folder().map(Path::to_path_buf);
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
        eframe::set_value(storage, "menus2", &self.menu_state.types);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        if self.hwnd == 0 {
            self.hwnd = window_handle(frame);
        }
        self.handle_messages();
        self.refresh_drives();
        self.thumbs.poll(ctx);
        if let Some(until) = self.storage.prune_until {
            self.storage.prune();
            if Instant::now() > until {
                self.storage.prune_until = None;
            } else {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
        }
        if self.settings.auto_update && Instant::now() >= self.update_at {
            self.update_at = Instant::now() + Duration::from_secs(6 * 3600);
            self.spawn(|| Msg::Update(update::check(), false));
        }
        // Load preview details when the single selected item changes.
        if self.settings.preview {
            let sel = self.tabs[self.active].selection();
            let one = (sel.len() == 1).then(|| sel[0].path.clone());
            if one != self.info_for {
                self.info_for = one.clone();
                if let Some(p) = one {
                    self.spawn(move || Msg::Info(preview::load_info(&p)));
                }
            }
        }

        let mut actions = Vec::new();
        self.keyboard(ctx, &mut actions);

        let v = ui.style().visuals.clone();
        egui::Panel::top("tabs")
            .frame(
                egui::Frame::new()
                    .fill(v.extreme_bg_color)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 6,
                        bottom: 0,
                    }),
            )
            .show_separator_line(false)
            .show(ui, |ui| self.tab_strip(ui, &mut actions));
        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::new()
                    .fill(v.panel_fill)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| self.toolbar(ui, &mut actions));

        egui::Panel::bottom("status")
            .exact_size(26.0)
            .frame(
                egui::Frame::new()
                    .fill(v.panel_fill)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("side")
            .default_size(210.0)
            .size_range(160.0..=360.0)
            .frame(egui::Frame::new().fill(v.panel_fill))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.sidebar(ui, &mut actions));
            });
        if self.settings.preview && !matches!(self.tabs[self.active].loc, Loc::Storage) {
            egui::Panel::right("preview")
                .default_size(300.0)
                .size_range(220.0..=560.0)
                .frame(egui::Frame::new().fill(v.panel_fill))
                .show(ui, |ui| {
                    let sel = self.tabs[self.active].selection();
                    egui::ScrollArea::vertical()
                        .id_salt("preview_scroll")
                        .show(ui, |ui| {
                            preview::pane(ui, &sel, self.info.as_ref(), &mut self.thumbs);
                        });
                });
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(v.extreme_bg_color)
                    .inner_margin(egui::Margin {
                        left: 4,
                        right: 4,
                        top: 2,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let tab = &self.tabs[self.active];
                let searching = !tab.query.trim().is_empty() || tab.kind != Kind::Any;
                match tab.loc {
                    Loc::Storage => {
                        let mut reqs = Vec::new();
                        let menu = &mut self.menu_state;
                        storage::show(
                            ui,
                            &mut self.storage,
                            &self.drives,
                            &mut reqs,
                            &mut |r, paths| {
                                r.context_menu(|ui| {
                                    shell_menu_ui(ui, paths, menu, false, &mut actions)
                                });
                            },
                        );
                        actions.extend(reqs.into_iter().map(Action::Storage));
                    }
                    Loc::ThisPc if !searching => self.this_pc(ui, &mut actions),
                    _ => {
                        if tab.filters_open || searching {
                            ui.add_space(4.0);
                            self.filter_row(ui, &mut actions);
                            ui.add_space(2.0);
                        }
                        let empty = self.tabs[self.active].view.is_empty();
                        if self.settings.grid {
                            self.grid_view(ui, &mut actions);
                        } else {
                            self.file_table(ui, &mut actions);
                        }
                        if empty {
                            self.empty_state(ui);
                        }
                    }
                }
            });

        if std::mem::take(&mut self.pending_install) {
            actions.push(Action::InstallUpdate);
        }
        for a in actions {
            self.apply(a);
        }

        let tab = &self.tabs[self.active];
        let title = match &tab.loc {
            Loc::ThisPc => "This PC - Quiver".to_string(),
            Loc::Storage => "Storage - Quiver".to_string(),
            Loc::Folder(_) => format!("{} - Quiver", tab.loc.title()),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

#[cfg(windows)]
fn window_handle(frame: &eframe::Frame) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

#[cfg(not(windows))]
fn window_handle(_: &eframe::Frame) -> isize {
    1
}
