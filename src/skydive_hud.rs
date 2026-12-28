//! SayHand draggable waveform and status bar.
use crate::annotate::Measure;
use crate::annotate_window::{D2, Dib, Sheet};
use crate::overlay::{Bar, HudMood, HudSkin};
use anyhow::Result;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING};
use windows_numerics::Vector2;

fn col(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

/// Smooth Porter-Duff SRC_OVER composite of premultiplied BGRA pixel `src` over `dst`.
#[inline]
fn blend_over(dst: &mut [u8], sr: f32, sg: f32, sb: f32, sa: f32) {
    let sa = sa.clamp(0.0, 1.0);
    if sa <= 1e-4 {
        return;
    }
    let inv = 1.0 - sa;
    let db = dst[0] as f32;
    let dg = dst[1] as f32;
    let dr = dst[2] as f32;
    let da = dst[3] as f32 / 255.0;
    dst[0] = (sb * sa + db * inv).clamp(0.0, 255.0).round() as u8;
    dst[1] = (sg * sa + dg * inv).clamp(0.0, 255.0).round() as u8;
    dst[2] = (sr * sa + dr * inv).clamp(0.0, 255.0).round() as u8;
    dst[3] = ((sa + da * inv) * 255.0).clamp(0.0, 255.0).round() as u8;
}


fn composite_wave(buf: &mut [u8], stride: usize, height: usize, cx: f32, cy: f32, r: f32, phase: f32, level: f32, mood: HudMood) {
    let (top, bottom) = match mood {
        HudMood::Listening => ([133., 255., 209.], [20., 196., 176.]),
        HudMood::Working => ([199., 183., 255.], [140., 121., 251.]),
        HudMood::Confirm => ([255., 227., 144.], [255., 152., 70.]),
        HudMood::Paused | HudMood::Muted => ([214., 224., 227.], [133., 152., 166.]),
        HudMood::Connecting => ([147., 236., 255.], [62., 174., 235.]),
    };
    let mut bars = [0.10, 0.32, 0.50, 0.26, 0.08];
    for (i, h) in bars.iter_mut().enumerate() {
        let beat = (phase * 5.0 + i as f32 * 1.6).sin();
        *h *= match mood {
            HudMood::Muted | HudMood::Paused => 0.0,
            HudMood::Listening => 0.85 + level.clamp(0., 1.) * (0.35 + 0.25 * beat),
            _ => 1.0 + 0.23 * beat,
        };
    }
    let distance = |x: f32, y: f32| {
        let (a, b) = (x.abs() - 0.5, y.abs() - 0.5);
        (a.max(0.).hypot(b.max(0.)) + a.max(b).min(0.) - 0.5) * r
    };
    for y in (cy - r * 1.5) as usize..height.min((cy + r * 1.5).ceil() as usize) {
        for x in (cx - r * 1.5) as usize..stride.min((cx + r * 1.5).ceil() as usize) {
            let (u, v) = ((x as f32 + 0.5 - cx) / r, (y as f32 + 0.5 - cy) / r);
            let pixel = &mut buf[(y * stride + x) * 4..][..4];
            let d = distance(u, v);
            let shadow = (distance(u, v - 0.1).max(0.) / (r * 0.16)).powi(2);
            blend_over(pixel, 5., 23., 40., 0.32 * (-shadow).exp());
            if d >= 0.5 { continue; }
            let t = (0.5 + 0.34 * v + 0.16 * u).clamp(0., 1.);
            let rim = (1.0 + d).clamp(0., 1.) * 0.45;
            let color = |i: usize| (top[i] * (1. - t) + bottom[i] * t) * (1. - rim) + 255. * rim;
            blend_over(pixel, color(0), color(1), color(2), 0.5 - d);
            let i = (u / 0.29 + 2.).round().clamp(0., 4.) as usize;
            let bar = (u - (i as f32 - 2.) * 0.29).hypot((v.abs() - bars[i]).max(0.));
            blend_over(pixel, 11., 32., 49., 0.5 + (0.095 - bar) * r);
        }
    }
}

pub fn render_tray_icon(size: usize, mood: HudMood) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.46;
    composite_aurora(&mut buf, size, size, c, c, r, 0.0, 0.0, mood);
    buf
}

/// Signed distance to a rounded symmetric circular arc in the first quadrant (`au = |u|, av = |v|`).
fn sd_sym_arc(au: f32, av: f32, radius: f32, half_angle: f32, half_thick: f32) -> f32 {
    let ang = av.atan2(au);
    if ang <= half_angle {
        (au.hypot(av) - radius).abs() - half_thick
    } else {
        let (ex, ey) = (radius * half_angle.cos(), radius * half_angle.sin());
        (au - ex).hypot(av - ey) - half_thick
    }
}

