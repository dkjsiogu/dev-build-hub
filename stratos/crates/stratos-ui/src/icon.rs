use egui::IconData;
use std::sync::Arc;

/// Generates a crisp, supersampled RGBA icon for STRATOS (obsidian rounded squircle
/// with a glowing stratospheric arc and ascending forge chevron).
pub fn generate_rgba(size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let half = s * 0.5;
    let samples = 2; // 2x2 supersampling for silky anti-aliased edges
    let inv_samples = 1.0 / (samples * samples) as f32;

    for py in 0..size {
        for px in 0..size {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..samples {
                for sx in 0..samples {
                    let fx = (px as f32 + (sx as f32 + 0.5) / samples as f32 - half) / half;
                    let fy = (py as f32 + (sy as f32 + 0.5) / samples as f32 - half) / half;
                    let (r, g, b, a) = sample_icon(fx, fy);
                    r_acc += r * a;
                    g_acc += g * a;
                    b_acc += b * a;
                    a_acc += a;
                }
            }

            let alpha = (a_acc * inv_samples).clamp(0.0, 1.0);
            let idx = ((py * size + px) * 4) as usize;
            if alpha > 0.001 {
                let inv_a = 1.0 / (a_acc.max(0.001));
                pixels[idx] = ((r_acc * inv_a).clamp(0.0, 1.0) * 255.0) as u8;
                pixels[idx + 1] = ((g_acc * inv_a).clamp(0.0, 1.0) * 255.0) as u8;
                pixels[idx + 2] = ((b_acc * inv_a).clamp(0.0, 1.0) * 255.0) as u8;
                pixels[idx + 3] = (alpha * 255.0) as u8;
            }
        }
    }
    pixels
}

fn sample_icon(x: f32, y: f32) -> (f32, f32, f32, f32) {
    // Rounded squircle SDF
    let r = 0.24;
    let b = 0.92 - r;
    let qx = x.abs() - b;
    let qy = y.abs() - b;
    let dist = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - r;
    if dist > 0.02 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mask = ((-dist / 0.02).clamp(0.0, 1.0)).min(1.0);

    // Matte fog-slate background (#15181E -> #22262F) matching Fog Blue design baseline
    let grad = ((x * 0.3 - y * 0.5) + 0.7).clamp(0.0, 1.0);
    let mut col = (
        0.082 + grad * 0.048,
        0.094 + grad * 0.054,
        0.118 + grad * 0.065,
    );

    // Subtle rim border (no neon glow)
    let border_band = (1.0 - ((dist + 0.025).abs() / 0.022).clamp(0.0, 1.0)) * 0.25;
    col.0 += 0.30 * border_band;
    col.1 += 0.34 * border_band;
    col.2 += 0.42 * border_band;

    // Quiet matte fog-blue orbital horizon arc (#859FD6)
    let arc_cy = 1.08;
    let arc_r = 1.32;
    let arc_d = (x.hypot(y - arc_cy) - arc_r).abs();
    if y < 0.35 && x.abs() < 0.78 {
        let fade_x = (1.0 - (x.abs() / 0.78).powf(2.4)).clamp(0.0, 1.0);
        let arc_glow = (1.0 - (arc_d / 0.050).clamp(0.0, 1.0)) * fade_x;
        col = lerp3(col, (0.52, 0.62, 0.84), arc_glow * 0.75);
    }

    // Crisp matte ivory upper chevron (#E6E9F0) + fog-blue lower chevron (#859FD6)
    let chev_upper = chevron_sdf(x, y + 0.05, 0.48, 0.095);
    let chev_lower = chevron_sdf(x, y - 0.24, 0.34, 0.080);

    if chev_upper < 0.02 {
        let k = (1.0 - (chev_upper / 0.02).clamp(0.0, 1.0)).clamp(0.0, 1.0);
        col = lerp3(col, (0.90, 0.91, 0.94), k);
    }
    if chev_lower < 0.02 {
        let k = (1.0 - (chev_lower / 0.02).clamp(0.0, 1.0)).clamp(0.0, 1.0);
        col = lerp3(col, (0.52, 0.62, 0.84), k * 0.92);
    }

    (col.0, col.1, col.2, mask)
}

fn chevron_sdf(x: f32, y: f32, span: f32, thickness: f32) -> f32 {
    let ax = x.abs();
    // Line segment from (0, -span*0.58) to (span, span*0.32)
    let p0 = (0.0f32, -span * 0.58);
    let p1 = (span, span * 0.32);
    let vx = p1.0 - p0.0;
    let vy = p1.1 - p0.1;
    let wx = ax - p0.0;
    let wy = y - p0.1;
    let t = ((wx * vx + wy * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
    let dx = wx - vx * t;
    let dy = wy - vy * t;
    dx.hypot(dy) - thickness
}

fn lerp3(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

pub fn window_icon() -> Arc<IconData> {
    let size = 64;
    Arc::new(IconData {
        rgba: generate_rgba(size),
        width: size,
        height: size,
    })
}
