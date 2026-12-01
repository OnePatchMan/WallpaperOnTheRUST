use anyhow::{Context, Result, bail};
use image::{DynamicImage, GenericImageView, ImageBuffer, ImageReader, Limits, Rgb as ImgRgb, imageops::FilterType};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn to_rgba_css(self, alpha: f32) -> String {
        format!("rgba({}, {}, {}, {:.3})", self.r, self.g, self.b, alpha.clamp(0.0, 1.0))
    }

    pub fn to_hypr_rgba(self, alpha: f32) -> String {
        format!("rgba({},{},{},{:.1})", self.r, self.g, self.b, alpha.clamp(0.0, 1.0))
    }

    pub fn from_hex(s: &str) -> Result<Self> {
        let hex = s.trim().trim_start_matches('#');
        if hex.len() != 6 {
            bail!("Invalid hex color '{}'", s);
        }
        let r = u8::from_str_radix(&hex[0..2], 16)?;
        let g = u8::from_str_radix(&hex[2..4], 16)?;
        let b = u8::from_str_radix(&hex[4..6], 16)?;
        Ok(Self { r, g, b })
    }

    /// WCAG 2.1 relative luminance in [0.0, 1.0].
    pub fn relative_luminance(self) -> f64 {
        let rl = srgb_to_linear(self.r as f64 / 255.0);
        let gl = srgb_to_linear(self.g as f64 / 255.0);
        let bl = srgb_to_linear(self.b as f64 / 255.0);
        0.2126 * rl + 0.7152 * gl + 0.0722 * bl
    }

    pub fn contrast_ratio(self, other: Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    pub fn to_oklab(self) -> OkLab {
        let r = srgb_to_linear(self.r as f64 / 255.0);
        let g = srgb_to_linear(self.g as f64 / 255.0);
        let b = srgb_to_linear(self.b as f64 / 255.0);

        let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
        let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
        let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        OkLab {
            l: 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
            a: 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
            b: 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
        }
    }

    pub fn to_grayscale(self) -> Self {
        let lum = self.relative_luminance();
        let v = (linear_to_srgb(lum) * 255.0).round().clamp(0.0, 255.0) as u8;
        Self { r: v, g: v, b: v }
    }

    /// Derive a deep terminal background strictly darker than `self` (and any color in the palette)
    /// while preserving the subtle hue tint of `self` in OKLab space.
    pub fn darken_below_palette(self) -> Self {
        let lab = self.to_oklab();
        if lab.l <= 0.005 {
            return Self::new(0, 0, 0);
        }
        let target_l = (lab.l * 0.45).min(0.105).max(0.015);
        let ratio = (target_l / lab.l).clamp(0.0, 1.0);
        let (a, b) = if self.r == self.g && self.g == self.b {
            (0.0, 0.0)
        } else {
            (lab.a * ratio, lab.b * ratio)
        };
        OkLab { l: target_l, a, b }.to_rgb()
    }

    /// Lift lightness in OKLab (preserving exact hue, or pure grayscale if neutral)
    /// until WCAG contrast ratio against `bg` is at least `min_ratio`.
    pub fn lift_contrast_against(self, bg: Self, min_ratio: f64) -> Self {
        if self.contrast_ratio(bg) >= min_ratio {
            return self;
        }
        let is_gray = self.r == self.g && self.g == self.b;
        let lab = self.to_oklab();
        let mut lo = lab.l.clamp(0.0, 0.99);
        let mut hi = 0.99_f64;
        for _ in 0..22 {
            let mid = 0.5 * (lo + hi);
            let (a, b) = if is_gray {
                (0.0, 0.0)
            } else {
                let chroma_taper = if mid > 0.85 {
                    ((1.0 - mid) / 0.15).clamp(0.25, 1.0)
                } else {
                    1.0
                };
                (lab.a * chroma_taper, lab.b * chroma_taper)
            };
            let cand = OkLab { l: mid, a, b }.to_rgb();
            if cand.contrast_ratio(bg) >= min_ratio {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let (a, b) = if is_gray {
            (0.0, 0.0)
        } else {
            let chroma_taper = if hi > 0.85 {
                ((1.0 - hi) / 0.15).clamp(0.25, 1.0)
            } else {
                1.0
            };
            (lab.a * chroma_taper, lab.b * chroma_taper)
        };
        OkLab { l: hi, a, b }.to_rgb()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OkLab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

impl OkLab {
    pub fn dist_sq(self, other: Self) -> f64 {
        let dl = self.l - other.l;
        let da = self.a - other.a;
        let db = self.b - other.b;
        dl * dl + da * da + db * db
    }

    pub fn chroma(self) -> f64 {
        (self.a * self.a + self.b * self.b).sqrt()
    }

    pub fn to_rgb(self) -> Rgb {
        if self.a.abs() < 1e-6 && self.b.abs() < 1e-6 {
            let lin = self.l.clamp(0.0, 1.0).powi(3);
            let v = (linear_to_srgb(lin) * 255.0).round().clamp(0.0, 255.0) as u8;
            return Rgb::new(v, v, v);
        }
        let l_ = self.l + 0.3963377774 * self.a + 0.2158037573 * self.b;
        let m_ = self.l - 0.1055613458 * self.a - 0.0638541728 * self.b;
        let s_ = self.l - 0.0894841775 * self.a - 1.2914855480 * self.b;

        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;

        let r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
        let g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
        let b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;

        Rgb {
            r: (linear_to_srgb(r) * 255.0).round().clamp(0.0, 255.0) as u8,
            g: (linear_to_srgb(g) * 255.0).round().clamp(0.0, 255.0) as u8,
            b: (linear_to_srgb(b) * 255.0).round().clamp(0.0, 255.0) as u8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EightColorPalette {
    pub colors: [String; 8],
    pub wallpaper: String,
    pub bw: bool,
    pub background: String,
    pub foreground: String,
    pub accent: String,
    pub surface: String,
    pub border: String,
    pub muted: String,
}

impl EightColorPalette {
    pub fn from_rgbs(rgbs: [Rgb; 8], wallpaper: impl Into<String>, bw: bool) -> Self {
        // Order darkest -> lightest by perceptual OKLab L (with WCAG luminance tie-breaker).
        let mut sorted = rgbs;
        sorted.sort_by(|a, b| {
            a.to_oklab()
                .l
                .partial_cmp(&b.to_oklab().l)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    a.relative_luminance()
                        .partial_cmp(&b.relative_luminance())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });

        let background = sorted[0];
        let surface = sorted[1];
        let border = sorted[2];
        let muted = sorted[3];
        let foreground = sorted[7];

        // Choose accent strictly from the 8 extracted colors:
        // prefer colors[1..=6] with strong chroma AND readable contrast against background.
        let accent = *sorted[1..=6]
            .iter()
            .max_by(|a, b| {
                let score = |c: &Rgb| -> f64 {
                    let lab = c.to_oklab();
                    let chroma = lab.chroma();
                    let contrast = c.contrast_ratio(background).min(6.0);
                    if bw {
                        // In B&W mode chroma is 0; pick a clear mid-bright real shade.
                        let target_l = if background.relative_luminance() < 0.25 { 0.68 } else { 0.35 };
                        1.0 - (lab.l - target_l).abs() + contrast * 0.05
                    } else {
                        chroma * 10.0 + contrast * 0.15
                    }
                };
                score(a).partial_cmp(&score(b)).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(&sorted[4]);

        let hexes: [String; 8] = std::array::from_fn(|i| sorted[i].to_hex());

        Self {
            colors: hexes,
            wallpaper: wallpaper.into(),
            bw,
            background: background.to_hex(),
            foreground: foreground.to_hex(),
            accent: accent.to_hex(),
            surface: surface.to_hex(),
            border: border.to_hex(),
            muted: muted.to_hex(),
        }
    }

    pub fn parsed_colors(&self) -> [Rgb; 8] {
        let mut out = [Rgb::new(24, 24, 27); 8];
        for (i, hex) in self.colors.iter().enumerate() {
            if let Ok(rgb) = Rgb::from_hex(hex) {
                out[i] = rgb;
            }
        }
        out
    }

    pub fn bg_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.background).unwrap_or_else(|_| self.parsed_colors()[0])
    }

    pub fn fg_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.foreground).unwrap_or_else(|_| self.parsed_colors()[7])
    }

    pub fn accent_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.accent).unwrap_or_else(|_| self.parsed_colors()[4])
    }

    pub fn surface_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.surface).unwrap_or_else(|_| self.parsed_colors()[1])
    }

    pub fn border_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.border).unwrap_or_else(|_| self.parsed_colors()[2])
    }

    pub fn muted_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.muted).unwrap_or_else(|_| self.parsed_colors()[3])
    }

    /// Pick the highest-contrast color from the 8-color palette for text on `bg`.
    pub fn best_text_on(&self, bg: Rgb) -> Rgb {
        self.parsed_colors()
            .into_iter()
            .max_by(|a, b| {
                a.contrast_ratio(bg)
                    .partial_cmp(&b.contrast_ratio(bg))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or_else(|| self.fg_rgb())
    }
}

impl Default for EightColorPalette {
    fn default() -> Self {
        let defaults = [
            Rgb::new(18, 20, 24),
            Rgb::new(32, 36, 44),
            Rgb::new(56, 63, 77),
            Rgb::new(88, 99, 120),
            Rgb::new(112, 138, 178),
            Rgb::new(152, 173, 204),
            Rgb::new(196, 208, 224),
            Rgb::new(235, 239, 245),
        ];
        Self::from_rgbs(defaults, "", false)
    }
}

pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" | "wmv" | "ts"
    )
}

pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tiff" | "tif" | "avif" | "jxl"
    )
}

/// Quick header check (~64 bytes) to skip corrupt/empty files or HTML error pages saved as .jpg/.png.
pub fn is_valid_image_header(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 64];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    if n < 8 {
        return false;
    }
    let slice = &buf[..n];
    let trimmed = slice
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &slice[i..])
        .unwrap_or(slice);
    let lower: Vec<u8> = trimmed.iter().take(16).map(|b| b.to_ascii_lowercase()).collect();
    if lower.starts_with(b"<!doctype")
        || lower.starts_with(b"<html")
        || lower.starts_with(b"<head")
        || lower.starts_with(b"<script")
        || lower.starts_with(b"<?xml")
    {
        return false;
    }
    true
}

/// Decode an image using magic-byte format detection (handles PNG/WebP saved with .jpg extension,
/// high-resolution images without 512MB allocation limits, and ffmpeg/magick fallbacks).
pub fn open_image_smart(path: &Path) -> Result<DynamicImage> {
    if let Ok(reader) = ImageReader::open(path) {
        if let Ok(mut guessed) = reader.with_guessed_format() {
            guessed.limits(Limits::no_limits());
            if let Ok(img) = guessed.decode() {
                return Ok(img);
            }
        }
    }

    // Fallback 1: ffmpeg decode to PNG pipe
    if let Ok(out) = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
    {
        if out.status.success() && !out.stdout.is_empty() {
            if let Ok(img) = image::load_from_memory(&out.stdout) {
                return Ok(img);
            }
        }
    }

    // Fallback 2: ImageMagick decode to PNG pipe
    if let Ok(out) = Command::new("magick")
        .arg(path)
        .args(["-auto-orient", "png:-"])
        .output()
    {
        if out.status.success() && !out.stdout.is_empty() {
            if let Ok(img) = image::load_from_memory(&out.stdout) {
                return Ok(img);
            }
        }
    }

    bail!("Failed to decode image {}", path.display())
}

