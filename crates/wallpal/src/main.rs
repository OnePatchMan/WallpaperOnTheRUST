use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use wallpal_core::config::Config;
use wallpal_core::palette_apply::{apply_palette, load_active_palette};
use wallpal_core::palette_extract::{EightColorPalette, Rgb, extract_palette_from_path};

/// Standalone 8-color faithful palette extractor & system theme applier.
#[derive(Debug, Parser)]
#[command(name = "wallpal", version, about = "Extract and apply a faithful 8-color system palette from an image or video")]
struct Cli {
    /// Path to an image or video file
    input: Option<PathBuf>,

    /// Apply B&W (grayscale) filter before extracting the 8-color palette
    #[arg(long)]
    bw: bool,

    /// Only preview extracted colors without updating system theme files
    #[arg(long)]
    dry_run: bool,

    /// Print the currently active 8-color system palette
    #[arg(long)]
    current: bool,

    /// Output palette as JSON
    #[arg(long)]
    json: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    let palette = if cli.current {
        load_active_palette()
    } else if let Some(path) = cli.input.as_deref() {
        let pal = extract_palette_from_path(path, cli.bw)?;
        if !cli.dry_run {
            let cfg = Config::load_or_create().ok();
            apply_palette(&pal, cfg.as_ref())?;
        }
        pal
    } else {
        // Without arguments, print current active palette
        load_active_palette()
    };

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&palette)?);
    } else {
        print_palette_terminal(&palette, !cli.current && !cli.dry_run && cli.input.is_some());
    }

    Ok(())
}

fn print_palette_terminal(p: &EightColorPalette, applied: bool) {
    println!(
        "8-Color Palette ({}){}",
        if p.bw { "B&W" } else { "Color" },
        if applied { " [applied]" } else { "" }
    );
    if !p.wallpaper.is_empty() {
        println!("Source: {}", p.wallpaper);
    }
    println!();
    for (i, hex) in p.colors.iter().enumerate() {
        let rgb = Rgb::from_hex(hex).unwrap_or(Rgb::new(0, 0, 0));
        let role = if hex == &p.background {
            "background"
        } else if hex == &p.foreground {
            "foreground"
        } else if hex == &p.accent {
            "accent"
        } else if hex == &p.surface {
            "surface"
        } else if hex == &p.border {
            "border"
        } else if hex == &p.muted {
            "muted"
        } else {
            ""
        };
        println!(
            "  \x1b[48;2;{};{};{}m      \x1b[0m  color{}  {}  {}",
            rgb.r, rgb.g, rgb.b, i, hex, role
        );
    }
}
