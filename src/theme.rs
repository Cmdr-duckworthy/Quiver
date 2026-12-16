//! Look and feel: calm neutrals, one blue accent, square-ish corners, native font.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Theme,
};

pub const ACCENT: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
pub const FOLDER: Color32 = Color32::from_rgb(0xE0, 0xA9, 0x3B);

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_visuals_of(Theme::Dark, visuals(true));
    ctx.set_visuals_of(Theme::Light, visuals(false));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 4.0);
        s.spacing.interact_size.y = 26.0;
        s.interaction.selectable_labels = false;
        for (_, font) in s.text_styles.iter_mut() {
            font.size = font.size.max(13.0);
        }
        if let Some(f) = s.text_styles.get_mut(&egui::TextStyle::Small) {
            f.size = 11.5;
        }
    });
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // Use the system UI font when it is there, so Quiver feels at home on Windows.
    for (name, file) in [
        ("segoe", "C:\\Windows\\Fonts\\segoeui.ttf"),
        ("segoe-symbol", "C:\\Windows\\Fonts\\seguisym.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(file) {
            fonts
                .font_data
                .insert(name.into(), FontData::from_owned(bytes).into());
            let fam = fonts.families.entry(FontFamily::Proportional).or_default();
            let at = if name == "segoe" { 0 } else { fam.len() };
            fam.insert(at, name.into());
        }
    }
    ctx.set_fonts(fonts);
}

fn visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let (bg, panel, raised, border, text, weak) = if dark {
        (
            0x18_19_1B, 0x1E_1F_22, 0x2A_2C_30, 0x2F_31_35, 0xE4_E5_E7, 0x9A_9D_A3,
        )
    } else {
        (
            0xFF_FF_FF, 0xF6_F7_F8, 0xEC_EE_F1, 0xE2_E4_E8, 0x1E_21_25, 0x6A_6F_77,
        )
    };
    let c = |x: u32| Color32::from_rgb((x >> 16) as u8, (x >> 8) as u8, x as u8);
    let r = CornerRadius::same(5);

    v.panel_fill = c(panel);
    v.window_fill = c(panel);
    v.extreme_bg_color = c(bg);
    v.faint_bg_color = c(raised);
    v.window_stroke = Stroke::new(1.0, c(border));
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    v.override_text_color = Some(c(text));
    v.weak_text_color = Some(c(weak));
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT.gamma_multiply(if dark { 0.35 } else { 0.22 });
    v.selection.stroke = Stroke::new(1.0, c(text));
    // Column lines only faintly visible; they still work as resize handles.
    v.table.resize_stroke = Some(Stroke::new(1.0, c(border).gamma_multiply(0.35)));
    v.text_cursor.stroke = Stroke::new(1.5, ACCENT);

    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, c(border));
    w.noninteractive.bg_fill = c(panel);
    for (state, fill) in [
        (&mut w.inactive, Color32::TRANSPARENT),
        (&mut w.hovered, c(raised)),
        (&mut w.active, c(border)),
        (&mut w.open, c(raised)),
    ] {
        state.corner_radius = r;
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.expansion = 0.0;
        state.fg_stroke.color = c(text);
    }
    w.inactive.bg_fill = c(raised);
    // Plain buttons get a soft fill so they read as buttons; frameless ones stay flat.
    w.inactive.weak_bg_fill = c(raised);
    v
}

pub fn weak(ui: &egui::Ui) -> Color32 {
    ui.visuals().weak_text_color()
}

pub fn border(ui: &egui::Ui) -> Color32 {
    ui.visuals().widgets.noninteractive.bg_stroke.color
}