/// Original SayHand Aurora icon: deep ocean-teal to emerald-jade frosted glass superellipse squircle
/// with a glowing inner rim, centered luminous 4-point AI spark, and voice-reactive sound-wave arcs `(( ✦ ))`.
fn composite_aurora(buf: &mut [u8], stride: usize, height: usize, cx: f32, cy: f32, r: f32, phase: f32, level: f32, mood: HudMood) {
    let (top, bottom, g1_col, g2_col, rim_col, arc_col) = match mood {
        HudMood::Listening | HudMood::Connecting => (
            [10., 46., 66.],
            [14., 124., 107.],
            [52., 245., 208.],
            [56., 189., 248.],
            [168., 255., 238.],
            [146., 255., 234.],
        ),
        HudMood::Working => (
            [22., 30., 74.],
            [44., 84., 178.],
            [116., 184., 255.],
            [168., 126., 255.],
            [202., 220., 255.],
            [184., 216., 255.],
        ),
        HudMood::Confirm => (
            [74., 42., 12.],
            [196., 122., 28.],
            [255., 216., 104.],
            [255., 164., 62.],
            [255., 238., 186.],
            [255., 224., 142.],
        ),
        HudMood::Paused | HudMood::Muted => (
            [28., 44., 56.],
            [58., 84., 100.],
            [116., 172., 188.],
            [104., 146., 172.],
            [182., 210., 222.],
            [168., 200., 214.],
        ),
    };
    let active = !matches!(mood, HudMood::Paused | HudMood::Muted);
    let lv = level.clamp(0.0, 1.0);
    let breath = if active { 1.0 + lv * 0.06 + 0.016 * (phase * 2.2).sin() } else { 0.96 };
    let rr = r * 1.02 * breath;
    let star_r = 0.255 * (1.0 + lv * 0.15 + if active { 0.028 * (phase * 3.0).sin() } else { 0.0 });
    let r1 = 0.45 + if active { lv * 0.035 + 0.012 * (phase * 3.4).sin() } else { 0.0 };
    let r2 = 0.64 + if active { lv * 0.055 + 0.016 * (phase * 3.4 - 0.9).sin() } else { 0.0 };
    let arc2_alpha = if active { (0.74 + lv * 0.22).min(0.96) } else { 0.56 };

    let y0 = (cy - rr * 1.40).max(0.0) as usize;
    let y1 = height.min((cy + rr * 1.45).ceil() as usize);
    let x0 = (cx - rr * 1.40).max(0.0) as usize;
    let x1 = stride.min((cx + rr * 1.40).ceil() as usize);

    for y in y0..y1 {
        for x in x0..x1 {
            let (u, v) = ((x as f32 + 0.5 - cx) / rr, (y as f32 + 0.5 - cy) / rr);
            let pixel = &mut buf[(y * stride + x) * 4..][..4];
            let (au, av) = (u.abs(), v.abs());

            // Superellipse squircle (p = 3.4) with soft drop shadow beneath.
            let sq = (au.powf(3.4) + av.powf(3.4)).powf(1.0 / 3.4);
            let d_sq = (sq - 0.96) * rr;
            let sh_sq = (au.powf(3.4) + (v - 0.10).abs().powf(3.4)).powf(1.0 / 3.4);
            let sh_d = ((sh_sq - 0.96).max(0.0) * rr / (rr * 0.24)).powi(2);
            blend_over(pixel, 6., 24., 32., 0.30 * (-sh_d).exp());

            if d_sq >= 0.75 {
                continue;
            }
            let cov = (0.5 - d_sq).clamp(0.0, 1.0);
            let t = (0.5 + 0.40 * v + 0.30 * u).clamp(0.0, 1.0);
            let g1 = (-((u + 0.36).powi(2) + (v + 0.38).powi(2)) * 2.2).exp() * 0.42;
            let g2 = (-((u - 0.34).powi(2) + (v - 0.34).powi(2)) * 2.0).exp() * 0.28;
            let rim = (1.0 - (-d_sq / (rr * 0.14)).clamp(0.0, 1.0)).powf(2.2) * 0.46;
            let top_spec = (-((u + 0.08).powi(2) * 1.6 + (v + 0.72).powi(2) * 8.0)).exp() * 0.22;
            let halo = (-(u * u + v * v) * 9.5).exp() * (0.24 + lv * 0.20);

            let ch = |i: usize| {
                let base = top[i] * (1.0 - t) + bottom[i] * t;
                let glow = base + g1_col[i] * g1 + g2_col[i] * g2 + rim_col[i] * rim + 255.0 * (top_spec + halo * 0.65);
                glow.clamp(0.0, 255.0)
            };
            blend_over(pixel, ch(0), ch(1), ch(2), cov * 0.96);

            // Centered luminous 4-point AI spark ✦.
            let astroid = (au.max(1e-5).powf(0.58) + av.max(1e-5).powf(0.58)).powf(1.0 / 0.58);
            let d_star = (astroid - star_r) * rr * 0.72;
            if d_star < 0.75 {
                let s_cov = (0.5 - d_star).clamp(0.0, 1.0);
                blend_over(pixel, 255., 255., 255., s_cov * 0.98);
            }

            // Symmetric left/right rounded voice-wave arcs `(( ✦ ))`.
            let d_arc1 = sd_sym_arc(au, av, r1, 0.78, 0.048) * rr;
            if d_arc1 < 0.75 {
                let a_cov = (0.5 - d_arc1).clamp(0.0, 1.0);
                blend_over(pixel, 240., 255., 252., a_cov * 0.92);
            }
            let d_arc2 = sd_sym_arc(au, av, r2, 0.86, 0.044) * rr;
            if d_arc2 < 0.75 {
                let a_cov = (0.5 - d_arc2).clamp(0.0, 1.0);
                blend_over(pixel, arc_col[0], arc_col[1], arc_col[2], a_cov * arc2_alpha);
            }
        }
    }
}

