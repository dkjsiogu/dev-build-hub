//! 克制、哑光、像素对齐的通用组件库（参照 Fog Blue 设计基线）。
//! 规则：一屏最多一个雾蓝实色主按钮；次按钮用轻表面+1px细边；列表靠 1px hairline 分隔，不套多层卡片。

use crate::theme::{hover_amount, mix, Palette, R, R_CARD};
use egui::{
    Color32, CornerRadius, FontId, Frame, Margin, Rect, Response, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};
use std::path::PathBuf;
use std::time::Duration;

/// 1.35px 统一线宽的极简纯矢量微图标，零字体缺字风险。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Search,
    Refresh,
    Sun,
    Moon,
    Close,
    Folder,
    Play,
    Rocket,
    Camera,
    Flame,
    Logs,
    Radar,
    Fleet,
    Queue,
    Shield,
    External,
    Download,
    Check,
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.5;
    let stroke = Stroke::new(1.35_f32, color);
    let thin = Stroke::new(1.2_f32, color);

    match icon {
        Icon::Plus => {
            let r = s * 0.65;
            painter.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], stroke);
            painter.line_segment([pos2(c.x, c.y - r), pos2(c.x, c.y + r)], stroke);
        }
        Icon::Close => {
            let r = s * 0.50;
            painter.line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], stroke);
            painter.line_segment([pos2(c.x + r, c.y - r), pos2(c.x - r, c.y + r)], stroke);
        }
        Icon::Search => {
            let gc = pos2(c.x - s * 0.14, c.y - s * 0.14);
            let gr = s * 0.45;
            painter.circle_stroke(gc, gr, stroke);
            painter.line_segment(
                [pos2(gc.x + gr * 0.72, gc.y + gr * 0.72), pos2(c.x + s * 0.72, c.y + s * 0.72)],
                stroke,
            );
        }
        Icon::Refresh => {
            let r = s * 0.62;
            let segs = 14;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = -0.35_f32 + (i as f32 / segs as f32) * 4.9_f32;
                pts.push(pos2(c.x + a.cos() * r, c.y + a.sin() * r));
            }
            painter.add(Shape::line(pts, stroke));
            let tip = pos2(c.x + (-0.35_f32).cos() * r, c.y + (-0.35_f32).sin() * r);
            painter.line_segment([tip, pos2(tip.x - s * 0.34, tip.y - s * 0.05)], stroke);
            painter.line_segment([tip, pos2(tip.x + s * 0.05, tip.y - s * 0.34)], stroke);
        }
        Icon::Sun => {
            painter.circle_stroke(c, s * 0.35, stroke);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                painter.line_segment(
                    [
                        pos2(c.x + a.cos() * s * 0.56, c.y + a.sin() * s * 0.56),
                        pos2(c.x + a.cos() * s * 0.78, c.y + a.sin() * s * 0.78),
                    ],
                    thin,
                );
            }
        }
        Icon::Moon => {
            let r = s * 0.62;
            let mut pts = Vec::with_capacity(17);
            for i in 0..=16 {
                let a = 0.55_f32 + (i as f32 / 16.0) * 4.2_f32;
                pts.push(pos2(c.x + a.cos() * r, c.y + a.sin() * r));
            }
            painter.add(Shape::line(pts, stroke));
        }
        Icon::Folder => {
            let (l, r, t, b) = (c.x - s * 0.72, c.x + s * 0.72, c.y - s * 0.52, c.y + s * 0.58);
            painter.add(Shape::line(
                vec![
                    pos2(l, b),
                    pos2(l, t),
                    pos2(l + s * 0.55, t),
                    pos2(l + s * 0.74, t + s * 0.22),
                    pos2(r, t + s * 0.22),
                    pos2(r, b),
                    pos2(l, b),
                ],
                stroke,
            ));
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x - s * 0.38, c.y - s * 0.54),
                    pos2(c.x + s * 0.58, c.y),
                    pos2(c.x - s * 0.38, c.y + s * 0.54),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Rocket => {
            painter.add(Shape::line(
                vec![
                    pos2(c.x, c.y - s * 0.72),
                    pos2(c.x + s * 0.44, c.y + s * 0.14),
                    pos2(c.x, c.y - s * 0.06),
                    pos2(c.x - s * 0.44, c.y + s * 0.14),
                    pos2(c.x, c.y - s * 0.72),
                ],
                stroke,
            ));
            painter.line_segment([pos2(c.x, c.y + s * 0.16), pos2(c.x, c.y + s * 0.70)], stroke);
        }
        Icon::Camera => {
            let body = Rect::from_center_size(pos2(c.x, c.y + s * 0.10), vec2(s * 1.42, s * 0.98));
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.circle_stroke(body.center(), s * 0.26, thin);
        }
        Icon::Flame => {
            painter.add(Shape::closed_line(
                vec![
                    pos2(c.x, c.y - s * 0.72),
                    pos2(c.x + s * 0.50, c.y),
                    pos2(c.x, c.y + s * 0.72),
                    pos2(c.x - s * 0.50, c.y),
                ],
                stroke,
            ));
        }
        Icon::Logs => {
            let (l, r) = (c.x - s * 0.64, c.x + s * 0.64);
            for (dy, k) in [(-0.42_f32, 1.0_f32), (0.0_f32, 0.82_f32), (0.42_f32, 0.62_f32)] {
                painter.line_segment(
                    [pos2(l, c.y + s * dy), pos2(l + (r - l) * k, c.y + s * dy)],
                    stroke,
                );
            }
        }
        Icon::Radar => {
            painter.circle_stroke(c, s * 0.68, thin);
            painter.circle_stroke(c, s * 0.34, thin);
            painter.line_segment([c, pos2(c.x + s * 0.50, c.y - s * 0.46)], stroke);
        }
        Icon::Fleet => {
            let gap = s * 0.16;
            let sz = s * 0.52;
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let r = Rect::from_center_size(
                    pos2(c.x + dx * (sz * 0.5 + gap), c.y + dy * (sz * 0.5 + gap)),
                    Vec2::splat(sz),
                );
                painter.rect_stroke(r, CornerRadius::same(1), thin, StrokeKind::Inside);
            }
        }
        Icon::Queue => {
            painter.add(Shape::line(
                vec![
                    pos2(c.x - s * 0.72, c.y),
                    pos2(c.x - s * 0.30, c.y),
                    pos2(c.x - s * 0.08, c.y - s * 0.52),
                    pos2(c.x + s * 0.16, c.y + s * 0.52),
                    pos2(c.x + s * 0.36, c.y),
                    pos2(c.x + s * 0.72, c.y),
                ],
                stroke,
            ));
        }
        Icon::Shield => {
            painter.add(Shape::closed_line(
                vec![
                    pos2(c.x, c.y - s * 0.70),
                    pos2(c.x + s * 0.58, c.y - s * 0.40),
                    pos2(c.x + s * 0.50, c.y + s * 0.20),
                    pos2(c.x, c.y + s * 0.70),
                    pos2(c.x - s * 0.50, c.y + s * 0.20),
                    pos2(c.x - s * 0.58, c.y - s * 0.40),
                ],
                stroke,
            ));
        }
        Icon::External => {
            let bx = Rect::from_center_size(pos2(c.x - s * 0.10, c.y + s * 0.10), Vec2::splat(s * 1.05));
            painter.line_segment([bx.left_top(), bx.left_bottom()], thin);
            painter.line_segment([bx.left_bottom(), bx.right_bottom()], thin);
            painter.line_segment([bx.right_bottom(), pos2(bx.right(), c.y)], thin);
            painter.line_segment([bx.left_top(), pos2(c.x, bx.top())], thin);
            let tr = pos2(c.x + s * 0.66, c.y - s * 0.66);
            painter.line_segment([pos2(c.x - s * 0.06, c.y + s * 0.06), tr], stroke);
            painter.line_segment([tr, pos2(tr.x - s * 0.42, tr.y)], stroke);
            painter.line_segment([tr, pos2(tr.x, tr.y + s * 0.42)], stroke);
        }
        Icon::Download => {
            painter.line_segment([pos2(c.x, c.y - s * 0.64), pos2(c.x, c.y + s * 0.28)], stroke);
            painter.line_segment([pos2(c.x - s * 0.36, c.y - s * 0.04), pos2(c.x, c.y + s * 0.32)], stroke);
            painter.line_segment([pos2(c.x + s * 0.36, c.y - s * 0.04), pos2(c.x, c.y + s * 0.32)], stroke);
            painter.line_segment([pos2(c.x - s * 0.58, c.y + s * 0.60), pos2(c.x + s * 0.58, c.y + s * 0.60)], stroke);
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![
                    pos2(c.x - s * 0.52, c.y + s * 0.04),
                    pos2(c.x - s * 0.12, c.y + s * 0.42),
                    pos2(c.x + s * 0.58, c.y - s * 0.40),
                ],
                stroke,
            ));
        }
    }
}

