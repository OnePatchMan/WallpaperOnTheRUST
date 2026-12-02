use crate::config::{
    Config, config_dir, kitty_dir, lockscreen_image_path, obsidian_config_path, palette_css_path,
    palette_hyprland_path, palette_json_path, quickshell_dir, wal_cache_dir,
};
use crate::palette_extract::{EightColorPalette, Rgb};
use anyhow::{Context, Result};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

/// Load the currently active system palette.
/// Checks `~/.config/wallpicker/palette.json` first, then falls back to `~/.cache/wal/colors.json`,
/// and finally to a clean default palette.
pub fn load_active_palette() -> EightColorPalette {
    let primary = palette_json_path();
    if let Ok(content) = fs::read_to_string(&primary) {
        if let Ok(pal) = serde_json::from_str::<EightColorPalette>(&content) {
            return pal;
        }
    }

    let wal_json = wal_cache_dir().join("colors.json");
    if let Ok(content) = fs::read_to_string(&wal_json) {
        if let Some(pal) = parse_wal_colors_json(&content) {
            return pal;
        }
    }

    EightColorPalette::default()
}

fn parse_wal_colors_json(content: &str) -> Option<EightColorPalette> {
    let val: Value = serde_json::from_str(content).ok()?;
    let colors_obj = val.get("colors")?.as_object()?;
    let mut rgbs = [Rgb::new(24, 24, 27); 8];
    for (i, slot) in rgbs.iter_mut().enumerate() {
        let key = format!("color{i}");
        let hex = colors_obj.get(&key)?.as_str()?;
        *slot = Rgb::from_hex(hex).ok()?;
    }
    let wallpaper = val
        .get("wallpaper")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let bw = rgbs.iter().all(|c| c.r == c.g && c.g == c.b);
    Some(EightColorPalette::from_rgbs(rgbs, wallpaper, bw))
}

/// Apply an 8-color palette to the system:
/// - Writes `~/.config/wallpicker/palette.{json,css}` and `palette-hyprland.conf` (strictly 8 colors)
/// - Writes pywal-compatible files in `~/.cache/wal/` using ONLY the 8 extracted colors
///   (mapping slots 8..15 cleanly to the 8 real colors so zero extraneous hues are ever introduced)
/// - Streams OSC color sequences to active user PTYs
/// - Notifies running tools (kitty, waybar, swaync) and any configured post-apply hooks
pub fn apply_palette(palette: &EightColorPalette, config: Option<&Config>) -> Result<()> {
    fs::create_dir_all(config_dir())?;
    let wal_dir = wal_cache_dir();
    fs::create_dir_all(&wal_dir)?;

    // 1. Canonical 8-color palette files (preserving exact 8 extracted colors + derived readable UI/terminal contrast values)
    let term = TerminalTheme::from_palette(palette);
    let mut json_val = serde_json::to_value(palette)?;
    if let Some(obj) = json_val.as_object_mut() {
        obj.insert(
            "terminal_theme".to_string(),
            serde_json::json!({
                "background": term.bg.to_hex(),
                "foreground": term.fg.to_hex(),
                "accent": term.accent.to_hex(),
                "accent_alt": term.accent_alt.to_hex(),
                "highlight": term.highlight.to_hex(),
                "muted": term.muted.to_hex(),
                "colors": term.slots.iter().map(|c| c.to_hex()).collect::<Vec<_>>(),
            }),
        );
    }
    let json = serde_json::to_string_pretty(&json_val)?;
    fs::write(palette_json_path(), &json)
        .with_context(|| "Failed to write palette.json")?;
    fs::write(palette_css_path(), render_palette_css(palette))?;
    fs::write(palette_hyprland_path(), render_palette_hyprland(palette))?;

    // 2. Pywal-compatible cache files (strictly using only the 8 colors!)
    fs::write(wal_dir.join("colors.json"), render_wal_json(palette))?;
    fs::write(wal_dir.join("colors.css"), render_wal_css(palette))?;
    fs::write(wal_dir.join("colors-waybar.css"), render_wal_waybar_css(palette))?;
    fs::write(wal_dir.join("colors-hyprland.conf"), render_wal_hyprland(palette))?;
    fs::write(wal_dir.join("colors-hyprland"), render_wal_hyprland_hex(palette, &term))?;
    fs::write(wal_dir.join("colors-kitty.conf"), render_wal_kitty(palette))?;
    fs::write(wal_dir.join("colors.sh"), render_wal_sh(palette))?;
    fs::write(wal_dir.join("colors.qml"), render_wal_qml(palette))?;
    fs::write(
        wal_dir.join("colors"),
        palette.colors.join("\n") + "\n",
    )?;
    fs::write(wal_dir.join("wal"), &palette.wallpaper)?;

    let sequences = render_osc_sequences(palette);
    fs::write(wal_dir.join("sequences"), &sequences)?;

    // 3. Quickshell config palette (theme/Theme.qml + qmldir + colors.json)
    write_quickshell_theme(palette, &json);

    // 4. Kitty config theme (persists palette for all newly opened kitty windows)
    write_kitty_theme(palette);

    // 5. Obsidian vault CSS snippet + accentColor
    write_obsidian_theme(palette, &term);

    // 6. Apply live OSC sequences to user's open terminals
    apply_osc_to_ptys(&sequences);

    // 7. Reload running desktop components best-effort
    reload_desktop_apps(&wal_dir, config);

    Ok(())
}