/// Layout geometry for the SayHand HUD relative to its top-left (0, 0).
struct Layout {
    total_w: i32,
    total_h: i32,
    orb_cx: f32,
    orb_cy: f32,
    orb_r: f32,
    pill_x: f32,
    pill_y: f32,
    pill_w: f32,
    pill_h: f32,
    font: f32,
    text_x: f32,
    text_y: f32,
    text_w: f32,
    btn_cx: f32,
    btn_cy: f32,
    btn_r: f32,
    /// When mood == Confirm && bar.stop: [x, y, w, h] of Cancel and Confirm pill buttons.
    cancel_btn: Option<[f32; 4]>,
    confirm_btn: Option<[f32; 4]>,
    card: Option<[f32; 4]>,
    card_heard_h: f32,
    card_step_hs: Vec<f32>,
    card_stats_h: f32,
}

impl Layout {
    fn compute(bar: &Bar, m: &impl Measure, show_card: bool) -> Self {
        let k = bar.scale.max(0.5);
        let font = 13.5 * k;
        let (tw, th) = m.text(&bar.text, font, 320.0 * k);
        let pill_h = (th + 14.0 * k).max(34.0 * k).ceil();
        let btn_r = (pill_h * 0.34).round();
        let pad_l = 16.0 * k;
        let gap = 10.0 * k;
        let pad_r = 6.0 * k;
        let confirm_mode = bar.stop && bar.mood == HudMood::Confirm;
        let act_btn_w = (46.0 * k).round();
        let act_btn_h = (pill_h - 10.0 * k).max(22.0 * k).round();
        let act_gap = (6.0 * k).round();
        let pill_w = if confirm_mode {
            (pad_l + tw + gap + act_btn_w * 2.0 + act_gap + pad_r + 2.0 * k).max(198.0 * k)
        } else if bar.stop {
            (pad_l + tw + gap + btn_r * 2.0 + pad_r).max(122.0 * k)
        } else {
            (pad_l + tw + pad_l).max(96.0 * k)
        }
        .ceil();

        let orb_r = 22.0 * k;
        let pad = 12.0 * k;
        let orb_cy = pad + orb_r + 3.0 * k;
        // Icon bottom gently nestles on the top border of the frosted glass pill without crowding the text.
        let pill_y = (orb_cy + orb_r * 0.95).round();

        let mut card = None;
        let mut card_heard_h = 0.0;
        let mut card_step_hs = vec![];
        let mut card_stats_h = 0.0;
        let mut content_w = pill_w.max(orb_r * 2.4);
        let mut bottom_y = pill_y + pill_h;

        if show_card && !bar.card.stats.is_empty() {
            let cw = (264.0 * k).max(pill_w).ceil();
            let inner_w = cw - 24.0 * k;
            let mut ch = 10.0 * k;
            if !bar.card.heard.is_empty() {
                let (_, hh) = m.text(&format!("🎙 {}", bar.card.heard), 12.0 * k, inner_w);
                card_heard_h = hh;
                ch += hh + 6.0 * k;
            }
            for st in bar.card.steps.iter().take(3) {
                let (_, sh) = m.text(st, 11.5 * k, inner_w);
                card_step_hs.push(sh);
                ch += sh + 3.5 * k;
            }
            if !bar.card.heard.is_empty() || !card_step_hs.is_empty() {
                ch += 7.0 * k; // divider spacing
            }
            let (_, sth) = m.text(&bar.card.stats, 11.0 * k, inner_w);
            card_stats_h = sth;
            let (_, hth) = m.text("左键单击唤醒/拖动 · 右键打字", 10.5 * k, inner_w);
            ch += sth + 3.0 * k + hth + 10.0 * k;
            let cy = pill_y + pill_h + 7.0 * k;
            content_w = content_w.max(cw);
            bottom_y = cy + ch;
            card = Some([0.0, cy, cw, ch.ceil()]);
        }

        let total_w = (content_w + pad * 2.0).ceil() as i32;
        let total_h = (bottom_y + pad + 4.0 * k).ceil() as i32;
        let pill_x = ((total_w as f32 - pill_w) / 2.0).round();
        let orb_cx = total_w as f32 / 2.0;
        if let Some(c) = &mut card {
            c[0] = ((total_w as f32 - c[2]) / 2.0).round();
        }

        let text_x = pill_x + pad_l;
        let text_y = pill_y + (pill_h - th) / 2.0;
        let btn_cx = pill_x + pill_w - pad_r - btn_r;
        let btn_cy = pill_y + pill_h / 2.0;
        let (cancel_btn, confirm_btn) = if confirm_mode {
            let by = pill_y + (pill_h - act_btn_h) / 2.0;
            let ok_x = pill_x + pill_w - pad_r - act_btn_w;
            let no_x = ok_x - act_gap - act_btn_w;
            (Some([no_x, by, act_btn_w, act_btn_h]), Some([ok_x, by, act_btn_w, act_btn_h]))
        } else {
            (None, None)
        };

        Self {
            total_w,
            total_h,
            orb_cx,
            orb_cy,
            orb_r,
            pill_x,
            pill_y,
            pill_w,
            pill_h,
            font,
            text_x,
            text_y,
            text_w: tw + 2.0,
            btn_cx,
            btn_cy,
            btn_r,
            cancel_btn,
            confirm_btn,
            card,
            card_heard_h,
            card_step_hs,
            card_stats_h,
        }
    }