pub fn inline_icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_icon(ui.painter(), rect, icon, color);
}

/// 雾蓝实色主按钮（一屏最多一个）：柔和顶棱微高光，悬停平滑提亮、不位移。
pub fn primary_button(
    ui: &mut Ui,
    p: Palette,
    icon: Option<Icon>,
    label: &str,
    enabled: bool,
) -> Response {
    let fg = if enabled { p.on_accent } else { p.dim };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.5), fg);
    let icon_w = if icon.is_some() { 13.0 } else { 0.0 };
    let gap = if icon.is_some() && !label.is_empty() { 7.0 } else { 0.0 };
    let w = (galley.size().x + icon_w + gap + 28.0).max(84.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), sense);

    let hover = hover_amount(ui, resp.id.with("prim_h"), enabled && resp.hovered());
    let pressed = enabled && resp.is_pointer_button_down_on();
    let fill = if !enabled {
        p.wash
    } else if pressed {
        p.accent_press
    } else {
        mix(p.accent, p.accent_hover, hover)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(R), fill);
    if enabled && !pressed {
        let rim_alpha = if p.is_light() { 55 } else { 42 };
        let x0 = rect.left() + R as f32;
        let x1 = rect.right() - R as f32;
        if x1 > x0 {
            painter.line_segment(
                [pos2(x0, rect.top() + 1.0), pos2(x1, rect.top() + 1.0)],
                Stroke::new(1.0_f32, Color32::from_white_alpha(rim_alpha)),
            );
        }
    }

    let content_w = icon_w + gap + galley.size().x;
    let start_x = rect.center().x - content_w * 0.5;
    if let Some(ic) = icon {
        let ir = Rect::from_center_size(pos2(start_x + icon_w * 0.5, rect.center().y), Vec2::splat(icon_w));
        paint_icon(painter, ir, ic, fg);
    }
    painter.galley(
        pos2(start_x + icon_w + gap, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    resp
}

/// 克制次按钮：哑光表面底 + 1px hairline 边，悬停平顺过渡到 wash，无彩色花边。
pub fn secondary_button(
    ui: &mut Ui,
    p: Palette,
    icon: Option<Icon>,
    label: &str,
    enabled: bool,
) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let dummy_galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), p.ink);
    let icon_w = if icon.is_some() { 13.0 } else { 0.0 };
    let gap = if icon.is_some() && !label.is_empty() { 6.0 } else { 0.0 };
    let pad_x = if label.is_empty() { 9.0 } else { 13.0 };
    let w = (dummy_galley.size().x + icon_w + gap + pad_x * 2.0).max(32.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), sense);

    let hover = hover_amount(ui, resp.id.with("sec_h"), enabled && resp.hovered());
    let pressed = enabled && resp.is_pointer_button_down_on();
    let fill = if !enabled {
        Color32::TRANSPARENT
    } else if pressed {
        mix(p.wash, p.control, 0.25)
    } else {
        mix(Palette::tint(p.surface, 0.75), p.wash, hover)
    };
    let border = if !enabled {
        p.hairline
    } else if pressed {
        p.control
    } else {
        mix(p.hairline, p.control, hover)
    };
    let fg = if !enabled {
        p.dim
    } else {
        mix(p.sub, p.ink, 0.65 + 0.35 * hover)
    };

    let painter = ui.painter();
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, CornerRadius::same(R), fill);
    }
    painter.rect_stroke(rect, CornerRadius::same(R), Stroke::new(1.0_f32, border), StrokeKind::Inside);

    let galley = painter.layout_no_wrap(label.to_owned(), FontId::proportional(13.0), fg);
    let content_w = icon_w + gap + galley.size().x;
    let start_x = rect.center().x - content_w * 0.5;
    if let Some(ic) = icon {
        let ir = Rect::from_center_size(pos2(start_x + icon_w * 0.5, rect.center().y), Vec2::splat(icon_w));
        paint_icon(painter, ir, ic, fg);
    }
    if !label.is_empty() {
        painter.galley(
            pos2(start_x + icon_w + gap, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp
}

/// 静谧文字按钮：`sub` 文字，悬停平滑亮成 `ink` 并垫极浅 `wash`。
pub fn text_button(ui: &mut Ui, p: Palette, label: &str, enabled: bool) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), p.sub);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 14.0, 28.0), sense);
    let hover = hover_amount(ui, resp.id.with("txt_h"), enabled && resp.hovered());
    if hover > 0.01 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(R), Palette::tint(p.wash, 0.75 * hover));
    }
    let fg = if !enabled {
        p.dim
    } else {
        mix(p.sub, p.ink, hover)
    };
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), fg);
    ui.painter().galley(
        pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5),
        g,
        fg,
    );
    resp
}