/// Apply Rec.709 grayscale filter to an image in-place or return a new grayscale DynamicImage.
pub fn apply_bw_filter(img: &DynamicImage) -> DynamicImage {
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut out = ImageBuffer::<ImgRgb<u8>, Vec<u8>>::new(w, h);
    for (x, y, px) in rgb.enumerate_pixels() {
        let g = Rgb::new(px[0], px[1], px[2]).to_grayscale();
        out.put_pixel(x, y, ImgRgb([g.r, g.g, g.b]));
    }
    DynamicImage::ImageRgb8(out)
}

/// Load a representative sample image from either an image file or a video file (via ffmpeg).
pub fn load_sample_image(path: &Path) -> Result<DynamicImage> {
    if is_video_path(path) {
        load_video_sample_image(path)
    } else {
        open_image_smart(path)
    }
}

fn probe_video_duration(path: &Path) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&output.stdout);
    s.trim().parse::<f64>().ok().filter(|d| d.is_finite() && *d > 0.0)
}

fn extract_video_frame_raw(path: &Path, seek_secs: f64, width: u32, height: u32) -> Option<Vec<u8>> {
    let scale = format!("scale={width}:{height}:flags=bilinear");
    let seek = format!("{seek_secs:.2}");
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-ss",
            &seek,
            "-i",
        ])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &scale,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let expected = (width * height * 3) as usize;
    if output.stdout.len() >= expected {
        Some(output.stdout[..expected].to_vec())
    } else {
        None
    }
}

