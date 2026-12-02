use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub folders: Vec<PathBuf>,
    pub recursive: bool,
    pub apply_palette: bool,
    pub live_video_preview: bool,
    pub bw_default: bool,
    pub monitor: String,
    pub transition_type: String,
    pub transition_fps: u32,
    pub transition_duration: f32,
    pub post_apply_commands: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            folders: detect_default_folders(),
            recursive: true,
            apply_palette: true,
            live_video_preview: true,
            bw_default: false,
            monitor: "ALL".to_string(),
            transition_type: "grow".to_string(),
            transition_fps: 60,
            transition_duration: 0.7,
            post_apply_commands: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperState {
    pub current_path: Option<PathBuf>,
    pub bw: bool,
    pub is_video: bool,
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("wallpicker")
}

pub fn quickshell_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("quickshell")
}

pub fn kitty_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("kitty")
}

pub fn obsidian_config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("obsidian")
        .join("obsidian.json")
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
        .join("wallpicker")
}

pub fn wal_cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"))
        .join("wal")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

pub fn lockscreen_image_path() -> PathBuf {
    cache_dir().join("lockscreen.jpg")
}

pub fn palette_json_path() -> PathBuf {
    config_dir().join("palette.json")
}

pub fn palette_css_path() -> PathBuf {
    config_dir().join("palette.css")
}

pub fn palette_hyprland_path() -> PathBuf {
    config_dir().join("palette-hyprland.conf")
}

pub fn runtime_socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("wallpicker.sock")
}

fn detect_default_folders() -> Vec<PathBuf> {
    let home = home_dir();
    let candidates = [
        home.join("wallpapers/walls"),
        home.join("wallpapers"),
        home.join("Pictures/Wallpapers"),
        home.join("Pictures"),
    ];
    let mut found = Vec::new();
    for dir in candidates {
        if dir.is_dir() {
            // Avoid adding parent if a specific subfolder was already added, or keep distinct
            if !found.iter().any(|p: &PathBuf| p == &dir || dir.starts_with(p) || p.starts_with(&dir)) {
                found.push(dir);
            }
        }
    }
    if found.is_empty() {
        found.push(home.join("Pictures/Wallpapers"));
    }
    found
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        home_dir()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        path.to_path_buf()
    }
}

impl Config {
    pub fn load_or_create() -> Result<Self> {
        let path = config_path();
        if path.exists() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            let mut cfg: Config = toml::from_str(&content)
                .with_context(|| format!("Failed to parse {}", path.display()))?;
            cfg.folders = cfg.folders.into_iter().map(|p| expand_tilde(&p)).collect();
            Ok(cfg)
        } else {
            let cfg = Config::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        fs::create_dir_all(&dir)?;
        let path = config_path();
        let serialized = toml::to_string_pretty(self)?;
        fs::write(&path, serialized)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok(())
    }
}

impl WallpaperState {
    pub fn load() -> Self {
        let path = state_path();
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        fs::create_dir_all(&dir)?;
        let json = serde_json::to_string_pretty(self)?;
        fs::write(state_path(), json)?;
        Ok(())
    }
}

