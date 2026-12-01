use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, DropDown, Entry, FileDialog, Label, Orientation, ScrolledWindow,
    StringList, Switch, Window, gio,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use wallpal_core::config::{Config, expand_tilde};
use wallpal_core::media::detect_hyprland_monitors;
use wallpal_core::palette_extract::EightColorPalette;

pub struct SettingsOverlay {
    pub root: GtkBox,
    folders_list: GtkBox,
    draft_folders: Rc<RefCell<Vec<PathBuf>>>,
    recursive_switch: Switch,
    palette_switch: Switch,
    video_preview_switch: Switch,
    monitor_dropdown: DropDown,
    monitor_options: Rc<RefCell<Vec<String>>>,
    palette_swatches_box: GtkBox,
}

impl SettingsOverlay {
    pub fn new(
        parent_window: &Window,
        initial_config: &Config,
        current_palette: &EightColorPalette,
        on_save: impl Fn(Config) + 'static,
        on_close: impl Fn() + 'static,
    ) -> Self {
        let backdrop = GtkBox::new(Orientation::Vertical, 0);
        backdrop.add_css_class("settings-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_halign(Align::Fill);
        backdrop.set_valign(Align::Fill);
        backdrop.set_visible(false);

        let center_wrap = GtkBox::new(Orientation::Vertical, 0);
        center_wrap.set_hexpand(true);
        center_wrap.set_vexpand(true);
        center_wrap.set_halign(Align::Center);
        center_wrap.set_valign(Align::Center);

        let card = GtkBox::new(Orientation::Vertical, 14);
        card.add_css_class("settings-card");
        card.set_width_request(560);

        // Header
        let header = GtkBox::new(Orientation::Horizontal, 10);
        let title = Label::new(Some("Настройки обоев и палитры"));
        title.add_css_class("title-label");
        title.set_halign(Align::Start);
        title.set_hexpand(true);
        header.append(&title);

        let close_x = Button::with_label("✕");
        close_x.add_css_class("icon-btn");
        header.append(&close_x);
        card.append(&header);

        // Folders section
        let folders_lbl = Label::new(Some("ПАПКИ С ОБОЯМИ (ФОТО И ВИДЕО)"));
        folders_lbl.add_css_class("section-label");
        folders_lbl.set_halign(Align::Start);
        card.append(&folders_lbl);

        let scroll = ScrolledWindow::new();
        scroll.set_min_content_height(130);
        scroll.set_max_content_height(210);
        let folders_list = GtkBox::new(Orientation::Vertical, 6);
        scroll.set_child(Some(&folders_list));
        card.append(&scroll);

        // Add folder row (Entry + Add + Browse)
        let add_row = GtkBox::new(Orientation::Horizontal, 8);
        let path_entry = Entry::new();
        path_entry.set_placeholder_text(Some("~/wallpapers или /путь/к/папке"));
        path_entry.add_css_class("themed-entry");
        path_entry.set_hexpand(true);

        let add_path_btn = Button::with_label("+ Добавить");
        add_path_btn.add_css_class("icon-btn");

        let browse_btn = Button::with_label("Обзор...");
        browse_btn.add_css_class("icon-btn");

        add_row.append(&path_entry);
        add_row.append(&add_path_btn);
        add_row.append(&browse_btn);
        card.append(&add_row);

        // Switches
        let options_lbl = Label::new(Some("ПАРАМЕТРЫ"));
        options_lbl.add_css_class("section-label");
        options_lbl.set_halign(Align::Start);
        card.append(&options_lbl);

        let (recursive_row, recursive_switch) =
            make_switch_row("Искать в подпапках (рекурсивно)", initial_config.recursive);
        let (palette_row, palette_switch) = make_switch_row(
            "Обновлять палитру системы (8 цветов с учётом фильтра)",
            initial_config.apply_palette,
        );
        let (video_row, video_preview_switch) = make_switch_row(
            "Живой превью видео в центральной карточке",
            initial_config.live_video_preview,
        );
        card.append(&recursive_row);
        card.append(&palette_row);
        card.append(&video_row);

        // Monitor selector
        let mon_row = GtkBox::new(Orientation::Horizontal, 10);
        let mon_lbl = Label::new(Some("Монитор Hyprland"));
        mon_lbl.add_css_class("pill-label");
        mon_lbl.set_halign(Align::Start);
        mon_lbl.set_hexpand(true);

        let mut opts = vec!["ALL".to_string()];
        for m in detect_hyprland_monitors() {
            if !opts.contains(&m) {
                opts.push(m);
            }
        }
        if !initial_config.monitor.is_empty() && !opts.contains(&initial_config.monitor) {
            opts.push(initial_config.monitor.clone());
        }
        let str_refs: Vec<&str> = opts.iter().map(|s| s.as_str()).collect();
        let monitor_list = StringList::new(&str_refs);
        let monitor_dropdown = DropDown::new(Some(monitor_list), gtk4::Expression::NONE);
        if let Some(pos) = opts.iter().position(|m| m == &initial_config.monitor) {
            monitor_dropdown.set_selected(pos as u32);
        }
        mon_row.append(&mon_lbl);
        mon_row.append(&monitor_dropdown);
        card.append(&mon_row);

        // Current 8-color palette display
        let pal_lbl = Label::new(Some("ТЕКУЩАЯ СИСТЕМНАЯ ПАЛИТРА (8 ЦВЕТОВ)"));
        pal_lbl.add_css_class("section-label");
        pal_lbl.set_halign(Align::Start);
        card.append(&pal_lbl);

        let palette_swatches_box = GtkBox::new(Orientation::Horizontal, 6);
        palette_swatches_box.set_homogeneous(true);
        card.append(&palette_swatches_box);

        // Action buttons
        let actions = GtkBox::new(Orientation::Horizontal, 10);
        actions.set_halign(Align::End);
        actions.set_margin_top(6);

        let cancel_btn = Button::with_label("Отмена");
        cancel_btn.add_css_class("action-back");

        let save_btn = Button::with_label("Сохранить и обновить");
        save_btn.add_css_class("action-apply");

        actions.append(&cancel_btn);
        actions.append(&save_btn);
        card.append(&actions);

        center_wrap.append(&card);
        backdrop.append(&center_wrap);

        let draft_folders = Rc::new(RefCell::new(initial_config.folders.clone()));
        let monitor_options = Rc::new(RefCell::new(opts));

        let overlay = Self {
            root: backdrop,
            folders_list,
            draft_folders: Rc::clone(&draft_folders),
            recursive_switch,
            palette_switch,
            video_preview_switch,
            monitor_dropdown,
            monitor_options: Rc::clone(&monitor_options),
            palette_swatches_box,
        };
        overlay.rebuild_folder_rows();
        overlay.update_palette_swatches(current_palette);

        // Add typed path
        {
            let list_box = overlay.folders_list.clone();
            let draft = Rc::clone(&draft_folders);
            let entry = path_entry.clone();
            let add_action = Rc::new(move || {
                let raw = entry.text().trim().to_string();
                if raw.is_empty() {
                    return;
                }
                let p = expand_tilde(std::path::Path::new(&raw));
                {
                    let mut guard = draft.borrow_mut();
                    if !guard.contains(&p) {
                        guard.push(p);
                    }
                }
                entry.set_text("");
                populate_folder_rows(&list_box, &draft);
            });
            let add_action_btn = Rc::clone(&add_action);
            add_path_btn.connect_clicked(move |_| add_action_btn());
            path_entry.connect_activate(move |_| add_action());
        }

        // Native folder picker
        {
            let win = parent_window.clone();
            let list_box = overlay.folders_list.clone();
            let draft = Rc::clone(&draft_folders);
            browse_btn.connect_clicked(move |_| {
                let dialog = FileDialog::builder()
                    .title("Выберите папку с обоями")
                    .modal(true)
                    .build();
                let list_box_c = list_box.clone();
                let draft_c = Rc::clone(&draft);
                dialog.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            let mut guard = draft_c.borrow_mut();
                            if !guard.contains(&path) {
                                guard.push(path);
                            }
                            drop(guard);
                            populate_folder_rows(&list_box_c, &draft_c);
                        }
                    }
                });
            });
        }

        // Close / Cancel
        let on_close = Rc::new(on_close);
        {
            let cb = Rc::clone(&on_close);
            close_x.connect_clicked(move |_| cb());
        }
        {
            let cb = Rc::clone(&on_close);
            cancel_btn.connect_clicked(move |_| cb());
        }

        // Save
        {
            let draft = Rc::clone(&draft_folders);
            let rec_sw = overlay.recursive_switch.clone();
            let pal_sw = overlay.palette_switch.clone();
            let vid_sw = overlay.video_preview_switch.clone();
            let mon_dd = overlay.monitor_dropdown.clone();
            let mon_opts = Rc::clone(&monitor_options);
            let base_cfg = initial_config.clone();
            save_btn.connect_clicked(move |_| {
                let mut cfg = Config::load_or_create().unwrap_or_else(|_| base_cfg.clone());
                cfg.folders = draft.borrow().clone();
                cfg.recursive = rec_sw.is_active();
                cfg.apply_palette = pal_sw.is_active();
                cfg.live_video_preview = vid_sw.is_active();
                let sel_idx = mon_dd.selected() as usize;
                let opts_guard = mon_opts.borrow();
                if let Some(m) = opts_guard.get(sel_idx) {
                    cfg.monitor = m.clone();
                }
                on_save(cfg);
            });
        }

        overlay
    }

    pub fn sync_from_config(&self, cfg: &Config) {
        *self.draft_folders.borrow_mut() = cfg.folders.clone();
        self.recursive_switch.set_active(cfg.recursive);
        self.palette_switch.set_active(cfg.apply_palette);
        self.video_preview_switch.set_active(cfg.live_video_preview);
        let opts = self.monitor_options.borrow();
        if let Some(pos) = opts.iter().position(|m| m == &cfg.monitor) {
            self.monitor_dropdown.set_selected(pos as u32);
        }
        self.rebuild_folder_rows();
    }

    pub fn update_palette_swatches(&self, palette: &EightColorPalette) {
        while let Some(child) = self.palette_swatches_box.first_child() {
            self.palette_swatches_box.remove(&child);
        }
        for hex in &palette.colors {
            let chip = Label::new(Some(hex));
            chip.add_css_class("swatch-chip");
            let rgb = wallpal_core::palette_extract::Rgb::from_hex(hex)
                .unwrap_or_else(|_| palette.bg_rgb());
            let txt = palette.best_text_on(rgb).to_hex();
            let css = format!(
                "label.swatch-chip {{ background-color: {hex}; color: {txt}; }}"
            );
            let prov = gtk4::CssProvider::new();
            prov.load_from_string(&css);
            #[allow(deprecated)]
            chip.style_context().add_provider(&prov, gtk4::STYLE_PROVIDER_PRIORITY_USER);
            self.palette_swatches_box.append(&chip);
        }
    }

    pub fn show(&self) {
        self.root.set_visible(true);
    }

    pub fn hide(&self) {
        self.root.set_visible(false);
    }

    pub fn is_visible(&self) -> bool {
        self.root.is_visible()
    }

    fn rebuild_folder_rows(&self) {
        populate_folder_rows(&self.folders_list, &self.draft_folders);
    }
}