fn render_palette_css(p: &EightColorPalette) -> String {
    let mut out = String::from("/* Generated by wallpal (strict 8-color palette) */\n");
    for (i, hex) in p.colors.iter().enumerate() {
        out.push_str(&format!("@define-color color{i} {hex};\n"));
    }
    out.push_str(&format!("@define-color background {};\n", p.background));
    out.push_str(&format!("@define-color foreground {};\n", p.foreground));
    out.push_str(&format!("@define-color accent {};\n", p.accent));
    out.push_str(&format!("@define-color surface {};\n", p.surface));
    out.push_str(&format!("@define-color border {};\n", p.border));
    out.push_str(&format!("@define-color muted {};\n\n:root {{\n", p.muted));
    out.push_str(&format!("    --background: {};\n", p.background));
    out.push_str(&format!("    --foreground: {};\n", p.foreground));
    out.push_str(&format!("    --accent: {};\n", p.accent));
    out.push_str(&format!("    --surface: {};\n", p.surface));
    out.push_str(&format!("    --border: {};\n", p.border));
    out.push_str(&format!("    --muted: {};\n", p.muted));
    for (i, hex) in p.colors.iter().enumerate() {
        out.push_str(&format!("    --color{i}: {hex};\n"));
    }
    out.push_str("}\n");
    out
}

fn render_palette_hyprland(p: &EightColorPalette) -> String {
    let rgbs = p.parsed_colors();
    let mut out = format!("# Generated by wallpal (8-color palette)\n$wallpaper = {}\n\n", p.wallpaper);
    out.push_str(&format!("$background = {}\n", p.bg_rgb().to_hypr_rgba(1.0)));
    out.push_str(&format!("$foreground = {}\n", p.fg_rgb().to_hypr_rgba(1.0)));
    out.push_str(&format!("$accent = {}\n", p.accent_rgb().to_hypr_rgba(1.0)));
    out.push_str(&format!("$surface = {}\n", p.surface_rgb().to_hypr_rgba(1.0)));
    out.push_str(&format!("$border = {}\n\n", p.border_rgb().to_hypr_rgba(1.0)));
    for (i, rgb) in rgbs.iter().enumerate() {
        out.push_str(&format!("$color{i} = {}\n", rgb.to_hypr_rgba(1.0)));
    }
    out
}

struct TerminalTheme {
    bg: Rgb,
    fg: Rgb,
    accent: Rgb,
    accent_alt: Rgb,
    highlight: Rgb,
    muted: Rgb,
    slots: [Rgb; 16],
}

