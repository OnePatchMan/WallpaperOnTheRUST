use gtk4::CssProvider;
use gtk4::gdk;
use wallpal_core::palette_extract::{EightColorPalette, Rgb};

#[derive(Debug, Clone)]
pub struct ThemeColors {
    #[allow(dead_code)]
    pub palette: EightColorPalette,
    pub bg: Rgb,
    pub surface: Rgb,
    pub border: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub fg: Rgb,
    pub accent_fg: Rgb,
}

impl ThemeColors {
    pub fn from_palette(palette: EightColorPalette) -> Self {
        let bg = palette.bg_rgb().darken_below_palette();
        let surface = palette.surface_rgb();
        let border = palette.border_rgb();
        let muted = palette.muted_rgb();
        let accent = palette.accent_rgb().lift_contrast_against(surface, 4.5);
        let fg = palette.best_text_on(bg).lift_contrast_against(bg, 7.5);
        let accent_fg = palette.best_text_on(accent);
        Self {
            palette,
            bg,
            surface,
            border,
            muted,
            accent,
            fg,
            accent_fg,
        }
    }

    pub fn css(&self) -> String {
        let bg = self.bg;
        let surface = self.surface;
        let border = self.border;
        let muted = self.muted;
        let accent = self.accent;
        let fg = self.fg;
        let accent_fg = self.accent_fg;

        format!(
            r#"
.background,
window,
window.background,
window.csd,
window.wallpicker-window,
window.wallpicker-window.background,
window.wallpicker-window.csd {{
    background: transparent;
    background-color: rgba(0, 0, 0, 0);
    background-image: none;
    box-shadow: none;
    border: none;
    color: {fg_hex};
}}

.top-pill {{
    background-color: {surface_glass};
    border: 1.5px solid {border_glass};
    border-radius: 999px;
    padding: 8px 18px;
    color: {fg_hex};
    box-shadow: 0 8px 28px rgba(0, 0, 0, 0.45);
}}

.bottom-dock {{
    background-color: {surface_glass};
    border: 1.5px solid {border_glass};
    border-radius: 22px;
    padding: 10px 16px;
    color: {fg_hex};
    box-shadow: 0 12px 36px rgba(0, 0, 0, 0.55);
}}

.settings-card {{
    background-color: {bg_solid};
    border: 1.5px solid {accent_glass};
    border-radius: 20px;
    padding: 22px;
    color: {fg_hex};
    box-shadow: 0 20px 60px rgba(0, 0, 0, 0.65);
}}

.settings-backdrop {{
    background-color: transparent;
}}

.pill-label {{
    color: {fg_hex};
    font-weight: 600;
    font-size: 13px;
}}

.muted-label {{
    color: {muted_hex};
    font-size: 12px;
}}

.title-label {{
    color: {fg_hex};
    font-weight: 700;
    font-size: 16px;
}}

.section-label {{
    color: {accent_hex};
    font-weight: 700;
    font-size: 12px;
}}

switch {{
    background-color: {border_glass};
    border: 1px solid {muted_glass};
    border-radius: 999px;
    min-width: 44px;
    min-height: 24px;
}}

switch:checked {{
    background-color: {accent_hex};
    border-color: {accent_hex};
}}

switch slider {{
    background-color: {fg_hex};
    border-radius: 999px;
    min-width: 18px;
    min-height: 18px;
    margin: 2px;
}}

switch:checked slider {{
    background-color: {accent_fg_hex};
}}

button.action-apply {{
    background-color: {accent_hex};
    color: {accent_fg_hex};
    border: 1.5px solid {accent_hex};
    border-radius: 999px;
    padding: 7px 22px;
    font-weight: 700;
    font-size: 13px;
}}

button.action-apply:hover {{
    background-color: {fg_hex};
    color: {bg_hex};
    border-color: {fg_hex};
}}

button.action-back, button.icon-btn {{
    background-color: {bg_glass};
    color: {fg_hex};
    border: 1.5px solid {border_glass};
    border-radius: 999px;
    padding: 7px 18px;
    font-weight: 600;
    font-size: 13px;
}}

button.action-back:hover, button.icon-btn:hover {{
    border-color: {accent_hex};
    background-color: {surface_glass};
}}

button.square-icon-btn {{
    background-color: {surface_glass};
    color: {fg_hex};
    border: 1.5px solid {border_glass};
    border-radius: 12px;
    padding: 8px 12px;
    font-weight: 600;
    font-size: 13px;
}}

button.square-icon-btn:hover {{
    border-color: {accent_hex};
}}

button.filter-card {{
    background-color: {bg_glass};
    color: {fg_hex};
    border: 1.5px solid {border_glass};
    border-radius: 12px;
    padding: 4px;
}}

button.filter-card:hover {{
    border-color: {fg_hex};
}}

button.filter-card.selected {{
    border: 2px solid {accent_hex};
    background-color: {surface_glass};
}}

.filter-caption {{
    color: {fg_hex};
    font-size: 11px;
    font-weight: 600;
}}

.folder-row {{
    background-color: {surface_glass};
    border: 1px solid {border_glass};
    border-radius: 10px;
    padding: 8px 12px;
}}

entry.themed-entry {{
    background-color: {surface_glass};
    color: {fg_hex};
    border: 1px solid {border_glass};
    border-radius: 10px;
    padding: 6px 10px;
    caret-color: {accent_hex};
}}

entry.themed-entry:focus {{
    border-color: {accent_hex};
}}

dropdown > button {{
    background-color: {surface_glass};
    color: {fg_hex};
    border: 1px solid {border_glass};
    border-radius: 10px;
    padding: 6px 12px;
}}

.swatch-chip {{
    border-radius: 6px;
    border: 1px solid {border_glass};
    padding: 4px 8px;
    font-size: 11px;
    font-family: monospace;
}}
"#,
            surface_glass = surface.to_rgba_css(0.90),
            bg_glass = bg.to_rgba_css(0.82),
            bg_solid = bg.to_rgba_css(0.96),
            border_glass = border.to_rgba_css(0.85),
            muted_glass = muted.to_rgba_css(0.65),
            accent_glass = accent.to_rgba_css(0.90),
            bg_hex = bg.to_hex(),
            fg_hex = fg.to_hex(),
            accent_hex = accent.to_hex(),
            accent_fg_hex = accent_fg.to_hex(),
            muted_hex = self.best_readable_muted().to_hex(),
        )
    }

    pub fn best_readable_muted(&self) -> Rgb {
        self.muted.lift_contrast_against(self.surface, 4.2)
    }

    pub fn apply_to_display(&self, provider: &CssProvider) {
        provider.load_from_string(&self.css());
        if let Some(display) = gdk::Display::default() {
            // Must exceed STYLE_PROVIDER_PRIORITY_USER (800) so ~/.config/gtk-4.0/gtk.css
            // (.background { background-color: ... }) cannot paint opaque bars behind the carousel.
            gtk4::style_context_add_provider_for_display(
                &display,
                provider,
                gtk4::STYLE_PROVIDER_PRIORITY_USER + 100,
            );
        }
    }
}

