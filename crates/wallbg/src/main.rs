mod mpv_gl;

use crate::mpv_gl::{VideoWidget, WakePipe};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, DrawingArea, Stack, StackTransitionType,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use wallpal_core::config::WallpaperState;
use wallpal_core::media::update_lockscreen_image;
use wallpal_core::palette_extract::{apply_bw_filter, is_video_path, open_image_smart};

#[derive(Debug, Parser)]
#[command(name = "wallbg", version, about = "Native Rust Wayland wallpaper daemon for photos and videos")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the Wayland Layer::Background daemon
    Daemon,
    /// Set a photo or video as the desktop wallpaper (auto-starts daemon if needed)
    Set {
        /// Path to photo or video
        path: PathBuf,
        /// Apply Rec.709 B&W grayscale filter
        #[arg(long)]
        bw: bool,
        /// Target monitor connector (e.g. DP-2) or ALL
        #[arg(long, default_value = "ALL")]
        monitor: String,
    },
    /// Stop the running wallbg daemon
    Stop,
    /// Print current wallpaper state
    Status,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum IpcRequest {
    Set {
        path: PathBuf,
        bw: bool,
        monitor: String,
    },
    Stop,
    Ping,
}

struct ImageCanvasState {
    prev: Option<cairo::ImageSurface>,
    curr: Option<cairo::ImageSurface>,
    fade_alpha: f64,
    fade_start: Option<Instant>,
}

impl ImageCanvasState {
    fn new() -> Self {
        Self {
            prev: None,
            curr: None,
            fade_alpha: 1.0,
            fade_start: None,
        }
    }

    fn set_surface(&mut self, surf: cairo::ImageSurface) {
        if let Some(old) = self.curr.take() {
            self.prev = Some(old);
            self.fade_alpha = 0.0;
            self.fade_start = Some(Instant::now());
        } else {
            self.prev = None;
            self.fade_alpha = 1.0;
            self.fade_start = None;
        }
        self.curr = Some(surf);
    }

    fn tick(&mut self) -> bool {
        let Some(start) = self.fade_start else {
            return false;
        };
        let t = (start.elapsed().as_secs_f64() / 0.45).clamp(0.0, 1.0);
        // Smoothstep ease
        self.fade_alpha = t * t * (3.0 - 2.0 * t);
        if t >= 1.0 {
            self.fade_start = None;
            self.prev = None;
            self.fade_alpha = 1.0;
        }
        true
    }

    fn draw(&self, cr: &cairo::Context, width: f64, height: f64) {
        cr.set_source_rgb(0.0, 0.0, 0.0);
        let _ = cr.paint();

        if let Some(prev) = &self.prev {
            paint_cover(cr, prev, width, height, 1.0);
        }
        if let Some(curr) = &self.curr {
            paint_cover(cr, curr, width, height, self.fade_alpha);
        }
    }
}

fn paint_cover(cr: &cairo::Context, surf: &cairo::ImageSurface, w: f64, h: f64, alpha: f64) {
    let iw = surf.width() as f64;
    let ih = surf.height() as f64;
    if iw <= 0.0 || ih <= 0.0 || alpha <= 0.0 {
        return;
    }
    let scale = (w / iw).max(h / ih);
    let draw_w = iw * scale;
    let draw_h = ih * scale;
    let ox = (w - draw_w) * 0.5;
    let oy = (h - draw_h) * 0.5;

    let _ = cr.save();
    cr.translate(ox, oy);
    cr.scale(scale, scale);
    let _ = cr.set_source_surface(surf, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Bilinear);
    if alpha >= 0.999 {
        let _ = cr.paint();
    } else {
        let _ = cr.paint_with_alpha(alpha);
    }
    let _ = cr.restore();
}

struct MonitorSurface {
    connector: Option<String>,
    window: ApplicationWindow,
    stack: Stack,
    image_area: DrawingArea,
    image_state: Rc<RefCell<ImageCanvasState>>,
    video: VideoWidget,
}

struct DecodedImageMsg {
    seq: u64,
    monitor: String,
    width: i32,
    height: i32,
    bgra: Vec<u8>,
}

pub fn wallbg_socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("wallbg.sock")
}