impl TerminalTheme {
    fn from_palette(p: &EightColorPalette) -> Self {
        let raw = p.parsed_colors();
        // Darken terminal background below every color in the 8-color palette
        let bg = raw[0].darken_below_palette();
        let fg = raw[7].lift_contrast_against(bg, 9.5);
        let accent = p.accent_rgb().lift_contrast_against(bg, 5.2);
        let muted = raw[3].lift_contrast_against(bg, 4.2);

        let raw_alt = if raw[5] != p.accent_rgb() { raw[5] } else { raw[6] };
        let raw_hi = if raw[6] != raw[7] { raw[6] } else { raw[5] };
        let accent_alt = raw_alt.lift_contrast_against(bg, 5.0);
        let highlight = raw_hi.lift_contrast_against(bg, 5.2);

        let mut slots = [bg; 16];
        slots[0] = bg;
        for i in 1..=6 {
            slots[i] = raw[i].lift_contrast_against(bg, 5.0);
        }
        slots[7] = fg;
        slots[8] = raw[2].lift_contrast_against(bg, 3.6);
        for i in 1..=6 {
            slots[8 + i] = raw[i].lift_contrast_against(bg, 6.5);
        }
        slots[15] = fg;

        Self {
            bg,
            fg,
            accent,
            accent_alt,
            highlight,
            muted,
            slots,
        }
    }

    fn hex_slots(&self) -> [String; 16] {
        std::array::from_fn(|i| self.slots[i].to_hex())
    }
}

fn render_wal_json(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let mut colors_map = serde_json::Map::new();
    for (i, c) in slots.iter().enumerate() {
        colors_map.insert(format!("color{i}"), Value::String(c.clone()));
    }
    let root = serde_json::json!({
        "wallpaper": p.wallpaper,
        "alpha": "100",
        "bw": p.bw,
        "palette8": p.colors,
        "special": {
            "background": term.bg.to_hex(),
            "foreground": term.fg.to_hex(),
            "cursor": term.accent.to_hex(),
        },
        "colors": colors_map,
    });
    serde_json::to_string_pretty(&root).unwrap_or_default()
}

fn render_wal_css(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let bg = term.bg.to_hex();
    let fg = term.fg.to_hex();
    let acc = term.accent.to_hex();
    let mut out = format!(
        "/* CSS variables generated by wallpal (8-color faithful, contrast-safe) */\n:root {{\n    --wallpaper: url(\"{}\");\n\n    --background: {};\n    --foreground: {};\n    --cursor: {};\n    --accent: {};\n\n",
        p.wallpaper, bg, fg, acc, acc
    );
    for (i, c) in slots.iter().enumerate() {
        out.push_str(&format!("    --color{i}: {c};\n"));
    }
    out.push_str("}\n");
    out
}

fn render_wal_waybar_css(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let mut out = format!(
        "@define-color foreground {};\n@define-color background {};\n@define-color cursor {};\n@define-color accent {};\n\n",
        term.fg.to_hex(), term.bg.to_hex(), term.accent.to_hex(), term.accent.to_hex()
    );
    for (i, c) in slots.iter().enumerate() {
        out.push_str(&format!("@define-color color{i} {c};\n"));
    }
    out
}

fn render_wal_hyprland(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let mut out = format!("$wallpaper = {}\n\n", p.wallpaper);
    out.push_str(&format!("$foreground = {}\n", term.fg.to_hypr_rgba(1.0)));
    out.push_str(&format!("$background = {}\n", term.bg.to_hypr_rgba(1.0)));
    out.push_str(&format!("$accent = {}\n\n", term.accent.to_hypr_rgba(1.0)));
    for (i, rgb) in term.slots.iter().enumerate() {
        out.push_str(&format!("$color{i} = {}\n", rgb.to_hypr_rgba(1.0)));
    }
    out
}