    fn stop_rect(&self, origin_x: i32, origin_y: i32, scale: f32) -> [i32; 4] {
        if let Some([bx, by, bw, bh]) = self.cancel_btn {
            return [
                origin_x + (bx - 2.0 * scale).floor() as i32,
                origin_y + (by - 2.0 * scale).floor() as i32,
                origin_x + (bx + bw + 2.0 * scale).ceil() as i32,
                origin_y + (by + bh + 2.0 * scale).ceil() as i32,
            ];
        }
        let hit = self.btn_r + 5.0 * scale;
        [
            origin_x + (self.btn_cx - hit).floor() as i32,
            origin_y + (self.pill_y - 2.0 * scale).floor() as i32,
            origin_x + (self.pill_x + self.pill_w + 2.0 * scale).ceil() as i32,
            origin_y + (self.pill_y + self.pill_h + 2.0 * scale).ceil() as i32,
        ]
    }

    fn confirm_rect(&self, origin_x: i32, origin_y: i32, scale: f32) -> Option<[i32; 4]> {
        let [bx, by, bw, bh] = self.confirm_btn?;
        Some([
            origin_x + (bx - 2.0 * scale).floor() as i32,
            origin_y + (by - 2.0 * scale).floor() as i32,
            origin_x + (bx + bw + 2.0 * scale).ceil() as i32,
            origin_y + (by + bh + 2.0 * scale).ceil() as i32,
        ])
    }
}

