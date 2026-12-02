use crate::gl_renderer::WakePipe;
use crate::theme::ThemeColors;
use gtk4::cairo;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wallpal_core::media::{MediaItem, MediaKind, ensure_thumbnail, thumbnail_path};

const MAX_PRELOAD_RADIUS: usize = 16;

pub struct MiniThumbPair {
    pub color: cairo::ImageSurface,
    pub bw: cairo::ImageSurface,
}

pub struct PendingGpuUpload {
    pub index: usize,
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
}

struct LoadedThumb {
    generation: u64,
    index: usize,
    width: i32,
    height: i32,
    rgba: Vec<u8>,
    mini: Option<(i32, i32, Vec<u8>, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy)]
pub struct CardGeometry {
    pub index: usize,
    pub x: f64,
    pub top_y: f64,
    pub w: f64,
    pub h: f64,
    pub skew: f64,
}

impl CardGeometry {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        if py < self.top_y || py > self.top_y + self.h {
            return false;
        }
        let t = (self.top_y + self.h - py) / self.h;
        let left_x = self.x + self.skew * t;
        let right_x = left_x + self.w;
        px >= left_x && px <= right_x
    }
}

struct LoaderQueues {
    fast: Vec<usize>,
    slow: Vec<usize>,
}

struct LoaderSignal {
    queues: Mutex<LoaderQueues>,
    cv: Condvar,
}

pub struct CarouselState {
    pub items: Vec<MediaItem>,
    pub selected: usize,
    pub animated_pos: f64,
    pub velocity: f64,
    pub bw: bool,
    pub live_video_preview: bool,
    pub mini_thumbs: HashMap<usize, MiniThumbPair>,
    pub theme: ThemeColors,
    pending_gpu_uploads: Vec<PendingGpuUpload>,
    clear_gpu_textures: bool,
    pending_video_at: Option<Instant>,
    pending_video_cmd: Option<Option<PathBuf>>,
    active_video_target: Option<PathBuf>,
    thumb_rx: Receiver<LoadedThumb>,
    thumb_wake: Option<Arc<WakePipe>>,
    generation: Arc<AtomicU64>,
    selected_atomic: Arc<AtomicUsize>,
    loader_signal: Option<Arc<LoaderSignal>>,
    card_geometries: Vec<CardGeometry>,
    widths_scratch: Vec<f64>,
    lefts_scratch: Vec<f64>,
}

impl CarouselState {
    pub fn new(
        items: Vec<MediaItem>,
        selected: usize,
        bw: bool,
        live_video_preview: bool,
        theme: ThemeColors,
        thumb_wake: Option<Arc<WakePipe>>,
    ) -> Self {
        let (_tx, rx) = mpsc::channel();
        let mut state = Self {
            items,
            selected: 0,
            animated_pos: 0.0,
            velocity: 0.0,
            bw,
            live_video_preview,
            mini_thumbs: HashMap::new(),
            theme,
            pending_gpu_uploads: Vec::new(),
            clear_gpu_textures: false,
            pending_video_at: None,
            pending_video_cmd: None,
            active_video_target: None,
            thumb_rx: rx,
            thumb_wake,
            generation: Arc::new(AtomicU64::new(0)),
            selected_atomic: Arc::new(AtomicUsize::new(0)),
            loader_signal: None,
            card_geometries: Vec::new(),
            widths_scratch: Vec::new(),
            lefts_scratch: Vec::new(),
        };
        state.set_items(state.items.clone(), selected);
        state
    }

    pub fn set_items(&mut self, items: Vec<MediaItem>, selected: usize) {
        self.stop_video();
        if let Some(sig) = &self.loader_signal {
            sig.cv.notify_all();
        }
        self.mini_thumbs.clear();
        self.pending_gpu_uploads.clear();
        self.clear_gpu_textures = true;
        self.items = items;
        self.selected = if self.items.is_empty() {
            0
        } else {
            selected.min(self.items.len() - 1)
        };
        self.selected_atomic.store(self.selected, Ordering::Relaxed);
        self.animated_pos = self.selected as f64;
        self.velocity = 0.0;
        self.start_thumb_loader();
        self.schedule_video_player();
    }

