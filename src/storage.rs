//! The Storage view: clearing out junk, and finding what takes up space.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, vec2, Align, Color32, CornerRadius, Layout, RichText, Sense, Stroke};
use rayon::prelude::*;

use crate::icons::{self, Icon};
use crate::listing::fmt_size;
use crate::shell::{self, Drive};
use crate::theme;

// ---------- cleanup ----------

#[derive(Clone)]
pub struct Category {
    pub name: &'static str,
    pub detail: &'static str,
    /// Folders whose contents are removed (the folders themselves stay).
    dirs: Vec<PathBuf>,
    /// Only files whose name starts with one of these, when set.
    prefixes: &'static [&'static str],
    recycle_bin: bool,
    pub checked: bool,
    pub size: Option<(u64, u64)>,
}

fn env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// Profile folders of Chromium-style browsers: Default, Profile 1, ...
fn browser_caches(user_data: PathBuf) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(&user_data) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|d| d.path())
        .filter(|p| p.join("Preferences").exists())
        .flat_map(|p| [p.join("Cache"), p.join("Code Cache"), p.join("GPUCache")])
        .collect()
}

pub fn categories() -> Vec<Category> {
    let local = env("LOCALAPPDATA").unwrap_or_default();
    let windir = env("SystemRoot").unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let progdata = env("ProgramData").unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
    let mut firefox = Vec::new();
    if let Ok(rd) = std::fs::read_dir(local.join("Mozilla").join("Firefox").join("Profiles")) {
        firefox.extend(rd.flatten().map(|d| d.path().join("cache2")));
    }
    let mut browsers = browser_caches(local.join("Google").join("Chrome").join("User Data"));
    browsers.extend(browser_caches(
        local.join("Microsoft").join("Edge").join("User Data"),
    ));
    browsers.extend(browser_caches(
        local
            .join("BraveSoftware")
            .join("Brave-Browser")
            .join("User Data"),
    ));
    browsers.extend(firefox);

    let mk = |name, detail, dirs: Vec<PathBuf>, checked| Category {
        name,
        detail,
        dirs: dirs.into_iter().filter(|d| d.is_dir()).collect(),
        prefixes: &[],
        recycle_bin: false,
        checked,
        size: None,
    };
    let mut cats = vec![
        Category {
            recycle_bin: true,
            ..mk(
                "Recycle Bin",
                "Files you have already deleted.",
                Vec::new(),
                false,
            )
        },
        mk(
            "Temporary files",
            "Leftovers from installers and apps in your temp folder.",
            env("TEMP").into_iter().collect(),
            true,
        ),
        mk(
            "Windows temporary files",
            "System temp folder. Some files need Quiver to run as administrator.",
            vec![windir.join("Temp")],
            true,
        ),
        mk(
            "Windows Update downloads",
            "Update packages that are already installed. Needs administrator.",
            vec![windir.join("SoftwareDistribution").join("Download")],
            false,
        ),
        mk(
            "Crash dumps and error reports",
            "Memory dumps and reports saved when apps crash.",
            vec![
                local.join("CrashDumps"),
                local.join("Microsoft").join("Windows").join("WER"),
                progdata
                    .join("Microsoft")
                    .join("Windows")
                    .join("WER")
                    .join("ReportArchive"),
                progdata
                    .join("Microsoft")
                    .join("Windows")
                    .join("WER")
                    .join("ReportQueue"),
            ],
            true,
        ),
        Category {
            prefixes: &["thumbcache_", "iconcache_"],
            ..mk(
                "Thumbnail cache",
                "Picture previews Windows rebuilds when needed. Files in use are skipped.",
                vec![local.join("Microsoft").join("Windows").join("Explorer")],
                true,
            )
        },
        mk(
            "Browser caches",
            "Cached web pages from Chrome, Edge, Brave and Firefox. Close the browser first.",
            browsers,
            false,
        ),
    ];
    cats.retain(|c| c.recycle_bin || !c.dirs.is_empty() || cfg!(not(windows)));
    cats
}

