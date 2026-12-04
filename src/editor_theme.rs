use eframe::egui::{self, Color32, Frame, Margin, Stroke};

pub const BACKGROUND: Color32 = Color32::from_rgb(18, 17, 23);
pub const CHROME: Color32 = Color32::from_rgb(24, 22, 30);
pub const SURFACE: Color32 = Color32::from_rgb(31, 28, 38);
pub const BORDER: Color32 = Color32::from_rgb(58, 51, 67);
pub const TEXT: Color32 = Color32::from_rgb(245, 239, 246);
pub const MUTED: Color32 = Color32::from_rgb(177, 166, 185);
pub const ACCENT: Color32 = Color32::from_rgb(255, 151, 163);
pub const SUCCESS: Color32 = Color32::from_rgb(143, 222, 180);
pub const WARNING: Color32 = Color32::from_rgb(247, 192, 127);
pub const ERROR: Color32 = Color32::from_rgb(255, 158, 152);

pub fn apply(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};

    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        for (role, size, family) in [
            (TextStyle::Small, 12.0, FontFamily::Proportional),
            (TextStyle::Body, 14.0, FontFamily::Proportional),
            (TextStyle::Button, 14.0, FontFamily::Proportional),
            (TextStyle::Heading, 20.0, FontFamily::Proportional),
            (TextStyle::Monospace, 13.0, FontFamily::Monospace),
        ] {
            style.text_styles.insert(role, FontId::new(size, family));
        }
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        style.spacing.window_margin = Margin::same(18);

        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = SURFACE;
        visuals.window_stroke = Stroke::new(1.0, BORDER);
        visuals.window_corner_radius = 12.into();
        visuals.menu_corner_radius = 8.into();
        visuals.extreme_bg_color = BACKGROUND;
        visuals.faint_bg_color = CHROME;
        visuals.weak_text_color = Some(MUTED);
        visuals.warn_fg_color = WARNING;
        visuals.error_fg_color = ERROR;
        visuals.hyperlink_color = ACCENT;
        visuals.selection.bg_fill = Color32::from_rgb(82, 42, 58);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        visuals.widgets.noninteractive.bg_fill = SURFACE;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);

        let widgets = &mut visuals.widgets;
        for (widget, fill, border) in [
            (&mut widgets.inactive, Color32::from_rgb(42, 37, 51), BORDER),
            (&mut widgets.hovered, Color32::from_rgb(54, 44, 63), MUTED),
            (&mut widgets.active, Color32::from_rgb(69, 45, 62), ACCENT),
            (&mut widgets.open, Color32::from_rgb(54, 44, 63), ACCENT),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, border);
            widget.fg_stroke.color = TEXT;
            widget.corner_radius = 7.into();
            widget.expansion = 0.0;
        }
    });
}

pub fn card() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(12)
        .inner_margin(16)
}

pub fn primary(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for (widget, fill) in [
            (&mut widgets.inactive, ACCENT),
            (&mut widgets.hovered, Color32::from_rgb(255, 181, 190)),
            (&mut widgets.active, Color32::from_rgb(255, 201, 205)),
        ] {
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, fill);
            widget.fg_stroke.color = BACKGROUND;
        }
        ui.button(egui::RichText::new(label).strong())
    })
    .inner
}
