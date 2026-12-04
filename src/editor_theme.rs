use eframe::egui::{self, Color32, Frame, Margin, Stroke};
use ikb::config::ProfileColors;
use std::cell::Cell;

/// Every colour the settings window uses. The built-in one is hand-tuned; a profile's
/// own colours derive the rest from a background and a foreground.
#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub background: Color32,
    pub chrome: Color32,
    pub surface: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub selection: Color32,
    pub inactive: Color32,
    pub hovered: Color32,
    pub active: Color32,
    pub accent_hover: Color32,
    pub accent_active: Color32,
    /// Label colour on accent-filled buttons.
    pub on_accent: Color32,
    /// Label colour on error-filled (destructive) buttons.
    pub on_danger: Color32,
    pub dark: bool,
}

pub const DEFAULT_COLORS: ProfileColors = ProfileColors { background: [18, 17, 23], foreground: [255, 151, 163] };

pub const BUILT_IN: Palette = Palette {
    background: Color32::from_rgb(18, 17, 23),
    chrome: Color32::from_rgb(24, 22, 30),
    surface: Color32::from_rgb(31, 28, 38),
    border: Color32::from_rgb(58, 51, 67),
    text: Color32::from_rgb(245, 239, 246),
    muted: Color32::from_rgb(177, 166, 185),
    accent: Color32::from_rgb(255, 151, 163),
    success: Color32::from_rgb(143, 222, 180),
    warning: Color32::from_rgb(247, 192, 127),
    error: Color32::from_rgb(255, 158, 152),
    selection: Color32::from_rgb(82, 42, 58),
    inactive: Color32::from_rgb(42, 37, 51),
    hovered: Color32::from_rgb(54, 44, 63),
    active: Color32::from_rgb(69, 45, 62),
    accent_hover: Color32::from_rgb(255, 181, 190),
    accent_active: Color32::from_rgb(255, 201, 205),
    on_accent: Color32::from_rgb(18, 17, 23),
    on_danger: Color32::from_rgb(18, 17, 23),
    dark: true,
};

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Move `c` towards `pole` until it reaches `ratio` contrast against `bg`.
fn readable(c: Color32, pole: Color32, bg: Color32, ratio: f32) -> Color32 {
    (0..=20).map(|i| mix(c, pole, i as f32 / 20.0)).find(|&v| contrast(v, bg) >= ratio).unwrap_or(pole)
}

impl Palette {
    pub fn from_colors(c: ProfileColors) -> Palette {
        if c == DEFAULT_COLORS {
            return BUILT_IN;
        }
        let [r, g, b] = c.background;
        let bg = Color32::from_rgb(r, g, b);
        let [r, g, b] = c.foreground;
        let fg = Color32::from_rgb(r, g, b);
        let dark = contrast(Color32::WHITE, bg) > contrast(Color32::BLACK, bg);
        let pole = if dark { Color32::WHITE } else { Color32::BLACK };
        let text = readable(mix(pole, fg, 0.06), pole, bg, 12.0);
        let accent = readable(fg, pole, bg, 3.5);
        // Status colours keep their hue but sit on the right side of the background.
        let status = |base: Color32| if dark { readable(base, pole, bg, 4.5) } else { readable(mix(base, pole, 0.45), pole, bg, 4.5) };
        let ink = mix(text, accent, 0.25);
        let on_accent = if contrast(bg, accent) >= contrast(text, accent) { bg } else { text };
        let error = status(BUILT_IN.error);
        let on_danger = if contrast(bg, error) >= contrast(text, error) { bg } else { text };
        Palette {
            background: bg,
            chrome: mix(bg, ink, 0.03),
            surface: mix(bg, ink, 0.06),
            border: mix(bg, ink, 0.17),
            text,
            muted: mix(text, bg, 0.3),
            accent,
            success: status(BUILT_IN.success),
            warning: status(BUILT_IN.warning),
            error,
            selection: mix(bg, accent, 0.27),
            inactive: mix(bg, ink, 0.1),
            hovered: mix(mix(bg, ink, 0.13), accent, 0.06),
            active: mix(bg, accent, 0.2),
            accent_hover: mix(accent, text, 0.25),
            accent_active: mix(accent, text, 0.42),
            on_accent,
            on_danger,
            dark,
        }
    }
}

/// Colours for a profile from its app's icon (RGBA pixels): the icon's main vivid hue as
/// the foreground, and a very dark shade of it as the background. None for grey icons.
pub fn colors_from_icon(pixels: &[[u8; 4]]) -> Option<ProfileColors> {
    const BINS: usize = 12;
    let mut weight = [0f32; BINS];
    let mut sum = [[0f32; 3]; BINS];
    let mut opaque = 0usize;
    for &[r, g, b, a] in pixels {
        if a < 128 {
            continue;
        }
        opaque += 1;
        let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let (s, v) = (if max > 0.0 { (max - min) / max } else { 0.0 }, max);
        if s < 0.3 || v < 0.25 {
            continue;
        }
        let d = max - min;
        let h = if max == rf {
            ((gf - bf) / d).rem_euclid(6.0)
        } else if max == gf {
            (bf - rf) / d + 2.0
        } else {
            (rf - gf) / d + 4.0
        } / 6.0;
        let bin = ((h * BINS as f32) as usize).min(BINS - 1);
        let w = s * v;
        weight[bin] += w;
        for (acc, c) in sum[bin].iter_mut().zip([r, g, b]) {
            *acc += c as f32 * w;
        }
    }
    let (best, &w) = weight.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    // Ignore icons whose colour is just a few stray pixels.
    if opaque == 0 || w < opaque as f32 * 0.05 {
        return None;
    }
    let foreground = sum[best].map(|c| (c / w).round() as u8);
    let dark = Color32::from_rgb(13, 12, 16);
    let bg = mix(dark, Color32::from_rgb(foreground[0], foreground[1], foreground[2]), 0.1);
    Some(ProfileColors { background: [bg.r(), bg.g(), bg.b()], foreground })
}

