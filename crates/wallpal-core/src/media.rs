use crate::config::{Config, WallpaperState, cache_dir};
use crate::palette_extract::{apply_bw_filter, is_image_path, is_valid_image_header, is_video_path, open_image_smart};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone)]
pub struct MediaItem {
    pub path: PathBuf,
    pub name: String,
    pub kind: MediaKind,
    pub mtime_secs: u64,
}

impl MediaItem {
    pub fn cache_key(&self) -> String {
        let mut h = DefaultHasher::new();
        self.path.hash(&mut h);
        self.mtime_secs.hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

pub fn scan_folders(config: &Config) -> Vec<MediaItem> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();

    for folder in &config.folders {
        if !folder.is_dir() {
            continue;
        }
        collect_dir(folder, config.recursive, &mut seen, &mut items);
    }

    items.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    items
}

fn collect_dir(
    dir: &Path,
    recursive: bool,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<MediaItem>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_dir(&path, recursive, seen, out);
            }
            continue;
        }
        let kind = if is_image_path(&path) && is_valid_image_header(&path) {
            Some(MediaKind::Image)
        } else if is_video_path(&path) {
            Some(MediaKind::Video)
        } else {
            None
        };
        let Some(kind) = kind else {
            continue;
        };

        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canonical) {
            continue;
        }

        let mtime_secs = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("wallpaper")
            .to_string();

        out.push(MediaItem {
            path,
            name,
            kind,
            mtime_secs,
        });
    }
}

pub fn thumbs_dir() -> PathBuf {
    cache_dir().join("thumbs")
}

pub fn thumbnail_path(item: &MediaItem) -> PathBuf {
    thumbs_dir().join(format!("{}.jpg", item.cache_key()))
}

/// Ensure a cached JPEG thumbnail exists on disk (used for fast carousel rendering).
pub fn ensure_thumbnail(item: &MediaItem) -> Result<PathBuf> {
    let dir = thumbs_dir();
    fs::create_dir_all(&dir)?;
    let thumb = thumbnail_path(item);
    if thumb.exists() {
        return Ok(thumb);
    }

    match item.kind {
        MediaKind::Image => {
            let img = open_image_smart(&item.path)?;
            let resized = img.resize(960, 560, image::imageops::FilterType::Triangle);
            resized
                .to_rgb8()
                .save_with_format(&thumb, image::ImageFormat::Jpeg)
                .with_context(|| format!("Failed to save thumbnail {}", thumb.display()))?;
        }
        MediaKind::Video => {
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-ss", "1.0", "-i"])
                .arg(&item.path)
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=960:-2:flags=bilinear",
                    "-q:v",
                    "3",
                ])
                .arg(&thumb)
                .status();

            let ok = status.map(|s| s.success()).unwrap_or(false) && thumb.exists();
            if !ok {
                let status2 = Command::new("ffmpeg")
                    .args(["-v", "error", "-y", "-ss", "0.0", "-i"])
                    .arg(&item.path)
                    .args([
                        "-frames:v",
                        "1",
                        "-vf",
                        "scale=960:-2:flags=bilinear",
                        "-q:v",
                        "3",
                    ])
                    .arg(&thumb)
                    .status()
                    .context("Failed to run ffmpeg for video thumbnail")?;
                if !status2.success() || !thumb.exists() {
                    bail!("ffmpeg could not generate thumbnail for {}", item.path.display());
                }
            }
        }
    }

    Ok(thumb)
}

/// Apply a photo or video as the Hyprland wallpaper, with optional B&W filter.
/// Uses our native Rust `wallbg` daemon by default, falling back to `awww`/`mpvpaper` if unavailable.
pub fn apply_wallpaper(item: &MediaItem, bw: bool, config: &Config) -> Result<()> {
    if try_apply_via_wallbg(&item.path, bw, config)? {
        let state = WallpaperState {
            current_path: Some(item.path.clone()),
            bw,
            is_video: item.kind == MediaKind::Video,
        };
        let _ = state.save();
        return Ok(());
    }

    match item.kind {
        MediaKind::Image => apply_image_wallpaper(&item.path, bw, config)?,
        MediaKind::Video => apply_video_wallpaper(&item.path, bw, config)?,
    }

    let state = WallpaperState {
        current_path: Some(item.path.clone()),
        bw,
        is_video: item.kind == MediaKind::Video,
    };
    let _ = state.save();
    Ok(())
}

fn try_apply_via_wallbg(path: &Path, bw: bool, config: &Config) -> Result<bool> {
    let sibling_wallbg = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("wallbg")));
    let bin = if let Some(p) = sibling_wallbg.filter(|p| p.is_file()) {
        p
    } else if Command::new("which")
        .arg("wallbg")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        PathBuf::from("wallbg")
    } else {
        return Ok(false);
    };

    // Ensure legacy wallpaper daemons don't sit on top of wallbg's background layer
    stop_mpvpaper();
    let _ = Command::new("pkill").args(["-x", "awww-daemon"]).status();

    let monitor = if config.monitor.is_empty() {
        "ALL"
    } else {
        &config.monitor
    };
    let mut cmd = Command::new(bin);
    cmd.arg("set").arg(path).args(["--monitor", monitor]);
    if bw {
        cmd.arg("--bw");
    }
    let out = cmd.output().context("Failed to execute wallbg")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("wallbg set failed: {}", if err.is_empty() { out.status.to_string() } else { err });
    }
    Ok(true)
}

