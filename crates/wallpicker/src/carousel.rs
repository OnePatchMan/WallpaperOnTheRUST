use crate::theme::ThemeColors;
use gtk4::cairo;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wallpal_core::media::{MediaItem, MediaKind, ensure_thumbnail};
use wallpal_core::palette_extract::Rgb;

pub struct ThumbPair {
    pub color: cairo::ImageSurface,
    pub bw: cairo::ImageSurface,
}

struct LoadedThumb {
    index: usize,
    width: i32,
    height: i32,
    bgra_color: Vec<u8>,
    bgra_bw: Vec<u8>,
}

struct VideoFrame {
    width: i32,
    height: i32,
    bgra: Vec<u8>,
}

pub struct VideoPlayer {
    stop_flag: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    latest_frame: Arc<Mutex<Option<VideoFrame>>>,
    pub path: PathBuf,
}

impl VideoPlayer {
    pub fn start(path: PathBuf) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let child_arc: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let latest_frame: Arc<Mutex<Option<VideoFrame>>> = Arc::new(Mutex::new(None));

        let stop_clone = Arc::clone(&stop_flag);
        let child_clone = Arc::clone(&child_arc);
        let frame_clone = Arc::clone(&latest_frame);
        let path_clone = path.clone();

        thread::spawn(move || {
            let w: i32 = 768;
            let h: i32 = 432;
            let vf = format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}");
            let Ok(mut proc) = Command::new("ffmpeg")
                .args([
                    "-stream_loop",
                    "-1",
                    "-re",
                    "-v",
                    "error",
                    "-i",
                ])
                .arg(&path_clone)
                .args([
                    "-an",
                    "-vf",
                    &vf,
                    "-r",
                    "24",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "bgra",
                    "-",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };

            let Some(mut stdout) = proc.stdout.take() else {
                let _ = proc.kill();
                let _ = proc.wait();
                return;
            };

            if let Ok(mut guard) = child_clone.lock() {
                *guard = Some(proc);
            }

            let frame_bytes = (w * h * 4) as usize;
            let mut buf = vec![0u8; frame_bytes];

            while !stop_clone.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                if let Ok(mut guard) = frame_clone.lock() {
                    *guard = Some(VideoFrame {
                        width: w,
                        height: h,
                        bgra: buf.clone(),
                    });
                }
            }

            if let Ok(mut guard) = child_clone.lock() {
                if let Some(mut c) = guard.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        });