    pub fn select(&mut self, idx: usize) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let clamped = idx.min(self.items.len() - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.selected_atomic.store(clamped, Ordering::Relaxed);
            if let Some(sig) = &self.loader_signal {
                sig.cv.notify_all();
            }
            self.schedule_video_player();
            true
        } else {
            false
        }
    }

    pub fn step(&mut self, delta: isize) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let len = self.items.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1) as usize;
        self.select(next)
    }

    pub fn current_item(&self) -> Option<&MediaItem> {
        self.items.get(self.selected)
    }

    pub fn stop_video(&mut self) {
        self.pending_video_at = None;
        if self.active_video_target.take().is_some() {
            self.pending_video_cmd = Some(None);
        }
    }

    pub fn set_live_video_preview(&mut self, enabled: bool) {
        self.live_video_preview = enabled;
        if !enabled {
            self.stop_video();
        } else {
            self.schedule_video_player();
        }
    }

    pub fn take_video_command(&mut self) -> Option<Option<PathBuf>> {
        self.pending_video_cmd.take()
    }

    pub fn has_pending_video(&self) -> bool {
        self.pending_video_at.is_some()
    }

    pub fn clear_gpu_textures_flag(&mut self) -> bool {
        let was = self.clear_gpu_textures;
        self.clear_gpu_textures = false;
        was
    }

    pub fn take_pending_gpu_uploads(&mut self) -> Vec<PendingGpuUpload> {
        std::mem::take(&mut self.pending_gpu_uploads)
    }

    pub fn clear_geometries(&mut self) {
        self.card_geometries.clear();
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
        if self.active_video_target.as_ref() == Some(&item.path) {
            return;
        }
        self.stop_video();
        self.pending_video_at = Some(Instant::now() + Duration::from_millis(260));
    }

    /// Trigger pending video playback if its debounce expired and spring has settled.
    /// Returns `Some(true)` if started, `Some(false)` if nothing pending, or `None` if still waiting on spring/due time.
    pub fn try_start_pending_video(&mut self) -> Option<bool> {
        let due = self.pending_video_at?;
        if Instant::now() < due {
            return None;
        }
        if (self.selected as f64 - self.animated_pos).abs() > 0.18 {
            return None;
        }
        self.pending_video_at = None;
        if !self.live_video_preview {
            return Some(false);
        }
        if let Some(item) = self.items.get(self.selected) {
            if item.kind == MediaKind::Video {
                self.active_video_target = Some(item.path.clone());
                self.pending_video_cmd = Some(Some(item.path.clone()));
                return Some(true);
            }
        }
        Some(false)
    }

    fn start_thumb_loader(&mut self) {
        let (tx, rx) = mpsc::channel::<LoadedThumb>();
        self.thumb_rx = rx;
        let gen_val = self.generation.fetch_add(1, Ordering::SeqCst) + 1;

        if self.items.is_empty() {
            self.loader_signal = None;
            return;
        }

        let n = self.items.len();
        let mut fast = Vec::new();
        let mut slow = Vec::new();
        for i in 0..n {
            if thumbnail_path(&self.items[i]).exists() {
                fast.push(i);
            } else {
                slow.push(i);
            }
        }

        let signal = Arc::new(LoaderSignal {
            queues: Mutex::new(LoaderQueues { fast, slow }),
            cv: Condvar::new(),
        });
        self.loader_signal = Some(Arc::clone(&signal));

        let items = Arc::new(self.items.clone());
        let gen_arc = Arc::clone(&self.generation);
        let sel_arc = Arc::clone(&self.selected_atomic);

        // Single prioritized worker thread (cached JPEGs first, then uncached within radius)
        // so background thumbnail loading never spikes multi-core CPU during scrolling.
        let sig = Arc::clone(&signal);
        let items_ref = Arc::clone(&items);
        let tx_w: Sender<LoadedThumb> = tx;
        let gen_w = Arc::clone(&gen_arc);
        let sel_w = Arc::clone(&sel_arc);
        let wake_w = self.thumb_wake.clone();

        thread::spawn(move || {
            loop {
                let idx = {
                    let mut guard = sig.queues.lock().unwrap();
                    loop {
                        if gen_w.load(Ordering::Relaxed) != gen_val {
                            return;
                        }
                        if guard.fast.is_empty() && guard.slow.is_empty() {
                            return;
                        }
                        let center = sel_w.load(Ordering::Relaxed);
                        let picked =
                            pop_closest_in_radius(&mut guard.fast, center, MAX_PRELOAD_RADIUS)
                                .or_else(|| {
                                    pop_closest_in_radius(
                                        &mut guard.slow,
                                        center,
                                        MAX_PRELOAD_RADIUS,
                                    )
                                });
                        if let Some(i) = picked {
                            break i;
                        }
                        guard = sig.cv.wait(guard).unwrap();
                    }
                };

                if let Some(loaded) = load_thumb_rgba(gen_val, idx, &items_ref[idx]) {
                    if tx_w.send(loaded).is_err() {
                        break;
                    }
                    if let Some(w) = &wake_w {
                        w.notify();
                    }
                }
            }
        });
    }

    /// Drain newly loaded thumbnails from background workers.
    /// Returns `(any_loaded, selected_loaded)`.
    pub fn drain_thumbs(&mut self) -> (bool, bool) {
        let mut any = false;
        let mut selected_hit = false;
        let cur_gen = self.generation.load(Ordering::Relaxed);

        while let Ok(t) = self.thumb_rx.try_recv() {
            if t.generation != cur_gen {
                continue;
            }
            if t.index == self.selected {
                selected_hit = true;
            }
            if let Some((mw, mh, c_bgra, b_bgra)) = t.mini {
                if let (Some(c_surf), Some(b_surf)) = (
                    make_cairo_surface(mw, mh, c_bgra),
                    make_cairo_surface(mw, mh, b_bgra),
                ) {
                    if self.mini_thumbs.len() >= 160 {
                        self.mini_thumbs.clear();
                    }
                    self.mini_thumbs.insert(
                        t.index,
                        MiniThumbPair {
                            color: c_surf,
                            bw: b_surf,
                        },
                    );
                }
            }
            self.pending_gpu_uploads.push(PendingGpuUpload {
                index: t.index,
                width: t.width,
                height: t.height,
                rgba: t.rgba,
            });
            any = true;
        }
        (any, selected_hit)
    }

    /// Advance spring physics. Returns true if still animating and redraw is needed.
    pub fn tick_spring(&mut self, dt_secs: f64) -> bool {
        let target = self.selected as f64;
        let diff = target - self.animated_pos;
        if diff.abs() > 0.0005 || self.velocity.abs() > 0.002 {
            let w = 45.0_f64;
            let x0 = self.animated_pos - target;
            let v0 = self.velocity;
            let c1 = x0;
            let c2 = v0 + w * x0;
            let exp = (-w * dt_secs).exp();
            self.animated_pos = target + (c1 + c2 * dt_secs) * exp;
            self.velocity = (c2 - w * (c1 + c2 * dt_secs)) * exp;

            if (target - self.animated_pos).abs() < 0.0005 && self.velocity.abs() < 0.002 {
                self.animated_pos = target;
                self.velocity = 0.0;
            }
            true
        } else if (self.animated_pos - target).abs() > 0.0 {
            self.animated_pos = target;
            self.velocity = 0.0;
            true
        } else {
            false
        }
    }

    pub fn is_spring_animating(&self) -> bool {
        (self.selected as f64 - self.animated_pos).abs() > 0.0 || self.velocity.abs() > 0.0
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<usize> {
        for geom in self.card_geometries.iter().rev() {
            if geom.contains(x, y) {
                return Some(geom.index);
            }
        }
        None
    }

    /// Compute visible cards sorted back-to-front (farthest first, focused last)
    /// and update `card_geometries` for hit testing.
    pub fn compute_visible_cards(
        &mut self,
        width: f64,
        height: f64,
    ) -> Vec<(CardGeometry, bool, f64)> {
        self.card_geometries.clear();
        if self.items.is_empty() || width <= 0.0 || height <= 0.0 {
            return Vec::new();
        }

        let card_h = (height * 0.66).clamp(260.0, 680.0);
        let top_y = (height - card_h) * 0.45;
        let skew = card_h * 0.22;
        let center_w = (card_h * 1.42).min(width * 0.43);
        let side_w = (card_h * 0.25).clamp(84.0, 210.0);
        let gap = 12.0;

        let n = self.items.len();
        self.widths_scratch.clear();
        self.lefts_scratch.clear();
        let mut cursor = 0.0;
        for i in 0..n {
            let dist = (i as f64 - self.animated_pos).abs();
            let prox = (1.0 - dist).clamp(0.0, 1.0);
            let smooth = prox * prox * (3.0 - 2.0 * prox);
            let w = side_w + (center_w - side_w) * smooth;
            self.widths_scratch.push(w);
            self.lefts_scratch.push(cursor);
            cursor += w + gap;
        }

        let base = (self.animated_pos.floor() as isize).clamp(0, (n - 1) as isize) as usize;
        let next = (base + 1).min(n - 1);
        let frac = (self.animated_pos - base as f64).clamp(0.0, 1.0);
        let c0 = self.lefts_scratch[base] + self.widths_scratch[base] * 0.5;
        let c1 = self.lefts_scratch[next] + self.widths_scratch[next] * 0.5;
        let focal_center = c0 + (c1 - c0) * frac;
        let shift = (width * 0.5) - (focal_center + skew * 0.5);

        let mut visible = Vec::with_capacity(24);
        for i in 0..n {
            let x = self.lefts_scratch[i] + shift;
            let w = self.widths_scratch[i];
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
            let is_focused = i == self.selected;
            let dist = (i as f64 - self.animated_pos).abs();
            let prox = (1.0 - dist).clamp(0.0, 1.0);
            visible.push((geom, is_focused, prox));
        }

        visible.sort_by(|a, b| {
            let da = (a.0.index as f64 - self.animated_pos).abs();
            let db = (b.0.index as f64 - self.animated_pos).abs();
            db.partial_cmp(&da).unwrap_or(std::cmp::Ordering::Equal)
        });

        for &(geom, _, _) in &visible {
            self.card_geometries.push(geom);
        }

        visible
    }
}