/// Renders the frosted pill + text + white circular stop button via Direct2D, then composites the animated waveform.
fn render_hud_into(d2: &mut D2, bar: &Bar, phase: f32, level: f32, l: &Layout, compact: bool) -> Result<()> {
    if d2.dib.as_ref().is_none_or(|d| d.w < l.total_w || d.h < l.total_h) {
        let round = |n: i32| ((n + 63) / 64) * 64;
        let (cw, ch) = d2.dib.as_ref().map_or((0, 0), |d| (d.w, d.h));
        d2.dib = Some(Dib::new(round(l.total_w).max(cw), round(l.total_h).max(ch))?);
    }
    let k = bar.scale.max(0.5);
    let r_pill = l.pill_h / 2.0;
    let dib_w = d2.dib.as_ref().expect("created").w;
    let dib_h = d2.dib.as_ref().expect("created").h;
    let dib_dc = d2.dib.as_ref().expect("created").dc;
    let dib_bits = d2.dib.as_ref().expect("created").bits;

    unsafe {
        let t = &d2.target;
        t.BindDC(dib_dc, &RECT { left: 0, top: 0, right: dib_w, bottom: dib_h })?;
        t.BeginDraw();
        t.Clear(Some(&D2D1_COLOR_F::default()));
        if !compact {
            t.SetTransform(&windows_numerics::Matrix3x2::identity());
            t.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = t.CreateSolidColorBrush(&col(0, 0, 0, 1.0), None)?;

            // Soft multi-layer drop shadow under the pill.
            for (expand, dy, alpha) in [(4.5 * k, 3.0 * k, 0.08), (2.5 * k, 2.0 * k, 0.12), (1.0 * k, 1.2 * k, 0.16)] {
                brush.SetColor(&col(12, 16, 22, alpha));
                let rect = D2D_RECT_F {
                    left: l.pill_x - expand,
                    top: l.pill_y - expand * 0.4 + dy,
                    right: l.pill_x + l.pill_w + expand,
                    bottom: l.pill_y + l.pill_h + expand * 0.7 + dy,
                };
                t.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: r_pill + expand, radiusY: r_pill + expand }, &brush);
            }

            // Frosted dark translucent glass capsule fill.
            let pill_rect = D2D_RECT_F { left: l.pill_x, top: l.pill_y, right: l.pill_x + l.pill_w, bottom: l.pill_y + l.pill_h };
            let pill_rr = D2D1_ROUNDED_RECT { rect: pill_rect, radiusX: r_pill, radiusY: r_pill };
            brush.SetColor(&col(58, 56, 52, 0.74));
            t.FillRoundedRectangle(&pill_rr, &brush);

            // Subtle cool-dark inner tint + frosted rim border.
            brush.SetColor(&col(32, 36, 42, 0.28));
            t.FillRoundedRectangle(&pill_rr, &brush);
            brush.SetColor(&col(236, 240, 246, 0.42));
            t.DrawRoundedRectangle(&pill_rr, &brush, (1.15 * k).max(1.0), None);

            // Crisp white status text.
            if !bar.text.is_empty() {
                let layout = d2.layout(&bar.text, l.font, l.text_w + 4.0)?;
                layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                brush.SetColor(&col(255, 255, 255, 0.98));
                t.DrawTextLayout(Vector2 { x: l.text_x, y: l.text_y }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }

            // Right-side action buttons: Confirm/Cancel pill buttons during confirmation, or circular stop button otherwise.
            if let (Some([nx, ny, nw, nh]), Some([ox, oy, ow, oh])) = (l.cancel_btn, l.confirm_btn) {
                let br = nh / 2.0;
                let btn_font = 12.0 * k;
                // Cancel pill button (soft translucent slate).
                let no_rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: nx, top: ny, right: nx + nw, bottom: ny + nh }, radiusX: br, radiusY: br };
                brush.SetColor(&col(92, 98, 108, 0.85));
                t.FillRoundedRectangle(&no_rr, &brush);
                brush.SetColor(&col(226, 232, 240, 0.42));
                t.DrawRoundedRectangle(&no_rr, &brush, (1.0 * k).max(1.0), None);
                let no_lay = d2.layout("取消", btn_font, nw)?;
                no_lay.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                let (_, bh) = d2.text("取消", btn_font, nw);
                brush.SetColor(&col(245, 248, 252, 0.96));
                t.DrawTextLayout(Vector2 { x: nx, y: ny + (nh - bh) / 2.0 }, &no_lay, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);

                // Confirm pill button (vibrant SayHand Aurora emerald-jade).
                let ok_rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: ox, top: oy, right: ox + ow, bottom: oy + oh }, radiusX: br, radiusY: br };
                brush.SetColor(&col(18, 176, 134, 0.96));
                t.FillRoundedRectangle(&ok_rr, &brush);
                brush.SetColor(&col(168, 255, 234, 0.55));
                t.DrawRoundedRectangle(&ok_rr, &brush, (1.0 * k).max(1.0), None);
                let ok_lay = d2.layout("确认", btn_font, ow)?;
                ok_lay.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                brush.SetColor(&col(255, 255, 255, 0.99));
                t.DrawTextLayout(Vector2 { x: ox, y: oy + (oh - bh) / 2.0 }, &ok_lay, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            } else if bar.stop {
                brush.SetColor(&col(255, 255, 255, 0.96));
                t.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { x: l.btn_cx, y: l.btn_cy }, radiusX: l.btn_r, radiusY: l.btn_r }, &brush);
                let sq = (l.btn_r * 0.38).max(3.0);
                let sq_r = (1.5 * k).max(1.0);
                brush.SetColor(&col(42, 46, 52, 0.96));
                t.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: l.btn_cx - sq, top: l.btn_cy - sq, right: l.btn_cx + sq, bottom: l.btn_cy + sq },
                        radiusX: sq_r,
                        radiusY: sq_r,
                    },
                    &brush,
                );
            }

            // Expandable frosted mini status card on hover (full transcript + recent steps + live cost).
            if let Some([cx, cy, cw, ch]) = l.card {
                let cr = 12.0 * k;
                for (expand, dy, alpha) in [(4.0 * k, 3.0 * k, 0.08), (1.5 * k, 1.5 * k, 0.14)] {
                    brush.SetColor(&col(10, 14, 22, alpha));
                    let sr = D2D_RECT_F {
                        left: cx - expand,
                        top: cy - expand * 0.3 + dy,
                        right: cx + cw + expand,
                        bottom: cy + ch + expand * 0.6 + dy,
                    };
                    t.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: cr + expand, radiusY: cr + expand }, &brush);
                }
                let card_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + ch },
                    radiusX: cr,
                    radiusY: cr,
                };
                brush.SetColor(&col(36, 39, 46, 0.86));
                t.FillRoundedRectangle(&card_rr, &brush);
                brush.SetColor(&col(226, 234, 246, 0.30));
                t.DrawRoundedRectangle(&card_rr, &brush, (1.0 * k).max(1.0), None);

                let inner_x = cx + 12.0 * k;
                let inner_w = cw - 24.0 * k;
                let mut cur_y = cy + 10.0 * k;

                if !bar.card.heard.is_empty() {
                    let h_text = format!("🎙 {}", bar.card.heard);
                    let layout = d2.layout(&h_text, 12.0 * k, inner_w)?;
                    layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                    brush.SetColor(&col(168, 216, 255, 0.98));
                    t.DrawTextLayout(Vector2 { x: inner_x, y: cur_y }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    cur_y += l.card_heard_h + 6.0 * k;
                }
                for (st, sh) in bar.card.steps.iter().take(3).zip(&l.card_step_hs) {
                    let layout = d2.layout(st, 11.5 * k, inner_w)?;
                    layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                    brush.SetColor(&col(236, 240, 248, 0.92));
                    t.DrawTextLayout(Vector2 { x: inner_x, y: cur_y }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    cur_y += *sh + 3.5 * k;
                }
                if !bar.card.heard.is_empty() || !l.card_step_hs.is_empty() {
                    cur_y += 2.0 * k;
                    brush.SetColor(&col(210, 222, 238, 0.22));
                    t.FillRectangle(&D2D_RECT_F { left: inner_x, top: cur_y, right: inner_x + inner_w, bottom: cur_y + (1.0 * k).max(1.0) }, &brush);
                    cur_y += 5.0 * k;
                }
                let st_layout = d2.layout(&bar.card.stats, 11.0 * k, inner_w)?;
                st_layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                brush.SetColor(&col(194, 206, 224, 0.92));
                t.DrawTextLayout(Vector2 { x: inner_x, y: cur_y }, &st_layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                cur_y += l.card_stats_h + 3.0 * k;

                let hint_layout = d2.layout("左键单击唤醒/拖动 · 右键打字", 10.5 * k, inner_w)?;
                hint_layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                brush.SetColor(&col(148, 164, 186, 0.82));
                t.DrawTextLayout(Vector2 { x: inner_x, y: cur_y }, &hint_layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }

        }
        t.EndDraw(None, None)?;

        // Composite the animated icon (SayHand Aurora spark or minimal waveform) on top of the pill's upper center.
        let slice = std::slice::from_raw_parts_mut(dib_bits, (dib_w * dib_h * 4) as usize);
        match bar.skin {
            HudSkin::Wave => composite_wave(slice, dib_w as usize, l.total_h as usize, l.orb_cx, l.orb_cy, l.orb_r, phase, level, bar.mood),
            HudSkin::Aurora => composite_aurora(slice, dib_w as usize, l.total_h as usize, l.orb_cx, l.orb_cy, l.orb_r, phase, level, bar.mood),
        }
    }

    Ok(())
}