        Self {
            stop_flag,
            child: child_arc,
            latest_frame,
            path,
        }
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    pub fn take_latest_surface(&self, bw: bool) -> Option<cairo::ImageSurface> {
        let frame = {
            let mut guard = self.latest_frame.lock().ok()?;
            guard.take()?
        };
        let mut data = frame.bgra;
        if bw {
            apply_bw_bgra_in_place(&mut data);
        }
        make_cairo_surface(frame.width, frame.height, data)
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct CarouselState {
    pub items: Vec<MediaItem>,
    pub selected: usize,
    pub animated_pos: f64,
    pub velocity: f64,
    pub bw: bool,
    pub live_video_preview: bool,
    pub thumbs: HashMap<usize, ThumbPair>,
    pub theme: ThemeColors,
    pub active_video_surface: Option<cairo::ImageSurface>,
    video_player: Option<VideoPlayer>,
    pending_video_at: Option<Instant>,
    thumb_rx: Receiver<LoadedThumb>,
    generation: Arc<Mutex<u64>>,
    card_geometries: Vec<CardGeometry>,
}

#[derive(Debug, Clone, Copy)]
struct CardGeometry {
    index: usize,
    x: f64,
    top_y: f64,
    w: f64,
    h: f64,
    skew: f64,
}

impl CardGeometry {
    fn contains(&self, px: f64, py: f64) -> bool {
        if py < self.top_y || py > self.top_y + self.h {
            return false;
        }
        let t = (self.top_y + self.h - py) / self.h; // 1 at top, 0 at bottom
        let left_x = self.x + self.skew * t;
        let right_x = left_x + self.w;
        px >= left_x && px <= right_x
    }
}

impl CarouselState {
    pub fn new(items: Vec<MediaItem>, selected: usize, bw: bool, live_video_preview: bool, theme: ThemeColors) -> Self {
        let (_tx, rx) = mpsc::channel();
        let mut state = Self {
            items,
            selected: 0,
            animated_pos: 0.0,
            velocity: 0.0,
            bw,
            live_video_preview,
            thumbs: HashMap::new(),
            theme,
            active_video_surface: None,
            video_player: None,
            pending_video_at: None,
            thumb_rx: rx,
            generation: Arc::new(Mutex::new(0)),
            card_geometries: Vec::new(),
        };
        state.set_items(state.items.clone(), selected);
        state
    }

    pub fn set_items(&mut self, items: Vec<MediaItem>, selected: usize) {
        self.stop_video();
        self.thumbs.clear();
        self.items = items;
        self.selected = if self.items.is_empty() {
            0
        } else {
            selected.min(self.items.len() - 1)
        };
        self.animated_pos = self.selected as f64;
        self.velocity = 0.0;
        self.start_thumb_loader();
        self.schedule_video_player();
    }

    pub fn select(&mut self, idx: usize) {
        if self.items.is_empty() {
            return;
        }
        let clamped = idx.min(self.items.len() - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.schedule_video_player();
        }
    }

    pub fn step(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1) as usize;
        self.select(next);
    }

    pub fn current_item(&self) -> Option<&MediaItem> {
        self.items.get(self.selected)
    }

    pub fn stop_video(&mut self) {
        self.pending_video_at = None;
        if let Some(vp) = self.video_player.take() {
            vp.stop();
        }
        self.active_video_surface = None;
    }

    pub fn set_live_video_preview(&mut self, enabled: bool) {
        self.live_video_preview = enabled;
        if !enabled {
            self.stop_video();
        } else {
            self.schedule_video_player();
        }
    }

    fn schedule_video_player(&mut self) {
        if !self.live_video_preview {
            self.stop_video();
            return;
        }
        let Some(item) = self.items.get(self.selected) else {
            self.stop_video();
            return;
        };
        if item.kind != MediaKind::Video {
            self.stop_video();
            return;
        }
        if let Some(vp) = &self.video_player {
            if vp.path == item.path {
                return;
            }
        }
        self.stop_video();
        self.pending_video_at = Some(Instant::now() + Duration::from_millis(220));
    }

    fn maybe_start_pending_video(&mut self) {
        let Some(due) = self.pending_video_at else {
            return;
        };
        if Instant::now() < due {
            return;
        }
        self.pending_video_at = None;
        if !self.live_video_preview {
            return;
        }
        if let Some(item) = self.items.get(self.selected) {
            if item.kind == MediaKind::Video {
                self.video_player = Some(VideoPlayer::start(item.path.clone()));
            }
        }
    }

    fn start_thumb_loader(&mut self) {
        let (tx, rx) = mpsc::channel::<LoadedThumb>();
        self.thumb_rx = rx;
        let gen_val = {
            let mut g = self.generation.lock().unwrap();
            *g += 1;
            *g
        };

        if self.items.is_empty() {
            return;
        }

        // Order indices outward from current selected item so visible cards load first!
        let n = self.items.len();
        let center = self.selected;
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| i.abs_diff(center));

        let items = self.items.clone();
        let gen_arc = Arc::clone(&self.generation);

        thread::spawn(move || {
            let workers = 3usize;
            let queue = Arc::new(Mutex::new(order.into_iter()));
            let mut handles = Vec::new();
            for _ in 0..workers {
                let q = Arc::clone(&queue);
                let items_ref = items.clone();
                let tx_w: Sender<LoadedThumb> = tx.clone();
                let gen_w = Arc::clone(&gen_arc);
                handles.push(thread::spawn(move || {
                    loop {
                        if *gen_w.lock().unwrap() != gen_val {
                            break;
                        }
                        let idx = {
                            let mut guard = q.lock().unwrap();
                            guard.next()
                        };
                        let Some(idx) = idx else { break };
                        let item = &items_ref[idx];
                        if let Some(loaded) = load_thumb_bgra(idx, item) {
                            if tx_w.send(loaded).is_err() {
                                break;
                            }
                        }
                    }
                }));
            }
            for h in handles {
                let _ = h.join();
            }
        });
    }