fn render_wal_hyprland_hex(p: &EightColorPalette, term: &TerminalTheme) -> String {
    let lock_img = lockscreen_image_path();
    let wp = if lock_img.is_file() {
        lock_img.to_string_lossy().to_string()
    } else {
        p.wallpaper.clone()
    };
    let mut out = format!("$wallpaper = {wp}\n");
    out.push_str(&format!(
        "$foregroundCol = 0xff{:02x}{:02x}{:02x}\n",
        term.fg.r, term.fg.g, term.fg.b
    ));
    out.push_str(&format!(
        "$backgroundCol = 0xff{:02x}{:02x}{:02x}\n",
        term.bg.r, term.bg.g, term.bg.b
    ));
    for (i, rgb) in term.slots.iter().enumerate() {
        out.push_str(&format!(
            "$color{i} = 0xff{:02x}{:02x}{:02x}\n",
            rgb.r, rgb.g, rgb.b
        ));
    }
    out
}

fn render_wal_kitty(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let bg = term.bg.to_hex();
    let fg = term.fg.to_hex();
    let acc = term.accent.to_hex();
    let surf = p.surface_rgb().lift_contrast_against(term.bg, 1.4).to_hex();
    let mut out = format!(
        "foreground            {}\nbackground            {}\nselection_foreground  {}\nselection_background  {}\nurl_color             {}\ncursor                {}\ncursor_text_color     {}\n\ntab_bar_background    {}\ntab_bar_margin_color  {}\nactive_tab_foreground   {}\nactive_tab_background   {}\ninactive_tab_foreground {}\ninactive_tab_background {}\n\nactive_border_color   {}\ninactive_border_color {}\nbell_border_color     {}\n\n",
        fg, bg, bg, acc, acc, acc, bg, bg, bg, bg, acc, fg, surf, acc, surf, acc
    );
    for (i, c) in slots.iter().enumerate() {
        out.push_str(&format!("color{i:<8} {c}\n"));
    }
    out
}

fn write_kitty_theme(p: &EightColorPalette) {
    let k_dir = kitty_dir();
    if !k_dir.is_dir() {
        return;
    }
    let _ = fs::write(k_dir.join("current-theme.conf"), render_wal_kitty(p));
}

fn write_obsidian_theme(p: &EightColorPalette, term: &TerminalTheme) {
    let obs_cfg = obsidian_config_path();
    let Ok(raw) = fs::read_to_string(&obs_cfg) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(vaults) = val.get("vaults").and_then(|v| v.as_object()) else {
        return;
    };

    let css = render_obsidian_css(p, term);
    let accent_hex = term.accent.to_hex();

    for vault in vaults.values() {
        let Some(vault_path_str) = vault.get("path").and_then(|s| s.as_str()) else {
            continue;
        };
        let dot_obsidian = Path::new(vault_path_str).join(".obsidian");
        if !dot_obsidian.is_dir() {
            continue;
        }

        let snippets_dir = dot_obsidian.join("snippets");
        if fs::create_dir_all(&snippets_dir).is_ok() {
            let _ = fs::write(snippets_dir.join("wallpal.css"), &css);
        }

        let theme_dir = dot_obsidian.join("themes").join("wallpal");
        if fs::create_dir_all(&theme_dir).is_ok() {
            let manifest = serde_json::json!({
                "name": "wallpal",
                "version": "1.0.0",
                "minAppVersion": "1.0.0",
                "author": "wallpal"
            });
            if let Ok(m_str) = serde_json::to_string_pretty(&manifest) {
                let _ = fs::write(theme_dir.join("manifest.json"), m_str);
            }
            let _ = fs::write(theme_dir.join("theme.css"), &css);
        }

        let app_path = dot_obsidian.join("appearance.json");
        let mut app_val = fs::read_to_string(&app_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));

        if let Some(obj) = app_val.as_object_mut() {
            obj.insert("theme".to_string(), Value::String("obsidian".to_string()));
            obj.insert("cssTheme".to_string(), Value::String("wallpal".to_string()));
            obj.insert("accentColor".to_string(), Value::String(accent_hex.clone()));

            let snippets = obj
                .entry("enabledCssSnippets".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = snippets.as_array_mut() {
                if !arr.iter().any(|v| v.as_str() == Some("wallpal")) {
                    arr.push(Value::String("wallpal".to_string()));
                }
            }
        }
        if let Ok(pretty) = serde_json::to_string_pretty(&app_val) {
            let _ = fs::write(&app_path, pretty);
        }
    }
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    Rgb::new(
        (a.r as f64 + (b.r as f64 - a.r as f64) * t).round() as u8,
        (a.g as f64 + (b.g as f64 - a.g as f64) * t).round() as u8,
        (a.b as f64 + (b.b as f64 - a.b as f64) * t).round() as u8,
    )
}

