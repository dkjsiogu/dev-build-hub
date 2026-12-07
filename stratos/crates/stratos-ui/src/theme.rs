//! 雾蓝主题（Fog Blue）：克制、哑光、高对比度，深浅双套共享同一组语义 token。
//! 原则：大面积只用灰，雾蓝仅表示主行动、当前项与实时运行态；层级靠字号、灰度与 1px 细线。

use egui::{Color32, CornerRadius, FontId, Shadow, Stroke, Style, TextStyle, Visuals};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    pub fn from_config_str(s: Option<&str>) -> Self {
        match s {
            Some("light") => Self::Light,
            _ => Self::Dark,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

const fn white_alpha(a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(a, a, a, a)
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub mode: ThemeMode,
    pub rail: Color32,
    pub bg: Color32,
    pub surface: Color32,
    pub wash: Color32,
    pub hairline: Color32,
    pub rim: Color32,
    pub control: Color32,
    pub ink: Color32,
    pub sub: Color32,
    pub dim: Color32,
    pub dot: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_press: Color32,
    pub on_accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        mode: ThemeMode::Dark,
        rail: rgb(0x15, 0x18, 0x1E),
        bg: rgb(0x1B, 0x1E, 0x25),
        surface: rgb(0x22, 0x26, 0x2F),
        wash: rgb(0x2B, 0x30, 0x3C),
        hairline: rgb(0x30, 0x36, 0x43),
        rim: white_alpha(18),
        control: rgb(0x6B, 0x72, 0x82),
        ink: rgb(0xE6, 0xE9, 0xF0),
        sub: rgb(0xA4, 0xAA, 0xB8),
        dim: rgb(0x8D, 0x94, 0xA4),
        dot: rgb(0x7D, 0x84, 0x94),
        accent: rgb(0x85, 0x9F, 0xD6),
        accent_hover: rgb(0x96, 0xAF, 0xE3),
        accent_press: rgb(0x73, 0x8D, 0xC4),
        on_accent: rgb(0x12, 0x15, 0x1B),
        ok: rgb(0x82, 0xB3, 0x9B),
        warn: rgb(0xCC, 0xA8, 0x72),
        danger: rgb(0xD4, 0x8A, 0x82),
    };

    pub const LIGHT: Self = Self {
        mode: ThemeMode::Light,
        rail: rgb(0xE9, 0xEB, 0xE7),
        bg: rgb(0xF3, 0xF4, 0xF1),
        surface: rgb(0xFC, 0xFC, 0xFA),
        wash: rgb(0xE4, 0xE7, 0xE4),
        hairline: rgb(0xD8, 0xDC, 0xE0),
        rim: white_alpha(180),
        control: rgb(0x7D, 0x83, 0x90),
        ink: rgb(0x1F, 0x23, 0x2A),
        sub: rgb(0x54, 0x5A, 0x66),
        dim: rgb(0x64, 0x6A, 0x75),
        dot: rgb(0x82, 0x88, 0x94),
        accent: rgb(0x4A, 0x63, 0x99),
        accent_hover: rgb(0x56, 0x70, 0xA8),
        accent_press: rgb(0x3E, 0x55, 0x87),
        on_accent: rgb(0xF8, 0xF9, 0xFB),
        ok: rgb(0x42, 0x73, 0x5B),
        warn: rgb(0x87, 0x66, 0x2B),
        danger: rgb(0xA8, 0x4E, 0x46),
    };

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }

    pub fn is_light(self) -> bool {
        self.mode == ThemeMode::Light
    }

    pub fn tint(color: Color32, alpha: f32) -> Color32 {
        color.gamma_multiply(alpha.clamp(0.0, 1.0))
    }

    pub fn prefix_tone(self, prefix: &str) -> Color32 {
        if prefix.starts_with("pack/") {
            self.accent
        } else if prefix.starts_with("cache/") {
            self.ok
        } else if prefix.starts_with("sccache/rust") {
            self.warn
        } else if prefix.starts_with("sccache/cpp") {
            if self.is_light() {
                rgb(0x46, 0x5E, 0x7E)
            } else {
                rgb(0x94, 0xA8, 0xC4)
            }
        } else {
            self.dot
        }
    }
}

pub const R: u8 = 7;
pub const R_CARD: u8 = 10;
pub const R_MODAL: u8 = 12;

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| egui::lerp(x as f32..=y as f32, t).round() as u8;
    Color32::from_rgba_premultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

pub fn hover_amount(ui: &egui::Ui, id: egui::Id, hovered: bool) -> f32 {
    ui.ctx().animate_bool_with_time(id, hovered, 0.12)
}

#[derive(Clone, Copy)]
struct SpringRectState {
    x: [f32; 4],
    v: [f32; 4],
    last_key: u64,
    last_target: [f32; 4],
    animating: bool,
    last_time: f64,
}

