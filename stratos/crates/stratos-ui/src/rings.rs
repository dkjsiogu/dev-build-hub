//! Stratos 三层哑光状态圆环（参照 Fog Blue 设计基线）：
//! - 中心圆点：云端枢纽与实时 Agent 活跃态（仅运行中缓慢扩散，空闲零重绘）
//! - 内环弧线：Cloudflare R2 10 GB 免费红线占用比例
//! - 外环节点：托管仓库群健康分布（每个项目一点：雾蓝运行 / 鼠尾草通过 / 砖红失败 / 静灰待机）

use crate::theme::{Palette, mix};
use egui::{Color32, Pos2, Sense, Shape, Stroke, Ui, pos2, vec2};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingLayer {
    Core,
    Storage,
    Fleet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoDotState {
    Active,
    Ok,
    Failed,
    Idle,
}

pub struct RingData {
    pub active_ops: usize,
    pub r2_fraction: f32,
    pub r2_label: String,
    pub repos: Vec<RepoDotState>,
    pub core_label: String,
    pub fleet_label: String,
}

pub fn show_status_ring(ui: &mut Ui, p: Palette, data: &RingData, size: f32) -> Option<RingLayer> {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let center = rect.center();
    let scale = size / 156.0;
    let r_core = 6.5 * scale;
    let r_r2 = 34.0 * scale;
    let r_fleet = 58.0 * scale;

    // Determine hovered ring layer cleanly by radial distance
    let hovered_layer = resp.hover_pos().and_then(|pos| {
        let d = pos.distance(center) / scale;
        if d <= 18.0 {
            Some(RingLayer::Core)
        } else if d <= 46.0 {
            Some(RingLayer::Storage)
        } else if d <= 72.0 {
            Some(RingLayer::Fleet)
        } else {
            None
        }
    });

    let layer_alpha = |layer: RingLayer| -> f32 {
        match hovered_layer {
            None => 1.0,
            Some(h) if h == layer => 1.0,
            Some(_) => 0.28,
        }
    };

    let painter = ui.painter();

    // 1. Outer Ring: Repository Fleet Dots (hairline orbit + quiet matte dots)
    let fleet_a = layer_alpha(RingLayer::Fleet);
    painter.circle_stroke(
        center,
        r_fleet,
        Stroke::new(1.0_f32, Palette::tint(p.hairline, fleet_a)),
    );

    let count = data.repos.len();
    if count > 0 {
        let max_dots = count.min(36);
        for (i, state) in data.repos.iter().take(max_dots).enumerate() {
            let angle = -FRAC_PI_2 + (i as f32 / max_dots as f32) * TAU;
            let pt = center + vec2(angle.cos(), angle.sin()) * r_fleet;
            let (col, dot_r) = match state {
                RepoDotState::Active => (p.accent, 4.2 * scale),
                RepoDotState::Ok => (p.ok, 3.2 * scale),
                RepoDotState::Failed => (p.danger, 3.8 * scale),
                RepoDotState::Idle => (p.dot, 2.8 * scale),
            };
            painter.circle_filled(pt, dot_r, Palette::tint(col, fleet_a));
        }
    }

    // 2. Inner Ring: R2 10 GB Quota Arc
    let r2_a = layer_alpha(RingLayer::Storage);
    painter.circle_stroke(
        center,
        r_r2,
        Stroke::new(2.0_f32, Palette::tint(p.hairline, r2_a)),
    );
    let frac = data.r2_fraction.clamp(0.0, 1.0);
    if frac > 0.002 {
        let r2_col = if frac >= 0.90 {
            p.danger
        } else if frac >= 0.75 {
            p.warn
        } else {
            p.accent
        };
        let segs = ((frac * 48.0).ceil() as usize).max(4);
        let mut pts = Vec::with_capacity(segs + 1);
        for i in 0..=segs {
            let a = -FRAC_PI_2 + (i as f32 / segs as f32) * frac * TAU;
            pts.push(center + vec2(a.cos(), a.sin()) * r_r2);
        }
        let stroke_w = if hovered_layer == Some(RingLayer::Storage) {
            3.2_f32
        } else {
            2.4_f32
        };
        painter.add(Shape::line(
            pts,
            Stroke::new(stroke_w, Palette::tint(r2_col, r2_a)),
        ));
    }

    // 3. Center Core Dot (quiet matte when idle; slow expanding matte ripple ONLY while running)
    let core_a = layer_alpha(RingLayer::Core);
    let core_col = if data.active_ops > 0 {
        p.accent
    } else if data.repos.contains(&RepoDotState::Failed) {
        p.danger
    } else {
        p.ok
    };

    if data.active_ops > 0 {
        let t = ui.ctx().input(|i| i.time);
        let phase = ((t * 0.65) % 1.0) as f32;
        let ripple_r = r_core + phase * (r_r2 - r_core - 3.0);
        let ripple_alpha = (1.0 - phase) * 0.45 * core_a;
        painter.circle_stroke(
            center,
            ripple_r,
            Stroke::new(1.2_f32, Palette::tint(p.accent, ripple_alpha)),
        );
        ui.ctx().request_repaint_after(Duration::from_millis(40));
    }

    let core_draw_r = if hovered_layer == Some(RingLayer::Core) {
        r_core * 1.18
    } else {
        r_core
    };
    painter.circle_filled(center, core_draw_r, Palette::tint(core_col, core_a));

    // Crisp hover tooltip floating gently beside the ring
    if let Some(layer) = hovered_layer {
        let (title, detail) = match layer {
            RingLayer::Core => ("云端枢纽状态", data.core_label.as_str()),
            RingLayer::Storage => ("R2 存储配额 · 点击查看", data.r2_label.as_str()),
            RingLayer::Fleet => ("托管仓库分布 · 点击管理", data.fleet_label.as_str()),
        };
        resp.clone().on_hover_ui(|ui| {
            ui.label(egui::RichText::new(title).size(12.5).color(p.ink));
            ui.label(egui::RichText::new(detail).size(12.0).color(p.sub));
        });
        if resp.clicked() {
            return Some(layer);
        }
    }

    // Subtle pointer tint cue when hovering
    if hovered_layer.is_some() {
        let _ = mix(Color32::TRANSPARENT, p.accent, 0.1);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    None
}

/// Magpie 风格水平路由流向线：清晰呈现「本地项目 ──▶ 云端目标 / R2 缓存」；
/// 仅当该路由处于实时运行态时，沿细线平滑滑过一枚柔和雾蓝脉冲点，空闲完全静止（0 CPU）。
pub fn route_flow_line(
    ui: &mut Ui,
    p: Palette,
    width: f32,
    active: bool,
    healthy: bool,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 16.0), Sense::hover());
    let y = rect.center().y;
    let x0 = rect.left() + 2.0;
    let x1 = rect.right() - 4.0;
    let painter = ui.painter();

    let line_col = if active {
        Palette::tint(p.accent, 0.72)
    } else if healthy {
        p.hairline
    } else {
        Palette::tint(p.hairline, 0.7)
    };

    // Subtle left origin dot
    painter.circle_filled(
        pos2(x0, y),
        2.0,
        if active { p.accent } else { p.dot },
    );

    // 1px matte route wire
    painter.line_segment([pos2(x0 + 3.0, y), pos2(x1 - 3.0, y)], Stroke::new(1.0_f32, line_col));

    // Tiny crisp chevron tip
    let tip = pos2(x1, y);
    painter.line_segment(
        [pos2(tip.x - 4.5, tip.y - 3.0), tip],
        Stroke::new(1.2_f32, if active { p.accent } else { p.dot }),
    );
    painter.line_segment(
        [pos2(tip.x - 4.5, tip.y + 3.0), tip],
        Stroke::new(1.2_f32, if active { p.accent } else { p.dot }),
    );

    // Smooth traveling fog-blue signal dot ONLY while actively running
    if active && x1 - x0 > 18.0 {
        let t = ui.ctx().input(|i| i.time);
        let phase = ((t * 0.75) % 1.0) as f32;
        let px = egui::lerp((x0 + 5.0)..=(x1 - 6.0), phase);
        painter.circle_filled(pos2(px, y), 2.8, p.accent);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

#[allow(dead_code)]
fn _keep_pos2(_: Pos2) {}
