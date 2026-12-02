use gtk4::GLArea;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::os::fd::RawFd;
use std::path::Path;
use std::ptr;
use std::rc::Rc;

const MPV_RENDER_PARAM_INVALID: c_int = 0;
const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
const MPV_RENDER_PARAM_WL_DISPLAY: c_int = 9;
const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
const MPV_RENDER_PARAM_DRM_DISPLAY_V2: c_int = 16;
const MPV_RENDER_UPDATE_FRAME: u64 = 1;

const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const LC_NUMERIC: c_int = 1;
const O_RDONLY: c_int = 0;
const O_NONBLOCK: c_int = 0o4000;
const O_CLOEXEC: c_int = 0o2000000;

#[repr(C)]
struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvRenderContext {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvRenderParam {
    param_type: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct MpvOpenGlInitParams {
    get_proc_address: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct MpvOpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

#[repr(C)]
struct MpvOpenGlDrmParamsV2 {
    fd: c_int,
    crtc_id: c_int,
    connector_id: c_int,
    atomic_request_ptr: *mut c_void,
    render_fd: c_int,
}

type MpvRenderUpdateFn = Option<unsafe extern "C" fn(*mut c_void)>;

unsafe extern "C" {
    fn mpv_create() -> *mut MpvHandle;
    fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
    fn mpv_terminate_destroy(ctx: *mut MpvHandle);
    fn mpv_set_option_string(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
    fn mpv_set_property_string(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
    fn mpv_command(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;

    fn mpv_render_context_create(
        res: *mut *mut MpvRenderContext,
        mpv: *mut MpvHandle,
        params: *mut MpvRenderParam,
    ) -> c_int;
    fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderContext,
        callback: MpvRenderUpdateFn,
        callback_ctx: *mut c_void,
    );
    fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
    fn mpv_render_context_render(ctx: *mut MpvRenderContext, params: *mut MpvRenderParam) -> c_int;
    fn mpv_render_context_free(ctx: *mut MpvRenderContext);

    fn eglGetProcAddress(procname: *const c_char) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn glGetIntegerv(pname: u32, data: *mut c_int);
    fn setlocale(category: c_int, locale: *const c_char) -> *const c_char;
    fn gdk_wayland_display_get_wl_display(display: *mut c_void) -> *mut c_void;

    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn open(pathname: *const c_char, flags: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

pub struct WakePipe {
    pub read_fd: RawFd,
    pub write_fd: RawFd,
}

impl WakePipe {
    pub fn new() -> Option<Self> {
        let mut fds = [-1 as c_int; 2];
        let rc = unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) };
        if rc == 0 {
            Some(Self {
                read_fd: fds[0],
                write_fd: fds[1],
            })
        } else {
            None
        }
    }

    pub fn notify(&self) {
        let b: u8 = 1;
        unsafe {
            let _ = write(self.write_fd, (&raw const b) as *const c_void, 1);
        }
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        unsafe {
            if self.read_fd >= 0 {
                close(self.read_fd);
            }
            if self.write_fd >= 0 {
                close(self.write_fd);
            }
        }
    }
}

unsafe extern "C" fn gl_get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe {
        let p = eglGetProcAddress(name);
        if !p.is_null() {
            return p;
        }
        dlsym(ptr::null_mut(), name)
    }
}

unsafe extern "C" fn on_mpv_render_update(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let write_fd = ctx as isize as c_int;
    let b: u8 = 1;
    unsafe {
        let _ = write(write_fd, (&raw const b) as *const c_void, 1);
    }
}

struct MpvState {
    mpv: *mut MpvHandle,
    render_ctx: *mut MpvRenderContext,
    drm_render_fd: c_int,
    wake_write_fd: c_int,
    gl_realized: bool,
    pending_video: Option<(String, bool)>,
    current_video: Option<String>,
    current_bw: bool,
}

impl MpvState {
    fn new(wake_write_fd: c_int) -> Self {
        Self {
            mpv: ptr::null_mut(),
            render_ctx: ptr::null_mut(),
            drm_render_fd: -1,
            wake_write_fd,
            gl_realized: false,
            pending_video: None,
            current_video: None,
            current_bw: false,
        }
    }

    fn ensure_init(&mut self) -> Result<(), String> {
        if !self.render_ctx.is_null() {
            return Ok(());
        }
        if !self.gl_realized {
            return Err("GLArea not realized".into());
        }
        unsafe {
            setlocale(LC_NUMERIC, c"C".as_ptr());
            let mpv = mpv_create();
            if mpv.is_null() {
                return Err("mpv_create failed".into());
            }

            let opts = [
                ("vo", "libmpv"),
                ("hwdec", "auto-safe"),
                ("loop-file", "inf"),
                ("mute", "yes"),
                ("ao", "null"),
                ("aid", "no"),
                ("sid", "no"),
                ("keepaspect", "yes"),
                ("panscan", "1.0"),
                ("demuxer-max-bytes", "8MiB"),
                ("demuxer-max-back-bytes", "0"),
                ("vd-lavc-threads", "2"),
                ("framedrop", "vo"),
                ("scale", "bilinear"),
                ("cscale", "bilinear"),
                ("dscale", "bilinear"),
                ("dither-depth", "no"),
                ("correct-downscaling", "no"),
                ("terminal", "no"),
                ("msg-level", "all=error"),
            ];
            for (k, v) in opts {
                let ck = CString::new(k).unwrap();
                let cv = CString::new(v).unwrap();
                mpv_set_option_string(mpv, ck.as_ptr(), cv.as_ptr());
            }

            if mpv_initialize(mpv) < 0 {
                mpv_terminate_destroy(mpv);
                return Err("mpv_initialize failed".into());
            }

            let wl_disp = gdk::Display::default()
                .map(|d| gdk_wayland_display_get_wl_display(d.as_ptr() as *mut c_void))
                .unwrap_or(ptr::null_mut());

            // Open DRM render node for zero-copy VAAPI hardware video decoding
            let render_fd = open(c"/dev/dri/renderD128".as_ptr(), O_RDONLY | O_CLOEXEC);
            self.drm_render_fd = render_fd;
            let mut drm_params = MpvOpenGlDrmParamsV2 {
                fd: -1,
                crtc_id: 0,
                connector_id: 0,
                atomic_request_ptr: ptr::null_mut(),
                render_fd,
            };

            let api = CString::new("opengl").unwrap();
            let mut init_params = MpvOpenGlInitParams {
                get_proc_address: Some(gl_get_proc_address),
                get_proc_address_ctx: ptr::null_mut(),
            };
            let mut params = Vec::with_capacity(5);
            params.push(MpvRenderParam {
                param_type: MPV_RENDER_PARAM_API_TYPE,
                data: api.as_ptr() as *mut c_void,
            });
            params.push(MpvRenderParam {
                param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&raw mut init_params) as *mut c_void,
            });
            if !wl_disp.is_null() {
                params.push(MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_WL_DISPLAY,
                    data: wl_disp,
                });
            }
            if render_fd >= 0 {
                params.push(MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_DRM_DISPLAY_V2,
                    data: (&raw mut drm_params) as *mut c_void,
                });
            }
            params.push(MpvRenderParam {
                param_type: MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            });

            let mut render_ctx: *mut MpvRenderContext = ptr::null_mut();
            let rc = mpv_render_context_create(&raw mut render_ctx, mpv, params.as_mut_ptr());
            if rc < 0 || render_ctx.is_null() {
                mpv_terminate_destroy(mpv);
                return Err(format!("mpv_render_context_create failed ({rc})"));
            }

            mpv_render_context_set_update_callback(
                render_ctx,
                Some(on_mpv_render_update),
                self.wake_write_fd as isize as *mut c_void,
            );

            self.mpv = mpv;
            self.render_ctx = render_ctx;
        }
        Ok(())
    }

    fn play(&mut self, path: &str, bw: bool) {
        if !self.gl_realized {
            self.pending_video = Some((path.to_string(), bw));
            return;
        }
        if self.render_ctx.is_null() {
            if let Err(e) = self.ensure_init() {
                eprintln!("wallbg libmpv init error: {e}");
                return;
            }
        }
        unsafe {
            // Use libmpv's GPU color matrix saturation (-100 = pure grayscale) so B&W works
            // instantaneously even with zero-copy VAAPI hardware decoding.
            let sat_val = if bw { c"-100" } else { c"0" };
            mpv_set_property_string(self.mpv, c"saturation".as_ptr(), sat_val.as_ptr());

            let needs_reload = self.current_video.as_deref() != Some(path);
            self.current_video = Some(path.to_string());
            self.current_bw = bw;

            if needs_reload {
                let c_cmd = CString::new("loadfile").unwrap();
                let c_path = CString::new(path).unwrap();
                let c_mode = CString::new("replace").unwrap();
                let args = [c_cmd.as_ptr(), c_path.as_ptr(), c_mode.as_ptr(), ptr::null()];
                mpv_command(self.mpv, args.as_ptr());
            }
        }
    }

    fn poll_update(&self) -> bool {
        if self.render_ctx.is_null() {
            return false;
        }
        let flags = unsafe { mpv_render_context_update(self.render_ctx) };
        (flags & MPV_RENDER_UPDATE_FRAME) != 0
    }

    fn set_paused(&self, paused: bool) {
        if self.mpv.is_null() {
            return;
        }
        let val = if paused { c"yes" } else { c"no" };
        unsafe {
            mpv_set_property_string(self.mpv, c"pause".as_ptr(), val.as_ptr());
        }
    }

    fn render(&self, width: i32, height: i32) {
        if self.render_ctx.is_null() || width <= 0 || height <= 0 {
            return;
        }
        unsafe {
            let mut fbo: c_int = 0;
            glGetIntegerv(GL_FRAMEBUFFER_BINDING, &raw mut fbo);

            let mut opengl_fbo = MpvOpenGlFbo {
                fbo,
                w: width,
                h: height,
                internal_format: 0,
            };
            let mut flip_y: c_int = 1;
            let mut block_timing: c_int = 0;
            let mut params = [
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_OPENGL_FBO,
                    data: (&raw mut opengl_fbo) as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_FLIP_Y,
                    data: (&raw mut flip_y) as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: (&raw mut block_timing) as *mut c_void,
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_INVALID,
                    data: ptr::null_mut(),
                },
            ];
            mpv_render_context_render(self.render_ctx, params.as_mut_ptr());
        }
    }

    fn destroy(&mut self) {
        self.pending_video = None;
        self.current_video = None;
        unsafe {
            if !self.render_ctx.is_null() {
                mpv_render_context_set_update_callback(self.render_ctx, None, ptr::null_mut());
                mpv_render_context_free(self.render_ctx);
                self.render_ctx = ptr::null_mut();
            }
            if !self.mpv.is_null() {
                mpv_terminate_destroy(self.mpv);
                self.mpv = ptr::null_mut();
            }
            if self.drm_render_fd >= 0 {
                close(self.drm_render_fd);
                self.drm_render_fd = -1;
            }
        }
    }
}