fn load_video_sample_image(path: &Path) -> Result<DynamicImage> {
    let w = 160u32;
    let h = 90u32;
    let duration = probe_video_duration(path).unwrap_or(10.0);
    let timestamps = [
        (duration * 0.15).min(duration.max(0.1) - 0.05).max(0.0),
        (duration * 0.45).min(duration.max(0.1) - 0.05).max(0.0),
        (duration * 0.75).min(duration.max(0.1) - 0.05).max(0.0),
    ];

    let mut frames = Vec::new();
    for t in timestamps {
        if let Some(raw) = extract_video_frame_raw(path, t, w, h) {
            // Skip completely black fade frames if possible
            let avg_lum: f64 = raw
                .chunks_exact(3)
                .map(|c| (c[0] as f64 + c[1] as f64 + c[2] as f64) / (3.0 * 255.0))
                .sum::<f64>()
                / (w * h) as f64;
            frames.push((avg_lum, raw));
        }
    }

    if frames.is_empty() {
        if let Some(raw) = extract_video_frame_raw(path, 0.0, w, h) {
            let buf = ImageBuffer::<ImgRgb<u8>, Vec<u8>>::from_raw(w, h, raw)
                .context("Invalid ffmpeg frame buffer")?;
            return Ok(DynamicImage::ImageRgb8(buf));
        }
        bail!("Failed to extract video frame via ffmpeg for {}", path.display());
    }

    // Prefer non-black frames; if all are dark, keep them all.
    let non_black: Vec<Vec<u8>> = frames
        .iter()
        .filter(|(lum, _)| *lum > 0.02)
        .map(|(_, data)| data.clone())
        .collect();
    let chosen = if non_black.is_empty() {
        frames.into_iter().map(|(_, d)| d).collect::<Vec<_>>()
    } else {
        non_black
    };

    let total_h = h * chosen.len() as u32;
    let mut combined = Vec::with_capacity((w * total_h * 3) as usize);
    for frame in chosen {
        combined.extend_from_slice(&frame);
    }
    let buf = ImageBuffer::<ImgRgb<u8>, Vec<u8>>::from_raw(w, total_h, combined)
        .context("Failed to combine video sample frames")?;
    Ok(DynamicImage::ImageRgb8(buf))
}

/// Extract strictly 8 colors present in the media (with optional B&W filter applied first).
/// Guarantees that every returned color is an actual pixel color from the filtered image
/// (medoid/pixel-anchored clustering in perceptual OKLab space), so extraneous/hallucinated
/// colors are never introduced.
pub fn extract_palette_from_path(path: &Path, bw: bool) -> Result<EightColorPalette> {
    let img = load_sample_image(path)?;
    Ok(extract_palette_from_image(&img, path.to_string_lossy(), bw))
}

