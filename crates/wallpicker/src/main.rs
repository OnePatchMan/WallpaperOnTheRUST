mod carousel;
mod ipc;
mod settings;
mod theme;

use crate::carousel::CarouselState;
use crate::settings::SettingsOverlay;
use crate::theme::ThemeColors;
use clap::Parser;
use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, DrawingArea,
    EventControllerKey, EventControllerScroll, EventControllerScrollFlags, GestureClick, Label,
    Orientation, Overlay, Switch,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wallpal_core::config::{Config, WallpaperState};
use wallpal_core::media::{MediaItem, MediaKind, apply_wallpaper, ensure_thumbnail, scan_folders};
use wallpal_core::palette_apply::{apply_palette, load_active_palette};
use wallpal_core::palette_extract::{EightColorPalette, Rgb, extract_palette_from_path};

#[derive(Debug, Parser)]
#[command(name = "wallpicker", version, about = "Slanted carousel wallpaper & video picker for Hyprland")]
struct Cli {
    /// Action: open or toggle (default: toggle existing instance or open)
    #[arg(default_value = "toggle")]
    action: String,
}

struct PreviewPaletteMsg {
    seq: u64,
    key: (PathBuf, bool),
    palette: EightColorPalette,
}

struct ApplyResultMsg {
    palette: Option<EightColorPalette>,
    error: Option<String>,
    close_after: bool,
}

fn main() {
    let cli = Cli::parse();

    if cli.action == "toggle" || cli.action == "close" {
        if ipc::try_toggle_existing() {
            return;
        }
        if cli.action == "close" {
            return;
        }
    }

    let app = Application::builder()
        .application_id("dev.wallpicker.App")
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    app.connect_activate(|app| {
        build_ui(app);
    });

    app.run_with_args::<&str>(&[]);
    ipc::cleanup_ipc_socket();
}