fn rgb_to_hsl(c: Rgb) -> (u16, u8, u8) {
    let r = c.r as f64 / 255.0;
    let g = c.g as f64 / 255.0;
    let b = c.b as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = 0.5 * (max + min);
    let d = max - min;
    if d < 1e-6 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-9 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-9 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (
        (h * 360.0).round() as u16 % 360,
        (s * 100.0).round() as u8,
        (l * 100.0).round() as u8,
    )
}

fn render_obsidian_css(p: &EightColorPalette, term: &TerminalTheme) -> String {
    let bg_primary = term.bg.to_hex();
    let bg_sec_rgb = p.bg_rgb();
    let bg_secondary = bg_sec_rgb.to_hex();
    let surface_rgb = p.surface_rgb();
    let border_rgb = p.border_rgb();
    let surface = surface_rgb.to_hex();
    let border_hover = term.accent.to_hex();
    let fg = term.fg.to_hex();
    let muted = term.muted.to_hex();
    let faint = term.slots[8].to_hex();
    let accent = term.accent.to_hex();
    let accent_alt = term.accent_alt.to_hex();
    let highlight = term.highlight.to_hex();
    let on_accent = p.best_text_on(term.accent).to_hex();
    let (acc_h, acc_s, acc_l) = rgb_to_hsl(term.accent);

    let base_05 = lerp_rgb(term.bg, bg_sec_rgb, 0.5).to_hex();
    let base_25 = lerp_rgb(surface_rgb, border_rgb, 0.45).to_hex();
    let base_35 = lerp_rgb(border_rgb, term.muted, 0.35).to_hex();
    let base_60 = lerp_rgb(term.muted, term.fg, 0.35).to_hex();
    let base_70 = lerp_rgb(term.muted, term.fg, 0.65).to_hex();

    format!(
        r#"/* Generated by wallpal (8-color faithful Obsidian theme) */
body.theme-dark,
.theme-dark {{
    --accent-h: {acc_h};
    --accent-s: {acc_s}%;
    --accent-l: {acc_l}%;
    --interactive-accent-hsl: {acc_h}, {acc_s}%, {acc_l}%;

    --mono-rgb-0: {bg_r}, {bg_g}, {bg_b};
    --mono-rgb-100: {fg_r}, {fg_g}, {fg_b};

    --color-base-00: {bg_primary};
    --color-base-05: {base_05};
    --color-base-10: {bg_secondary};
    --color-base-20: {surface};
    --color-base-25: {base_25};
    --color-base-30: {border_hex};
    --color-base-35: {base_35};
    --color-base-40: {faint};
    --color-base-50: {muted};
    --color-base-60: {base_60};
    --color-base-70: {base_70};
    --color-base-100: {fg};

    --color-red: {c1};
    --color-orange: {c2};
    --color-yellow: {c3};
    --color-green: {c4};
    --color-cyan: {c5};
    --color-blue: {c6};
    --color-purple: {accent};
    --color-pink: {accent_alt};

    --background-primary: {bg_primary};
    --background-primary-alt: {surface};
    --background-secondary: {bg_secondary};
    --background-secondary-alt: {bg_primary};
    --background-modifier-hover: {hover_rgba};
    --background-modifier-active-hover: {accent_soft};
    --background-modifier-border: {border_rgba};
    --background-modifier-border-hover: {border_hover};
    --background-modifier-border-focus: {border_hover};
    --background-modifier-form-field: {surface};
    --background-modifier-cover: rgba({bg_r}, {bg_g}, {bg_b}, 0.78);

    --modal-background: {bg_secondary};
    --prompt-background: {bg_secondary};
    --status-bar-background: {bg_primary};
    --tab-container-background: {bg_primary};
    --titlebar-background: {bg_primary};
    --titlebar-background-focused: {bg_secondary};
    --ribbon-background: {bg_primary};
    --ribbon-background-collapsed: {bg_primary};
    --divider-color: {border_rgba};
    --divider-color-hover: {border_hover};

    --text-normal: {fg};
    --text-muted: {muted};
    --text-faint: {faint};
    --text-accent: {accent};
    --text-accent-hover: {highlight};
    --text-on-accent: {on_accent};
    --text-selection: {accent_sel};

    --interactive-normal: {surface};
    --interactive-hover: {border_hex};
    --interactive-accent: {accent};
    --interactive-accent-hover: {highlight};

    --h1-color: {fg};
    --h2-color: {accent};
    --h3-color: {highlight};
    --h4-color: {accent_alt};
    --h5-color: {c3};
    --h6-color: {c2};
    --bold-color: {fg};
    --italic-color: {highlight};

    --link-color: {accent};
    --link-color-hover: {highlight};
    --link-unresolved-color: {muted};
    --link-external-color: {accent_alt};
    --link-external-color-hover: {highlight};

    --tag-color: {accent};
    --tag-background: {accent_soft};
    --tag-background-hover: {accent_sel};

    --code-normal: {fg};
    --code-background: {surface};
    --blockquote-border-color: {accent};
    --hr-color: {border_rgba};

    --nav-item-color: {muted};
    --nav-item-color-hover: {fg};
    --nav-item-color-active: {fg};
    --nav-item-background-hover: {hover_rgba};
    --nav-item-background-active: {accent_soft};

    --tab-background-active: {bg_primary};
    --tab-text-color: {muted};
    --tab-text-color-focused: {fg};
    --tab-text-color-focused-active: {fg};
    --tab-text-color-focused-active-current: {accent};

    --graph-line: {border_rgba};
    --graph-node: {accent};
    --graph-node-unresolved: {muted};
    --graph-node-focused: {highlight};
    --graph-node-tag: {accent_alt};

    --scrollbar-bg: transparent;
    --scrollbar-thumb-bg: {border_rgba};
    --scrollbar-active-thumb-bg: {accent};
}}
"#,
        acc_h = acc_h,
        acc_s = acc_s,
        acc_l = acc_l,
        bg_r = term.bg.r,
        bg_g = term.bg.g,
        bg_b = term.bg.b,
        fg_r = term.fg.r,
        fg_g = term.fg.g,
        fg_b = term.fg.b,
        bg_primary = bg_primary,
        base_05 = base_05,
        bg_secondary = bg_secondary,
        surface = surface,
        base_25 = base_25,
        border_hex = border_rgb.to_hex(),
        base_35 = base_35,
        faint = faint,
        muted = muted,
        base_60 = base_60,
        base_70 = base_70,
        fg = fg,
        c1 = term.slots[1].to_hex(),
        c2 = term.slots[2].to_hex(),
        c3 = term.slots[3].to_hex(),
        c4 = term.slots[4].to_hex(),
        c5 = term.slots[5].to_hex(),
        c6 = term.slots[6].to_hex(),
        border_rgba = border_rgb.to_rgba_css(0.70),
        hover_rgba = border_rgb.to_rgba_css(0.42),
        accent_soft = term.accent.to_rgba_css(0.18),
        accent_sel = term.accent.to_rgba_css(0.32),
        border_hover = border_hover,
        accent = accent,
        accent_alt = accent_alt,
        highlight = highlight,
        on_accent = on_accent,
    )
}