/// 无框图标轻按钮（如外链、关闭、移除）。
pub fn ghost_icon(ui: &mut Ui, p: Palette, icon: Icon) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    let hover = hover_amount(ui, resp.id.with("gi_h"), resp.hovered());
    if hover > 0.01 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(R), Palette::tint(p.wash, 0.85 * hover));
    }
    let fg = mix(p.dim, p.ink, hover);
    paint_icon(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
        icon,
        fg,
    );
    resp
}

/// 克制 1px 水平细分隔线。
pub fn hairline_h(ui: &mut Ui, p: Palette) {
    let w = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    ui.painter().line_segment(
        [pos2(rect.left(), rect.center().y), pos2(rect.right(), rect.center().y)],
        Stroke::new(1.0_f32, p.hairline),
    );
}

/// 列表行悬停与选中填充（`wash`，零外框堆叠）。
pub fn paint_row_bg(ui: &Ui, p: Palette, rect: Rect, active: bool, resp: &Response) {
    let hover = hover_amount(ui, resp.id.with("row_h"), resp.hovered());
    let fill = if resp.is_pointer_button_down_on() {
        mix(p.wash, p.control, 0.28)
    } else if active {
        p.wash
    } else if hover > 0.01 {
        Palette::tint(p.wash, 0.70 * hover)
    } else {
        return;
    };
    ui.painter().rect_filled(rect, CornerRadius::same(R), fill);
}