fn main() -> Result<()> {
    // GTK 4.14+ defaults to GSK Vulkan, which forces slow GL<->Vulkan FBO copies for GLArea.
    // Using the OpenGL GSK renderer keeps GLArea+libmpv zero-copy (~3% CPU on 4K video).
    if std::env::var_os("GSK_RENDERER").is_none() {
        unsafe {
            std::env::set_var("GSK_RENDERER", "gl");
        }
    }

    let cli = Cli::parse();

    match cli.command {
        Commands::Daemon => run_daemon(),
        Commands::Set { path, bw, monitor } => cmd_set(path, bw, monitor),
        Commands::Stop => cmd_stop(),
        Commands::Status => cmd_status(),
    }
}

fn cmd_status() -> Result<()> {
    let state = WallpaperState::load();
    println!("{}", serde_json::to_string_pretty(&state)?);
    Ok(())
}

fn cmd_stop() -> Result<()> {
    let sock = wallbg_socket_path();
    if let Ok(mut stream) = UnixStream::connect(&sock) {
        let line = serde_json::to_string(&IpcRequest::Stop)? + "\n";
        let _ = stream.write_all(line.as_bytes());
    }
    let _ = fs::remove_file(&sock);
    Ok(())
}

fn ensure_daemon_running() -> Result<()> {
    let sock = wallbg_socket_path();
    if let Ok(mut stream) = UnixStream::connect(&sock) {
        let ping = serde_json::to_string(&IpcRequest::Ping)? + "\n";
        if stream.write_all(ping.as_bytes()).is_ok() {
            return Ok(());
        }
    }

    let _ = fs::remove_file(&sock);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wallbg"));
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        unsafe extern "C" {
            fn setsid() -> i32;
        }
        cmd.pre_exec(|| {
            setsid();
            Ok(())
        });
    }
    cmd.spawn().context("Failed to spawn wallbg daemon")?;

    for _ in 0..50 {
        thread::sleep(Duration::from_millis(40));
        if UnixStream::connect(&sock).is_ok() {
            return Ok(());
        }
    }
    bail!("Timed out waiting for wallbg daemon socket at {}", sock.display());
}