fn render_wal_sh(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let mut out = format!(
        "# Shell variables generated by wallpal\nwallpaper=\"{}\"\nbackground='{}'\nforeground='{}'\ncursor='{}'\naccent='{}'\n\n",
        p.wallpaper, term.bg.to_hex(), term.fg.to_hex(), term.accent.to_hex(), term.accent.to_hex()
    );
    for (i, c) in slots.iter().enumerate() {
        out.push_str(&format!("color{i}='{c}'\n"));
    }
    out
}

fn render_wal_qml(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let mut out = format!(
        "import QtQuick\nQtObject {{\n    readonly property color background: \"{}\"\n    readonly property color foreground: \"{}\"\n    readonly property color cursor: \"{}\"\n    readonly property color accent: \"{}\"\n",
        term.bg.to_hex(), term.fg.to_hex(), term.accent.to_hex(), term.accent.to_hex()
    );
    for (i, c) in slots.iter().enumerate() {
        out.push_str(&format!("    readonly property color color{i}: \"{c}\"\n"));
        out.push_str(&format!("    readonly property color color{i}Light: Qt.lighter(color{i}, 1.3)\n"));
        out.push_str(&format!("    readonly property color color{i}Dark: Qt.darker(color{i}, 1.3)\n"));
    }
    out.push_str("}\n");
    out
}