/// Keep the icon near the pointer, including when the status pill is wider
/// than the distance to the edge. Only the inactive icon may be partly hidden.
fn place(l: &mut Layout, bar: &Bar, center: Option<(i32, i32)>, rested: bool) -> (i32, i32, bool) {
    let [sx, sy, sw, sh] = bar.screen;
    let k = bar.scale.max(0.5);
    let oy = l.orb_cy.round() as i32;
    let (cx, cy) = center.unwrap_or((sx + sw / 2, sy + oy + (4.0 * k).round() as i32));
    let y = (cy - oy).clamp(sy, sy + (sh - l.total_h).max(0));
    let near = (38.0 * k).round() as i32;
    let left = cx <= sx + near;
    let right = cx >= sx + sw - near;
    let tuck = bar.hud.edge_hide && (left || right);
    let compact = bar.idle && rested && (bar.hud.compact || tuck);
    if compact {
        l.total_w = (2. * l.orb_cy).ceil() as i32;
        l.total_h = l.total_w;
    }
    let x = (cx - l.total_w / 2).clamp(sx, sx + (sw - l.total_w).max(0));
    let pad = l.orb_r + 4. * k;
    l.orb_cx = if compact && tuck {
        if left { 2. * k } else { l.total_w as f32 - 2. * k }
    } else {
        ((cx - x) as f32).clamp(pad, l.total_w as f32 - pad)
    };
    (x, y, compact)
}

pub struct SkydivePill {
    d2: D2,
    sheet: Sheet,
    input: crate::overlay::StopButton,
    last_activity: Instant,
    bounds: Option<[i32; 4]>,
    still: Option<(Bar, Option<(i32, i32)>, bool, bool, Option<[i32; 4]>)>,
}