impl Drop for CarouselState {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(sig) = &self.loader_signal {
            sig.cv.notify_all();
        }
    }
}

fn pop_closest_in_radius(queue: &mut Vec<usize>, center: usize, radius: usize) -> Option<usize> {
    if queue.is_empty() {
        return None;
    }
    let mut best_pos = None;
    let mut best_dist = usize::MAX;
    for (pos, &idx) in queue.iter().enumerate() {
        let d = idx.abs_diff(center);
        if d <= radius && d < best_dist {
            best_dist = d;
            best_pos = Some(pos);
            if d == 0 {
                break;
            }
        }
    }
    best_pos.map(|pos| queue.swap_remove(pos))
}

fn load_thumb_rgba(
    generation: u64,
    index: usize,
    item: &MediaItem,
) -> Option<LoadedThumb> {
    let thumb_path = ensure_thumbnail(item).ok()?;
    let mut img = image::open(thumb_path).ok()?;
    if img.width() > 960 || img.height() > 560 {
        img = img.resize(960, 560, FilterType::Triangle);
    }

    let m = img.resize(72, 44, FilterType::Nearest).to_rgba8();
    let (mw, mh) = m.dimensions();
    let raw = m.into_raw();
    let mut c_bgra = vec![0u8; raw.len()];
    let mut b_bgra = vec![0u8; raw.len()];
    for (dc, (db, src)) in c_bgra
        .chunks_exact_mut(4)
        .zip(b_bgra.chunks_exact_mut(4).zip(raw.chunks_exact(4)))
    {
        let (r, g, b, a) = (src[0], src[1], src[2], src[3]);
        dc[0] = b;
        dc[1] = g;
        dc[2] = r;
        dc[3] = a;
        let gray = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32)
            .round()
            .clamp(0.0, 255.0) as u8;
        db[0] = gray;
        db[1] = gray;
        db[2] = gray;
        db[3] = a;
    }

    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();

    Some(LoadedThumb {
        generation,
        index,
        width: w as i32,
        height: h as i32,
        rgba: rgba.into_raw(),
        mini: Some((mw as i32, mh as i32, c_bgra, b_bgra)),
    })
}