    /// Tick animation, drain loaded thumbnails, and fetch latest video frame.
    /// Returns true if a redraw is needed.
    pub fn tick(&mut self, dt_secs: f64) -> bool {
        let mut dirty = false;

        // Drain up to 4 thumbnails per frame to avoid blocking UI thread
        for _ in 0..4 {
            match self.thumb_rx.try_recv() {
                Ok(t) => {
                    if let (Some(c_surf), Some(b_surf)) = (
                        make_cairo_surface(t.width, t.height, t.bgra_color),
                        make_cairo_surface(t.width, t.height, t.bgra_bw),
                    ) {
                        self.thumbs.insert(
                            t.index,
                            ThumbPair {
                                color: c_surf,
                                bw: b_surf,
                            },
                        );
                        dirty = true;
                    }
                }
                Err(_) => break,
            }
        }

        self.maybe_start_pending_video();

        // Critically damped spring animation toward selected index (smooth at 60-240Hz)
        let target = self.selected as f64;
        let diff = target - self.animated_pos;
        if diff.abs() > 0.0004 || self.velocity.abs() > 0.0015 {
            let stiffness = 220.0_f64;
            let damping = 2.0 * stiffness.sqrt();
            let substeps = 2;
            let h = dt_secs / substeps as f64;
            for _ in 0..substeps {
                let accel = stiffness * (target - self.animated_pos) - damping * self.velocity;
                self.velocity += accel * h;
                self.animated_pos += self.velocity * h;
            }
            if (target - self.animated_pos).abs() < 0.0004 && self.velocity.abs() < 0.0015 {
                self.animated_pos = target;
                self.velocity = 0.0;
            }
            dirty = true;
        } else if (self.animated_pos - target).abs() > 0.0 {
            self.animated_pos = target;
            self.velocity = 0.0;
            dirty = true;
        }

        if let Some(vp) = &self.video_player {
            if let Some(surf) = vp.take_latest_surface(self.bw) {
                self.active_video_surface = Some(surf);
                dirty = true;
            }
        }

        dirty
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<usize> {
        for geom in &self.card_geometries {
            if geom.contains(x, y) {
                return Some(geom.index);
            }
        }
        None
    }

    pub fn draw(&mut self, cr: &cairo::Context, width: f64, height: f64) {
        self.card_geometries.clear();

        if self.items.is_empty() {
            self.draw_empty_state(cr, width, height);
            return;
        }

        let card_h = (height * 0.66).clamp(260.0, 680.0);
        let top_y = (height - card_h) * 0.45;
        let skew = card_h * 0.22;
        let center_w = (card_h * 1.42).min(width * 0.43);
        let side_w = (card_h * 0.25).clamp(84.0, 210.0);
        let gap = 12.0;

        let n = self.items.len();
        let mut widths = Vec::with_capacity(n);
        for i in 0..n {
            let dist = (i as f64 - self.animated_pos).abs();
            let prox = (1.0 - dist).clamp(0.0, 1.0);
            let smooth = prox * prox * (3.0 - 2.0 * prox);
            widths.push(side_w + (center_w - side_w) * smooth);
        }

        let mut lefts = Vec::with_capacity(n);
        let mut cursor = 0.0;
        for w in &widths {
            lefts.push(cursor);
            cursor += *w + gap;
        }

        // Interpolate horizontal center of `animated_pos`
        let base = (self.animated_pos.floor() as isize).clamp(0, (n - 1) as isize) as usize;
        let next = (base + 1).min(n - 1);
        let frac = (self.animated_pos - base as f64).clamp(0.0, 1.0);
        let c0 = lefts[base] + widths[base] * 0.5;
        let c1 = lefts[next] + widths[next] * 0.5;
        let focal_center = c0 + (c1 - c0) * frac;
        let shift = (width * 0.5) - (focal_center + skew * 0.5);

        // Draw non-selected cards first, then selected card on top so its border is crisp
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            let da = (a as f64 - self.animated_pos).abs();
            let db = (b as f64 - self.animated_pos).abs();
            db.partial_cmp(&da).unwrap_or(std::cmp::Ordering::Equal)
        });