fn mpvpaper_running() -> bool {
    Command::new("pgrep")
        .args(["-x", "mpvpaper"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn stop_mpvpaper() {
    if !mpvpaper_running() {
        return;
    }
    let _ = Command::new("pkill").args(["-TERM", "-x", "mpvpaper"]).status();
    for _ in 0..8 {
        if !mpvpaper_running() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    // mpvpaper catches SIGTERM and can hang while paused/hidden; force SIGKILL so static wallpapers are visible
    let _ = Command::new("pkill").args(["-KILL", "-x", "mpvpaper"]).status();
    for _ in 0..8 {
        if !mpvpaper_running() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn ensure_awww_daemon() {
    let query_ok = Command::new("awww")
        .arg("query")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if query_ok {
        return;
    }

    let running = Command::new("pgrep")
        .args(["-x", "awww-daemon"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !running {
        let _ = Command::new("awww-daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    for _ in 0..15 {
        thread::sleep(Duration::from_millis(80));
        let ok = Command::new("awww")
            .arg("query")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            break;
        }
    }
}

fn run_awww_img(target_path: &Path, config: &Config) -> Result<()> {
    let mut cmd = Command::new("awww");
    cmd.arg("img").arg(target_path);

    if !config.monitor.is_empty() && !config.monitor.eq_ignore_ascii_case("ALL") {
        cmd.args(["--outputs", &config.monitor]);
    }
    cmd.args([
        "--transition-type",
        &config.transition_type,
        "--transition-fps",
        &config.transition_fps.to_string(),
        "--transition-duration",
        &format!("{:.2}", config.transition_duration),
    ]);

    let out = cmd.output().context("Failed to execute awww")?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("awww img failed: {}", if err.is_empty() { out.status.to_string() } else { err })
    }
}

fn apply_image_wallpaper(path: &Path, bw: bool, config: &Config) -> Result<()> {
    stop_mpvpaper();

    let target_path: PathBuf = if bw {
        fs::create_dir_all(cache_dir())?;
        // Clean previous B&W outputs and use a unique path so awww never skips reloading
        if let Ok(entries) = fs::read_dir(cache_dir()) {
            for e in entries.flatten() {
                if let Some(name) = e.file_name().to_str() {
                    if name.starts_with("current_bw_") && name.ends_with(".png") {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let bw_path = cache_dir().join(format!("current_bw_{stamp}.png"));
        let img = open_image_smart(path)?;
        let gray = apply_bw_filter(&img);
        gray.save_with_format(&bw_path, image::ImageFormat::Png)
            .with_context(|| format!("Failed to save B&W image {}", bw_path.display()))?;
        bw_path
    } else {
        path.to_path_buf()
    };

    ensure_awww_daemon();

    if run_awww_img(&target_path, config).is_ok() {
        return Ok(());
    }

    // If awww rejected the image format (e.g. AVIF), convert to PNG via `image` and retry
    if !bw {
        if let Ok(img) = open_image_smart(path) {
            let _ = fs::create_dir_all(cache_dir());
            let png_path = cache_dir().join("current_converted.png");
            if img.save_with_format(&png_path, image::ImageFormat::Png).is_ok() {
                if run_awww_img(&png_path, config).is_ok() {
                    return Ok(());
                }
            }
        }
    }

    let swww_status = Command::new("swww")
        .arg("img")
        .arg(&target_path)
        .status();
    if swww_status.map(|s| s.success()).unwrap_or(false) {
        return Ok(());
    }

    let _ = Command::new("hyprctl")
        .args(["hyprpaper", "preload", &target_path.to_string_lossy()])
        .status();
    let monitor = if config.monitor.eq_ignore_ascii_case("ALL") {
        ""
    } else {
        &config.monitor
    };
    let arg = format!("{monitor},{}", target_path.to_string_lossy());
    let hypr_status = Command::new("hyprctl")
        .args(["hyprpaper", "wallpaper", &arg])
        .status()
        .context("Failed to set wallpaper via awww/swww/hyprpaper")?;
    if !hypr_status.success() {
        bail!("Failed to apply image wallpaper via awww, swww, or hyprpaper");
    }
    Ok(())
}

fn apply_video_wallpaper(path: &Path, bw: bool, config: &Config) -> Result<()> {
    stop_mpvpaper();
    thread::sleep(Duration::from_millis(80));

    let output = if config.monitor.is_empty() || config.monitor.eq_ignore_ascii_case("ALL") {
        "*".to_string()
    } else {
        config.monitor.clone()
    };

    let mpv_opts = if bw {
        "no-audio loop panscan=1.0 saturation=-100"
    } else {
        "no-audio loop panscan=1.0"
    };

    let status = Command::new("mpvpaper")
        .args(["-f", "-o", mpv_opts, &output])
        .arg(path)
        .status()
        .context("Failed to launch mpvpaper")?;

    if !status.success() {
        bail!("mpvpaper exited with status {}", status);
    }
    Ok(())
}

/// Detect active Hyprland monitors via `hyprctl monitors -j`.
pub fn detect_hyprland_monitors() -> Vec<String> {
    let Ok(output) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Vec::new();
    };
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}
