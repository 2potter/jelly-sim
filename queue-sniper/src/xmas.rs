//! Christmas mode: a string of twinkling lights on a green cable around the
//! window edges, gently falling low-opacity snow, and a small Santa hat.
//! Painted on a foreground layer: it never blocks clicks.

use std::time::Duration;

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2, epaint::QuadraticBezierShape};

/// Space the light string needs along each edge (content margin when on).
pub const MARGIN: i8 = 17;

const BULBS: [Color32; 5] = [
    Color32::from_rgb(255, 64, 64),   // red
    Color32::from_rgb(255, 196, 60),  // gold
    Color32::from_rgb(70, 220, 100),  // green
    Color32::from_rgb(80, 160, 255),  // blue
    Color32::from_rgb(255, 140, 50),  // orange
];
const CABLE: Color32 = Color32::from_rgb(34, 112, 52);
const SOCKET: Color32 = Color32::from_rgb(22, 74, 34);

struct Flake {
    x: f32,
    y: f32,
    r: f32,
    vy: f32,
    sway: f32,
    phase: f32,
    alpha: u8,
}

pub struct Xmas {
    flakes: Vec<Flake>,
    last: f64,
    seed: u32,
    area: Vec2,
}

impl Xmas {
    pub fn new() -> Self {
        Self { flakes: Vec::new(), last: 0.0, seed: 0x9e37_79b9, area: Vec2::ZERO }
    }

    fn rnd(&mut self) -> f32 {
        // xorshift32: plenty for snowflakes
        let mut x = self.seed;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.seed = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }

    fn new_flake(&mut self, rect: Rect, anywhere: bool) -> Flake {
        let depth = self.rnd(); // 0 = far (small, slow, faint), 1 = near
        Flake {
            x: rect.left() + self.rnd() * rect.width(),
            y: if anywhere { rect.top() + self.rnd() * rect.height() } else { rect.top() - 4.0 },
            r: 0.7 + depth * 1.5,
            vy: 9.0 + depth * 22.0 + self.rnd() * 5.0,
            sway: 4.0 + self.rnd() * 9.0,
            phase: self.rnd() * 6.283,
            alpha: (45.0 + depth * 65.0) as u8,
        }
    }

    /// Paint snow + lights over `rect` and schedule the next frame (~30 fps).
    pub fn paint(&mut self, ctx: &egui::Context, rect: Rect) {
        let t = ctx.input(|i| i.time);
        let dt = ((t - self.last) as f32).clamp(0.0, 0.1);
        self.last = t;
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("xmas")));

        // ---- snow
        let want = ((rect.area() / 3000.0) as usize).clamp(20, 90);
        if self.area != rect.size() || self.flakes.len() != want {
            self.area = rect.size();
            self.flakes = (0..want).map(|_| self.new_flake(rect, true)).collect();
        }
        let tf = t as f32;
        for i in 0..self.flakes.len() {
            let f = &mut self.flakes[i];
            f.y += f.vy * dt;
            f.x += (tf * 0.9 + f.phase).sin() * f.sway * dt;
            if f.y > rect.bottom() + 4.0 || f.x < rect.left() - 6.0 || f.x > rect.right() + 6.0 {
                self.flakes[i] = self.new_flake(rect, false);
                continue;
            }
            p.circle_filled(Pos2::new(f.x, f.y), f.r, Color32::from_white_alpha(f.alpha));
        }

        // ---- lights
        lights(&p, rect, tf);

        // 30 fps while you look at it, 15 fps while another window (e.g. Minecraft) has focus.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        ctx.request_repaint_after(Duration::from_millis(if focused { 33 } else { 66 }));
    }
}