fn make_cairo_surface(width: i32, height: i32, data: Vec<u8>) -> Option<cairo::ImageSurface> {
    let stride = cairo::Format::ARgb32.stride_for_width(width as u32).ok()?;
    cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, width, height, stride).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wallpal_core::palette_extract::EightColorPalette;

    fn dummy_items(count: usize) -> Vec<MediaItem> {
        (0..count)
            .map(|i| MediaItem {
                path: PathBuf::from(format!("/tmp/wall_{i}.jpg")),
                name: format!("wall_{i}.jpg"),
                kind: if i % 3 == 0 {
                    MediaKind::Video
                } else {
                    MediaKind::Image
                },
                mtime_secs: 0,
            })
            .collect()
    }

    #[test]
    fn spring_converges_quickly_to_target() {
        let theme = ThemeColors::from_palette(EightColorPalette::default());
        let mut st = CarouselState::new(dummy_items(10), 0, false, false, theme, None);
        st.select(1);
        for _ in 0..9 {
            st.tick_spring(1.0 / 60.0); // 0.15s total
        }
        assert!(
            (st.animated_pos - 1.0).abs() < 0.02,
            "expected near-settled at 0.15s, got {}",
            st.animated_pos
        );
    }

    #[test]
    fn pop_closest_in_radius_respects_window_and_distance() {
        let mut q = vec![0, 1, 2, 10, 25, 26, 200];
        assert_eq!(pop_closest_in_radius(&mut q, 25, 16), Some(25));
        assert_eq!(pop_closest_in_radius(&mut q, 25, 16), Some(26));
        assert_eq!(pop_closest_in_radius(&mut q, 25, 16), Some(10));
        // 200 is outside radius 16 of center 25
        let mut far = vec![200];
        assert_eq!(pop_closest_in_radius(&mut far, 25, 16), None);
    }

    #[test]
    fn compute_visible_cards_orders_focused_last() {
        let theme = ThemeColors::from_palette(EightColorPalette::default());
        let mut st = CarouselState::new(dummy_items(20), 5, false, false, theme, None);
        let vis = st.compute_visible_cards(1920.0, 800.0);
        assert!(!vis.is_empty());
        let last = vis.last().unwrap();
        assert_eq!(last.0.index, 5);
        assert!(last.1);
    }
}