fn wanted(c: &Category, name: &str) -> bool {
    c.prefixes.is_empty()
        || c.prefixes
            .iter()
            .any(|p| name.to_lowercase().starts_with(p))
}

pub fn measure(c: &Category) -> (u64, u64) {
    if c.recycle_bin {
        return shell::recycle_bin();
    }
    let (mut bytes, mut files) = (0, 0);
    for d in &c.dirs {
        let top = |p: &Path| p.parent() == Some(d.as_path());
        walk_files(d, &mut |p, len| {
            if !top(p) || wanted(c, &p.file_name().unwrap_or_default().to_string_lossy()) {
                bytes += len;
                files += 1;
            }
        });
    }
    (bytes, files)
}

/// Deletes what it can and returns the bytes freed. Files in use are skipped.
pub fn clean(c: &Category) -> u64 {
    if c.recycle_bin {
        let (b, _) = shell::recycle_bin();
        shell::empty_recycle_bin();
        return b;
    }
    let mut freed = 0;
    for d in &c.dirs {
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        for de in rd.flatten() {
            let p = de.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if !wanted(c, &de.file_name().to_string_lossy()) {
                continue;
            }
            if md.is_dir() {
                let mut size = 0;
                walk_files(&p, &mut |_, len| size += len);
                if std::fs::remove_dir_all(&p).is_ok() {
                    freed += size;
                } else {
                    // Partly locked: remove what we can inside it.
                    walk_files(&p, &mut |f, len| {
                        if std::fs::remove_file(f).is_ok() {
                            freed += len;
                        }
                    });
                }
            } else if std::fs::remove_file(&p).is_ok() {
                freed += md.len();
            }
        }
    }
    freed
}

fn walk_files(dir: &Path, f: &mut dyn FnMut(&Path, u64)) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for de in rd.flatten() {
        let Ok(md) = de.metadata() else { continue };
        if md.is_dir() && !md.file_type().is_symlink() {
            walk_files(&de.path(), f);
        } else if md.is_file() {
            f(&de.path(), md.len());
        }
    }
}

// ---------- space usage ----------

pub struct Tree {
    pub name: String,
    pub size: u64,
    pub files: u64,
    pub children: Vec<Tree>,
}

pub struct Usage {
    pub root: PathBuf,
    pub tree: Tree,
    pub big: Vec<(u64, PathBuf)>,
}

pub fn scan(root: &Path, progress: &AtomicUsize, cancel: &AtomicBool) -> Usage {
    let big = Mutex::new(BinaryHeap::<Reverse<(u64, PathBuf)>>::new());
    let tree = scan_dir(root, root.display().to_string(), progress, cancel, &big);
    let mut big: Vec<(u64, PathBuf)> = big
        .into_inner()
        .unwrap_or_default()
        .into_iter()
        .map(|Reverse(x)| x)
        .collect();
    big.sort_by(|a, b| b.0.cmp(&a.0));
    Usage {
        root: root.to_path_buf(),
        tree,
        big,
    }
}

fn scan_dir(
    dir: &Path,
    name: String,
    progress: &AtomicUsize,
    cancel: &AtomicBool,
    big: &Mutex<BinaryHeap<Reverse<(u64, PathBuf)>>>,
) -> Tree {
    let mut t = Tree {
        name,
        size: 0,
        files: 0,
        children: Vec::new(),
    };
    if cancel.load(Ordering::Relaxed) || shell::skip_when_walking(dir) {
        return t;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return t;
    };
    let mut subdirs = Vec::new();
    let mut local_big = Vec::new();
    for de in rd.flatten() {
        let Ok(md) = de.metadata() else { continue };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            // Junctions show up as directories with the reparse flag on Windows.
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if md.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            subdirs.push((de.path(), de.file_name().to_string_lossy().into_owned()));
        } else {
            t.size += md.len();
            t.files += 1;
            if md.len() > 50 << 20 {
                local_big.push((md.len(), de.path()));
            }
        }
    }
    progress.fetch_add(t.files as usize + subdirs.len(), Ordering::Relaxed);
    if !local_big.is_empty() {
        if let Ok(mut h) = big.lock() {
            for item in local_big {
                h.push(Reverse(item));
                if h.len() > 100 {
                    h.pop();
                }
            }
        }
    }
    t.children = subdirs
        .into_par_iter()
        .map(|(p, n)| scan_dir(&p, n, progress, cancel, big))
        .collect();
    t.size += t.children.iter().map(|c| c.size).sum::<u64>();
    t.files += t.children.iter().map(|c| c.files).sum::<u64>();
    t.children.sort_by(|a, b| b.size.cmp(&a.size));
    t
}