        for i in order {
            let x = lefts[i] + shift;
            let w = widths[i];
            if x + w + skew < -40.0 || x > width + 40.0 {
                continue;
            }

            let geom = CardGeometry {
                index: i,
                x,
                top_y,
                w,
                h: card_h,
                skew,
            };
            self.card_geometries.push(geom);

            let is_focused = i == self.selected;
            let dist = (i as f64 - self.animated_pos).abs();
            let prox = (1.0 - dist).clamp(0.0, 1.0);

            self.draw_card(cr, &geom, is_focused, prox);
        }
    }

    fn draw_card(&self, cr: &cairo::Context, g: &CardGeometry, is_focused: bool, prox: f64) {
        let _ = cr.save();

        // Subtle drop shadow under center card
        if prox > 0.25 {
            cr.new_path();
            cr.move_to(g.x + g.skew + 6.0, g.top_y + 10.0);
            cr.line_to(g.x + g.w + g.skew + 6.0, g.top_y + 10.0);
            cr.line_to(g.x + g.w + 6.0, g.top_y + g.h + 10.0);
            cr.line_to(g.x + 6.0, g.top_y + g.h + 10.0);
            cr.close_path();
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.42 * prox);
            let _ = cr.fill();
        }

        // Parallelogram clip path
        trace_parallelogram(cr, g.x, g.top_y, g.w, g.h, g.skew);
        cr.clip();

        // Card placeholder background from system palette
        set_rgb(cr, self.theme.surface, 0.92);
        cr.rectangle(g.x - 2.0, g.top_y - 2.0, g.w + g.skew + 4.0, g.h + 4.0);
        let _ = cr.fill();

        // Determine surface to paint
        let surface_opt: Option<&cairo::ImageSurface> = if is_focused {
            if self.items[g.index].kind == MediaKind::Video && self.active_video_surface.is_some() {
                self.active_video_surface.as_ref()
            } else {
                self.thumbs.get(&g.index).map(|tp| {
                    if self.bw { &tp.bw } else { &tp.color }
                })
            }
        } else {
            self.thumbs.get(&g.index).map(|tp| &tp.color)
        };

        if let Some(surf) = surface_opt {
            let img_w = surf.width() as f64;
            let img_h = surf.height() as f64;
            if img_w > 0.0 && img_h > 0.0 {
                let box_w = g.w + g.skew;
                let box_h = g.h;
                let scale = (box_w / img_w).max(box_h / img_h);
                let draw_w = img_w * scale;
                let draw_h = img_h * scale;
                let ox = g.x + (box_w - draw_w) * 0.5;
                let oy = g.top_y + (box_h - draw_h) * 0.5;

                let _ = cr.save();
                cr.translate(ox, oy);
                cr.scale(scale, scale);
                let _ = cr.set_source_surface(surf, 0.0, 0.0);
                let filter = if is_focused && self.velocity.abs() < 0.45 {
                    cairo::Filter::Bilinear
                } else {
                    cairo::Filter::Fast
                };
                cr.source().set_filter(filter);
                let _ = cr.paint();
                let _ = cr.restore();
            }
        }

        // Gentle dim overlay on peripheral cards
        if prox < 0.99 {
            let dim = (1.0 - prox) * 0.28;
            set_rgb(cr, self.theme.bg, dim);
            cr.rectangle(g.x, g.top_y, g.w + g.skew, g.h);
            let _ = cr.fill();
        }

        // Video indicator badge on video items
        if self.items[g.index].kind == MediaKind::Video {
            let bx = g.x + g.skew + 14.0;
            let by = g.top_y + 14.0;
            set_rgb(cr, self.theme.bg, 0.82);
            draw_rounded_rect(cr, bx, by, 68.0, 22.0, 11.0);
            let _ = cr.fill();

            set_rgb(cr, self.theme.accent, 0.95);
            draw_rounded_rect(cr, bx, by, 68.0, 22.0, 11.0);
            cr.set_line_width(1.2);
            let _ = cr.stroke();

            set_rgb(cr, self.theme.fg, 0.96);
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(10.5);
            cr.move_to(bx + 10.0, by + 14.5);
            let _ = cr.show_text("▶ VIDEO");
        }

        let _ = cr.restore();

        // Crisp parallelogram border
        trace_parallelogram(cr, g.x, g.top_y, g.w, g.h, g.skew);
        if is_focused || prox > 0.5 {
            set_rgb(cr, self.theme.fg, 0.85);
            cr.set_line_width(2.2);
        } else {
            set_rgb(cr, self.theme.border, 0.45);
            cr.set_line_width(1.0);
        }
        let _ = cr.stroke();
    }

    fn draw_empty_state(&self, cr: &cairo::Context, width: f64, height: f64) {
        let box_w = 560.0f64.min(width * 0.8);
        let box_h = 150.0;
        let bx = (width - box_w) * 0.5;
        let by = (height - box_h) * 0.48;

        set_rgb(cr, self.theme.surface, 0.90);
        draw_rounded_rect(cr, bx, by, box_w, box_h, 20.0);
        let _ = cr.fill();

        set_rgb(cr, self.theme.border, 0.85);
        draw_rounded_rect(cr, bx, by, box_w, box_h, 20.0);
        cr.set_line_width(1.5);
        let _ = cr.stroke();

        set_rgb(cr, self.theme.fg, 0.95);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(18.0);
        let title = "Обои не найдены в выбранных папках";
        if let Ok(ext) = cr.text_extents(title) {
            cr.move_to(bx + (box_w - ext.width()) * 0.5, by + 64.0);
            let _ = cr.show_text(title);
        }

        set_rgb(cr, self.theme.accent, 0.95);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(13.5);
        let sub = "Нажмите ⚙ Настройки (или клавишу S), чтобы добавить папки с фото и видео";
        if let Ok(ext) = cr.text_extents(sub) {
            cr.move_to(bx + (box_w - ext.width()) * 0.5, by + 100.0);
            let _ = cr.show_text(sub);
        }
    }
}

