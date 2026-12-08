//! Image analysis of the real renders: does a landmark stand out on screen?
//!
//! The geometric landmarks ([`crate::anchors`]) are projected into a first
//! person capture of the game (`ps-client --capture-lineup`), and the pixels
//! around the crosshair are measured here: corner detectors (Harris,
//! Shi–Tomasi, FAST-9), an ORB-like binary descriptor to test uniqueness and
//! stability between renders, line support, local contrast, all over an image
//! pyramid (multi-scale). No dependency, deterministic, same code natively and
//! in the browser.
//!
//! SIFT was evaluated and not used: the candidate points are known exactly
//! from the geometry, so scale-invariant detection adds nothing that the
//! pyramid of the detectors below does not give (`docs/lineup-engine.md`,
//! « Analyse d'image »).

use serde::{Deserialize, Serialize};

/// A grayscale image, linear 0..1 luminance, row major.
#[derive(Debug, Clone, PartialEq)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

impl Gray {
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![0.0; w * h],
        }
    }

    /// From 8-bit sRGB pixels with `channels` (3 or 4) per pixel: relative
    /// luminance (Rec. 709) of the linearized colour.
    pub fn from_srgb8(w: usize, h: usize, bytes: &[u8], channels: usize) -> Option<Self> {
        if channels < 3 || bytes.len() < w * h * channels {
            return None;
        }
        let px = bytes
            .chunks_exact(channels)
            .take(w * h)
            .map(|p| {
                0.2126 * srgb_to_linear(p[0])
                    + 0.7152 * srgb_to_linear(p[1])
                    + 0.0722 * srgb_to_linear(p[2])
            })
            .collect();
        Some(Self { w, h, px })
    }

    #[inline]
    pub fn at(&self, x: isize, y: isize) -> f32 {
        let x = x.clamp(0, self.w as isize - 1) as usize;
        let y = y.clamp(0, self.h as isize - 1) as usize;
        self.px[y * self.w + x]
    }

    /// Half size, 2 × 2 box filter (one pyramid level).
    pub fn half(&self) -> Gray {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = (2 * x as isize, 2 * y as isize);
                g.px[y * w + x] = 0.25
                    * (self.at(sx, sy)
                        + self.at(sx + 1, sy)
                        + self.at(sx, sy + 1)
                        + self.at(sx + 1, sy + 1));
            }
        }
        g
    }

    /// Sobel gradients at (x, y).
    #[inline]
    pub fn sobel(&self, x: isize, y: isize) -> (f32, f32) {
        let p = |dx, dy| self.at(x + dx, y + dy);
        let gx = (p(1, -1) + 2.0 * p(1, 0) + p(1, 1)) - (p(-1, -1) + 2.0 * p(-1, 0) + p(-1, 1));
        let gy = (p(-1, 1) + 2.0 * p(0, 1) + p(1, 1)) - (p(-1, -1) + 2.0 * p(0, -1) + p(1, -1));
        (gx * 0.125, gy * 0.125)
    }

    /// Structure tensor summed over a (2r+1)² window: (Sxx, Sxy, Syy).
    pub fn tensor(&self, x: isize, y: isize, r: isize) -> (f32, f32, f32) {
        let (mut a, mut b, mut c) = (0.0, 0.0, 0.0);
        for dy in -r..=r {
            for dx in -r..=r {
                let (gx, gy) = self.sobel(x + dx, y + dy);
                a += gx * gx;
                b += gx * gy;
                c += gy * gy;
            }
        }
        (a, b, c)
    }

    /// Harris response det − k·trace² (k = 0.04).
    pub fn harris(&self, x: isize, y: isize, r: isize) -> f32 {
        let (a, b, c) = self.tensor(x, y, r);
        a * c - b * b - 0.04 * (a + c) * (a + c)
    }

    /// Shi–Tomasi response: smallest eigenvalue of the structure tensor.
    pub fn shi_tomasi(&self, x: isize, y: isize, r: isize) -> f32 {
        let (a, b, c) = self.tensor(x, y, r);
        let t = 0.5 * (a + c);
        let d = (0.25 * (a - c) * (a - c) + b * b).sqrt();
        t - d
    }

    /// Line support: coherence of the gradient orientation, 0 (isotropic or
    /// flat) .. 1 (one straight edge).
    pub fn coherence(&self, x: isize, y: isize, r: isize) -> f32 {
        let (a, b, c) = self.tensor(x, y, r);
        let t = a + c;
        if t < 1e-9 {
            return 0.0;
        }
        (((a - c) * (a - c) + 4.0 * b * b).sqrt() / t).clamp(0.0, 1.0)
    }

    /// Number of distinct straight edges through the window: peaks of the
    /// gradient-weighted orientation histogram (18 bins of 10°, modulo 180°).
    /// A corner or a "T" shows two, an edge one, a texture many or none.
    pub fn line_count(&self, x: isize, y: isize, r: isize) -> u32 {
        let mut hist = [0.0f32; 18];
        let mut total = 0.0;
        for dy in -r..=r {
            for dx in -r..=r {
                let (gx, gy) = self.sobel(x + dx, y + dy);
                let m = (gx * gx + gy * gy).sqrt();
                if m < 1e-4 {
                    continue;
                }
                let ang = gy.atan2(gx).to_degrees().rem_euclid(180.0);
                hist[(ang / 10.0) as usize % 18] += m;
                total += m;
            }
        }
        if total <= 0.0 {
            return 0;
        }
        (0..18)
            .filter(|&i| {
                let v = hist[i];
                v > 0.15 * total && v >= hist[(i + 17) % 18] && v >= hist[(i + 1) % 18]
            })
            .count() as u32
    }

    /// FAST-9: 9 contiguous pixels of the 16-pixel Bresenham circle all
    /// brighter or all darker than the centre by `t`. Returns the score (sum
    /// of absolute differences over the arc), 0 if not a corner.
    pub fn fast9(&self, x: isize, y: isize, t: f32) -> f32 {
        const C: [(isize, isize); 16] = [
            (0, -3),
            (1, -3),
            (2, -2),
            (3, -1),
            (3, 0),
            (3, 1),
            (2, 2),
            (1, 3),
            (0, 3),
            (-1, 3),
            (-2, 2),
            (-3, 1),
            (-3, 0),
            (-3, -1),
            (-2, -2),
            (-1, -3),
        ];
        let p = self.at(x, y);
        let ring: Vec<f32> = C.iter().map(|&(dx, dy)| self.at(x + dx, y + dy)).collect();
        let mut best = 0.0f32;
        for sign in [1.0f32, -1.0] {
            let mut run = 0;
            let mut sum = 0.0;
            for k in 0..32 {
                let d = (ring[k % 16] - p) * sign;
                if d > t {
                    run += 1;
                    sum += d;
                    if run >= 9 {
                        best = best.max(sum);
                    }
                } else {
                    run = 0;
                    sum = 0.0;
                }
            }
        }
        best
    }

    /// Root mean square contrast of the window, relative to its mean.
    pub fn rms_contrast(&self, x: isize, y: isize, r: isize) -> f32 {
        let mut s = 0.0;
        let mut s2 = 0.0;
        let mut n = 0.0;
        for dy in -r..=r {
            for dx in -r..=r {
                let v = self.at(x + dx, y + dy);
                s += v;
                s2 += v * v;
                n += 1.0;
            }
        }
        let mean = s / n;
        let var = (s2 / n - mean * mean).max(0.0);
        (var.sqrt() / (mean + 0.05)).min(1.0)
    }

    /// Normalized cross-correlation of the (2r+1)² patches at a and b.
    pub fn ncc(&self, a: (isize, isize), b: (isize, isize), r: isize) -> f32 {
        let n = ((2 * r + 1) * (2 * r + 1)) as f32;
        let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for dy in -r..=r {
            for dx in -r..=r {
                let u = self.at(a.0 + dx, a.1 + dy);
                let v = self.at(b.0 + dx, b.1 + dy);
                sa += u;
                sb += v;
                saa += u * u;
                sbb += v * v;
                sab += u * v;
            }
        }
        let cov = sab / n - (sa / n) * (sb / n);
        let va = saa / n - (sa / n).powi(2);
        let vb = sbb / n - (sb / n).powi(2);
        if va < 1e-8 || vb < 1e-8 {
            // A flat patch matches every other flat patch.
            return if va < 1e-8 && vb < 1e-8 { 1.0 } else { 0.0 };
        }
        cov / (va * vb).sqrt()
    }

    /// 1 − best normalized correlation of the patch at (x, y) with any other
    /// patch of the search window (excluding its own neighbourhood): 1 = no
    /// look-alike on screen, 0 = an identical spot nearby.
    pub fn uniqueness(&self, x: isize, y: isize, r: isize, search: isize) -> f32 {
        let mut best = -1.0f32;
        let step = (r / 2).max(1);
        let mut dy = -search;
        while dy <= search {
            let mut dx = -search;
            while dx <= search {
                if dx.abs() > r || dy.abs() > r {
                    best = best.max(self.ncc((x, y), (x + dx, y + dy), r));
                }
                dx += step;
            }
            dy += step;
        }
        (1.0 - best.max(0.0)).clamp(0.0, 1.0)
    }

    /// ORB-like binary descriptor: 256 intensity comparisons of smoothed
    /// pixels in a 31 × 31 patch, rotated by the patch's intensity-centroid
    /// orientation. The pattern is fixed (deterministic LCG).
    pub fn descriptor(&self, x: isize, y: isize) -> [u64; 4] {
        // Orientation from the intensity centroid (moments m10, m01).
        let (mut m01, mut m10) = (0.0f32, 0.0f32);
        for dy in -15isize..=15 {
            for dx in -15isize..=15 {
                if dx * dx + dy * dy > 225 {
                    continue;
                }
                let v = self.at(x + dx, y + dy);
                m10 += dx as f32 * v;
                m01 += dy as f32 * v;
            }
        }
        let (s, c) = m01.atan2(m10).sin_cos();
        let smooth = |px: f32, py: f32| {
            let (ix, iy) = (px.round() as isize, py.round() as isize);
            let mut a = 0.0;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    a += self.at(ix + dx, iy + dy);
                }
            }
            a
        };
        let mut seed: u32 = 0x9e37_79b9;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 16) % 25) as f32 - 12.0
        };
        let mut d = [0u64; 4];
        for bit in 0..256 {
            let (ax, ay, bx, by) = (rnd(), rnd(), rnd(), rnd());
            let rot = |u: f32, v: f32| (x as f32 + c * u - s * v, y as f32 + s * u + c * v);
            let (pax, pay) = rot(ax, ay);
            let (pbx, pby) = rot(bx, by);
            if smooth(pax, pay) < smooth(pbx, pby) {
                d[bit / 64] |= 1 << (bit % 64);
            }
        }
        d
    }
}