/// Light string around the edges. Hooks every ~30 px; the cable sags inward
/// between hooks and a bulb hangs from the lowest point of each sag.
fn lights(p: &egui::Painter, rect: Rect, t: f32) {
    let r = rect.shrink(3.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
    let mut idx = 0usize;
    for e in 0..4 {
        let (a, b) = (corners[e], corners[(e + 1) % 4]);
        let len = (b - a).length();
        let n_seg = ((len / 30.0).round() as usize).max(2);
        let dir = (b - a) / len;
        let inward = Vec2::new(-dir.y, dir.x); // clockwise path: left normal points inside
        for s in 0..n_seg {
            let p0 = a + dir * (len * s as f32 / n_seg as f32);
            let p2 = a + dir * (len * (s + 1) as f32 / n_seg as f32);
            let sag = 4.5;
            let ctrl = p0.lerp(p2, 0.5) + inward * (sag * 2.0);
            p.add(Shape::QuadraticBezier(QuadraticBezierShape::from_points_stroke(
                [p0, ctrl, p2],
                false,
                Color32::TRANSPARENT,
                Stroke::new(1.3, CABLE),
            )));
            let low = p0.lerp(p2, 0.5) + inward * sag;
            bulb(p, low, inward, idx, t);
            idx += 1;
        }
    }
}

fn bulb(p: &egui::Painter, at: Pos2, inward: Vec2, i: usize, t: f32) {
    let color = BULBS[i % BULBS.len()];
    // twinkle: slow waves running along the string + a little per-bulb flicker
    let wave = 0.5 + 0.5 * (t * 2.4 - i as f32 * 0.9).sin();
    let flick = 0.5 + 0.5 * (t * 7.3 + i as f32 * 2.17).sin();
    let on = (0.22 + 0.78 * wave * (0.8 + 0.2 * flick)).clamp(0.0, 1.0);

    // socket on the cable
    let s = Rect::from_center_size(at + inward * 1.2, Vec2::splat(2.6));
    p.rect_filled(s, 0.6, SOCKET);
    let c = at + inward * 4.3;
    // glow
    if on > 0.35 {
        let g = ((on - 0.35) / 0.65).clamp(0.0, 1.0);
        p.circle_filled(c, 9.0, color.gamma_multiply(0.10 * g));
        p.circle_filled(c, 5.5, color.gamma_multiply(0.22 * g));
    }
    // bulb: a slightly elongated drop pointing inward
    let body = lerp_color(Color32::from_rgb(40, 40, 46), color, on);
    p.circle_filled(c, 2.7, body);
    p.circle_filled(c + inward * 1.6, 2.0, body);
    if on > 0.6 {
        p.circle_filled(c - inward * 0.6 + Vec2::new(-0.7, -0.7), 0.8, Color32::from_white_alpha((150.0 * on) as u8));
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Snowflake icon (six spokes with little branches) centered in `r`.
pub fn snowflake(p: &egui::Painter, r: Rect, color: Color32) {
    let c = r.center();
    let len = r.width().min(r.height()) * 0.36;
    let st = Stroke::new(1.1, color);
    for k in 0..6 {
        let a = k as f32 * std::f32::consts::PI / 3.0 - std::f32::consts::FRAC_PI_2;
        let d = Vec2::new(a.cos(), a.sin());
        let end = c + d * len;
        p.line_segment([c, end], st);
        let b = c + d * (len * 0.62);
        for side in [-1.0f32, 1.0] {
            let a2 = a + side * 0.75;
            p.line_segment([b, b + Vec2::new(a2.cos(), a2.sin()) * (len * 0.38)], st);
        }
    }
}

/// Tiny Santa hat sitting on the top-left of `text` (e.g. the title label).
pub fn hat(p: &egui::Painter, text: Rect) {
    // sits on the "M", slightly tilted, tip flopping to the right
    let base_l = Pos2::new(text.left() - 1.0, text.top() + 1.0);
    let base_r = Pos2::new(text.left() + 10.5, text.top() - 0.2);
    let tip = Pos2::new(text.left() + 14.0, text.top() - 6.5);
    let mid = Pos2::new(text.left() + 4.5, text.top() - 6.0);
    p.add(Shape::convex_polygon(
        vec![base_l, mid, tip, base_r],
        Color32::from_rgb(214, 38, 46),
        Stroke::NONE,
    ));
    // fur trim + pompom
    p.add(Shape::line_segment([base_l + Vec2::new(-0.5, 0.6), base_r + Vec2::new(0.8, 0.6)], Stroke::new(2.6, Color32::from_rgb(245, 245, 245))));
    p.circle_filled(tip + Vec2::new(0.8, 0.3), 1.9, Color32::from_rgb(245, 245, 245));
}
