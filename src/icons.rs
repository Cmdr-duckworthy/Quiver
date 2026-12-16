//! Small vector icons drawn with the painter, so there are no image assets or emoji.

use eframe::egui::{
    self, vec2, Color32, CornerRadius, Painter, Rect, Response, Sense, Shape, Stroke, Ui,
};

#[derive(Clone, Copy)]
pub enum Icon {
    Back,
    Forward,
    Up,
    Refresh,
    Plus,
    Close,
    Search,
    More,
    Folder,
    File,
    Drive,
    Pc,
    List,
    Grid,
    Panel,
    Storage,
}

pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 16.0;
    let at = |x: f32, y: f32| c + vec2(x * s, y * s);
    let line = Stroke::new(1.5 * s.max(0.8), color);
    match icon {
        Icon::Back => {
            p.line(vec![at(2.5, -5.0), at(-2.5, 0.0), at(2.5, 5.0)], line);
        }
        Icon::Forward => {
            p.line(vec![at(-2.5, -5.0), at(2.5, 0.0), at(-2.5, 5.0)], line);
        }
        Icon::Up => {
            p.line(vec![at(-5.0, 2.5), at(0.0, -2.5), at(5.0, 2.5)], line);
        }
        Icon::Refresh => {
            let pts: Vec<_> = (0..=20)
                .map(|i| {
                    let a = -0.5 + i as f32 / 20.0 * 5.0;
                    at(5.0 * a.cos(), 5.0 * a.sin())
                })
                .collect();
            let end = pts[0];
            p.line(pts, line);
            p.line(
                vec![
                    end + vec2(-3.0 * s, -0.5 * s),
                    end,
                    end + vec2(0.5 * s, -3.0 * s),
                ],
                line,
            );
        }
        Icon::Plus => {
            p.line_segment([at(-5.0, 0.0), at(5.0, 0.0)], line);
            p.line_segment([at(0.0, -5.0), at(0.0, 5.0)], line);
        }
        Icon::Close => {
            p.line_segment([at(-4.0, -4.0), at(4.0, 4.0)], line);
            p.line_segment([at(4.0, -4.0), at(-4.0, 4.0)], line);
        }
        Icon::Search => {
            p.circle_stroke(at(-1.0, -1.0), 4.5 * s, line);
            p.line_segment([at(2.3, 2.3), at(5.5, 5.5)], line);
        }
        Icon::More => {
            for x in [-4.5, 0.0, 4.5] {
                p.circle_filled(at(x, 0.0), 1.2 * s, color);
            }
        }
        Icon::Folder => {
            let tab = Rect::from_min_max(at(-7.0, -5.5), at(-1.0, -2.0));
            p.rect_filled(tab, CornerRadius::same(2), color.gamma_multiply(0.8));
            let body = Rect::from_min_max(at(-7.0, -3.5), at(7.0, 5.5));
            p.rect_filled(body, CornerRadius::same(2), color);
        }
        Icon::File => {
            let (x0, y0, x1, y1, f) = (-5.0, -7.0, 5.0, 7.0, 3.5);
            let outline = vec![
                at(x0, y0),
                at(x1 - f, y0),
                at(x1, y0 + f),
                at(x1, y1),
                at(x0, y1),
                at(x0, y0),
            ];
            p.add(Shape::line(outline, Stroke::new(1.2 * s.max(0.8), color)));
            p.line(
                vec![at(x1 - f, y0), at(x1 - f, y0 + f), at(x1, y0 + f)],
                Stroke::new(1.2 * s.max(0.8), color),
            );
        }
        Icon::Drive => {
            let body = Rect::from_min_max(at(-7.0, -3.5), at(7.0, 3.5));
            p.rect_stroke(body, CornerRadius::same(2), line, egui::StrokeKind::Middle);
            p.circle_filled(at(4.0, 0.0), 1.1 * s, color);
            p.line_segment([at(-4.5, 0.0), at(0.5, 0.0)], Stroke::new(1.2 * s, color));
        }
        Icon::List => {
            for y in [-4.0, 0.0, 4.0] {
                p.line_segment([at(-6.0, y), at(6.0, y)], line);
            }
        }
        Icon::Grid => {
            for (x, y) in [(-3.5, -3.5), (3.5, -3.5), (-3.5, 3.5), (3.5, 3.5)] {
                let r = Rect::from_center_size(at(x, y), vec2(5.0 * s, 5.0 * s));
                p.rect_stroke(
                    r,
                    CornerRadius::same(1),
                    Stroke::new(1.3 * s.max(0.8), color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Icon::Panel => {
            let r = Rect::from_min_max(at(-7.0, -6.0), at(7.0, 6.0));
            p.rect_stroke(r, CornerRadius::same(2), line, egui::StrokeKind::Middle);
            p.line_segment([at(2.0, -6.0), at(2.0, 6.0)], line);
        }
        Icon::Storage => {
            p.circle_stroke(c, 6.0 * s, line);
            let wedge: Vec<_> = std::iter::once(c)
                .chain((0..=12).map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + i as f32 / 12.0 * 2.0;
                    at(6.0 * a.cos(), 6.0 * a.sin())
                }))
                .collect();
            p.add(Shape::convex_polygon(wedge, color, Stroke::NONE));
        }
        Icon::Pc => {
            let screen = Rect::from_min_max(at(-7.0, -5.5), at(7.0, 3.0));
            p.rect_stroke(
                screen,
                CornerRadius::same(2),
                line,
                egui::StrokeKind::Middle,
            );
            p.line_segment([at(-3.0, 6.0), at(3.0, 6.0)], line);
        }
    }
}

/// Flat square button with an icon and a hover background.
pub fn button(ui: &mut Ui, icon: Icon, enabled: bool, tip: &str) -> Response {
    toggle(ui, icon, enabled, false, tip)
}

/// Same as `button`, drawn as pressed when `on`.
pub fn toggle(ui: &mut Ui, icon: Icon, enabled: bool, on: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(28.0, 28.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let v = ui.visuals();
    if on {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), v.widgets.active.bg_fill);
    } else if enabled && resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), v.widgets.hovered.bg_fill);
    }
    let col = if enabled {
        v.text_color()
    } else {
        v.weak_text_color().gamma_multiply(0.6)
    };
    paint(ui.painter(), rect.shrink(6.0), icon, col);
    resp.on_hover_text(tip)
}

pub fn small(ui: &mut Ui, icon: Icon, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    paint(ui.painter(), rect, icon, color);
}

pub fn file_color(ext: Option<&str>) -> Color32 {
    match ext.unwrap_or("") {
        "exe" | "msi" | "bat" | "cmd" | "ps1" => Color32::from_rgb(0x4F, 0x9D, 0x69),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "svg" | "raw" | "dng" | "cr2"
        | "nef" | "arw" => Color32::from_rgb(0x3E, 0x9E, 0xB8),
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "mp3" | "wav" | "flac" | "m4a" => {
            Color32::from_rgb(0xC2, 0x6A, 0x4A)
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "iso" => Color32::from_rgb(0xA0, 0x84, 0x5C),
        "pdf" => Color32::from_rgb(0xC9, 0x4F, 0x4F),
        _ => Color32::from_rgb(0x8C, 0x93, 0x9D),
    }
}
