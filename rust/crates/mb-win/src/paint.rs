//! A tiny anti-aliased painter for the tray icons and the ripple (what C# drew with GDI+): shapes are "is this
//! point inside" tests, sampled 4×4 times per pixel.

/// Premultiplied RGBA, 0..1 per channel.
pub(crate) struct Canvas {
    pub w: usize,
    pub h: usize,
    px: Vec<[f32; 4]>,
}

const SAMPLES: usize = 4;

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![[0.0; 4]; w * h] }
    }

    /// Paints `rgb` at `alpha` over what is there, wherever `inside(x, y)` holds (canvas pixel coordinates).
    pub fn fill(&mut self, rgb: [u8; 3], alpha: f32, inside: impl Fn(f32, f32) -> bool) {
        let c = rgb.map(|v| v as f32 / 255.0);
        for y in 0..self.h {
            for x in 0..self.w {
                let mut hits = 0;
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let (fx, fy) = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32, y as f32 + (sy as f32 + 0.5) / SAMPLES as f32);
                        hits += inside(fx, fy) as usize;
                    }
                }
                if hits == 0 {
                    continue;
                }
                let a = alpha * hits as f32 / (SAMPLES * SAMPLES) as f32;
                let p = &mut self.px[y * self.w + x];
                for i in 0..3 {
                    p[i] = c[i] * a + p[i] * (1.0 - a);
                }
                p[3] = a + p[3] * (1.0 - a);
            }
        }
    }

    /// Straight-alpha RGBA bytes (PNG, previews).
    pub fn rgba(&self) -> Vec<u8> {
        self.px
            .iter()
            .flat_map(|p| {
                let a = p[3];
                let un = |v: f32| if a > 0.0 { (v / a * 255.0).round().clamp(0.0, 255.0) as u8 } else { 0 };
                [un(p[0]), un(p[1]), un(p[2]), (a * 255.0).round() as u8]
            })
            .collect()
    }

    /// Premultiplied BGRA bytes, top row first (icons, layered windows).
    pub fn bgra_premultiplied(&self) -> Vec<u8> {
        let b = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
        self.px.iter().flat_map(|p| [b(p[2]), b(p[1]), b(p[0]), b(p[3])]).collect()
    }
}

pub(crate) fn hex(s: &str) -> [u8; 3] {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// Signed distance to the outline of a rounded rectangle (negative inside).
pub(crate) fn round_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (hx, hy) = (w / 2.0, h / 2.0);
    let (qx, qy) = ((px - x - hx).abs() - hx + r, (py - y - hy).abs() - hy + r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Distance from a point to a line segment.
pub(crate) fn segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) };
    ((px - a.0 - t * dx).powi(2) + (py - a.1 - t * dy).powi(2)).sqrt()
}

/// Even-odd point in polygon.
pub(crate) fn in_polygon(px: f32, py: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[j]);
        if (a.1 > py) != (b.1 > py) && px < (b.0 - a.0) * (py - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Distance to the polygon's outline (closed).
pub(crate) fn polygon_edge(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    (0..pts.len()).map(|i| segment(px, py, pts[i], pts[(i + 1) % pts.len()])).fold(f32::MAX, f32::min)
}

pub(crate) fn dist(px: f32, py: f32, cx: f32, cy: f32) -> f32 {
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cover_keeps_the_exact_colour_and_edges_blend() {
        let mut c = Canvas::new(4, 1);
        c.fill([31, 138, 132], 1.0, |x, _| x < 2.5);
        let px = c.rgba();
        assert_eq!(&px[0..4], &[31, 138, 132, 255]);
        assert_eq!(px[2 * 4 + 3], 128); // half the samples of pixel 2
        assert_eq!(px[3 * 4 + 3], 0);
    }

    #[test]
    fn shapes() {
        assert!(round_rect(5.0, 5.0, 0.0, 0.0, 10.0, 10.0, 2.0) < 0.0);
        assert!((round_rect(10.0, 5.0, 0.0, 0.0, 10.0, 10.0, 2.0)).abs() < 1e-4);
        assert!(in_polygon(1.0, 1.0, &[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)]));
        assert!(!in_polygon(3.0, 3.0, &[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)]));
        assert_eq!(segment(0.0, 2.0, (-1.0, 0.0), (1.0, 0.0)), 2.0);
    }
}
