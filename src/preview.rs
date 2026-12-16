//! Thumbnails (loaded on worker threads) and the preview pane.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{self, vec2, ColorImage, RichText, TextureHandle, TextureOptions};

use crate::icons::{self, Icon};
use crate::listing::{self, Entry};
use crate::shell::{self, Thumb};
use crate::theme;

const MAX_CACHED: usize = 600;
const MAX_QUEUED: usize = 300;

type Key = (PathBuf, u32);
type Queue = Arc<(Mutex<Vec<Key>>, Condvar)>;

enum Slot {
    Pending,
    Ready(TextureHandle),
    Missing,
}

pub struct Thumbs {
    queue: Queue,
    results: Receiver<(Key, Option<Thumb>)>,
    cache: HashMap<Key, Slot>,
    order: VecDeque<Key>,
}

impl Thumbs {
    pub fn new(ctx: &egui::Context) -> Thumbs {
        let queue: Queue = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let (tx, results) = channel();
        for _ in 0..2 {
            let (queue, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                let job = {
                    let (lock, cv) = &*queue;
                    let mut q = lock.lock().unwrap();
                    while q.is_empty() {
                        q = cv.wait(q).unwrap();
                    }
                    // Newest first: whatever is on screen right now.
                    q.pop()
                };
                if let Some((path, size)) = job {
                    let thumb = shell::thumbnail(&path, size);
                    if tx.send(((path, size), thumb)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Thumbs {
            queue,
            results,
            cache: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns the texture if ready, otherwise asks for it.
    pub fn get(&mut self, path: &Path, size: u32) -> Option<TextureHandle> {
        let key = (path.to_path_buf(), size);
        match self.cache.get(&key) {
            Some(Slot::Ready(t)) => return Some(t.clone()),
            Some(_) => return None,
            None => {}
        }
        self.cache.insert(key.clone(), Slot::Pending);
        let (lock, cv) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.push(key);
            if q.len() > MAX_QUEUED {
                let extra = q.len() - MAX_QUEUED;
                let dropped: Vec<Key> = q.drain(..extra).collect();
                for k in dropped {
                    self.cache.remove(&k);
                }
            }
        }
        cv.notify_one();
        None
    }

    /// Moves finished thumbnails into textures. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((key, thumb)) = self.results.try_recv() {
            let slot = match thumb {
                Some(t) => {
                    let img = ColorImage::from_rgba_premultiplied([t.w, t.h], &t.rgba);
                    Slot::Ready(ctx.load_texture(
                        key.0.to_string_lossy(),
                        img,
                        TextureOptions::LINEAR,
                    ))
                }
                None => Slot::Missing,
            };
            self.cache.insert(key.clone(), slot);
            self.order.push_back(key);
        }
        while self.order.len() > MAX_CACHED {
            if let Some(k) = self.order.pop_front() {
                self.cache.remove(&k);
            }
        }
    }

    /// Drops queued work, e.g. after leaving a folder.
    pub fn clear_queue(&mut self) {
        if let Ok(mut q) = self.queue.0.lock() {
            for k in q.drain(..) {
                self.cache.remove(&k);
            }
        }
    }
}

/// Details shown in the preview pane, loaded off the UI thread.
pub struct Info {
    pub path: PathBuf,
    pub created: Option<std::time::SystemTime>,
    pub text: Option<String>,
    pub items: Option<usize>,
}

pub fn load_info(path: &Path) -> Info {
    let md = std::fs::metadata(path).ok();
    let created = md.as_ref().and_then(|m| m.created().ok());
    let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
    let items = is_dir.then(|| std::fs::read_dir(path).map(|r| r.count()).unwrap_or(0));
    let text = (!is_dir && is_text(path) && md.as_ref().is_some_and(|m| m.len() < 8 << 20))
        .then(|| {
            use std::io::Read;
            let mut buf = Vec::new();
            std::fs::File::open(path)
                .ok()?
                .take(64 * 1024)
                .read_to_end(&mut buf)
                .ok()?;
            // Binary files that only look like text by extension are skipped.
            (!buf.contains(&0)).then(|| String::from_utf8_lossy(&buf).into_owned())
        })
        .flatten();
    Info {
        path: path.to_path_buf(),
        created,
        text,
        items,
    }
}

fn is_text(path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "log"
            | "csv"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "ini"
            | "cfg"
            | "conf"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "rs"
            | "py"
            | "go"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cs"
            | "java"
            | "kt"
            | "lua"
            | "rb"
            | "php"
            | "sh"
            | "bat"
            | "cmd"
            | "ps1"
            | "sql"
            | "gitignore"
            | "env"
            | "srt"
            | "tex"
    )
}

pub fn pane(ui: &mut egui::Ui, sel: &[Entry], info: Option<&Info>, thumbs: &mut Thumbs) {
    let weak = theme::weak(ui);
    ui.add_space(12.0);
    if sel.len() != 1 {
        ui.vertical_centered(|ui| {
            ui.add_space(40.0);
            let msg = if sel.is_empty() {
                "Select a file to preview it".to_string()
            } else {
                let bytes: u64 = sel.iter().filter_map(|e| e.size).sum();
                format!("{} items selected\n{}", sel.len(), listing::fmt_size(bytes))
            };
            ui.label(RichText::new(msg).color(weak));
        });
        return;
    }
    let e = &sel[0];
    let w = (ui.available_width() - 24.0).max(64.0);
    let size = if w > 300.0 { 512 } else { 256 };
    ui.vertical_centered(|ui| {
        let box_h = w.min(260.0);
        match thumbs.get(&e.path, size) {
            Some(tex) => {
                let s = tex.resolution_vec2();
                let scale = (w / s.x).min(box_h / s.y).min(2.0);
                ui.add(
                    egui::Image::new(&tex)
                        .fit_to_exact_size(s * scale)
                        .corner_radius(4),
                );
            }
            None => {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(w, box_h.min(120.0)), egui::Sense::hover());
                let icon_rect = egui::Rect::from_center_size(rect.center(), vec2(64.0, 64.0));
                let (icon, col) = if e.is_dir {
                    (Icon::Folder, theme::FOLDER)
                } else {
                    (Icon::File, icons::file_color(e.extension().as_deref()))
                };
                icons::paint(ui.painter(), icon_rect, icon, col);
            }
        }
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.add(egui::Label::new(RichText::new(&e.name).size(14.5).strong()).wrap());
    });
    ui.add_space(6.0);
    let info = info.filter(|i| i.path == e.path);
    let mut rows: Vec<(&str, String)> = vec![("Type", e.kind.clone())];
    if let Some(s) = e.size {
        rows.push(("Size", format!("{} ({} bytes)", listing::fmt_size(s), s)));
    }
    if let Some(n) = info.and_then(|i| i.items) {
        rows.push((
            "Contains",
            format!("{n} item{}", if n == 1 { "" } else { "s" }),
        ));
    }
    if let Some(t) = e.modified {
        rows.push(("Modified", listing::fmt_time(t)));
    }
    if let Some(t) = info.and_then(|i| i.created) {
        rows.push(("Created", listing::fmt_time(t)));
    }
    if let Some(t) = &e.link_target {
        rows.push(("Points to", t.display().to_string()));
    }
    let attrs = e.attrs.short();
    if !attrs.is_empty() {
        rows.push(("Attributes", attrs));
    }
    rows.push((
        "Location",
        e.path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    ));
    egui::Grid::new("preview_details")
        .num_columns(2)
        .spacing([10.0, 4.0])
        .show(ui, |ui| {
            for (k, v) in rows {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(k).size(12.0).color(weak));
                });
                ui.add(egui::Label::new(RichText::new(v).size(12.0)).wrap());
                ui.end_row();
            }
        });
    if let Some(text) = info.and_then(|i| i.text.as_ref()) {
        ui.add_space(10.0);
        egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .stroke(egui::Stroke::new(1.0, theme::border(ui)))
            .corner_radius(6)
            .inner_margin(8)
            .outer_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 0,
                bottom: 10,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::both()
                    .id_salt("preview_text")
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(text).monospace().size(11.5)).extend(),
                        );
                    });
            });
    }
}