/// Hamming distance of two descriptors (0..256).
pub fn hamming(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// What the render says about a landmark at pixel (x, y).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VisualCheck {
    /// Harris and Shi–Tomasi responses, max over the pyramid levels and a
    /// 2-pixel neighbourhood (the projection is exact to about a pixel).
    pub harris: f32,
    pub shi_tomasi: f32,
    /// FAST-9 score (0: no FAST corner nearby).
    pub fast: f32,
    /// Pyramid levels (of 3) where a Shi–Tomasi corner is still present.
    pub scales: u32,
    /// Straight edges meeting near the point.
    pub lines: u32,
    pub contrast: f32,
    pub uniqueness: f32,
    /// 0..1 visual quality: what the landmark score's contrast and uniqueness
    /// become once measured on the real render.
    pub score: f32,
}

/// Shi–Tomasi response under which a point is not a corner (gradients are
/// scaled 1/8: a step of 0.1 luminance on a 5 × 5 window gives ~1e-3).
pub const CORNER_MIN: f32 = 2.0e-4;

pub fn check(img: &Gray, x: f32, y: f32) -> VisualCheck {
    let mut level = img.clone();
    let (mut fx, mut fy) = (x, y);
    let (mut harris, mut shi, mut fast) = (0.0f32, 0.0f32, 0.0f32);
    let mut scales = 0;
    for l in 0..3 {
        let (cx, cy) = (fx.round() as isize, fy.round() as isize);
        let mut best_st = 0.0f32;
        for dy in -2..=2 {
            for dx in -2..=2 {
                let st = level.shi_tomasi(cx + dx, cy + dy, 2);
                best_st = best_st.max(st);
                if l == 0 {
                    harris = harris.max(level.harris(cx + dx, cy + dy, 2));
                    fast = fast.max(level.fast9(cx + dx, cy + dy, 0.03));
                }
            }
        }
        if l == 0 {
            shi = best_st;
        }
        if best_st >= CORNER_MIN {
            scales += 1;
        }
        level = level.half();
        fx *= 0.5;
        fy *= 0.5;
    }
    let (cx, cy) = (x.round() as isize, y.round() as isize);
    let contrast = img.rms_contrast(cx, cy, 6);
    let uniqueness = img.uniqueness(cx, cy, 6, 40);
    let lines = img.line_count(cx, cy, 6);
    let corner = (shi / (CORNER_MIN * 10.0)).min(1.0);
    let score = (0.35 * corner
        + 0.25 * uniqueness
        + 0.2 * contrast
        + 0.1 * (scales as f32 / 3.0)
        + 0.1 * if lines >= 2 { 1.0 } else { 0.0 })
    .clamp(0.0, 1.0);
    VisualCheck {
        harris,
        shi_tomasi: shi,
        fast,
        scales,
        lines,
        contrast,
        uniqueness,
        score,
    }
}