fn cmd_set(path: PathBuf, bw: bool, monitor: String) -> Result<()> {
    let abs = fs::canonicalize(&path).unwrap_or(path);
    if !abs.exists() {
        bail!("Wallpaper file not found: {}", abs.display());
    }
    ensure_daemon_running()?;

    let sock = wallbg_socket_path();
    let mut stream = UnixStream::connect(&sock)
        .with_context(|| format!("Failed to connect to {}", sock.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;

    let req = IpcRequest::Set {
        path: abs.clone(),
        bw,
        monitor,
    };
    let payload = serde_json::to_string(&req)? + "\n";
    stream.write_all(payload.as_bytes())?;

    let mut resp = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut resp)?;
    let trimmed = resp.trim();
    if trimmed == "ok" {
        let state = WallpaperState {
            current_path: Some(abs.clone()),
            bw,
            is_video: is_video_path(&abs),
        };
        let _ = state.save();
        Ok(())
    } else if trimmed.is_empty() {
        bail!("wallbg daemon closed connection unexpectedly")
    } else {
        bail!("wallbg error: {trimmed}")
    }
}

fn run_daemon() -> Result<()> {
    let app = Application::builder()
        .application_id("dev.wallbg.Daemon")
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    app.connect_activate(|app| {
        build_daemon(app);
    });

    app.run_with_args::<&str>(&[]);
    let _ = fs::remove_file(wallbg_socket_path());
    Ok(())
}

fn build_daemon(app: &Application) {
    let display = gdk::Display::default().expect("Wayland display required");
    let monitors_model = display.monitors();
    let surfaces: Rc<RefCell<Vec<MonitorSurface>>> = Rc::new(RefCell::new(Vec::new()));

    let sync_monitors = {
        let app_c = app.clone();
        let model = monitors_model.clone();
        let surfs = Rc::clone(&surfaces);
        Rc::new(move || {
            let mut list = surfs.borrow_mut();
            // Rebuild monitor windows cleanly if monitor count changed
            let count = model.n_items();
            if list.len() == count as usize && count > 0 {
                return;
            }
            for old in list.drain(..) {
                old.video.stop();
                old.window.close();
            }
            if count == 0 {
                list.push(create_monitor_surface(&app_c, None));
            } else {
                for i in 0..count {
                    if let Some(obj) = model.item(i) {
                        if let Ok(mon) = obj.downcast::<gdk::Monitor>() {
                            list.push(create_monitor_surface(&app_c, Some(&mon)));
                        }
                    }
                }
            }
        })
    };
    sync_monitors();

    // Epoll wake pipe for IPC + image decode events (0 wakeups/sec when idle)
    let event_pipe = Arc::new(WakePipe::new().expect("Failed to create wake pipe"));

    // Start IPC socket server
    let (req_tx, req_rx) = mpsc::channel::<(IpcRequest, UnixStream)>();
    let sock_path = wallbg_socket_path();
    let _ = fs::remove_file(&sock_path);
    {
        let pipe_ipc = Arc::clone(&event_pipe);
        thread::spawn(move || {
            let Ok(listener) = UnixListener::bind(&sock_path) else {
                eprintln!("Failed to bind {}", sock_path.display());
                return;
            };
            for conn in listener.incoming() {
                let Ok(stream) = conn else { continue };
                let Ok(clone_stream) = stream.try_clone() else { continue };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    if let Ok(req) = serde_json::from_str::<IpcRequest>(line.trim()) {
                        if req_tx.send((req, clone_stream)).is_ok() {
                            pipe_ipc.notify();
                        }
                    }
                }
            }
        });
    }

    let (img_tx, img_rx) = mpsc::channel::<DecodedImageMsg>();
    let (pause_tx, pause_rx) = mpsc::channel::<bool>();
    let seq_counter = Rc::new(RefCell::new(0u64));

    // Auto-pause video playback when a fullscreen window covers the desktop (zero-CPU Hyprland event socket)
    {
        let pipe_fs = Arc::clone(&event_pipe);
        thread::spawn(move || {
            let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") else {
                return;
            };
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into());
            let sock2 = PathBuf::from(runtime)
                .join("hypr")
                .join(sig)
                .join(".socket2.sock");
            let Ok(stream) = UnixStream::connect(&sock2) else {
                return;
            };
            let reader = BufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(rest) = line.strip_prefix("fullscreen>>") {
                    let paused = rest.trim() == "1";
                    if pause_tx.send(paused).is_ok() {
                        pipe_fs.notify();
                    }
                } else if line.starts_with("workspace>>") || line.starts_with("focusedmon>>") {
                    if pause_tx.send(false).is_ok() {
                        pipe_fs.notify();
                    }
                }
            }
        });
    }

    let apply_request = {
        let surfs = Rc::clone(&surfaces);
        let seq_rc = Rc::clone(&seq_counter);
        let tx = img_tx.clone();
        let pipe_img = Arc::clone(&event_pipe);
        Rc::new(move |path: PathBuf, bw: bool, monitor: String| {
            let lock_path = path.clone();
            thread::spawn(move || {
                let _ = update_lockscreen_image(&lock_path, bw);
            });

            let is_vid = is_video_path(&path);
            if is_vid {
                for s in surfs.borrow().iter() {
                    if monitor_matches(s.connector.as_deref(), &monitor) {
                        s.stack.set_visible_child_name("video");
                        s.video.play(&path, bw);
                    }
                }
            } else {
                let seq = {
                    let mut g = seq_rc.borrow_mut();
                    *g += 1;
                    *g
                };
                let tx_c = tx.clone();
                let path_c = path.clone();
                let mon_c = monitor.clone();
                let pipe_c = Arc::clone(&pipe_img);
                thread::spawn(move || {
                    if let Ok((w, h, bgra)) = decode_image_bgra(&path_c, bw) {
                        if tx_c
                            .send(DecodedImageMsg {
                                seq,
                                monitor: mon_c,
                                width: w,
                                height: h,
                                bgra,
                            })
                            .is_ok()
                        {
                            pipe_c.notify();
                        }
                    }
                });
            }
        })
    };

    // Restore last wallpaper on daemon startup
    let prev_state = WallpaperState::load();
    if let Some(p) = prev_state.current_path {
        if p.exists() {
            apply_request(p, prev_state.bw, "ALL".to_string());
        }
    }

    // Monitor hotplug listener
    {
        let sync = Rc::clone(&sync_monitors);
        monitors_model.connect_items_changed(move |_, _, _, _| {
            sync();
        });
    }

    // Event-driven IPC & image decode dispatch (0% CPU when idle)
    let app_c = app.clone();
    let pipe_c = Arc::clone(&event_pipe);
    glib::unix_fd_add_local(event_pipe.read_fd, glib::IOCondition::IN, move |_fd, _cond| {
        pipe_c.drain();

        while let Ok((req, mut stream)) = req_rx.try_recv() {
            match req {
                IpcRequest::Ping => {
                    let _ = stream.write_all(b"ok\n");
                }
                IpcRequest::Stop => {
                    let _ = stream.write_all(b"ok\n");
                    for s in surfaces.borrow().iter() {
                        s.video.stop();
                        s.window.close();
                    }
                    app_c.quit();
                    return glib::ControlFlow::Break;
                }
                IpcRequest::Set { path, bw, monitor } => {
                    if !path.exists() {
                        let _ = stream.write_all(b"file not found\n");
                        continue;
                    }
                    apply_request(path, bw, monitor);
                    let _ = stream.write_all(b"ok\n");
                }
            }
        }

        while let Ok(paused) = pause_rx.try_recv() {
            for s in surfaces.borrow().iter() {
                if s.stack.visible_child_name().as_deref() == Some("video") {
                    s.video.set_paused(paused);
                }
            }
        }

        while let Ok(msg) = img_rx.try_recv() {
            if msg.seq != *seq_counter.borrow() {
                continue;
            }
            if let Some(surf) = make_cairo_surface(msg.width, msg.height, msg.bgra) {
                for s in surfaces.borrow().iter() {
                    if monitor_matches(s.connector.as_deref(), &msg.monitor) {
                        s.video.stop();
                        s.image_state.borrow_mut().set_surface(surf.clone());
                        s.stack.set_visible_child_name("image");
                        s.image_area.queue_draw();
                        if s.image_state.borrow().fade_start.is_some() {
                            let st = Rc::clone(&s.image_state);
                            s.image_area.add_tick_callback(move |da, _clock| {
                                if st.borrow_mut().tick() {
                                    da.queue_draw();
                                    glib::ControlFlow::Continue
                                } else {
                                    glib::ControlFlow::Break
                                }
                            });
                        }
                    }
                }
            }
        }

        glib::ControlFlow::Continue
    });
}