/// 左侧 2.5px 哑光雾蓝激活竖条。
pub fn paint_active_bar(painter: &egui::Painter, rect: Rect, color: Color32) {
    let h = (rect.height() - 12.0).clamp(12.0, 22.0);
    let bar = Rect::from_center_size(pos2(rect.left() + 3.0, rect.center().y), vec2(2.5, h));
    painter.rect_filled(bar, CornerRadius::same(2), color);
}

/// 极简表面容器：仅在真正需要独立表面（如弹窗、预览区、审图网格）时使用。
pub fn surface_box(ui: &mut Ui, p: Palette, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let resp = Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.hairline))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width((width - 32.0).max(160.0));
            add(ui);
        });
    let r = resp.response.rect;
    let inset = f32::from(R_CARD);
    if r.width() > inset * 2.0 {
        ui.painter().line_segment(
            [pos2(r.left() + inset, r.top() + 1.0), pos2(r.right() - inset, r.top() + 1.0)],
            Stroke::new(1.0_f32, p.rim),
        );
    }
}

/// 标签—值静谧信息行（平铺不套多余边框）。
pub fn info_row(ui: &mut Ui, p: Palette, label: &str, value: &str, value_color: Option<Color32>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(13.0).color(p.sub));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(value)
                    .size(13.0)
                    .color(value_color.unwrap_or(p.ink)),
            );
        });
    });
}