fn trace_parallelogram(cr: &cairo::Context, x: f64, top_y: f64, w: f64, h: f64, skew: f64) {
    cr.new_path();
    cr.move_to(x + skew, top_y);
    cr.line_to(x + w + skew, top_y);
    cr.line_to(x + w, top_y + h);
    cr.line_to(x, top_y + h);
    cr.close_path();
}

fn draw_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

fn set_rgb(cr: &cairo::Context, rgb: Rgb, alpha: f64) {
    cr.set_source_rgba(
        rgb.r as f64 / 255.0,
        rgb.g as f64 / 255.0,
        rgb.b as f64 / 255.0,
        alpha,
    );
}

fn load_thumb_bgra(index: usize, item: &MediaItem) -> Option<LoadedThumb> {
    let thumb_path = ensure_thumbnail(item).ok()?;
    let img = image::open(thumb_path).ok()?;
    let scaled = img.resize(640, 380, FilterType::Triangle);
    let rgba = scaled.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.into_raw();

    let mut bgra_color = vec![0u8; raw.len()];
    let mut bgra_bw = vec![0u8; raw.len()];

    for (dst_c, (dst_b, src)) in bgra_color
        .chunks_exact_mut(4)
        .zip(bgra_bw.chunks_exact_mut(4).zip(raw.chunks_exact(4)))
    {
        let (r, g, b, a) = (src[0], src[1], src[2], src[3]);
        dst_c[0] = b;
        dst_c[1] = g;
        dst_c[2] = r;
        dst_c[3] = a;

        let gray = ((0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32).round() as u8)
            .clamp(0, 255);
        dst_b[0] = gray;
        dst_b[1] = gray;
        dst_b[2] = gray;
        dst_b[3] = a;
    }

    Some(LoadedThumb {
        index,
        width: w as i32,
        height: h as i32,
        bgra_color,
        bgra_bw,
    })
}

fn apply_bw_bgra_in_place(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        let b = px[0] as f32;
        let g = px[1] as f32;
        let r = px[2] as f32;
        let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).round() as u8;
        px[0] = lum;
        px[1] = lum;
        px[2] = lum;
    }
}

fn make_cairo_surface(width: i32, height: i32, data: Vec<u8>) -> Option<cairo::ImageSurface> {
    let stride = cairo::Format::ARgb32.stride_for_width(width as u32).ok()?;
    cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, width, height, stride).ok()
}