fn create_monitor_surface(app: &Application, monitor: Option<&gdk::Monitor>) -> MonitorSurface {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("wallbg")
        .decorated(false)
        .build();

    if gtk4_layer_shell::is_supported() {
        window.init_layer_shell();
        window.set_layer(Layer::Background);
        window.set_namespace(Some("wallbg"));
        if let Some(mon) = monitor {
            window.set_monitor(Some(mon));
        }
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);
    }

    let stack = Stack::new();
    stack.set_transition_type(StackTransitionType::Crossfade);
    stack.set_transition_duration(450);
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let image_state = Rc::new(RefCell::new(ImageCanvasState::new()));
    let image_area = DrawingArea::new();
    image_area.set_hexpand(true);
    image_area.set_vexpand(true);
    {
        let st = Rc::clone(&image_state);
        image_area.set_draw_func(move |_da, cr, w, h| {
            st.borrow().draw(cr, w as f64, h as f64);
        });
    }

    let video = VideoWidget::new();

    stack.add_named(&image_area, Some("image"));
    stack.add_named(&video.gl_area, Some("video"));
    stack.set_visible_child_name("image");

    window.set_child(Some(&stack));
    window.present();

    let connector = monitor.and_then(|m| m.connector()).map(|s| s.to_string());
    MonitorSurface {
        connector,
        window,
        stack,
        image_area,
        image_state,
        video,
    }
}

fn monitor_matches(connector: Option<&str>, target: &str) -> bool {
    if target.is_empty() || target.eq_ignore_ascii_case("ALL") || target == "*" {
        return true;
    }
    match connector {
        Some(c) => c.eq_ignore_ascii_case(target),
        None => true,
    }
}

fn decode_image_bgra(path: &Path, bw: bool) -> Result<(i32, i32, Vec<u8>)> {
    let mut img = open_image_smart(path)?;
    if img.width() > 3840 || img.height() > 2160 {
        img = img.resize(3840, 2160, FilterType::Lanczos3);
    }
    if bw {
        img = apply_bw_filter(&img);
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    for px in raw.chunks_exact_mut(4) {
        px.swap(0, 2); // RGBA -> BGRA for Cairo ARgb32
    }
    Ok((w as i32, h as i32, raw))
}

fn make_cairo_surface(width: i32, height: i32, data: Vec<u8>) -> Option<cairo::ImageSurface> {
    let stride = cairo::Format::ARgb32.stride_for_width(width as u32).ok()?;
    cairo::ImageSurface::create_for_data(data, cairo::Format::ARgb32, width, height, stride).ok()
}