/// 哑光雾蓝拨动开关（关闭用 `control` 边框，开启填雾蓝 `accent`，150ms 平滑到位）。
pub fn toggle_switch(ui: &mut Ui, p: Palette, value: &mut bool, label: &str) -> Response {
    ui.horizontal(|ui| {
        let (rect, mut resp) = ui.allocate_exact_size(vec2(34.0, 18.0), Sense::click());
        if resp.clicked() {
            *value = !*value;
            resp.mark_changed();
        }
        let how_on = ui.ctx().animate_bool_with_time(resp.id, *value, 0.15);
        let painter = ui.painter();
        let track_col = mix(p.wash, p.accent, how_on);
        let border_col = mix(p.control, p.accent, how_on);
        let r = rect.height() * 0.5;
        painter.rect_filled(rect, CornerRadius::same(r as u8), track_col);
        painter.rect_stroke(
            rect,
            CornerRadius::same(r as u8),
            Stroke::new(1.0_f32, border_col),
            StrokeKind::Inside,
        );
        let thumb_x = egui::lerp((rect.left() + r)..=(rect.right() - r), how_on);
        let thumb_col = mix(p.sub, p.on_accent, how_on);
        painter.circle_filled(pos2(thumb_x, rect.center().y), r - 3.0, thumb_col);

        let lbl = ui.add(
            egui::Label::new(
                RichText::new(label)
                    .size(13.0)
                    .color(if *value { p.ink } else { p.sub }),
            )
            .sense(Sense::click()),
        );
        if lbl.clicked() {
            *value = !*value;
            resp.mark_changed();
        }
        resp.union(lbl)
    })
    .inner
}

/// 哑光状态圆点（仅真正运行中才温和扩散，空闲 0 CPU）。
pub fn status_dot(ui: &mut Ui, color: Color32, pulsing: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    let c = rect.center();
    let painter = ui.painter();
    if pulsing {
        let t = ui.ctx().input(|i| i.time);
        let phase = ((t * 1.1) % 1.0) as f32;
        let halo_r = 3.2 + phase * 3.8;
        painter.circle_stroke(
            c,
            halo_r,
            Stroke::new(1.1_f32, Palette::tint(color, (1.0 - phase) * 0.65)),
        );
        ui.ctx().request_repaint_after(Duration::from_millis(45));
    }
    painter.circle_filled(c, 3.3, color);
}

/// 克制的 4px / 6px 分段进度条（用于 R2 10 GB 配额）。
pub struct BarSegment {
    pub frac: f32,
    pub color: Color32,
    pub label: String,
    pub detail: String,
}

pub fn thin_segmented_bar(
    ui: &mut Ui,
    p: Palette,
    width: f32,
    height: f32,
    segments: &[BarSegment],
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let painter = ui.painter();
    let radius = (height * 0.5) as u8;
    painter.rect_filled(rect, CornerRadius::same(radius), p.hairline);

    let mut x = rect.left();
    for seg in segments {
        let f = seg.frac.clamp(0.0, 1.0);
        if f <= 0.001 {
            continue;
        }
        let w = (rect.width() * f).max(2.0).min(rect.right() - x);
        if w <= 0.0 {
            break;
        }
        let sr = Rect::from_min_max(pos2(x, rect.top()), pos2(x + w, rect.bottom()));
        painter.rect_filled(sr, CornerRadius::same(radius), seg.color);
        x += w + 1.0;
    }

    if !segments.is_empty() {
        resp.clone().on_hover_ui(|ui| {
            for seg in segments {
                ui.horizontal(|ui| {
                    let (d, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(d.center(), 3.0, seg.color);
                    ui.label(RichText::new(&seg.label).size(12.0).color(p.ink));
                    ui.label(RichText::new(&seg.detail).monospace().size(11.5).color(p.sub));
                });
            }
        });
    }
    resp
}

/// 轻盈下划线标签按钮（用于项目详情页「操作 / 日志 / 产物」）。
pub fn underline_tab(ui: &mut Ui, p: Palette, label: &str, active: bool) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(13.5),
        if active { p.ink } else { p.sub },
    );
    let w = (galley.size().x + 20.0).max(56.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    let hover = hover_amount(ui, resp.id.with("ut_h"), !active && resp.hovered());
    if hover > 0.01 {
        ui.painter().rect_filled(
            rect.shrink2(vec2(0.0, 3.0)),
            CornerRadius::same(R),
            Palette::tint(p.wash, 0.55 * hover),
        );
    }
    let col = if active { p.ink } else { mix(p.sub, p.ink, hover) };
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.5), col);
    ui.painter().galley(
        pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5 - 1.0),
        g,
        col,
    );
    if active {
        ui.painter().line_segment(
            [pos2(rect.left() + 8.0, rect.bottom() - 1.5), pos2(rect.right() - 8.0, rect.bottom() - 1.5)],
            Stroke::new(2.0_f32, p.accent),
        );
    }
    resp
}