fn write_quickshell_theme(p: &EightColorPalette, palette_json: &str) {
    let qs_dir = quickshell_dir();
    if !qs_dir.is_dir() {
        return;
    }

    // Remove any root-level qmldir so sibling QML components (Clock, Dashboard, etc.) remain visible
    let _ = fs::remove_file(qs_dir.join("qmldir"));
    let _ = fs::remove_file(qs_dir.join("Theme.qml"));

    let theme_dir = qs_dir.join("theme");
    if fs::create_dir_all(&theme_dir).is_err() {
        return;
    }
    let _ = fs::write(theme_dir.join("qmldir"), "singleton Theme 1.0 Theme.qml\n");
    let _ = fs::write(theme_dir.join("colors.json"), palette_json);
    let _ = fs::write(theme_dir.join("Theme.qml"), render_quickshell_theme_qml(p));
}

pub fn render_quickshell_theme_qml(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let bg = term.bg.to_hex();
    let fg = term.fg.to_hex();
    let acc = term.accent.to_hex();
    let acc_alt = term.accent_alt.to_hex();
    let hi = term.highlight.to_hex();
    let muted = term.muted.to_hex();

    format!(
        r#"pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

QtObject {{
    id: theme

    // Strictly 8 colors extracted by wallpal from current wallpaper
    property color color0: "{c0}"
    property color color1: "{c1}"
    property color color2: "{c2}"
    property color color3: "{c3}"
    property color color4: "{c4}"
    property color color5: "{c5}"
    property color color6: "{c6}"
    property color color7: "{c7}"

    property color background: "{bg}"
    property color surface: "{surface}"
    property color border: "{border}"
    property color muted: "{muted}"
    property color accent: "{accent}"
    property color accentAlt: "{accent_alt}"
    property color highlight: "{highlight}"
    property color foreground: "{fg}"

    // Translucent dark panel & card surfaces with high text readability
    readonly property color panelBg: Qt.rgba(background.r, background.g, background.b, 0.86)
    readonly property color popupBg: Qt.rgba(background.r, background.g, background.b, 0.90)
    readonly property color cardBg: Qt.rgba(surface.r, surface.g, surface.b, 0.92)
    readonly property color cardAltBg: Qt.rgba(surface.r, surface.g, surface.b, 0.96)
    readonly property color hoverBg: Qt.rgba(border.r, border.g, border.b, 0.72)
    readonly property color borderColor: Qt.rgba(border.r, border.g, border.b, 0.72)
    readonly property color borderBright: Qt.rgba(accent.r, accent.g, accent.b, 0.90)
    readonly property color dimOverlay: Qt.rgba(background.r, background.g, background.b, 0.50)
    readonly property color textPrimary: foreground
    readonly property color textSecondary: highlight
    readonly property color textMuted: muted

    function applyJson(raw) {{
        try {{
            var data = JSON.parse(raw);
            if (data.colors && data.colors.length >= 8) {{
                color0 = data.colors[0];
                color1 = data.colors[1];
                color2 = data.colors[2];
                color3 = data.colors[3];
                color4 = data.colors[4];
                color5 = data.colors[5];
                color6 = data.colors[6];
                color7 = data.colors[7];
            }}
            if (data.surface) surface = data.surface;
            if (data.border) border = data.border;
            if (data.terminal_theme) {{
                var t = data.terminal_theme;
                if (t.background) background = t.background;
                if (t.foreground) foreground = t.foreground;
                if (t.muted) muted = t.muted;
                if (t.accent) accent = t.accent;
                if (t.accent_alt) accentAlt = t.accent_alt;
                if (t.highlight) highlight = t.highlight;
            }} else {{
                if (data.background) background = data.background;
                if (data.foreground) foreground = data.foreground;
                if (data.muted) muted = data.muted;
                if (data.accent) accent = data.accent;
            }}
        }} catch (e) {{}}
    }}

    property var _paletteWatcher: FileView {{
        id: paletteWatcher
        path: Quickshell.env("HOME") + "/.config/wallpicker/palette.json"
        preload: true
        watchChanges: true
        onLoaded: theme.applyJson(paletteWatcher.text() || "")
        onFileChanged: {{
            reload();
            theme.applyJson(paletteWatcher.text() || "");
        }}
    }}
}}
"#,
        c0 = p.colors[0],
        c1 = p.colors[1],
        c2 = p.colors[2],
        c3 = p.colors[3],
        c4 = p.colors[4],
        c5 = p.colors[5],
        c6 = p.colors[6],
        c7 = p.colors[7],
        bg = bg,
        surface = p.surface,
        border = p.border,
        muted = muted,
        accent = acc,
        accent_alt = acc_alt,
        highlight = hi,
        fg = fg,
    )
}