pub fn extract_palette_from_image(
    img: &DynamicImage,
    wallpaper_label: impl Into<String>,
    bw: bool,
) -> EightColorPalette {
    let (orig_w, orig_h) = img.dimensions();
    let max_dim = 160u32;
    let scaled = if orig_w > max_dim || orig_h > max_dim {
        img.resize(max_dim, max_dim, FilterType::Triangle)
    } else {
        img.clone()
    };

    let filtered = if bw {
        apply_bw_filter(&scaled)
    } else {
        scaled
    };

    let rgb_img = filtered.to_rgb8();
    let pixels: Vec<Rgb> = rgb_img
        .pixels()
        .map(|p| Rgb::new(p[0], p[1], p[2]))
        .collect();

    let colors = extract_8_faithful_colors(&pixels, bw);
    EightColorPalette::from_rgbs(colors, wallpaper_label, bw)
}

fn extract_8_faithful_colors(pixels: &[Rgb], bw: bool) -> [Rgb; 8] {
    if pixels.is_empty() {
        return EightColorPalette::default().parsed_colors();
    }

    // Quantize slightly to deduplicate identical pixels while tracking exact pixel counts.
    // Using exact RGB (24-bit) counts via sort+dedup preserves 100% real pixel values!
    let mut sorted_px = pixels.to_vec();
    sorted_px.sort_unstable_by_key(|c| ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32));

    let mut unique: Vec<(Rgb, OkLab, usize)> = Vec::new();
    for px in sorted_px {
        if let Some(last) = unique.last_mut() {
            if last.0 == px {
                last.2 += 1;
                continue;
            }
        }
        unique.push((px, px.to_oklab(), 1));
    }

    // If image genuinely has <= 8 unique colors, pad by repeating the most dominant real colors
    // (never inventing outside colors).
    if unique.len() <= 8 {
        unique.sort_by(|a, b| b.2.cmp(&a.2));
        let mut out = [unique[0].0; 8];
        for i in 0..8 {
            out[i] = unique[i % unique.len()].0;
        }
        return out;
    }

    // If B&W mode (or essentially grayscale), use 1D luminance-weighted K-Means + real pixel medoids
    // across 8 tonal zones so highlights, midtones, and shadows are all faithfully represented.
    let total_weight: usize = unique.iter().map(|u| u.2).sum();
    let k = if bw { 8 } else { 18.min(unique.len()) };

    // Deterministic farthest-point / weighted K-Means++ initialization
    let mut centers: Vec<OkLab> = Vec::with_capacity(k);
    // Start with the most frequent pixel color
    let first_idx = unique
        .iter()
        .enumerate()
        .max_by_key(|(_, u)| u.2)
        .map(|(i, _)| i)
        .unwrap_or(0);
    centers.push(unique[first_idx].1);

    let mut min_dists = vec![f64::MAX; unique.len()];
    while centers.len() < k {
        let last = *centers.last().unwrap();
        let mut best_idx = 0;
        let mut best_score = -1.0;
        for (i, (_, lab, count)) in unique.iter().enumerate() {
            let d = lab.dist_sq(last);
            if d < min_dists[i] {
                min_dists[i] = d;
            }
            // Weighted farthest-point avoids picking 1-pixel outlier artifacts
            let score = min_dists[i] * (*count as f64).powf(0.35);
            if score > best_score {
                best_score = score;
                best_idx = i;
            }
        }
        centers.push(unique[best_idx].1);
    }

    // Run 25 weighted K-Means iterations in OKLab
    let mut assignments = vec![0usize; unique.len()];
    for _ in 0..25 {
        let mut changed = false;
        for (i, (_, lab, _)) in unique.iter().enumerate() {
            let mut best_c = 0;
            let mut best_d = f64::MAX;
            for (c_idx, c_lab) in centers.iter().enumerate() {
                let d = lab.dist_sq(*c_lab);
                if d < best_d {
                    best_d = d;
                    best_c = c_idx;
                }
            }
            if assignments[i] != best_c {
                assignments[i] = best_c;
                changed = true;
            }
        }

        let mut sum_l = vec![0.0f64; k];
        let mut sum_a = vec![0.0f64; k];
        let mut sum_b = vec![0.0f64; k];
        let mut sum_w = vec![0usize; k];

        for (i, (_, lab, count)) in unique.iter().enumerate() {
            let c = assignments[i];
            let w = *count;
            sum_l[c] += lab.l * w as f64;
            sum_a[c] += lab.a * w as f64;
            sum_b[c] += lab.b * w as f64;
            sum_w[c] += w;
        }

        for c in 0..k {
            if sum_w[c] > 0 {
                centers[c] = OkLab {
                    l: sum_l[c] / sum_w[c] as f64,
                    a: sum_a[c] / sum_w[c] as f64,
                    b: sum_b[c] / sum_w[c] as f64,
                };
            }
        }

        if !changed {
            break;
        }
    }

    // For each non-empty cluster, snap the centroid to the nearest ACTUAL pixel inside that cluster
    // (weighted slightly towards frequent pixels near the centroid). This guarantees 100% real image colors!
    struct Cluster {
        rgb: Rgb,
        lab: OkLab,
        weight: usize,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    for c in 0..k {
        let mut weight = 0usize;
        let mut best_rgb = None;
        let mut best_lab = OkLab::default();
        let mut best_dist = f64::MAX;

        for (i, (rgb, lab, count)) in unique.iter().enumerate() {
            if assignments[i] == c {
                weight += *count;
                let d = lab.dist_sq(centers[c]);
                if d < best_dist {
                    best_dist = d;
                    best_rgb = Some(*rgb);
                    best_lab = *lab;
                }
            }
        }

        if let Some(rgb) = best_rgb {
            if weight > 0 {
                clusters.push(Cluster {
                    rgb,
                    lab: best_lab,
                    weight,
                });
            }
        }
    }

    // Filter out tiny speckle noise (< 0.25% of image) if we still have >= 8 clusters left
    let min_noise_weight = (total_weight as f64 * 0.0025).ceil() as usize;
    let significant: Vec<Cluster> = clusters
        .iter()
        .filter(|c| c.weight >= min_noise_weight)
        .map(|c| Cluster {
            rgb: c.rgb,
            lab: c.lab,
            weight: c.weight,
        })
        .collect();
    if significant.len() >= 8 {
        clusters = significant;
    }

    // Deduplicate near-identical cluster medoids (merged weight) while keeping >= 8 if possible
    clusters.sort_by(|a, b| b.weight.cmp(&a.weight));
    let total_clusters = clusters.len();
    let mut merged: Vec<Cluster> = Vec::new();
    for (idx, cl) in clusters.into_iter().enumerate() {
        let remaining = total_clusters - idx;
        if merged.len() + remaining > 8 {
            if let Some(existing) = merged
                .iter_mut()
                .find(|m| m.lab.dist_sq(cl.lab) < 0.0005)
            {
                existing.weight += cl.weight;
                continue;
            }
        }
        merged.push(cl);
    }

    if merged.len() == 8 {
        let mut out = [Rgb::new(0, 0, 0); 8];
        for (i, c) in merged.iter().enumerate() {
            out[i] = c.rgb;
        }
        return out;
    }

    if merged.len() > 8 {
        // Select 8 representative colors: start with the single most dominant color,
        // then greedily pick colors that balance color diversity and cluster population.
        let mut selected: Vec<Cluster> = Vec::with_capacity(8);
        let first = merged.remove(0);
        selected.push(first);

        while selected.len() < 8 && !merged.is_empty() {
            let mut best_idx = 0;
            let mut best_score = -1.0;
            for (i, cand) in merged.iter().enumerate() {
                let min_d = selected
                    .iter()
                    .map(|s| s.lab.dist_sq(cand.lab).sqrt())
                    .fold(f64::MAX, f64::min);
                let pop_factor = (cand.weight as f64 / total_weight as f64).powf(0.22);
                let score = min_d * pop_factor;
                if score > best_score {
                    best_score = score;
                    best_idx = i;
                }
            }
            selected.push(merged.remove(best_idx));
        }

        let mut out = [Rgb::new(0, 0, 0); 8];
        for (i, c) in selected.iter().enumerate() {
            out[i] = c.rgb;
        }
        return out;
    }

    // If fewer than 8 clusters survived (e.g. a very simple low-color image),
    // fill remaining slots with actual distinct pixels farthest from already-chosen colors.
    let mut out_vec: Vec<(Rgb, OkLab)> = merged.into_iter().map(|c| (c.rgb, c.lab)).collect();
    while out_vec.len() < 8 {
        let mut best_px = unique[0].0;
        let mut best_lab = unique[0].1;
        let mut best_score = -1.0;
        for (rgb, lab, count) in &unique {
            if out_vec.iter().any(|(r, _)| r == rgb) {
                continue;
            }
            let min_d = out_vec
                .iter()
                .map(|(_, l)| l.dist_sq(*lab).sqrt())
                .fold(f64::MAX, f64::min);
            let score = min_d * (*count as f64).powf(0.25);
            if score > best_score {
                best_score = score;
                best_px = *rgb;
                best_lab = *lab;
            }
        }
        out_vec.push((best_px, best_lab));
    }

    let mut out = [Rgb::new(0, 0, 0); 8];
    for (i, (rgb, _)) in out_vec.into_iter().take(8).enumerate() {
        out[i] = rgb;
    }
    out
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bw_palette_produces_pure_grayscale_only() {
        let mut img = ImageBuffer::<ImgRgb<u8>, Vec<u8>>::new(64, 64);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = match (x / 16, y / 32) {
                (0, 0) => ImgRgb([220, 40, 40]),
                (1, 0) => ImgRgb([40, 200, 60]),
                (2, 0) => ImgRgb([30, 80, 220]),
                (3, 0) => ImgRgb([240, 220, 50]),
                (0, 1) => ImgRgb([20, 20, 25]),
                (1, 1) => ImgRgb([90, 40, 140]),
                (2, 1) => ImgRgb([230, 140, 40]),
                _ => ImgRgb([240, 240, 245]),
            };
        }
        let dyn_img = DynamicImage::ImageRgb8(img);
        let pal = extract_palette_from_image(&dyn_img, "test.png", true);
        assert_eq!(pal.colors.len(), 8);
        for c in pal.parsed_colors() {
            assert_eq!(c.r, c.g);
            assert_eq!(c.g, c.b);
        }
    }

    #[test]
    fn color_palette_contains_only_actual_image_colors() {
        let source_colors = [
            ImgRgb([15, 22, 36]),
            ImgRgb([36, 58, 92]),
            ImgRgb([72, 114, 156]),
            ImgRgb([184, 92, 54]),
            ImgRgb([224, 148, 72]),
            ImgRgb([240, 212, 168]),
            ImgRgb([48, 128, 112]),
            ImgRgb([124, 152, 138]),
        ];
        let mut img = ImageBuffer::<ImgRgb<u8>, Vec<u8>>::new(80, 40);
        for (x, _, px) in img.enumerate_pixels_mut() {
            let idx = (x as usize / 10).min(7);
            *px = source_colors[idx];
        }
        let dyn_img = DynamicImage::ImageRgb8(img);
        let pal = extract_palette_from_image(&dyn_img, "blocks.png", false);
        let expected: Vec<Rgb> = source_colors
            .iter()
            .map(|c| Rgb::new(c[0], c[1], c[2]))
            .collect();
        for extracted in pal.parsed_colors() {
            assert!(
                expected.contains(&extracted),
                "Extracted color {:?} was not present in source image!",
                extracted
            );
        }
    }

    #[test]
    fn terminal_bg_is_darker_and_text_has_high_contrast() {
        let dark_blue = Rgb::new(14, 24, 38);
        let term_bg = dark_blue.darken_below_palette();
        assert!(term_bg.relative_luminance() <= dark_blue.relative_luminance());
        let lifted = Rgb::new(32, 44, 62).lift_contrast_against(term_bg, 4.6);
        assert!(lifted.contrast_ratio(term_bg) >= 4.5);
        let gray_lifted = Rgb::new(40, 40, 40).lift_contrast_against(Rgb::new(8, 8, 8), 4.6);
        assert_eq!(gray_lifted.r, gray_lifted.g);
        assert_eq!(gray_lifted.g, gray_lifted.b);
        assert!(gray_lifted.contrast_ratio(Rgb::new(8, 8, 8)) >= 4.5);
    }
}