/// Removes vanished folders from the one being viewed; returns the bytes and files they held.
fn prune_tree(t: &mut Tree, at: &[usize], path: &Path) -> (u64, u64) {
    let gone = match at.split_first() {
        Some((&i, rest)) => match t.children.get_mut(i) {
            Some(c) => {
                let p = path.join(&c.name);
                prune_tree(c, rest, &p)
            }
            None => (0, 0),
        },
        None => {
            let mut gone = (0, 0);
            t.children.retain(|c| {
                let keep = path.join(&c.name).exists();
                if !keep {
                    gone = (gone.0 + c.size, gone.1 + c.files);
                }
                keep
            });
            gone
        }
    };
    t.size = t.size.saturating_sub(gone.0);
    t.files = t.files.saturating_sub(gone.1);
    gone
}

// ---------- view state and drawing ----------

#[derive(PartialEq, Clone, Copy)]
pub enum Section {
    Clean,
    Usage,
}

pub enum Request {
    Measure,
    Clean(Vec<Category>),
    Scan(PathBuf),
    OpenFolder(PathBuf),
    Reveal(PathBuf),
}

pub struct StorageState {
    pub section: Section,
    pub cats: Vec<Category>,
    pub measuring: bool,
    pub cleaning: bool,
    pub freed: Option<u64>,
    confirm: bool,
    pub usage: Option<Usage>,
    pub scanning: Option<PathBuf>,
    pub progress: Arc<AtomicUsize>,
    pub cancel: Arc<AtomicBool>,
    /// Child indexes from the scan root down to the folder being shown.
    pub at: Vec<usize>,
    target: Option<PathBuf>,
    pub prune_until: Option<std::time::Instant>,
    pruned_at: Option<std::time::Instant>,
}

impl StorageState {
    pub fn new() -> StorageState {
        StorageState {
            section: Section::Clean,
            cats: categories(),
            measuring: false,
            cleaning: false,
            freed: None,
            confirm: false,
            usage: None,
            scanning: None,
            progress: Arc::new(AtomicUsize::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            at: Vec::new(),
            target: None,
            prune_until: None,
            pruned_at: None,
        }
    }

    /// Drops files and folders deleted since the scan from what is on screen.
    pub fn prune(&mut self) {
        if self
            .pruned_at
            .is_some_and(|t| t.elapsed().as_millis() < 900)
        {
            return;
        }
        self.pruned_at = Some(std::time::Instant::now());
        let Some(u) = self.usage.as_mut() else { return };
        u.big.retain(|(_, p)| p.exists());
        prune_tree(&mut u.tree, &self.at, &u.root);
    }

    pub fn start_scan(&mut self, root: PathBuf) -> Request {
        self.section = Section::Usage;
        self.target = Some(root.clone());
        Request::Scan(root)
    }
}

/// `menu` attaches the right-click menu for the given paths to a row.
pub fn show(
    ui: &mut egui::Ui,
    st: &mut StorageState,
    drives: &[Drive],
    out: &mut Vec<Request>,
    menu: &mut dyn FnMut(&egui::Response, Vec<PathBuf>),
) {
    let weak = theme::weak(ui);
    egui::ScrollArea::vertical()
        .id_salt("storage")
        .show(ui, |ui| {
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("Storage").size(18.0).strong());
                ui.add_space(16.0);
                for (s, label) in [
                    (Section::Clean, "Clean up"),
                    (Section::Usage, "Space usage"),
                ] {
                    let on = st.section == s;
                    let b = egui::Button::new(RichText::new(label).color(if on {
                        ui.visuals().text_color()
                    } else {
                        weak
                    }))
                    .fill(if on {
                        ui.visuals().faint_bg_color
                    } else {
                        Color32::TRANSPARENT
                    })
                    .min_size(vec2(0.0, 28.0));
                    if ui.add(b).clicked() {
                        st.section = s;
                    }
                }
            });
            ui.add_space(10.0);
            // Drive space at a glance.
            ui.horizontal_wrapped(|ui| {
                ui.add_space(16.0);
                ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
                for d in drives.iter().filter(|d| d.total > 0) {
                    drive_bar(ui, d);
                }
            });
            ui.add_space(12.0);
            match st.section {
                Section::Clean => clean_view(ui, st, out),
                Section::Usage => usage_view(ui, st, drives, out, menu),
            }
        });
}