fn build_ui(app: &Application) {
    let config = Rc::new(RefCell::new(Config::load_or_create().unwrap_or_default()));
    let state = WallpaperState::load();
    let active_palette = Rc::new(RefCell::new(load_active_palette()));
    let theme = ThemeColors::from_palette(active_palette.borrow().clone());

    let css_provider = CssProvider::new();
    theme.apply_to_display(&css_provider);

    let items = scan_folders(&config.borrow());
    let initial_idx = state
        .current_path
        .as_ref()
        .and_then(|cur| items.iter().position(|it| &it.path == cur))
        .unwrap_or(0);
    let initial_bw = state.bw || config.borrow().bw_default;

    let carousel = Rc::new(RefCell::new(CarouselState::new(
        items,
        initial_idx,
        initial_bw,
        config.borrow().live_video_preview,
        theme,
    )));

    let window = ApplicationWindow::builder()
        .application(app)
        .title("wallpicker")
        .decorated(false)
        .build();
    window.add_css_class("wallpicker-window");

    let band_height = detect_band_height();
    window.set_default_size(-1, band_height);

    if gtk4_layer_shell::is_supported() {
        window.init_layer_shell();
        window.set_layer(Layer::Top);
        window.set_namespace(Some("wallpicker"));
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::Exclusive);
    } else {
        window.set_default_size(1440, band_height);
    }

    let overlay = Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);

    // Base canvas: slanted parallelogram carousel
    let drawing_area = DrawingArea::new();
    drawing_area.set_hexpand(true);
    drawing_area.set_vexpand(true);
    {
        let car = Rc::clone(&carousel);
        drawing_area.set_draw_func(move |_area, cr, w, h| {
            car.borrow_mut().draw(cr, w as f64, h as f64);
        });
    }
    overlay.set_child(Some(&drawing_area));

    // Top Floating Pill (matches "Use Wallpaper Filters" pill in screenshot)
    let top_pill = GtkBox::new(Orientation::Horizontal, 12);
    top_pill.add_css_class("top-pill");
    top_pill.set_halign(Align::Center);
    top_pill.set_valign(Align::Start);
    top_pill.set_margin_top(170);

    let filter_icon = Label::new(Some("◐"));
    filter_icon.add_css_class("pill-label");
    let filter_title = Label::new(Some("ЧБ фильтр"));
    filter_title.add_css_class("pill-label");
    let bw_switch = Switch::new();
    bw_switch.set_active(initial_bw);
    bw_switch.set_valign(Align::Center);

    top_pill.append(&filter_icon);
    top_pill.append(&filter_title);
    top_pill.append(&bw_switch);
    overlay.add_overlay(&top_pill);

    // Bottom Floating Filter & Action Dock (overlaps bottom of center card)
    let bottom_dock = GtkBox::new(Orientation::Horizontal, 14);
    bottom_dock.add_css_class("bottom-dock");
    bottom_dock.set_halign(Align::Center);
    bottom_dock.set_valign(Align::End);
    bottom_dock.set_margin_bottom(175);

    // Filter preview card 1: Normal
    let (normal_btn, normal_preview) = make_filter_card("Оригинал");
    // Filter preview card 2: B&W
    let (bw_btn, bw_preview) = make_filter_card("ЧБ (Noir)");
    if initial_bw {
        bw_btn.add_css_class("selected");
    } else {
        normal_btn.add_css_class("selected");
    }

    // 8-color live preview dots (shows exact 8 colors extracted for current selection + filter)
    let preview_palette_box = GtkBox::new(Orientation::Vertical, 4);
    preview_palette_box.set_valign(Align::Center);
    let preview_pal_title = Label::new(Some("Палитра (8 цв.)"));
    preview_pal_title.add_css_class("muted-label");
    preview_pal_title.set_halign(Align::Start);

    let preview_dots_row = GtkBox::new(Orientation::Horizontal, 5);
    preview_palette_box.append(&preview_pal_title);
    preview_palette_box.append(&preview_dots_row);

    // Apply & Back buttons stacked vertically just like screenshot
    let btns_col = GtkBox::new(Orientation::Vertical, 6);
    btns_col.set_valign(Align::Center);
    let apply_btn = Button::with_label("Применить");
    apply_btn.add_css_class("action-apply");
    let back_btn = Button::with_label("Закрыть");
    back_btn.add_css_class("action-back");
    btns_col.append(&apply_btn);
    btns_col.append(&back_btn);

    bottom_dock.append(&normal_btn);
    bottom_dock.append(&bw_btn);
    bottom_dock.append(&preview_palette_box);
    bottom_dock.append(&btns_col);
    overlay.add_overlay(&bottom_dock);

    // Bottom-left info & status bar
    let info_bar = GtkBox::new(Orientation::Horizontal, 10);
    info_bar.add_css_class("top-pill");
    info_bar.set_halign(Align::Start);
    info_bar.set_valign(Align::End);
    info_bar.set_margin_start(24);
    info_bar.set_margin_bottom(10);

    let info_label = Label::new(Some(""));
    info_label.add_css_class("pill-label");
    let status_label = Label::new(Some(""));
    status_label.add_css_class("muted-label");
    info_bar.append(&info_label);
    info_bar.append(&status_label);
    overlay.add_overlay(&info_bar);

    // Bottom-right hints + Settings icon button
    let right_bar = GtkBox::new(Orientation::Horizontal, 10);
    right_bar.set_halign(Align::End);
    right_bar.set_valign(Align::End);
    right_bar.set_margin_end(24);
    right_bar.set_margin_bottom(10);

    let hints_pill = GtkBox::new(Orientation::Horizontal, 8);
    hints_pill.add_css_class("top-pill");
    let hints_lbl = Label::new(Some("← → выбор · B ЧБ · Enter применить · S настройки · Esc выход"));
    hints_lbl.add_css_class("muted-label");
    hints_pill.append(&hints_lbl);

    let settings_btn = Button::with_label("⚙ Настройки");
    settings_btn.add_css_class("square-icon-btn");

    right_bar.append(&hints_pill);
    right_bar.append(&settings_btn);
    overlay.add_overlay(&right_bar);

    // Channels for background preview palette extraction & wallpaper application
    let (pal_tx, pal_rx) = mpsc::channel::<PreviewPaletteMsg>();
    let (apply_tx, apply_rx) = mpsc::channel::<ApplyResultMsg>();
    let preview_seq = Rc::new(RefCell::new(0u64));
    let preview_palette = Rc::new(RefCell::new(active_palette.borrow().clone()));
    let preview_cache: Rc<RefCell<HashMap<(PathBuf, bool), EightColorPalette>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let pending_palette_job: Rc<RefCell<Option<(Instant, u64, MediaItem, bool)>>> =
        Rc::new(RefCell::new(None));

    let update_preview_dots = {
        let row = preview_dots_row.clone();
        let pal_state = Rc::clone(&active_palette);
        Rc::new(move |pal: &EightColorPalette| {
            while let Some(c) = row.first_child() {
                row.remove(&c);
            }
            let border_hex = pal_state.borrow().border.clone();
            for hex in &pal.colors {
                let dot = GtkBox::new(Orientation::Horizontal, 0);
                dot.set_size_request(18, 18);
                dot.set_tooltip_text(Some(hex));
                let prov = CssProvider::new();
                prov.load_from_string(&format!(
                    "box {{ background-color: {hex}; border-radius: 5px; border: 1px solid {border_hex}; }}"
                ));
                #[allow(deprecated)]
                dot.style_context().add_provider(&prov, gtk4::STYLE_PROVIDER_PRIORITY_USER);
                row.append(&dot);
            }
        })
    };
    update_preview_dots(&active_palette.borrow());

    let schedule_preview_palette = {
        let car = Rc::clone(&carousel);
        let seq_rc = Rc::clone(&preview_seq);
        let cache_rc = Rc::clone(&preview_cache);
        let pending_rc = Rc::clone(&pending_palette_job);
        let prev_pal_rc = Rc::clone(&preview_palette);
        let update_dots = Rc::clone(&update_preview_dots);
        Rc::new(move || {
            let (item_opt, bw) = {
                let g = car.borrow();
                (g.current_item().cloned(), g.bw)
            };
            let Some(item) = item_opt else { return };
            let seq = {
                let mut s = seq_rc.borrow_mut();
                *s += 1;
                *s
            };
            if let Some(cached) = cache_rc.borrow().get(&(item.path.clone(), bw)).cloned() {
                *prev_pal_rc.borrow_mut() = cached.clone();
                update_dots(&cached);
                *pending_rc.borrow_mut() = None;
                return;
            }
            // Debounce by 160ms so rapid scrolling never spawns CPU/ffmpeg spikes
            *pending_rc.borrow_mut() =
                Some((Instant::now() + Duration::from_millis(160), seq, item, bw));
        })
    };

    let refresh_info_and_filter_cards = {
        let car = Rc::clone(&carousel);
        let info_lbl = info_label.clone();
        let normal_p = normal_preview.clone();
        let bw_p = bw_preview.clone();
        let normal_b = normal_btn.clone();
        let bw_b = bw_btn.clone();
        let bw_sw = bw_switch.clone();
        let sched = Rc::clone(&schedule_preview_palette);
        Rc::new(move || {
            let (text, bw) = {
                let g = car.borrow();
                let txt = if let Some(item) = g.current_item() {
                    let kind = match item.kind {
                        MediaKind::Image => "ФОТО",
                        MediaKind::Video => "ВИДЕО",
                    };
                    format!("{}  ·  {}  ·  {} / {}", item.name, kind, g.selected + 1, g.items.len())
                } else {
                    "Нет обоев".to_string()
                };
                (txt, g.bw)
            };
            info_lbl.set_text(&text);

            if bw {
                bw_b.add_css_class("selected");
                normal_b.remove_css_class("selected");
            } else {
                normal_b.add_css_class("selected");
                bw_b.remove_css_class("selected");
            }
            if bw_sw.is_active() != bw {
                bw_sw.set_active(bw);
            }

            normal_p.queue_draw();
            bw_p.queue_draw();
            sched();
        })
    };

    // Draw functions for filter preview mini-cards
    {
        let car = Rc::clone(&carousel);
        normal_preview.set_draw_func(move |_area, cr, w, h| {
            draw_filter_thumb(cr, w as f64, h as f64, &car.borrow(), false);
        });
    }
    {
        let car = Rc::clone(&carousel);
        bw_preview.set_draw_func(move |_area, cr, w, h| {
            draw_filter_thumb(cr, w as f64, h as f64, &car.borrow(), true);
        });
    }

    // Settings overlay
    let settings_overlay_rc: Rc<RefCell<Option<SettingsOverlay>>> = Rc::new(RefCell::new(None));
    {
        let car = Rc::clone(&carousel);
        let cfg_rc = Rc::clone(&config);
        let refresh = Rc::clone(&refresh_info_and_filter_cards);
        let da = drawing_area.clone();
        let status_lbl = status_label.clone();
        let settings_holder = Rc::clone(&settings_overlay_rc);

        let settings = SettingsOverlay::new(
            window.upcast_ref(),
            &config.borrow(),
            &active_palette.borrow(),
            move |new_cfg| {
                if let Err(e) = new_cfg.save() {
                    status_lbl.set_text(&format!("Ошибка сохранения: {e}"));
                } else {
                    status_lbl.set_text("Настройки сохранены ✓");
                }
                let new_items = scan_folders(&new_cfg);
                let live_vid = new_cfg.live_video_preview;
                *cfg_rc.borrow_mut() = new_cfg;
                {
                    let mut g = car.borrow_mut();
                    g.set_live_video_preview(live_vid);
                    g.set_items(new_items, 0);
                }
                if let Some(s) = settings_holder.borrow().as_ref() {
                    s.hide();
                }
                refresh();
                da.queue_draw();
            },
            {
                let settings_holder2 = Rc::clone(&settings_overlay_rc);
                move || {
                    if let Some(s) = settings_holder2.borrow().as_ref() {
                        s.hide();
                    }
                }
            },
        );
        overlay.add_overlay(&settings.root);
        *settings_overlay_rc.borrow_mut() = Some(settings);
    }

    // Apply helper (runs wallpaper + wallpal palette tool in background)
    let trigger_apply = {
        let car = Rc::clone(&carousel);
        let cfg_rc = Rc::clone(&config);
        let status_lbl = status_label.clone();
        let tx = apply_tx.clone();
        Rc::new(move |close_after: bool| {
            let (item_opt, bw) = {
                let g = car.borrow();
                (g.current_item().cloned(), g.bw)
            };
            let Some(item) = item_opt else { return };
            let cfg = cfg_rc.borrow().clone();
            status_lbl.set_text("Применение...");
            let tx_c = tx.clone();

            thread::spawn(move || {
                if let Err(e) = apply_wallpaper(&item, bw, &cfg) {
                    let _ = tx_c.send(ApplyResultMsg {
                        palette: None,
                        error: Some(format!("Ошибка обоев: {e}")),
                        close_after: false,
                    });
                    return;
                }

                let mut new_pal = None;
                if cfg.apply_palette {
                    match apply_via_wallpal_or_core(&item.path, bw, &cfg) {
                        Ok(pal) => new_pal = Some(pal),
                        Err(e) => {
                            let _ = tx_c.send(ApplyResultMsg {
                                palette: None,
                                error: Some(format!("Обои применены, ошибка палитры: {e}")),
                                close_after,
                            });
                            return;
                        }
                    }
                }

                let _ = tx_c.send(ApplyResultMsg {
                    palette: new_pal,
                    error: None,
                    close_after,
                });
            });
        })
    };

    // Helper to switch B&W filter
    let set_bw_mode = {
        let car = Rc::clone(&carousel);
        let refresh = Rc::clone(&refresh_info_and_filter_cards);
        let da = drawing_area.clone();
        Rc::new(move |enabled: bool| {
            {
                let mut g = car.borrow_mut();
                if g.bw == enabled {
                    return;
                }
                g.bw = enabled;
            }
            refresh();
            da.queue_draw();
        })
    };

    {
        let set_bw = Rc::clone(&set_bw_mode);
        bw_switch.connect_state_set(move |_sw, state| {
            set_bw(state);
            glib::Propagation::Proceed
        });
    }
    {
        let set_bw = Rc::clone(&set_bw_mode);
        normal_btn.connect_clicked(move |_| set_bw(false));
    }
    {
        let set_bw = Rc::clone(&set_bw_mode);
        bw_btn.connect_clicked(move |_| set_bw(true));
    }
    {
        let apply = Rc::clone(&trigger_apply);
        apply_btn.connect_clicked(move |_| apply(false));
    }
    {
        let win = window.clone();
        let car = Rc::clone(&carousel);
        back_btn.connect_clicked(move |_| {
            car.borrow_mut().stop_video();
            win.close();
        });
    }
    {
        let settings_holder = Rc::clone(&settings_overlay_rc);
        let cfg_rc = Rc::clone(&config);
        let pal_rc = Rc::clone(&active_palette);
        settings_btn.connect_clicked(move |_| {
            if let Some(s) = settings_holder.borrow().as_ref() {
                if s.is_visible() {
                    s.hide();
                } else {
                    s.sync_from_config(&cfg_rc.borrow());
                    s.update_palette_swatches(&pal_rc.borrow());
                    s.show();
                }
            }
        });
    }

    // Click on carousel cards (or backdrop)
    {
        let car = Rc::clone(&carousel);
        let refresh = Rc::clone(&refresh_info_and_filter_cards);
        let da = drawing_area.clone();
        let win = window.clone();
        let apply = Rc::clone(&trigger_apply);
        let settings_holder = Rc::clone(&settings_overlay_rc);
        let click = GestureClick::new();
        click.connect_pressed(move |_g, n_press, x, y| {
            if let Some(s) = settings_holder.borrow().as_ref() {
                if s.is_visible() {
                    return;
                }
            }
            let hit = car.borrow().hit_test(x, y);
            if let Some(idx) = hit {
                let was_selected = car.borrow().selected == idx;
                if was_selected && n_press >= 2 {
                    apply(true);
                } else if !was_selected {
                    car.borrow_mut().select(idx);
                    refresh();
                    da.queue_draw();
                }
            } else {
                // Click outside cards closes overlay
                car.borrow_mut().stop_video();
                win.close();
            }
        });
        drawing_area.add_controller(click);
    }

    // Scroll wheel navigation
    {
        let car = Rc::clone(&carousel);
        let refresh = Rc::clone(&refresh_info_and_filter_cards);
        let da = drawing_area.clone();
        let settings_holder = Rc::clone(&settings_overlay_rc);
        let scroll = EventControllerScroll::new(EventControllerScrollFlags::BOTH_AXES);
        scroll.connect_scroll(move |_ctrl, dx, dy| {
            if let Some(s) = settings_holder.borrow().as_ref() {
                if s.is_visible() {
                    return glib::Propagation::Proceed;
                }
            }
            let delta = if dy.abs() > dx.abs() { dy } else { dx };
            if delta > 0.1 {
                car.borrow_mut().step(1);
                refresh();
                da.queue_draw();
            } else if delta < -0.1 {
                car.borrow_mut().step(-1);
                refresh();
                da.queue_draw();
            }
            glib::Propagation::Stop
        });
        drawing_area.add_controller(scroll);
    }

    // Keyboard navigation
    {
        let car = Rc::clone(&carousel);
        let refresh = Rc::clone(&refresh_info_and_filter_cards);
        let da = drawing_area.clone();
        let win = window.clone();
        let apply = Rc::clone(&trigger_apply);
        let set_bw = Rc::clone(&set_bw_mode);
        let settings_holder = Rc::clone(&settings_overlay_rc);
        let cfg_rc = Rc::clone(&config);
        let pal_rc = Rc::clone(&active_palette);

        let key_ctrl = EventControllerKey::new();
        key_ctrl.connect_key_pressed(move |_ctrl, key, _code, _mods| {
            let settings_open = settings_holder
                .borrow()
                .as_ref()
                .map(|s| s.is_visible())
                .unwrap_or(false);

            if settings_open {
                if key == gdk::Key::Escape {
                    if let Some(s) = settings_holder.borrow().as_ref() {
                        s.hide();
                    }
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            match key {
                gdk::Key::Escape | gdk::Key::q => {
                    car.borrow_mut().stop_video();
                    win.close();
                    glib::Propagation::Stop
                }
                gdk::Key::Left | gdk::Key::a | gdk::Key::h => {
                    car.borrow_mut().step(-1);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::Right | gdk::Key::d | gdk::Key::l => {
                    car.borrow_mut().step(1);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::Page_Up => {
                    car.borrow_mut().step(-5);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::Page_Down => {
                    car.borrow_mut().step(5);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::Home => {
                    car.borrow_mut().select(0);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::End => {
                    let last = car.borrow().items.len().saturating_sub(1);
                    car.borrow_mut().select(last);
                    refresh();
                    da.queue_draw();
                    glib::Propagation::Stop
                }
                gdk::Key::b | gdk::Key::f => {
                    let next_bw = !car.borrow().bw;
                    set_bw(next_bw);
                    glib::Propagation::Stop
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    apply(true);
                    glib::Propagation::Stop
                }
                gdk::Key::space => {
                    apply(false);
                    glib::Propagation::Stop
                }
                gdk::Key::s => {
                    if let Some(s) = settings_holder.borrow().as_ref() {
                        s.sync_from_config(&cfg_rc.borrow());
                        s.update_palette_swatches(&pal_rc.borrow());
                        s.show();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        window.add_controller(key_ctrl);
    }

    // Native Wayland VSync frame-clock animation (runs at monitor refresh rate, e.g. 200Hz)
    let last_frame_us = Rc::new(RefCell::new(None::<i64>));
    let last_alloc_h = Rc::new(RefCell::new(0i32));
    {
        let car = Rc::clone(&carousel);
        let top_p = top_pill.clone();
        let bot_d = bottom_dock.clone();
        let normal_p = normal_preview.clone();
        let bw_p = bw_preview.clone();
        let last_us = Rc::clone(&last_frame_us);
        let alloc_h_rc = Rc::clone(&last_alloc_h);

        drawing_area.add_tick_callback(move |da, clock| {
            let alloc_h = da.height();
            if alloc_h > 100 && *alloc_h_rc.borrow() != alloc_h {
                *alloc_h_rc.borrow_mut() = alloc_h;
                let h = alloc_h as f64;
                let card_h = (h * 0.66).clamp(260.0, 680.0);
                let top_y = (h - card_h) * 0.45;
                let bottom_y = top_y + card_h;
                top_p.set_margin_top((top_y - 52.0).max(12.0) as i32);
                bot_d.set_margin_bottom((h - bottom_y - 26.0).max(58.0) as i32);
            }

            let frame_us = clock.frame_time();
            let dt = {
                let mut prev = last_us.borrow_mut();
                let dt = prev
                    .map(|p| ((frame_us - p) as f64 / 1_000_000.0).clamp(0.001, 0.033))
                    .unwrap_or(0.008);
                *prev = Some(frame_us);
                dt
            };

            let had_center_thumb = {
                let g = car.borrow();
                g.thumbs.contains_key(&g.selected)
            };

            if car.borrow_mut().tick(dt) {
                da.queue_draw();
                let has_center_thumb = {
                    let g = car.borrow();
                    g.thumbs.contains_key(&g.selected)
                };
                if !had_center_thumb && has_center_thumb {
                    normal_p.queue_draw();
                    bw_p.queue_draw();
                }
            }

            glib::ControlFlow::Continue
        });
    }

    // Lightweight background poll for IPC toggle, debounced palette preview, and apply results
    let ipc_rx = ipc::start_ipc_listener();
    {
        let car = Rc::clone(&carousel);
        let da = drawing_area.clone();
        let win = window.clone();
        let seq_rc = Rc::clone(&preview_seq);
        let prev_pal_rc = Rc::clone(&preview_palette);
        let act_pal_rc = Rc::clone(&active_palette);
        let cache_rc = Rc::clone(&preview_cache);
        let pending_rc = Rc::clone(&pending_palette_job);
        let pal_tx_c = pal_tx.clone();
        let update_dots = Rc::clone(&update_preview_dots);
        let css_prov = css_provider.clone();
        let status_lbl = status_label.clone();
        let settings_holder = Rc::clone(&settings_overlay_rc);

        glib::timeout_add_local(Duration::from_millis(40), move || {
            if !win.is_visible() {
                car.borrow_mut().stop_video();
                return glib::ControlFlow::Break;
            }

            // Check IPC toggle/close command from Hyprland keybind
            while let Ok(cmd) = ipc_rx.try_recv() {
                if cmd == "toggle" || cmd == "close" {
                    car.borrow_mut().stop_video();
                    win.close();
                    return glib::ControlFlow::Break;
                }
            }

            // Fire debounced palette preview extraction using cached thumbnail (instant, no 4K decode spike)
            let due_job = {
                let mut guard = pending_rc.borrow_mut();
                if let Some((due, _, _, _)) = guard.as_ref() {
                    if Instant::now() >= *due {
                        guard.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((_, seq, item, bw)) = due_job {
                let tx_c = pal_tx_c.clone();
                thread::spawn(move || {
                    let sample_path = ensure_thumbnail(&item).unwrap_or_else(|_| item.path.clone());
                    if let Ok(mut pal) = extract_palette_from_path(&sample_path, bw) {
                        pal.wallpaper = item.path.to_string_lossy().to_string();
                        let _ = tx_c.send(PreviewPaletteMsg {
                            seq,
                            key: (item.path, bw),
                            palette: pal,
                        });
                    }
                });
            }

            // Update 8-color preview dots from background extractor
            while let Ok(msg) = pal_rx.try_recv() {
                cache_rc.borrow_mut().insert(msg.key, msg.palette.clone());
                if msg.seq == *seq_rc.borrow() {
                    *prev_pal_rc.borrow_mut() = msg.palette.clone();
                    update_dots(&msg.palette);
                }
            }

            // Handle wallpaper/palette apply completion and re-theme UI live!
            while let Ok(res) = apply_rx.try_recv() {
                if let Some(pal) = res.palette {
                    *act_pal_rc.borrow_mut() = pal.clone();
                    let new_theme = ThemeColors::from_palette(pal.clone());
                    new_theme.apply_to_display(&css_prov);
                    car.borrow_mut().theme = new_theme;
                    if let Some(s) = settings_holder.borrow().as_ref() {
                        s.update_palette_swatches(&pal);
                    }
                    update_dots(&prev_pal_rc.borrow());
                    da.queue_draw();
                }
                if let Some(err) = res.error {
                    status_lbl.set_text(&err);
                } else {
                    status_lbl.set_text("Применено ✓");
                }
                if res.close_after {
                    car.borrow_mut().stop_video();
                    win.close();
                    return glib::ControlFlow::Break;
                }
            }

            glib::ControlFlow::Continue
        });
    }

    refresh_info_and_filter_cards();

    window.set_child(Some(&overlay));
    window.connect_close_request({
        let car = Rc::clone(&carousel);
        move |_| {
            car.borrow_mut().stop_video();
            glib::Propagation::Proceed
        }
    });
    window.present();
}

fn make_filter_card(caption: &str) -> (Button, DrawingArea) {
    let btn = Button::new();
    btn.add_css_class("filter-card");

    let vbox = GtkBox::new(Orientation::Vertical, 4);
    let preview = DrawingArea::new();
    preview.set_content_width(72);
    preview.set_content_height(44);

    let lbl = Label::new(Some(caption));
    lbl.add_css_class("filter-caption");
    lbl.set_halign(Align::Center);

    vbox.append(&preview);
    vbox.append(&lbl);
    btn.set_child(Some(&vbox));
    (btn, preview)
}

fn draw_filter_thumb(cr: &cairo::Context, w: f64, h: f64, car: &CarouselState, bw: bool) {
    let r = 8.0;
    cr.new_sub_path();
    cr.arc(w - r, r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(w - r, h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(r, h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(r, r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
    cr.clip();

    let bg = car.theme.bg;
    cr.set_source_rgb(bg.r as f64 / 255.0, bg.g as f64 / 255.0, bg.b as f64 / 255.0);
    cr.paint().ok();

    if let Some(pair) = car.thumbs.get(&car.selected) {
        let surf = if bw { &pair.bw } else { &pair.color };
        let iw = surf.width() as f64;
        let ih = surf.height() as f64;
        if iw > 0.0 && ih > 0.0 {
            let scale = (w / iw).max(h / ih);
            let ox = (w - iw * scale) * 0.5;
            let oy = (h - ih * scale) * 0.5;
            let _ = cr.save();
            cr.translate(ox, oy);
            cr.scale(scale, scale);
            let _ = cr.set_source_surface(surf, 0.0, 0.0);
            let _ = cr.paint();
            let _ = cr.restore();
        }
    } else {
        let fallback: Rgb = if bw {
            car.theme.fg.to_grayscale()
        } else {
            car.theme.accent
        };
        cr.set_source_rgb(
            fallback.r as f64 / 255.0,
            fallback.g as f64 / 255.0,
            fallback.b as f64 / 255.0,
        );
        let _ = cr.paint();
    }
}

/// Prefer invoking the standalone `wallpal` binary so the palette program handles system theming;
/// fall back to calling `wallpal-core` directly if `wallpal` binary isn't on PATH.
fn apply_via_wallpal_or_core(
    path: &PathBuf,
    bw: bool,
    cfg: &Config,
) -> anyhow::Result<EightColorPalette> {
    let sibling_wallpal = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("wallpal")));

    let bin = sibling_wallpal
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("wallpal"));

    let mut cmd = Command::new(bin);
    cmd.arg(path).arg("--json");
    if bw {
        cmd.arg("--bw");
    }

    if let Ok(output) = cmd.output() {
        if output.status.success() {
            if let Ok(pal) = serde_json::from_slice::<EightColorPalette>(&output.stdout) {
                return Ok(pal);
            }
        }
    }

    let pal = extract_palette_from_path(path, bw)?;
    apply_palette(&pal, Some(cfg))?;
    Ok(pal)
}

fn detect_band_height() -> i32 {
    if let Some(display) = gdk::Display::default() {
        let monitors = display.monitors();
        if let Some(obj) = monitors.item(0) {
            if let Ok(mon) = obj.downcast::<gdk::Monitor>() {
                let h = mon.geometry().height();
                if h > 0 {
                    return ((h as f64) * 0.68).round().clamp(580.0, 960.0) as i32;
                }
            }
        }
    }
    820
}