/// 键值门控临界阻尼弹簧：只在切换激活项时丝滑滑行，静止后 0 重绘、0 CPU。
pub fn spring_rect_on_key(
    ctx: &egui::Context,
    id: egui::Id,
    key: u64,
    target: egui::Rect,
) -> egui::Rect {
    let now = ctx.input(|i| i.time);
    let goal = [target.min.x, target.min.y, target.max.x, target.max.y];
    let Some(mut st) = ctx.data(|d| d.get_temp::<SpringRectState>(id)) else {
        ctx.data_mut(|d| {
            d.insert_temp(
                id,
                SpringRectState {
                    x: goal,
                    v: [0.0; 4],
                    last_key: key,
                    last_target: goal,
                    animating: false,
                    last_time: now,
                },
            );
        });
        return target;
    };

    let waking = !st.animating;
    if key != st.last_key {
        let jump = (goal[0] - st.x[0]).abs().max((goal[1] - st.x[1]).abs());
        st.last_key = key;
        st.last_target = goal;
        if jump > 560.0 {
            st.x = goal;
            st.v = [0.0; 4];
            st.animating = false;
            st.last_time = now;
            ctx.data_mut(|d| d.insert_temp(id, st));
            return target;
        }
        st.animating = true;
    } else if !st.animating {
        st.x = goal;
        st.v = [0.0; 4];
        st.last_target = goal;
        st.last_time = now;
        ctx.data_mut(|d| d.insert_temp(id, st));
        return target;
    } else {
        for ((x, &g), &prev) in st.x.iter_mut().zip(&goal).zip(&st.last_target) {
            let delta = g - prev;
            if delta.abs() > 0.01 {
                *x += delta;
            }
        }
        st.last_target = goal;
    }

    let dt = if waking {
        0.0
    } else {
        ((now - st.last_time).max(0.0) as f32).min(1.0 / 24.0)
    };
    let stiffness = 310.0_f32;
    let damping = 35.0_f32;
    let steps = 4;
    let h = dt / steps as f32;
    let mut moving = false;
    for ((x, v), &g) in st.x.iter_mut().zip(&mut st.v).zip(&goal) {
        if dt > 0.0 {
            for _ in 0..steps {
                *v += (stiffness * (g - *x) - damping * *v) * h;
                *x += *v * h;
            }
        }
        if (*x - g).abs() < 0.2 && v.abs() < 1.2 {
            *x = g;
            *v = 0.0;
        } else {
            moving = true;
        }
    }
    st.animating = moving;
    if moving {
        ctx.request_repaint();
    }
    st.last_time = now;
    ctx.data_mut(|d| d.insert_temp(id, st));
    egui::Rect::from_min_max(egui::pos2(st.x[0], st.x[1]), egui::pos2(st.x[2], st.x[3]))
}

pub fn apply_theme(ctx: &egui::Context, p: Palette) {
    let mut visuals = if p.is_light() {
        Visuals::light()
    } else {
        Visuals::dark()
    };

    let radius = CornerRadius::same(R);
    let shadow = Shadow {
        offset: [0, 8],
        blur: 22,
        spread: 0,
        color: Color32::from_black_alpha(if p.is_light() { 30 } else { 95 }),
    };

    visuals.override_text_color = Some(p.ink);
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.surface;
    visuals.faint_bg_color = p.wash;
    visuals.code_bg_color = p.rail;
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warn;
    visuals.error_fg_color = p.danger;
    visuals.window_stroke = Stroke::new(1.0_f32, p.hairline);
    visuals.window_corner_radius = CornerRadius::same(R_MODAL);
    visuals.menu_corner_radius = CornerRadius::same(9);
    visuals.window_shadow = shadow;
    visuals.popup_shadow = shadow;
    visuals.selection.bg_fill = Palette::tint(p.accent, 0.32);
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    visuals.text_cursor.stroke = Stroke::new(2.0_f32, p.accent);
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let widget = |fill: Color32, stroke: Color32| egui::style::WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0_f32, stroke),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };

    visuals.widgets.noninteractive = widget(Color32::TRANSPARENT, p.hairline);
    visuals.widgets.inactive = widget(p.surface, p.hairline);
    visuals.widgets.hovered = widget(p.wash, p.control);
    visuals.widgets.active = widget(p.wash, p.accent);
    visuals.widgets.open = widget(p.wash, p.accent);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.window_margin = egui::Margin::same(18);
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    style.animation_time = 0.12;
    // 文字默认不可误选，整行可点击顺滑无阻；日志等可复制区域单独开启。
    style.interaction.selectable_labels = false;

    style.text_styles.insert(TextStyle::Heading, FontId::proportional(24.0));
    style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(12.5));
    style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.5));

    ctx.set_style(style);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        let ch = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn fog_blue_palettes_meet_wcag_aa_contrast() {
        for p in [Palette::DARK, Palette::LIGHT] {
            for text in [p.ink, p.sub, p.dim, p.accent, p.ok, p.warn, p.danger] {
                assert!(contrast(text, p.bg) >= 4.5, "{text:?} on bg");
            }
            for text in [p.ink, p.sub, p.dim] {
                assert!(contrast(text, p.surface) >= 4.5, "{text:?} on surface");
            }
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            assert!(contrast(p.control, p.bg) >= 3.0);
        }
    }
}