impl Drop for MpvState {
    fn drop(&mut self) {
        self.destroy();
    }
}

pub struct VideoWidget {
    pub gl_area: GLArea,
    state: Rc<RefCell<MpvState>>,
    _wake_pipe: Rc<WakePipe>,
}

impl VideoWidget {
    pub fn new() -> Self {
        let gl_area = GLArea::new();
        gl_area.set_hexpand(true);
        gl_area.set_vexpand(true);
        gl_area.set_auto_render(false);

        let pipe = Rc::new(WakePipe::new().expect("Failed to create event pipe"));
        let state = Rc::new(RefCell::new(MpvState::new(pipe.write_fd)));

        {
            let st = Rc::clone(&state);
            gl_area.connect_realize(move |area| {
                area.make_current();
                if let Some(err) = area.error() {
                    eprintln!("GLArea error: {err}");
                    return;
                }
                let pending = {
                    let mut g = st.borrow_mut();
                    g.gl_realized = true;
                    g.pending_video.take()
                };
                if let Some((path, bw)) = pending {
                    st.borrow_mut().play(&path, bw);
                    area.queue_render();
                }
            });
        }

        {
            let st = Rc::clone(&state);
            gl_area.connect_unrealize(move |area| {
                area.make_current();
                let mut g = st.borrow_mut();
                g.gl_realized = false;
                g.destroy();
            });
        }

        {
            let st = Rc::clone(&state);
            gl_area.connect_render(move |area, _ctx| {
                let scale = area.scale_factor().max(1);
                let w = area.width() * scale;
                let h = area.height() * scale;
                st.borrow().render(w, h);
                glib::Propagation::Stop
            });
        }

        // Epoll-driven wakeup: 0% CPU when idle or displaying a static photo!
        {
            let pipe_c = Rc::clone(&pipe);
            let st_c = Rc::clone(&state);
            let area_weak = gl_area.downgrade();
            glib::unix_fd_add_local(pipe.read_fd, glib::IOCondition::IN, move |_fd, _cond| {
                pipe_c.drain();
                if let Some(area) = area_weak.upgrade() {
                    area.make_current();
                    if st_c.borrow().poll_update() {
                        area.queue_render();
                    }
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }

        Self {
            gl_area,
            state,
            _wake_pipe: pipe,
        }
    }

    pub fn play(&self, path: &Path, bw: bool) {
        self.gl_area.make_current();
        self.state
            .borrow_mut()
            .play(&path.to_string_lossy(), bw);
        self.gl_area.queue_render();
    }

    pub fn set_paused(&self, paused: bool) {
        self.state.borrow().set_paused(paused);
    }

    pub fn stop(&self) {
        if self.state.borrow().gl_realized {
            self.gl_area.make_current();
        }
        // Fully tear down libmpv when showing a static photo so RAM and CPU stay near zero
        self.state.borrow_mut().destroy();
    }
}