pub fn fmt_bytes(bytes: u64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn fmt_duration(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "—".to_owned();
    };
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

pub fn fmt_age(dt: Option<chrono::DateTime<chrono::Utc>>) -> String {
    let Some(dt) = dt else {
        return "—".to_owned();
    };
    let secs = chrono::Utc::now().signed_duration_since(dt).num_seconds();
    if secs < 0 {
        return "刚刚".to_owned();
    }
    if secs < 60 {
        format!("{secs} 秒前")
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时前", secs / 3600)
    } else {
        format!("{} 天前", secs / 86_400)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickOutcome {
    Picked(PathBuf),
    Cancelled,
    Unavailable,
}

fn dialog_candidates_for_desktop(xdg_desktop: &str) -> [&'static str; 4] {
    let lower = xdg_desktop.to_ascii_lowercase();
    if lower.contains("kde") || lower.contains("plasma") {
        ["kdialog", "zenity", "yad", "qarma"]
    } else {
        ["zenity", "kdialog", "yad", "qarma"]
    }
}

pub fn pick_directory_native(title: &str) -> PickOutcome {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    for tool in dialog_candidates_for_desktop(&desktop) {
        let mut cmd = std::process::Command::new(tool);
        match tool {
            "kdialog" => {
                cmd.args(["--getexistingdirectory", ".", "--title", title]);
            }
            "yad" => {
                cmd.args(["--file", "--directory", "--title", title]);
            }
            _ => {
                cmd.args(["--file-selection", "--directory", "--title", title]);
            }
        }
        match cmd.output() {
            Ok(out) => {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    return if s.is_empty() {
                        PickOutcome::Cancelled
                    } else {
                        PickOutcome::Picked(PathBuf::from(s))
                    };
                }
                let code = out.status.code();
                let stderr_empty = String::from_utf8_lossy(&out.stderr).trim().is_empty();
                if stderr_empty && (code == Some(1) || (tool == "yad" && code == Some(252))) {
                    return PickOutcome::Cancelled;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => continue,
        }
    }
    PickOutcome::Unavailable
}

pub fn open_external(target: &str) {
    use std::process::{Command, Stdio};

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let candidates: &[&[&str]] = &[&["xdg-open"], &["gio", "open"], &["kde-open"]];
        for argv in candidates {
            let mut cmd = Command::new(argv[0]);
            cmd.args(&argv[1..])
                .arg(target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if cmd.spawn().is_ok() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_order_matches_desktop_environment() {
        assert_eq!(
            dialog_candidates_for_desktop("KDE"),
            ["kdialog", "zenity", "yad", "qarma"]
        );
        assert_eq!(
            dialog_candidates_for_desktop("ubuntu:GNOME"),
            ["zenity", "kdialog", "yad", "qarma"]
        );
        assert_eq!(
            dialog_candidates_for_desktop("COSMIC"),
            ["zenity", "kdialog", "yad", "qarma"]
        );
        assert_eq!(
            dialog_candidates_for_desktop("XFCE"),
            ["zenity", "kdialog", "yad", "qarma"]
        );
        assert_eq!(
            dialog_candidates_for_desktop(""),
            ["zenity", "kdialog", "yad", "qarma"]
        );
    }
}