thread_local! {
    static CURRENT: Cell<Palette> = const { Cell::new(BUILT_IN) };
}

/// The palette in use right now.
pub fn pal() -> Palette {
    CURRENT.with(Cell::get)
}

/// Switch to `colors` (None = built-in theme), restyling only when it changes.
pub fn set(ctx: &egui::Context, colors: Option<ProfileColors>) {
    let p = colors.map_or(BUILT_IN, Palette::from_colors);
    if p != pal() {
        CURRENT.with(|c| c.set(p));
        style(ctx, &p);
    }
}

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
    });
    style(ctx, &pal());
}

fn style(ctx: &egui::Context, p: &Palette) {
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        let visuals = &mut style.visuals;
        visuals.dark_mode = p.dark;
        visuals.panel_fill = p.background;
        visuals.window_fill = p.surface;
        visuals.window_stroke = Stroke::new(1.0, p.border);
        visuals.window_corner_radius = 12.into();
        visuals.menu_corner_radius = 8.into();
        visuals.extreme_bg_color = p.background;
        visuals.text_edit_bg_color = Some(p.background);
        visuals.faint_bg_color = p.chrome;
        visuals.weak_text_color = Some(p.muted);
        visuals.warn_fg_color = p.warning;
        visuals.error_fg_color = p.error;
        visuals.hyperlink_color = p.accent;
        visuals.selection.bg_fill = p.selection;
        visuals.selection.stroke = Stroke::new(1.0, p.accent);
        visuals.widgets.noninteractive.bg_fill = p.surface;
        visuals.widgets.noninteractive.weak_bg_fill = p.surface;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);

        let widgets = &mut visuals.widgets;
        for (widget, fill, border) in [
            (&mut widgets.inactive, p.inactive, p.border),
            (&mut widgets.hovered, p.hovered, p.muted),
            (&mut widgets.active, p.active, p.accent),
            (&mut widgets.open, p.hovered, p.accent),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, border);
            widget.fg_stroke.color = p.text;
            widget.corner_radius = 7.into();
            widget.expansion = 0.0;
        }
    });
}

pub fn card() -> Frame {
    let p = pal();
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(12)
        .inner_margin(16)
}

pub fn primary(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = pal();
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for (widget, fill) in [
            (&mut widgets.inactive, p.accent),
            (&mut widgets.hovered, p.accent_hover),
            (&mut widgets.active, p.accent_active),
        ] {
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, fill);
            widget.fg_stroke.color = p.on_accent;
        }
        ui.button(egui::RichText::new(label).strong())
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_palettes_stay_readable() {
        let picks = [
            ([18, 17, 23], [255, 151, 163]),
            ([250, 248, 240], [255, 230, 120]),
            ([128, 128, 128], [128, 128, 128]),
            ([0, 0, 0], [0, 0, 0]),
            ([255, 255, 255], [255, 255, 255]),
            ([10, 40, 90], [120, 220, 255]),
        ];
        for (background, foreground) in picks {
            let p = Palette::from_colors(ProfileColors { background, foreground });
            assert!(contrast(p.text, p.background) >= 4.5, "text on {background:?}");
            assert!(contrast(p.accent, p.background) >= 3.0, "accent on {background:?}");
            assert!(contrast(p.warning, p.background) >= 3.0, "warning on {background:?}");
            assert!(contrast(p.on_accent, p.accent) >= 2.0, "button label on {foreground:?}");
            assert!(contrast(p.on_danger, p.error) >= 2.0, "delete label on {background:?}");
        }
        assert!(Palette::from_colors(DEFAULT_COLORS) == BUILT_IN);
    }

    #[test]
    fn icon_colours_follow_the_main_hue() {
        // Mostly blue with a red dot, on a transparent ground.
        let mut px = vec![[0, 0, 0, 0]; 100];
        px[..60].fill([30, 90, 230, 255]);
        px[60..65].fill([230, 30, 30, 255]);
        let c = colors_from_icon(&px).unwrap();
        assert_eq!(c.foreground, [30, 90, 230]);
        assert!(c.background.iter().all(|&v| v < 40));
        // Grey icons give nothing.
        assert!(colors_from_icon(&[[128, 128, 128, 255]; 50]).is_none());
        assert!(colors_from_icon(&[[0, 0, 0, 0]; 50]).is_none());
    }
}