fn populate_folder_rows(list_box: &GtkBox, draft: &Rc<RefCell<Vec<PathBuf>>>) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }

    let folders = draft.borrow().clone();
    if folders.is_empty() {
        let empty = Label::new(Some("Список папок пуст. Добавьте хотя бы одну папку."));
        empty.add_css_class("muted-label");
        empty.set_halign(Align::Start);
        list_box.append(&empty);
        return;
    }

    for (idx, path) in folders.iter().enumerate() {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.add_css_class("folder-row");

        let exists = path.is_dir();
        let display = if exists {
            path.display().to_string()
        } else {
            format!("{} (не найдена)", path.display())
        };
        let lbl = Label::new(Some(&display));
        lbl.add_css_class(if exists { "pill-label" } else { "muted-label" });
        lbl.set_halign(Align::Start);
        lbl.set_hexpand(true);
        lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

        let rm_btn = Button::with_label("✕");
        rm_btn.add_css_class("icon-btn");
        let list_c = list_box.clone();
        let draft_c = Rc::clone(draft);
        rm_btn.connect_clicked(move |_| {
            {
                let mut g = draft_c.borrow_mut();
                if idx < g.len() {
                    g.remove(idx);
                }
            }
            populate_folder_rows(&list_c, &draft_c);
        });

        row.append(&lbl);
        row.append(&rm_btn);
        list_box.append(&row);
    }
}

fn make_switch_row(label: &str, active: bool) -> (GtkBox, Switch) {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    let lbl = Label::new(Some(label));
    lbl.add_css_class("pill-label");
    lbl.set_halign(Align::Start);
    lbl.set_hexpand(true);

    let sw = Switch::new();
    sw.set_active(active);
    sw.set_valign(Align::Center);

    row.append(&lbl);
    row.append(&sw);
    (row, sw)
}