impl SkydivePill {
    pub fn new(input: crate::overlay::StopButton) -> Result<Self> {
        let sheet = Sheet::new()?;
        crate::overlay::apply_capture_affinity(sheet.hwnd)?;
        Ok(Self { d2: D2::new()?, sheet, input, last_activity: Instant::now(), bounds: None, still: None })
    }

    fn hide(&mut self) {
        self.input.icon(None);
        self.input.set_confirm(None);
        self.sheet.hide();
        self.last_activity = Instant::now();
        self.still = None;
        self.bounds = None;
    }

    fn hovering(&self) -> bool {
        let Some([x, y, w, h]) = self.bounds else { return false };
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.is_ok() && (x..x+w).contains(&p.x) && (y..y+h).contains(&p.y)
    }

    /// Activity and hovering always restore the full controls. Don't redraw
    /// the same still frame thirty times a second while waiting for speech.
    pub fn put(&mut self, bar: Option<&Bar>, phase: f32, level: f32) -> Option<[i32; 4]> {
        let Some(bar) = bar else { self.hide(); return None; };
        let hovered = self.hovering() && !self.input.dragging();
        let still = bar.idle && level < 0.005;
        if !still || self.input.dragging() || hovered || self.bounds.is_none() {
            self.last_activity = Instant::now();
        }
        let rested = self.last_activity.elapsed() >= Duration::from_secs(4);
        let center = self.input.center_on(bar.screen);
        if still && let Some((old, at, was_rested, was_hovered, button)) = &self.still
            && old == bar && *at == center && *was_rested == rested && *was_hovered == hovered {
            return *button;
        }
        let show_card = hovered && !bar.card.stats.is_empty();
        let mut l = Layout::compute(bar, &self.d2, show_card);
        // A hover card must not pull the icon or stop button out from under
        // the pointer when there isn't room beneath it on this display.
        let [_, sy, _, sh] = bar.screen;
        if show_card && center.is_some_and(|(_,cy)| cy - l.orb_cy.round() as i32 + l.total_h > sy + sh) {
            l = Layout::compute(bar, &self.d2, false);
        }
        let (x, y, compact) = place(&mut l, bar, center, rested);
        if render_hud_into(&mut self.d2, bar, phase, level, &l, compact).is_err() {
            self.hide();
            return None;
        }
        let dc = self.d2.dib.as_ref().expect("rendered").dc;
        let alpha = ((u16::from(bar.hud.opacity.clamp(55, 100)) * 255 + 50) / 100) as u8;
        if self.sheet.present_with_alpha(dc, x, y, l.total_w, l.total_h, alpha).is_err() {
            self.hide();
            return None;
        }
        self.bounds = Some([x, y, l.total_w, l.total_h]);
        let icon = (x + l.orb_cx.round() as i32, y + l.orb_cy.round() as i32, l.orb_r.round() as i32);
        self.input.icon_on(Some(icon), Some(bar.screen));
        self.input.set_confirm((!compact).then(|| l.confirm_rect(x, y, bar.scale)).flatten());
        let button = (bar.stop && !compact).then(|| l.stop_rect(x, y, bar.scale));
        self.still = still.then(|| (bar.clone(), center, rested, hovered, button));
        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::System::StationsAndDesktops::*;
    use windows::Win32::UI::WindowsAndMessaging::WDA_EXCLUDEFROMCAPTURE;
    use windows::core::w;

    #[test]
    fn resting_edge_icon_is_visible_grabbable_and_never_covers_other_displays() {
        let d2 = D2::new().unwrap();
        for scale in [1.0,1.25,1.5,2.0] {
            let mut bar = Bar { idle: true, hud: crate::voice_prefs::Hud { edge_hide: true, ..Default::default() },
                skin: HudSkin::Wave, card: Default::default(), text: "声纹聆听中".into(), stop: true, screen: [-1600, 10, 1600, 900], scale, mood: HudMood::Listening };
            for (cx,inner,outer) in [(-1600,-1590,-1601),(0,-10,0)] {
                let input = crate::overlay::StopButton::default();
                let mut l = Layout::compute(&bar,&d2,false);
                let (x,y,compact) = place(&mut l,&bar,Some((cx,850)),true);
                assert!(compact && x>=-1600 && x+l.total_w<=0 && y+l.total_h<=910);
                let cy = y+l.orb_cy.round() as i32;
                input.icon_on(Some((x+l.orb_cx.round() as i32,cy,l.orb_r.round() as i32)),Some(bar.screen));
                assert!(!input.grab((outer,cy)));
                assert!(input.grab((inner,cy)));
                input.drag((-800,300),true);
                let mut expanded = Layout::compute(&bar,&d2,false);
                let (ex,ey,compact) = place(&mut expanded, &bar, input.center_on(bar.screen), false);
                assert!(!compact);
                let [l,t,r,b] = expanded.stop_rect(ex,ey,scale);
                assert!(l>=-1600 && r<=0 && t>=10 && b<=910);
            }
            bar.idle = false;
            let mut l = Layout::compute(&bar,&d2,false);
            assert!(!place(&mut l,&bar,Some((0,300)),true).2);
            bar.idle = true;
            bar.hud.compact = false;
            assert!(!place(&mut l,&bar,Some((-800,300)),true).2);
        }
    }

    #[test]
    fn wave_pixels_are_valid_premultiplied_bgra() {
        let mut buf = vec![0u8; 96 * 96 * 4];
        composite_wave(&mut buf, 96, 96, 48.0, 48.0, 24.0, 0.3, 0.25, HudMood::Listening);
        assert!(buf.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "must be premultiplied");
        // Center contains dark waveform on mint.
        let center = &buf[(48 * 96 + 48) * 4..][..4];
        let lobe = &buf[(30 * 96 + 48) * 4..][..4];
        assert!(center[3] > 220, "center opaque: {center:?}");
        assert!(lobe[3] > 140 && lobe[0] > lobe[2], "mint background: {lobe:?}");
    }

    #[test]
    fn aurora_pixels_are_valid_premultiplied_bgra() {
        let mut buf = vec![0u8; 96 * 96 * 4];
        composite_aurora(&mut buf, 96, 96, 48.0, 48.0, 24.0, 0.3, 0.25, HudMood::Listening);
        assert!(buf.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "must be premultiplied");
        let center = &buf[(48 * 96 + 48) * 4..][..4];
        let body = &buf[(32 * 96 + 48) * 4..][..4];
        assert!(center[3] > 230 && center[1] > 200 && center[2] > 200, "center bright spark: {center:?}");
        assert!(body[3] > 200 && body[1] > body[2], "emerald-teal aurora body: {body:?}");
    }

    #[test]
    fn skydive_hud_floats_click_through_and_excluded_from_capture() {
        std::thread::spawn(|| unsafe {
            let desk = CreateDesktopW(w!("sayhand-skydive-hud-test"), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None).unwrap();
            SetThreadDesktop(desk).unwrap();
            let mut hud = SkydivePill::new(Default::default()).unwrap();
            let b = Bar { idle: false, hud: Default::default(), skin: HudSkin::Aurora, card: Default::default(), text: "正在连接...".into(), stop: true, screen: [0, 0, 1920, 1080], scale: 1.5, mood: HudMood::Connecting };
            let btn = hud.put(Some(&b), 0.2, 0.0).expect("stop button rect");
            assert!(windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hud.sheet.hwnd).as_bool());
            let mut a = 0;
            windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity(hud.sheet.hwnd, &mut a).unwrap();
            assert_eq!(a, WDA_EXCLUDEFROMCAPTURE.0);
            let mut r = RECT::default();
            windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hud.sheet.hwnd, &mut r).unwrap();
            assert!(btn[0] > r.left && btn[2] <= r.right + 4 && btn[1] >= r.top && btn[3] <= r.bottom + 4, "{r:?} {btn:?}");
            assert_eq!(hud.put(None, 0.0, 0.0), None);
        })
        .join()
        .unwrap();
    }

    /// Generates a visual preview PNG when SAYHAND_HUD_PREVIEW is set so we can inspect the exact pixels.
    #[test]
    #[ignore]
    fn render_hud_preview_png() {
        let out_path = std::env::var("SAYHAND_HUD_PREVIEW").unwrap_or_else(|_| "hud_preview.png".into());
        let mut d2 = D2::new().unwrap();
        let skin = HudSkin::from_str(&std::env::var("SAYHAND_HUD_SKIN").unwrap_or_else(|_| "aurora".to_string()));
        let bar = Bar { idle: false, hud: Default::default(), skin, card: Default::default(), text: "聆听中...".into(), stop: true, screen: [0, 0, 1920, 1080], scale: 2.0, mood: HudMood::Listening };
        let l = Layout::compute(&bar, &d2, false);
        render_hud_into(&mut d2, &bar, 0.4, 0.2, &l, false).unwrap();
        let dib = d2.dib.as_ref().unwrap();
        let (w, h) = (l.total_w as u32, l.total_h as u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // Soft desktop-like sage-grey backdrop so frosted translucency is clearly visible.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let src = unsafe { std::slice::from_raw_parts(dib.bits.add((y * dib.w as usize + x) * 4), 4) };
                let a = src[3] as f32 / 255.0;
                let inv = 1.0 - a;
                let checker = if ((x / 24) + (y / 24)) % 2 == 0 { [164.0, 174.0, 152.0] } else { [138.0, 150.0, 128.0] };
                let idx = (y * w as usize + x) * 4;
                rgba[idx] = (src[2] as f32 + checker[0] * inv).clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (src[1] as f32 + checker[1] * inv).clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (src[0] as f32 + checker[2] * inv).clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = 255;
            }
        }
        image::save_buffer(&out_path, &rgba, w, h, image::ColorType::Rgba8).unwrap();
    }
}