fn render_osc_sequences(p: &EightColorPalette) -> String {
    let term = TerminalTheme::from_palette(p);
    let slots = term.hex_slots();
    let mut seq = String::new();
    for (i, hex) in slots.iter().enumerate() {
        seq.push_str(&format!("\x1b]4;{i};{hex}\x1b\\"));
    }
    seq.push_str(&format!("\x1b]10;{}\x1b\\", term.fg.to_hex()));
    seq.push_str(&format!("\x1b]11;{}\x1b\\", term.bg.to_hex()));
    seq.push_str(&format!("\x1b]12;{}\x1b\\", term.accent.to_hex()));
    seq.push_str(&format!("\x1b]708;{}\x1b\\", term.bg.to_hex()));
    seq
}

fn apply_osc_to_ptys(sequences: &str) {
    let uid = unsafe { libc_getuid() };
    let Ok(entries) = fs::read_dir("/dev/pts") else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            if meta.uid() == uid {
                if let Ok(mut file) = OpenOptions::new().write(true).open(&path) {
                    let _ = file.write_all(sequences.as_bytes());
                }
            }
        }
    }
}

unsafe fn libc_getuid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

fn reload_desktop_apps(_wal_dir: &Path, config: Option<&Config>) {
    // Reload kitty config (current-theme.conf) across all running instances via SIGUSR1
    let _ = Command::new("pkill").args(["-SIGUSR1", "-x", "kitty"]).output();

    // Reload waybar CSS if running
    let _ = Command::new("pkill").args(["-SIGUSR2", "waybar"]).output();

    // Reload swaync CSS if running
    let _ = Command::new("swaync-client").arg("-rs").output();

    // Run any user-configured post-apply shell commands
    if let Some(cfg) = config {
        for cmd in &cfg.post_apply_commands {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                let _ = Command::new("sh").args(["-c", trimmed]).spawn();
            }
        }
    }
}