fn drive_bar(ui: &mut egui::Ui, d: &Drive) {
    let (rect, _) = ui.allocate_exact_size(vec2(260.0, 44.0), Sense::hover());
    let v = ui.visuals();
    let p = ui.painter();
    p.text(
        rect.left_top() + vec2(0.0, 6.0),
        egui::Align2::LEFT_CENTER,
        &d.label,
        egui::FontId::proportional(12.5),
        v.text_color(),
    );
    let used = 1.0 - d.free as f32 / d.total.max(1) as f32;
    let bar = egui::Rect::from_min_size(rect.left_top() + vec2(0.0, 16.0), vec2(rect.width(), 6.0));
    p.rect_filled(bar, CornerRadius::same(2), v.widgets.active.bg_fill);
    let col = if used > 0.9 {
        Color32::from_rgb(0xD9, 0x4F, 0x4F)
    } else {
        theme::ACCENT
    };
    p.rect_filled(
        egui::Rect::from_min_size(bar.min, vec2(bar.width() * used, 6.0)),
        CornerRadius::same(2),
        col,
    );
    p.text(
        rect.left_top() + vec2(0.0, 34.0),
        egui::Align2::LEFT_CENTER,
        format!("{} free of {}", fmt_size(d.free), fmt_size(d.total)),
        egui::FontId::proportional(11.5),
        v.weak_text_color(),
    );
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .stroke(Stroke::new(1.0, theme::border(ui)))
        .corner_radius(8)
        .inner_margin(14)
        .outer_margin(egui::Margin {
            left: 16,
            right: 16,
            top: 0,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn clean_view(ui: &mut egui::Ui, st: &mut StorageState, out: &mut Vec<Request>) {
    let weak = theme::weak(ui);
    if st.cats.iter().all(|c| c.size.is_none()) && !st.measuring {
        out.push(Request::Measure);
    }
    card(ui, |ui| {
        for c in st.cats.iter_mut() {
            ui.horizontal(|ui| {
                ui.checkbox(&mut c.checked, "");
                ui.vertical(|ui| {
                    ui.label(RichText::new(c.name).size(13.5));
                    ui.label(RichText::new(c.detail).size(12.0).color(weak));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let text = match c.size {
                        Some((b, _)) => fmt_size(b),
                        None => "Measuring".into(),
                    };
                    ui.label(RichText::new(text).size(13.0));
                });
            });
            ui.add_space(6.0);
        }
        ui.separator();
        ui.horizontal(|ui| {
            let total: u64 = st
                .cats
                .iter()
                .filter(|c| c.checked)
                .filter_map(|c| c.size.map(|s| s.0))
                .sum();
            ui.label(RichText::new(format!("Selected: {}", fmt_size(total))).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let busy = st.cleaning || st.measuring;
                let label = if st.cleaning { "Cleaning" } else { "Clean up" };
                let b = egui::Button::new(RichText::new(label).color(Color32::WHITE))
                    .fill(theme::ACCENT)
                    .min_size(vec2(96.0, 30.0));
                if ui.add_enabled(!busy && total > 0, b).clicked() {
                    st.confirm = true;
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Measure again").min_size(vec2(0.0, 30.0)),
                    )
                    .clicked()
                {
                    out.push(Request::Measure);
                }
            });
        });
        if let Some(f) = st.freed {
            ui.label(RichText::new(format!("Freed {}.", fmt_size(f))).color(theme::ACCENT));
        }
    });
    card(ui, |ui| {
        ui.label(RichText::new("More tools").size(13.5));
        ui.label(
            RichText::new(
                "Windows has its own cleanup for system files, old updates and restore points.",
            )
            .size(12.0)
            .color(weak),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Open Disk Cleanup").clicked() {
                let _ = std::process::Command::new("cleanmgr.exe").spawn();
            }
            if ui.button("Open Storage Sense").clicked() {
                shell::open_url("ms-settings:storagesense");
            }
        });
    });

    if st.confirm {
        let modal = egui::Modal::new(ui.make_persistent_id("confirm_clean")).show(ui.ctx(), |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Delete these files?").size(15.0).strong());
            ui.add_space(6.0);
            for c in st.cats.iter().filter(|c| c.checked) {
                ui.label(format!(
                    "{}  ({})",
                    c.name,
                    c.size.map(|s| fmt_size(s.0)).unwrap_or_default()
                ));
            }
            ui.add_space(6.0);
            ui.label(RichText::new("This can't be undone.").color(theme::weak(ui)));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Delete").color(Color32::WHITE))
                            .fill(theme::ACCENT),
                    )
                    .clicked()
                {
                    out.push(Request::Clean(
                        st.cats.iter().filter(|c| c.checked).cloned().collect(),
                    ));
                    st.confirm = false;
                }
                if ui.button("Cancel").clicked() {
                    st.confirm = false;
                }
            });
        });
        if modal.should_close() {
            st.confirm = false;
        }
    }
}