/// Stability of a landmark between two renders of the same view (another
/// resolution, shadows off, another graphics setting): descriptor distance
/// mapped to 0..1 (1 = identical neighbourhood). `b` is resampled to `a`'s
/// size by the caller's pixel coordinates.
pub fn stability(a: &Gray, pa: (f32, f32), b: &Gray, pb: (f32, f32)) -> f32 {
    let da = a.descriptor(pa.0.round() as isize, pa.1.round() as isize);
    let db = b.descriptor(pb.0.round() as isize, pb.1.round() as isize);
    // Two unrelated patches differ on ~128 bits.
    (1.0 - hamming(&da, &db) as f32 / 128.0).clamp(0.0, 1.0)
}

/// Pixel of a world point in a first-person view (the client's camera: Y up,
/// vertical field of view `vfov_deg`, crosshair at the centre). `None` behind
/// the camera.
pub fn project(
    eye: glam::Vec3,
    view: ps_sim_core::ViewAngles,
    point: glam::Vec3,
    vfov_deg: f32,
    w: u32,
    h: u32,
) -> Option<(f32, f32)> {
    let f = view.forward();
    let r = f.cross(glam::Vec3::Y).normalize_or_zero();
    let u = r.cross(f);
    let d = point - eye;
    let z = d.dot(f);
    if z <= 1e-3 {
        return None;
    }
    let t = (vfov_deg.to_radians() * 0.5).tan();
    let aspect = w as f32 / h as f32;
    let nx = d.dot(r) / (z * t * aspect);
    let ny = d.dot(u) / (z * t);
    Some(((nx * 0.5 + 0.5) * w as f32, (0.5 - ny * 0.5) * h as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 96 × 96 dark image with a bright square from (32, 32) to (63, 63).
    fn square() -> Gray {
        let mut g = Gray::new(96, 96);
        for y in 32..64 {
            for x in 32..64 {
                g.px[y * 96 + x] = 0.8;
            }
        }
        g.px.iter_mut().for_each(|v| *v += 0.05);
        g
    }

    #[test]
    fn corners_respond_edges_and_flat_do_not() {
        let g = square();
        let corner = g.shi_tomasi(32, 32, 2);
        let edge = g.shi_tomasi(48, 32, 2);
        let flat = g.shi_tomasi(10, 10, 2);
        assert!(corner > CORNER_MIN, "{corner}");
        assert!(edge < corner * 0.05, "{edge} vs {corner}");
        assert_eq!(flat, 0.0);
        assert!(g.harris(32, 32, 2) > 0.0);
        assert!(g.harris(48, 32, 2) < 0.0, "edges have negative Harris");
        assert!(g.fast9(32, 32, 0.1) > 0.0);
        assert_eq!(g.fast9(48, 40, 0.1), 0.0);
    }

    #[test]
    fn lines_and_coherence() {
        let g = square();
        assert!(g.coherence(48, 32, 3) > 0.95);
        assert_eq!(g.line_count(48, 32, 4), 1);
        assert_eq!(g.line_count(32, 32, 4), 2);
        assert_eq!(g.line_count(10, 10, 4), 0);
    }

    #[test]
    fn uniqueness_drops_on_repeated_patterns() {
        // Checkerboard of 8-pixel cells: every corner has look-alikes.
        let mut c = Gray::new(96, 96);
        for y in 0..96 {
            for x in 0..96 {
                c.px[y * 96 + x] = if (x / 8 + y / 8) % 2 == 0 { 0.1 } else { 0.9 };
            }
        }
        let rep = c.uniqueness(48, 48, 5, 32);
        let one = square().uniqueness(32, 32, 5, 32);
        assert!(rep < 0.05, "{rep}");
        assert!(one > 0.3, "{one}");
    }

    #[test]
    fn check_scores_a_real_corner_above_a_wall() {
        let g = square();
        let at_corner = check(&g, 32.0, 32.0);
        let on_wall = check(&g, 48.0, 48.0);
        assert!(
            at_corner.score > on_wall.score + 0.3,
            "{at_corner:?} {on_wall:?}"
        );
        assert!(at_corner.scales >= 2);
        assert_eq!(at_corner.lines, 2);
    }

    #[test]
    fn descriptor_is_stable_under_small_changes_only() {
        let g = square();
        let mut darker = g.clone();
        darker.px.iter_mut().for_each(|v| *v *= 0.8);
        assert!(stability(&g, (32.0, 32.0), &darker, (32.0, 32.0)) > 0.9);
        // Oriented (rotation invariant, as ORB): the opposite corner of the
        // square looks the same, an edge does not.
        assert!(stability(&g, (32.0, 32.0), &g, (63.0, 63.0)) > 0.8);
        // Measured: corner vs edge 0.66, corner vs flat 0.52.
        let edge = stability(&g, (32.0, 32.0), &g, (48.0, 32.0));
        let flat = stability(&g, (32.0, 32.0), &g, (80.0, 10.0));
        assert!(edge < 0.7 && flat < edge, "{edge} {flat}");
    }

    #[test]
    fn projection_puts_the_aim_at_the_centre() {
        use ps_sim_core::ViewAngles;
        let eye = glam::Vec3::new(0.0, 64.0, 0.0);
        let view = ViewAngles::new(10.0, 30.0);
        let p = eye + view.forward() * 500.0;
        let (x, y) = project(eye, view, p, 68.06, 1280, 720).unwrap();
        assert!((x - 640.0).abs() < 0.01 && (y - 360.0).abs() < 0.01);
        // A point to the right of the aim lands right of the centre; above
        // the aim, above the centre.
        let right = view.forward().cross(glam::Vec3::Y).normalize();
        let (xr, _) = project(eye, view, p + right * 50.0, 68.06, 1280, 720).unwrap();
        assert!(xr > 640.0);
        let (_, yu) = project(eye, view, p + glam::Vec3::Y * 50.0, 68.06, 1280, 720).unwrap();
        assert!(yu < 360.0);
        assert!(project(eye, view, eye - view.forward() * 10.0, 68.06, 1280, 720).is_none());
    }

    #[test]
    fn srgb_luminance() {
        let g = Gray::from_srgb8(2, 1, &[255, 255, 255, 0, 0, 0], 3).unwrap();
        assert!((g.px[0] - 1.0).abs() < 1e-5 && g.px[1] == 0.0);
        assert!(Gray::from_srgb8(2, 1, &[0; 5], 3).is_none());
    }
}