fn usage_view(
    ui: &mut egui::Ui,
    st: &mut StorageState,
    drives: &[Drive],
    out: &mut Vec<Request>,
    menu: &mut dyn FnMut(&egui::Response, Vec<PathBuf>),
) {
    let weak = theme::weak(ui);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Scan");
            let current = st
                .target
                .clone()
                .unwrap_or_else(|| drives.first().map(|d| d.path.clone()).unwrap_or_default());
            egui::ComboBox::from_id_salt("scan_target")
                .selected_text(current.display().to_string())
                .width(220.0)
                .show_ui(ui, |ui| {
                    for d in drives {
                        if ui.selectable_label(current == d.path, &d.label).clicked() {
                            st.target = Some(d.path.clone());
                        }
                    }
                });
            let busy = st.scanning.is_some();
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(RichText::new("Scan").color(Color32::WHITE))
                        .fill(theme::ACCENT)
                        .min_size(vec2(72.0, 0.0)),
                )
                .clicked()
            {
                out.push(st.start_scan(current));
            }
            if busy {
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "{} items",
                        crate::listing::fmt_count(st.progress.load(Ordering::Relaxed))
                    ))
                    .color(weak),
                );
                if ui.button("Stop").clicked() {
                    st.cancel.store(true, Ordering::Relaxed);
                }
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }
        });
    });
    let Some(u) = &st.usage else {
        if st.scanning.is_none() {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(
                    RichText::new(
                        "Pick a drive and press Scan to see which folders take the most space.",
                    )
                    .color(weak),
                );
            });
        }
        return;
    };

    // Walk down to the folder being shown.
    let mut node = &u.tree;
    let mut path = u.root.clone();
    let mut crumbs = vec![(u.root.display().to_string(), 0usize)];
    for (depth, &i) in st.at.iter().enumerate() {
        match node.children.get(i) {
            Some(c) => {
                node = c;
                path.push(&c.name);
                crumbs.push((c.name.clone(), depth + 1));
            }
            None => break,
        }
    }
    let mut go: Option<Vec<usize>> = None;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            for (k, (label, depth)) in crumbs.iter().enumerate() {
                if k > 0 {
                    ui.label(RichText::new("\u{203A}").color(weak));
                }
                if ui
                    .add(egui::Button::new(label.as_str()).frame(false))
                    .clicked()
                {
                    go = Some(st.at[..*depth].to_vec());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Open in Quiver").clicked() {
                    out.push(Request::OpenFolder(path.clone()));
                }
                ui.label(
                    RichText::new(format!(
                        "{}  in {} files",
                        fmt_size(node.size),
                        crate::listing::fmt_count(node.files as usize)
                    ))
                    .color(weak),
                );
            });
        });
        ui.add_space(6.0);
        let total = node.size.max(1) as f32;
        for (i, c) in node.children.iter().take(60).enumerate() {
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
            let v = ui.visuals();
            if resp.hovered() {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(4), v.faint_bg_color);
            }
            let p = ui.painter();
            icons::paint(
                p,
                egui::Rect::from_center_size(
                    rect.left_center() + vec2(14.0, 0.0),
                    vec2(15.0, 15.0),
                ),
                Icon::Folder,
                theme::FOLDER,
            );
            p.with_clip_rect(egui::Rect::from_min_max(
                rect.min,
                rect.min + vec2(rect.width() * 0.45, rect.height()),
            ))
            .text(
                rect.left_center() + vec2(32.0, 0.0),
                egui::Align2::LEFT_CENTER,
                &c.name,
                egui::FontId::proportional(13.0),
                v.text_color(),
            );
            let bar_x = rect.left() + rect.width() * 0.47;
            let bar = egui::Rect::from_min_size(
                egui::pos2(bar_x, rect.center().y - 3.0),
                vec2(rect.width() * 0.33, 6.0),
            );
            p.rect_filled(bar, CornerRadius::same(2), v.widgets.active.bg_fill);
            p.rect_filled(
                egui::Rect::from_min_size(
                    bar.min,
                    vec2(bar.width() * (c.size as f32 / total), 6.0),
                ),
                CornerRadius::same(2),
                theme::ACCENT,
            );
            p.text(
                rect.right_center() - vec2(8.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                fmt_size(c.size),
                egui::FontId::proportional(12.5),
                v.text_color(),
            );
            if resp.clicked() || resp.double_clicked() {
                let mut next = st.at.clone();
                next.push(i);
                go = Some(next);
            }
            menu(&resp, vec![path.join(&c.name)]);
        }
        if node.children.is_empty() {
            ui.label(RichText::new("No folders inside.").color(weak));
        }
    });
    if let Some(g) = go {
        st.at = g;
    }

    card(ui, |ui| {
        ui.label(RichText::new("Largest files").size(13.5));
        ui.label(
            RichText::new(
                "Files over 50 MB anywhere in this scan. Double-click to show one in its folder.",
            )
            .size(12.0)
            .color(weak),
        );
        ui.add_space(6.0);
        if u.big.is_empty() {
            ui.label(RichText::new("None found.").color(weak));
        }
        for (size, p) in u.big.iter().take(40) {
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
            let v = ui.visuals();
            if resp.hovered() {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(4), v.faint_bg_color);
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let folder = p
                .parent()
                .map(|f| f.display().to_string())
                .unwrap_or_default();
            let painter = ui.painter().with_clip_rect(rect);
            painter.text(
                rect.left_center() + vec2(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                &name,
                egui::FontId::proportional(13.0),
                v.text_color(),
            );
            painter.text(
                rect.left_center() + vec2(rect.width() * 0.4, 0.0),
                egui::Align2::LEFT_CENTER,
                folder,
                egui::FontId::proportional(12.0),
                v.weak_text_color(),
            );
            painter.text(
                rect.right_center() - vec2(8.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                fmt_size(*size),
                egui::FontId::proportional(12.5),
                v.text_color(),
            );
            if resp.double_clicked() {
                out.push(Request::Reveal(p.clone()));
            }
            menu(&resp, vec![p.clone()]);
        }
    });
}
