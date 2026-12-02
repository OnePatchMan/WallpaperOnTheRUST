use crate::carousel::{CardGeometry, CarouselState};
use crate::theme::ThemeColors;
use gtk4::GLArea;
use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::RawFd;
use std::path::Path;
use std::ptr;
use wallpal_core::media::MediaKind;
use wallpal_core::palette_extract::Rgb;

const MPV_RENDER_PARAM_INVALID: c_int = 0;
const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
const MPV_RENDER_PARAM_WL_DISPLAY: c_int = 9;
const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
const MPV_RENDER_PARAM_DRM_DISPLAY_V2: c_int = 16;
const MPV_RENDER_UPDATE_FRAME: u64 = 1;

const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE0: u32 = 0x84C0;
const GL_RGBA: u32 = 0x1908;
const GL_RGBA8: u32 = 0x8058;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FLOAT: u32 = 0x1406;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_LINEAR: i32 = 0x2601;
const GL_LINEAR_MIPMAP_LINEAR: i32 = 0x2703;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;
const GL_COLOR_BUFFER_BIT: u32 = 0x00004000;
const GL_BLEND: u32 = 0x0BE2;
const GL_ONE: u32 = 1;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
const GL_SCISSOR_TEST: u32 = 0x0C11;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_CULL_FACE: u32 = 0x0B44;
const GL_ARRAY_BUFFER: u32 = 0x8892;
const GL_STATIC_DRAW: u32 = 0x88E4;
const GL_TRIANGLES: u32 = 0x0004;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;

const LC_NUMERIC: c_int = 1;
const O_RDONLY: c_int = 0;
const O_NONBLOCK: c_int = 0o4000;
const O_CLOEXEC: c_int = 0o2000000;

const VIDEO_FBO_W: i32 = 768;
const VIDEO_FBO_H: i32 = 432;
const MAX_GPU_TEXTURES: usize = 160;

#[repr(C)]
struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvRenderContext {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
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
    fn mpv_command_async(
        ctx: *mut MpvHandle,
        reply_userdata: u64,
        args: *const *const c_char,
    ) -> c_int;
    fn mpv_wait_event(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEvent;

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

unsafe fn load_gl_sym<T>(name: &CStr) -> T {
    unsafe {
        let ptr = gl_get_proc_address(ptr::null_mut(), name.as_ptr());
        assert!(!ptr.is_null(), "Missing OpenGL symbol: {:?}", name);
        std::mem::transmute_copy(&ptr)
    }
}

struct GlFns {
    get_integerv: unsafe extern "C" fn(u32, *mut c_int),
    viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
    clear: unsafe extern "C" fn(u32),
    enable: unsafe extern "C" fn(u32),
    disable: unsafe extern "C" fn(u32),
    blend_func: unsafe extern "C" fn(u32, u32),
    gen_textures: unsafe extern "C" fn(i32, *mut u32),
    delete_textures: unsafe extern "C" fn(i32, *const u32),
    bind_texture: unsafe extern "C" fn(u32, u32),
    tex_image_2d: unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
    tex_parameteri: unsafe extern "C" fn(u32, u32, i32),
    generate_mipmap: unsafe extern "C" fn(u32),
    active_texture: unsafe extern "C" fn(u32),
    pixel_storei: unsafe extern "C" fn(u32, i32),
    gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    bind_framebuffer: unsafe extern "C" fn(u32, u32),
    framebuffer_texture_2d: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    check_framebuffer_status: unsafe extern "C" fn(u32) -> u32,
    gen_vertex_arrays: unsafe extern "C" fn(i32, *mut u32),
    delete_vertex_arrays: unsafe extern "C" fn(i32, *const u32),
    bind_vertex_array: unsafe extern "C" fn(u32),
    gen_buffers: unsafe extern "C" fn(i32, *mut u32),
    delete_buffers: unsafe extern "C" fn(i32, *const u32),
    bind_buffer: unsafe extern "C" fn(u32, u32),
    buffer_data: unsafe extern "C" fn(u32, isize, *const c_void, u32),
    vertex_attrib_pointer: unsafe extern "C" fn(u32, i32, u32, u8, i32, *const c_void),
    enable_vertex_attrib_array: unsafe extern "C" fn(u32),
    create_shader: unsafe extern "C" fn(u32) -> u32,
    shader_source: unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32),
    compile_shader: unsafe extern "C" fn(u32),
    get_shaderiv: unsafe extern "C" fn(u32, u32, *mut i32),
    get_shader_info_log: unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
    delete_shader: unsafe extern "C" fn(u32),
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    link_program: unsafe extern "C" fn(u32),
    get_programiv: unsafe extern "C" fn(u32, u32, *mut i32),
    get_program_info_log: unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
    delete_program: unsafe extern "C" fn(u32),
    use_program: unsafe extern "C" fn(u32),
    get_uniform_location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    uniform1i: unsafe extern "C" fn(i32, i32),
    uniform1f: unsafe extern "C" fn(i32, f32),
    uniform2f: unsafe extern "C" fn(i32, f32, f32),
    uniform3f: unsafe extern "C" fn(i32, f32, f32, f32),
    uniform4f: unsafe extern "C" fn(i32, f32, f32, f32, f32),
    draw_arrays: unsafe extern "C" fn(u32, i32, i32),
}

impl GlFns {
    unsafe fn load() -> Self {
        unsafe {
            Self {
                get_integerv: load_gl_sym(c"glGetIntegerv"),
                viewport: load_gl_sym(c"glViewport"),
                clear_color: load_gl_sym(c"glClearColor"),
                clear: load_gl_sym(c"glClear"),
                enable: load_gl_sym(c"glEnable"),
                disable: load_gl_sym(c"glDisable"),
                blend_func: load_gl_sym(c"glBlendFunc"),
                gen_textures: load_gl_sym(c"glGenTextures"),
                delete_textures: load_gl_sym(c"glDeleteTextures"),
                bind_texture: load_gl_sym(c"glBindTexture"),
                tex_image_2d: load_gl_sym(c"glTexImage2D"),
                tex_parameteri: load_gl_sym(c"glTexParameteri"),
                generate_mipmap: load_gl_sym(c"glGenerateMipmap"),
                active_texture: load_gl_sym(c"glActiveTexture"),
                pixel_storei: load_gl_sym(c"glPixelStorei"),
                gen_framebuffers: load_gl_sym(c"glGenFramebuffers"),
                delete_framebuffers: load_gl_sym(c"glDeleteFramebuffers"),
                bind_framebuffer: load_gl_sym(c"glBindFramebuffer"),
                framebuffer_texture_2d: load_gl_sym(c"glFramebufferTexture2D"),
                check_framebuffer_status: load_gl_sym(c"glCheckFramebufferStatus"),
                gen_vertex_arrays: load_gl_sym(c"glGenVertexArrays"),
                delete_vertex_arrays: load_gl_sym(c"glDeleteVertexArrays"),
                bind_vertex_array: load_gl_sym(c"glBindVertexArray"),
                gen_buffers: load_gl_sym(c"glGenBuffers"),
                delete_buffers: load_gl_sym(c"glDeleteBuffers"),
                bind_buffer: load_gl_sym(c"glBindBuffer"),
                buffer_data: load_gl_sym(c"glBufferData"),
                vertex_attrib_pointer: load_gl_sym(c"glVertexAttribPointer"),
                enable_vertex_attrib_array: load_gl_sym(c"glEnableVertexAttribArray"),
                create_shader: load_gl_sym(c"glCreateShader"),
                shader_source: load_gl_sym(c"glShaderSource"),
                compile_shader: load_gl_sym(c"glCompileShader"),
                get_shaderiv: load_gl_sym(c"glGetShaderiv"),
                get_shader_info_log: load_gl_sym(c"glGetShaderInfoLog"),
                delete_shader: load_gl_sym(c"glDeleteShader"),
                create_program: load_gl_sym(c"glCreateProgram"),
                attach_shader: load_gl_sym(c"glAttachShader"),
                link_program: load_gl_sym(c"glLinkProgram"),
                get_programiv: load_gl_sym(c"glGetProgramiv"),
                get_program_info_log: load_gl_sym(c"glGetProgramInfoLog"),
                delete_program: load_gl_sym(c"glDeleteProgram"),
                use_program: load_gl_sym(c"glUseProgram"),
                get_uniform_location: load_gl_sym(c"glGetUniformLocation"),
                uniform1i: load_gl_sym(c"glUniform1i"),
                uniform1f: load_gl_sym(c"glUniform1f"),
                uniform2f: load_gl_sym(c"glUniform2f"),
                uniform3f: load_gl_sym(c"glUniform3f"),
                uniform4f: load_gl_sym(c"glUniform4f"),
                draw_arrays: load_gl_sym(c"glDrawArrays"),
            }
        }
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

struct MpvOffscreen {
    mpv: *mut MpvHandle,
    render_ctx: *mut MpvRenderContext,
    drm_render_fd: c_int,
    wake_write_fd: c_int,
    fbo: u32,
    tex: u32,
    playing_active: bool,
    frame_pending: bool,
    has_frame: bool,
}

impl MpvOffscreen {
    fn new(wake_write_fd: c_int) -> Self {
        Self {
            mpv: ptr::null_mut(),
            render_ctx: ptr::null_mut(),
            drm_render_fd: -1,
            wake_write_fd,
            fbo: 0,
            tex: 0,
            playing_active: false,
            frame_pending: false,
            has_frame: false,
        }
    }

    fn ensure_init(&mut self, gl: &GlFns) -> Result<(), String> {
        if !self.render_ctx.is_null() {
            return Ok(());
        }
        unsafe {
            // Create offscreen RGBA8 texture + FBO for hardware video preview
            let mut tex: u32 = 0;
            (gl.gen_textures)(1, &raw mut tex);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8 as i32,
                VIDEO_FBO_W,
                VIDEO_FBO_H,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                ptr::null(),
            );
            (gl.bind_texture)(GL_TEXTURE_2D, 0);

            let mut fbo: u32 = 0;
            let mut prev_fbo: i32 = 0;
            (gl.get_integerv)(GL_FRAMEBUFFER_BINDING, &raw mut prev_fbo);
            (gl.gen_framebuffers)(1, &raw mut fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                tex,
                0,
            );
            let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, prev_fbo as u32);
            if status != GL_FRAMEBUFFER_COMPLETE {
                (gl.delete_framebuffers)(1, &raw const fbo);
                (gl.delete_textures)(1, &raw const tex);
                return Err(format!("Incomplete video preview FBO: 0x{status:x}"));
            }
            self.tex = tex;
            self.fbo = fbo;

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
                ("demuxer-max-bytes", "1MiB"),
                ("demuxer-max-back-bytes", "0"),
                ("demuxer-readahead-secs", "1"),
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

    fn drain_events(&self) {
        if self.mpv.is_null() {
            return;
        }
        unsafe {
            loop {
                let ev = mpv_wait_event(self.mpv, 0.0);
                if ev.is_null() || (*ev).event_id == 0 {
                    break;
                }
            }
        }
    }

    fn play_async(&mut self, gl: &GlFns, path: &Path) {
        if self.render_ctx.is_null() {
            if let Err(e) = self.ensure_init(gl) {
                eprintln!("wallpicker libmpv init error: {e}");
                return;
            }
        }
        self.drain_events();
        self.has_frame = false;
        self.frame_pending = false;
        self.playing_active = true;

        if let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) {
            let c_cmd = c"loadfile";
            let c_mode = c"replace";
            let args = [c_cmd.as_ptr(), c_path.as_ptr(), c_mode.as_ptr(), ptr::null()];
            unsafe {
                mpv_command_async(self.mpv, 0, args.as_ptr());
            }
        }
    }

    fn stop_async(&mut self) {
        self.playing_active = false;
        self.has_frame = false;
        self.frame_pending = false;
        if self.mpv.is_null() {
            return;
        }
        self.drain_events();
        let c_cmd = c"stop";
        let args = [c_cmd.as_ptr(), ptr::null()];
        unsafe {
            mpv_command_async(self.mpv, 0, args.as_ptr());
        }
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

    fn poll_update(&mut self) -> bool {
        self.drain_events();
        if self.render_ctx.is_null() {
            return false;
        }
        let flags = unsafe { mpv_render_context_update(self.render_ctx) };
        if (flags & MPV_RENDER_UPDATE_FRAME) != 0 && self.playing_active {
            self.frame_pending = true;
            return true;
        }
        false
    }

    fn render_to_fbo(&mut self, gl: &GlFns) {
        if !self.playing_active || !self.frame_pending || self.render_ctx.is_null() {
            return;
        }
        self.frame_pending = false;
        unsafe {
            let mut prev_fbo: i32 = 0;
            (gl.get_integerv)(GL_FRAMEBUFFER_BINDING, &raw mut prev_fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.fbo);
            (gl.viewport)(0, 0, VIDEO_FBO_W, VIDEO_FBO_H);

            let mut opengl_fbo = MpvOpenGlFbo {
                fbo: self.fbo as i32,
                w: VIDEO_FBO_W,
                h: VIDEO_FBO_H,
                internal_format: 0,
            };
            // flip_y = 0 puts top of video at texcoord.y = 0, matching uploaded image textures
            let mut flip_y: c_int = 0;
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
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, prev_fbo as u32);
            self.has_frame = true;
        }
    }

    fn destroy(&mut self, gl: Option<&GlFns>) {
        self.playing_active = false;
        self.has_frame = false;
        self.frame_pending = false;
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
            if let Some(gl) = gl {
                if self.fbo != 0 {
                    (gl.delete_framebuffers)(1, &raw const self.fbo);
                    self.fbo = 0;
                }
                if self.tex != 0 {
                    (gl.delete_textures)(1, &raw const self.tex);
                    self.tex = 0;
                }
            }
        }
    }
}

impl Drop for MpvOffscreen {
    fn drop(&mut self) {
        self.destroy(None);
    }
}

struct GpuTexture {
    id: u32,
    w: i32,
    h: i32,
}

struct CardUniforms {
    rect: i32,
    screen: i32,
    card_geom: i32,
    skew: i32,
    scale_px: i32,
    tex_rect: i32,
    has_tex: i32,
    bw: i32,
    tex: i32,
    surface_col: i32,
    dim_col: i32,
    dim_amount: i32,
    border_col: i32,
    border_w: i32,
    shadow_alpha: i32,
}

struct QuadUniforms {
    rect: i32,
    screen: i32,
    tex: i32,
    alpha: i32,
}

pub struct GlCarouselRenderer {
    gl: Option<GlFns>,
    vao: u32,
    vbo: u32,
    card_prog: u32,
    card_u: Option<CardUniforms>,
    quad_prog: u32,
    quad_u: Option<QuadUniforms>,
    textures: HashMap<usize, GpuTexture>,
    badge_tex: Option<GpuTexture>,
    empty_tex: Option<GpuTexture>,
    cached_theme_key: Option<(Rgb, Rgb, Rgb, Rgb)>,
    mpv: MpvOffscreen,
    active_video_path: Option<std::path::PathBuf>,
}

impl GlCarouselRenderer {
    pub fn new(wake_write_fd: c_int) -> Self {
        Self {
            gl: None,
            vao: 0,
            vbo: 0,
            card_prog: 0,
            card_u: None,
            quad_prog: 0,
            quad_u: None,
            textures: HashMap::new(),
            badge_tex: None,
            empty_tex: None,
            cached_theme_key: None,
            mpv: MpvOffscreen::new(wake_write_fd),
            active_video_path: None,
        }
    }

    pub fn realize(&mut self, uses_es: bool, theme: &ThemeColors) {
        unsafe {
            let gl = GlFns::load();

            let header = if uses_es {
                "#version 300 es\nprecision highp float;\n"
            } else {
                "#version 330 core\n"
            };

            let card_vs = format!(
                "{header}
layout(location = 0) in vec2 a_pos;
uniform vec4 u_rect;   // x, y, w, h in logical px
uniform vec2 u_screen; // screen w, h in logical px
out vec2 v_pos;
void main() {{
    vec2 px = u_rect.xy + a_pos * u_rect.zw;
    v_pos = px;
    vec2 ndc = vec2((px.x / u_screen.x) * 2.0 - 1.0, 1.0 - (px.y / u_screen.y) * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}}"
            );

            let card_fs = format!(
                "{header}
in vec2 v_pos;
uniform vec4 u_card_geom; // x, top_y, w, h
uniform float u_skew;
uniform float u_scale_px;
uniform vec4 u_tex_rect;  // ox, oy, draw_w, draw_h
uniform int u_has_tex;
uniform int u_bw;
uniform sampler2D u_tex;
uniform vec3 u_surface_col;
uniform vec3 u_dim_col;
uniform float u_dim_amount;
uniform vec4 u_border_col;
uniform float u_border_w;
uniform float u_shadow_alpha;
out vec4 frag_color;

float sd_parallelogram(vec2 p, vec4 geom, float skew) {{
    float top_y = geom.y;
    float h = geom.w;
    float dy = max(top_y - p.y, p.y - (top_y + h));
    float t = clamp((top_y + h - p.y) / h, 0.0, 1.0);
    float left_x = geom.x + skew * t;
    float right_x = left_x + geom.z;
    float inv_len = inversesqrt(1.0 + (skew / h) * (skew / h));
    float dx = max(left_x - p.x, p.x - right_x) * inv_len;
    return length(max(vec2(dx, dy), 0.0)) + min(max(dx, dy), 0.0);
}}

void main() {{
    float aa = 0.85 / max(u_scale_px, 1.0);
    float d = sd_parallelogram(v_pos, u_card_geom, u_skew);

    float fill_mask = 1.0 - smoothstep(-aa, aa, d);
    float border_mask = (1.0 - smoothstep(u_border_w * 0.5 - aa, u_border_w * 0.5 + aa, abs(d))) * u_border_col.a;

    vec4 out_col = vec4(0.0);
    if (u_shadow_alpha > 0.001) {{
        float d_shad = sd_parallelogram(v_pos - vec2(6.0, 10.0), u_card_geom, u_skew);
        float shad_mask = (1.0 - smoothstep(-2.0, 7.0, d_shad)) * u_shadow_alpha;
        out_col = vec4(0.0, 0.0, 0.0, shad_mask);
    }}

    if (fill_mask > 0.001) {{
        vec3 fill_rgb = u_surface_col;
        if (u_has_tex != 0) {{
            vec2 uv = (v_pos - u_tex_rect.xy) / u_tex_rect.zw;
            vec4 texel = texture(u_tex, uv);
            fill_rgb = mix(u_surface_col, texel.rgb, texel.a);
        }}
        if (u_bw != 0) {{
            float lum = dot(fill_rgb, vec3(0.2126, 0.7152, 0.0722));
            fill_rgb = vec3(lum);
        }}
        if (u_dim_amount > 0.001) {{
            fill_rgb = mix(fill_rgb, u_dim_col, u_dim_amount);
        }}
        vec4 fill_prem = vec4(fill_rgb * fill_mask, fill_mask);
        out_col = fill_prem + out_col * (1.0 - fill_mask);
    }}

    if (border_mask > 0.001) {{
        vec4 bord_prem = vec4(u_border_col.rgb * border_mask, border_mask);
        out_col = bord_prem + out_col * (1.0 - border_mask);
    }}

    if (out_col.a <= 0.001) {{
        discard;
    }}
    frag_color = out_col;
}}"
            );

            let quad_vs = format!(
                "{header}
layout(location = 0) in vec2 a_pos;
uniform vec4 u_rect;
uniform vec2 u_screen;
out vec2 v_uv;
void main() {{
    v_uv = a_pos;
    vec2 px = u_rect.xy + a_pos * u_rect.zw;
    vec2 ndc = vec2((px.x / u_screen.x) * 2.0 - 1.0, 1.0 - (px.y / u_screen.y) * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
}}"
            );

            let quad_fs = format!(
                "{header}
in vec2 v_uv;
uniform sampler2D u_tex;
uniform float u_alpha;
out vec4 frag_color;
void main() {{
    vec4 texel = texture(u_tex, v_uv);
    frag_color = texel * u_alpha;
}}"
            );

            let card_prog = compile_program(&gl, &card_vs, &card_fs).expect("card shader compile");
            let quad_prog = compile_program(&gl, &quad_vs, &quad_fs).expect("quad shader compile");

            let card_u = CardUniforms {
                rect: (gl.get_uniform_location)(card_prog, c"u_rect".as_ptr()),
                screen: (gl.get_uniform_location)(card_prog, c"u_screen".as_ptr()),
                card_geom: (gl.get_uniform_location)(card_prog, c"u_card_geom".as_ptr()),
                skew: (gl.get_uniform_location)(card_prog, c"u_skew".as_ptr()),
                scale_px: (gl.get_uniform_location)(card_prog, c"u_scale_px".as_ptr()),
                tex_rect: (gl.get_uniform_location)(card_prog, c"u_tex_rect".as_ptr()),
                has_tex: (gl.get_uniform_location)(card_prog, c"u_has_tex".as_ptr()),
                bw: (gl.get_uniform_location)(card_prog, c"u_bw".as_ptr()),
                tex: (gl.get_uniform_location)(card_prog, c"u_tex".as_ptr()),
                surface_col: (gl.get_uniform_location)(card_prog, c"u_surface_col".as_ptr()),
                dim_col: (gl.get_uniform_location)(card_prog, c"u_dim_col".as_ptr()),
                dim_amount: (gl.get_uniform_location)(card_prog, c"u_dim_amount".as_ptr()),
                border_col: (gl.get_uniform_location)(card_prog, c"u_border_col".as_ptr()),
                border_w: (gl.get_uniform_location)(card_prog, c"u_border_w".as_ptr()),
                shadow_alpha: (gl.get_uniform_location)(card_prog, c"u_shadow_alpha".as_ptr()),
            };

            let quad_u = QuadUniforms {
                rect: (gl.get_uniform_location)(quad_prog, c"u_rect".as_ptr()),
                screen: (gl.get_uniform_location)(quad_prog, c"u_screen".as_ptr()),
                tex: (gl.get_uniform_location)(quad_prog, c"u_tex".as_ptr()),
                alpha: (gl.get_uniform_location)(quad_prog, c"u_alpha".as_ptr()),
            };

            let verts: [f32; 12] = [
                0.0, 0.0, 1.0, 0.0, 1.0, 1.0,
                0.0, 0.0, 1.0, 1.0, 0.0, 1.0,
            ];
            let mut vao: u32 = 0;
            let mut vbo: u32 = 0;
            (gl.gen_vertex_arrays)(1, &raw mut vao);
            (gl.gen_buffers)(1, &raw mut vbo);
            (gl.bind_vertex_array)(vao);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
            (gl.buffer_data)(
                GL_ARRAY_BUFFER,
                std::mem::size_of_val(&verts) as isize,
                verts.as_ptr() as *const c_void,
                GL_STATIC_DRAW,
            );
            (gl.enable_vertex_attrib_array)(0);
            (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, 0, 8, ptr::null());
            (gl.bind_vertex_array)(0);

            self.vao = vao;
            self.vbo = vbo;
            self.card_prog = card_prog;
            self.card_u = Some(card_u);
            self.quad_prog = quad_prog;
            self.quad_u = Some(quad_u);
            self.gl = Some(gl);
            self.ensure_theme_textures(theme);
        }
    }

    pub fn unrealize(&mut self) {
        let gl = self.gl.take();
        self.mpv.destroy(gl.as_ref());
        self.active_video_path = None;
        if let Some(gl) = gl {
            unsafe {
                for (_, t) in self.textures.drain() {
                    (gl.delete_textures)(1, &raw const t.id);
                }
                if let Some(t) = self.badge_tex.take() {
                    (gl.delete_textures)(1, &raw const t.id);
                }
                if let Some(t) = self.empty_tex.take() {
                    (gl.delete_textures)(1, &raw const t.id);
                }
                if self.card_prog != 0 {
                    (gl.delete_program)(self.card_prog);
                    self.card_prog = 0;
                }
                if self.quad_prog != 0 {
                    (gl.delete_program)(self.quad_prog);
                    self.quad_prog = 0;
                }
                if self.vbo != 0 {
                    (gl.delete_buffers)(1, &raw const self.vbo);
                    self.vbo = 0;
                }
                if self.vao != 0 {
                    (gl.delete_vertex_arrays)(1, &raw const self.vao);
                    self.vao = 0;
                }
            }
        }
        self.card_u = None;
        self.quad_u = None;
        self.cached_theme_key = None;
    }

    pub fn stop_video(&mut self) {
        if self.active_video_path.is_some() || self.mpv.playing_active {
            self.active_video_path = None;
            self.mpv.stop_async();
        }
    }

    pub fn set_video_paused(&self, paused: bool) {
        self.mpv.set_paused(paused);
    }

    pub fn poll_mpv_update(&mut self) -> bool {
        self.mpv.poll_update()
    }

    fn sync_video_playback(&mut self, state: &mut CarouselState) {
        if let Some(req) = state.take_video_command() {
            match req {
                Some(path) => {
                    if self.active_video_path.as_ref() != Some(&path) {
                        if let Some(gl) = &self.gl {
                            self.active_video_path = Some(path.clone());
                            self.mpv.play_async(gl, &path);
                        }
                    }
                }
                None => {
                    self.stop_video();
                }
            }
        }
    }

    fn upload_pending_textures(&mut self, state: &mut CarouselState) {
        let Some(gl) = &self.gl else {
            return;
        };
        if state.clear_gpu_textures_flag() {
            unsafe {
                for (_, t) in self.textures.drain() {
                    (gl.delete_textures)(1, &raw const t.id);
                }
            }
        }
        let pending = state.take_pending_gpu_uploads();
        if pending.is_empty() {
            return;
        }
        unsafe {
            (gl.pixel_storei)(GL_UNPACK_ALIGNMENT, 1);
            for up in pending {
                if let Some(old) = self.textures.remove(&up.index) {
                    (gl.delete_textures)(1, &raw const old.id);
                }
                let id = upload_rgba_texture(gl, up.width, up.height, &up.rgba, true);
                self.textures.insert(
                    up.index,
                    GpuTexture {
                        id,
                        w: up.width,
                        h: up.height,
                    },
                );
            }
        }
        // Evict textures far away from selection if library is very large
        if self.textures.len() > MAX_GPU_TEXTURES {
            let center = state.selected;
            let mut keys: Vec<usize> = self.textures.keys().copied().collect();
            keys.sort_by_key(|&i| std::cmp::Reverse(i.abs_diff(center)));
            let to_remove = self.textures.len() - MAX_GPU_TEXTURES;
            unsafe {
                for idx in keys.into_iter().take(to_remove) {
                    if let Some(t) = self.textures.remove(&idx) {
                        (gl.delete_textures)(1, &raw const t.id);
                    }
                }
            }
        }
    }

    fn ensure_theme_textures(&mut self, theme: &ThemeColors) {
        let key = (theme.bg, theme.surface, theme.accent, theme.fg);
        if self.cached_theme_key == Some(key) {
            return;
        }
        let Some(gl) = &self.gl else {
            return;
        };
        self.cached_theme_key = Some(key);

        unsafe {
            if let Some(old) = self.badge_tex.take() {
                (gl.delete_textures)(1, &raw const old.id);
            }
            if let Some(old) = self.empty_tex.take() {
                (gl.delete_textures)(1, &raw const old.id);
            }
            if let Some((w, h, rgba)) = render_badge_rgba(theme) {
                let id = upload_rgba_texture(gl, w, h, &rgba, false);
                self.badge_tex = Some(GpuTexture { id, w, h });
            }
            if let Some((w, h, rgba)) = render_empty_state_rgba(theme) {
                let id = upload_rgba_texture(gl, w, h, &rgba, false);
                self.empty_tex = Some(GpuTexture { id, w, h });
            }
        }
    }

    pub fn render(&mut self, state: &mut CarouselState, width: f64, height: f64, scale: i32) {
        self.ensure_theme_textures(&state.theme);
        self.upload_pending_textures(state);
        self.sync_video_playback(state);

        let Some(gl) = &self.gl else {
            return;
        };
        let (Some(card_u), Some(quad_u)) = (&self.card_u, &self.quad_u) else {
            return;
        };

        // Render incoming libmpv frame to offscreen FBO (only when mpv flagged a new frame)
        if self.mpv.frame_pending {
            self.mpv.render_to_fbo(gl);
        }

        let fb_w = (width as i32) * scale.max(1);
        let fb_h = (height as i32) * scale.max(1);

        unsafe {
            (gl.viewport)(0, 0, fb_w, fb_h);
            (gl.disable)(GL_SCISSOR_TEST);
            (gl.disable)(GL_DEPTH_TEST);
            (gl.disable)(GL_CULL_FACE);
            (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT);

            (gl.enable)(GL_BLEND);
            (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (gl.bind_vertex_array)(self.vao);

            if state.items.is_empty() {
                state.clear_geometries();
                if let Some(empty) = &self.empty_tex {
                    let box_w = 560.0_f64.min(width * 0.8);
                    let box_h = 150.0;
                    let bx = (width - box_w) * 0.5;
                    let by = (height - box_h) * 0.48;
                    (gl.use_program)(self.quad_prog);
                    (gl.uniform4f)(quad_u.rect, bx as f32, by as f32, box_w as f32, box_h as f32);
                    (gl.uniform2f)(quad_u.screen, width as f32, height as f32);
                    (gl.uniform1f)(quad_u.alpha, 1.0);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, empty.id);
                    (gl.uniform1i)(quad_u.tex, 0);
                    (gl.draw_arrays)(GL_TRIANGLES, 0, 6);
                }
                (gl.bind_vertex_array)(0);
                return;
            }

            let visible = state.compute_visible_cards(width, height);
            let surface_rgb = rgb_f32(state.theme.surface);
            let dim_rgb = rgb_f32(state.theme.bg);
            let fg_rgb = rgb_f32(state.theme.fg);
            let border_rgb = rgb_f32(state.theme.border);

            for (geom, is_focused, prox) in &visible {
                (gl.use_program)(self.card_prog);
                let pad = 16.0_f64;
                (gl.uniform4f)(
                    card_u.rect,
                    (geom.x - pad) as f32,
                    (geom.top_y - pad) as f32,
                    (geom.w + geom.skew + pad * 2.0 + 8.0) as f32,
                    (geom.h + pad * 2.0 + 12.0) as f32,
                );
                (gl.uniform2f)(card_u.screen, width as f32, height as f32);
                (gl.uniform4f)(
                    card_u.card_geom,
                    geom.x as f32,
                    geom.top_y as f32,
                    geom.w as f32,
                    geom.h as f32,
                );
                (gl.uniform1f)(card_u.skew, geom.skew as f32);
                (gl.uniform1f)(card_u.scale_px, scale.max(1) as f32);
                (gl.uniform3f)(card_u.surface_col, surface_rgb.0, surface_rgb.1, surface_rgb.2);
                (gl.uniform3f)(card_u.dim_col, dim_rgb.0, dim_rgb.1, dim_rgb.2);
                let dim_amount = if *prox < 0.99 {
                    ((1.0 - *prox) * 0.28) as f32
                } else {
                    0.0
                };
                (gl.uniform1f)(card_u.dim_amount, dim_amount);

                if *is_focused || *prox > 0.5 {
                    (gl.uniform4f)(card_u.border_col, fg_rgb.0, fg_rgb.1, fg_rgb.2, 0.85);
                    (gl.uniform1f)(card_u.border_w, 2.2);
                } else {
                    (gl.uniform4f)(
                        card_u.border_col,
                        border_rgb.0,
                        border_rgb.1,
                        border_rgb.2,
                        0.45,
                    );
                    (gl.uniform1f)(card_u.border_w, 1.0);
                }
                let shadow_alpha = if *prox > 0.25 {
                    (0.42 * *prox) as f32
                } else {
                    0.0
                };
                (gl.uniform1f)(card_u.shadow_alpha, shadow_alpha);

                let is_video = state.items[geom.index].kind == MediaKind::Video;
                let use_video_fbo = *is_focused && is_video && self.mpv.has_frame;

                let tex_info = if use_video_fbo {
                    Some((self.mpv.tex, VIDEO_FBO_W, VIDEO_FBO_H))
                } else {
                    self.textures.get(&geom.index).map(|t| (t.id, t.w, t.h))
                };

                if let Some((tex_id, img_w, img_h)) = tex_info {
                    let (ox, oy, draw_w, draw_h) =
                        cover_rect(geom, img_w as f64, img_h as f64);
                    (gl.uniform4f)(
                        card_u.tex_rect,
                        ox as f32,
                        oy as f32,
                        draw_w as f32,
                        draw_h as f32,
                    );
                    (gl.uniform1i)(card_u.has_tex, 1);
                    (gl.uniform1i)(card_u.bw, if *is_focused && state.bw { 1 } else { 0 });
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, tex_id);
                    (gl.uniform1i)(card_u.tex, 0);
                } else {
                    (gl.uniform4f)(card_u.tex_rect, 0.0, 0.0, 1.0, 1.0);
                    (gl.uniform1i)(card_u.has_tex, 0);
                    (gl.uniform1i)(card_u.bw, 0);
                }

                (gl.draw_arrays)(GL_TRIANGLES, 0, 6);

                // Draw cached VIDEO badge on video cards
                if is_video {
                    if let Some(badge) = &self.badge_tex {
                        let bx = geom.x + geom.skew + 14.0;
                        let by = geom.top_y + 14.0;
                        (gl.use_program)(self.quad_prog);
                        (gl.uniform4f)(quad_u.rect, bx as f32, by as f32, 68.0, 22.0);
                        (gl.uniform2f)(quad_u.screen, width as f32, height as f32);
                        (gl.uniform1f)(quad_u.alpha, 1.0);
                        (gl.active_texture)(GL_TEXTURE0);
                        (gl.bind_texture)(GL_TEXTURE_2D, badge.id);
                        (gl.uniform1i)(quad_u.tex, 0);
                        (gl.draw_arrays)(GL_TRIANGLES, 0, 6);
                    }
                }
            }

            (gl.bind_vertex_array)(0);
            (gl.use_program)(0);
        }
    }
}

pub fn attach_wake_pipe_watcher(
    gl_area: &GLArea,
    pipe: &std::sync::Arc<WakePipe>,
    renderer: &std::rc::Rc<std::cell::RefCell<GlCarouselRenderer>>,
) {
    let pipe_c = std::sync::Arc::clone(pipe);
    let rend_c = std::rc::Rc::clone(renderer);
    let area_weak = gl_area.downgrade();
    let last_render = std::rc::Rc::new(std::cell::Cell::new(
        std::time::Instant::now() - std::time::Duration::from_millis(40),
    ));
    let timer_pending = std::rc::Rc::new(std::cell::Cell::new(false));
    let min_interval = std::time::Duration::from_millis(33); // ~30fps cap for preview overlay

    glib::unix_fd_add_local(pipe.read_fd, glib::IOCondition::IN, move |_fd, _cond| {
        pipe_c.drain();
        let Some(area) = area_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        area.make_current();
        if rend_c.borrow_mut().poll_mpv_update() {
            let elapsed = last_render.get().elapsed();
            if elapsed >= min_interval {
                last_render.set(std::time::Instant::now());
                area.queue_render();
            } else if !timer_pending.get() {
                timer_pending.set(true);
                let area_w2 = area.downgrade();
                let last_r2 = std::rc::Rc::clone(&last_render);
                let tp2 = std::rc::Rc::clone(&timer_pending);
                glib::timeout_add_local_once(min_interval - elapsed, move || {
                    tp2.set(false);
                    if let Some(a) = area_w2.upgrade() {
                        last_r2.set(std::time::Instant::now());
                        a.queue_render();
                    }
                });
            }
        }
        glib::ControlFlow::Continue
    });
}

fn cover_rect(g: &CardGeometry, img_w: f64, img_h: f64) -> (f64, f64, f64, f64) {
    let box_w = g.w + g.skew;
    let box_h = g.h;
    let scale = (box_w / img_w).max(box_h / img_h);
    let draw_w = img_w * scale;
    let draw_h = img_h * scale;
    let ox = g.x + (box_w - draw_w) * 0.5;
    let oy = g.top_y + (box_h - draw_h) * 0.5;
    (ox, oy, draw_w, draw_h)
}

fn rgb_f32(c: Rgb) -> (f32, f32, f32) {
    (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0)
}

unsafe fn upload_rgba_texture(
    gl: &GlFns,
    w: i32,
    h: i32,
    rgba: &[u8],
    mipmaps: bool,
) -> u32 {
    unsafe {
        let mut id: u32 = 0;
        (gl.gen_textures)(1, &raw mut id);
        (gl.bind_texture)(GL_TEXTURE_2D, id);
        (gl.tex_parameteri)(
            GL_TEXTURE_2D,
            GL_TEXTURE_MIN_FILTER,
            if mipmaps {
                GL_LINEAR_MIPMAP_LINEAR
            } else {
                GL_LINEAR
            },
        );
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8 as i32,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            rgba.as_ptr() as *const c_void,
        );
        if mipmaps {
            (gl.generate_mipmap)(GL_TEXTURE_2D);
        }
        (gl.bind_texture)(GL_TEXTURE_2D, 0);
        id
    }
}

unsafe fn compile_shader(gl: &GlFns, kind: u32, src: &str) -> Result<u32, String> {
    unsafe {
        let shader = (gl.create_shader)(kind);
        let c_src = CString::new(src).map_err(|_| "NUL in shader".to_string())?;
        let ptr = c_src.as_ptr();
        (gl.shader_source)(shader, 1, &raw const ptr, ptr::null());
        (gl.compile_shader)(shader);
        let mut ok: i32 = 0;
        (gl.get_shaderiv)(shader, GL_COMPILE_STATUS, &raw mut ok);
        if ok == 0 {
            let mut buf = [0u8; 1024];
            let mut len: i32 = 0;
            (gl.get_shader_info_log)(shader, buf.len() as i32, &raw mut len, buf.as_mut_ptr() as *mut c_char);
            let msg = String::from_utf8_lossy(&buf[..len.max(0) as usize]).to_string();
            (gl.delete_shader)(shader);
            return Err(msg);
        }
        Ok(shader)
    }
}

unsafe fn compile_program(gl: &GlFns, vs_src: &str, fs_src: &str) -> Result<u32, String> {
    unsafe {
        let vs = compile_shader(gl, GL_VERTEX_SHADER, vs_src)?;
        let fs = match compile_shader(gl, GL_FRAGMENT_SHADER, fs_src) {
            Ok(s) => s,
            Err(e) => {
                (gl.delete_shader)(vs);
                return Err(e);
            }
        };
        let prog = (gl.create_program)();
        (gl.attach_shader)(prog, vs);
        (gl.attach_shader)(prog, fs);
        (gl.link_program)(prog);
        (gl.delete_shader)(vs);
        (gl.delete_shader)(fs);

        let mut ok: i32 = 0;
        (gl.get_programiv)(prog, GL_LINK_STATUS, &raw mut ok);
        if ok == 0 {
            let mut buf = [0u8; 1024];
            let mut len: i32 = 0;
            (gl.get_program_info_log)(prog, buf.len() as i32, &raw mut len, buf.as_mut_ptr() as *mut c_char);
            let msg = String::from_utf8_lossy(&buf[..len.max(0) as usize]).to_string();
            (gl.delete_program)(prog);
            return Err(msg);
        }
        Ok(prog)
    }
}

fn render_badge_rgba(theme: &ThemeColors) -> Option<(i32, i32, Vec<u8>)> {
    let scale = 2;
    let w = 68 * scale;
    let h = 22 * scale;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        cr.scale(scale as f64, scale as f64);

        set_rgb(&cr, theme.bg, 0.82);
        draw_rounded_rect(&cr, 0.5, 0.5, 67.0, 21.0, 10.5);
        let _ = cr.fill();

        set_rgb(&cr, theme.accent, 0.95);
        draw_rounded_rect(&cr, 0.5, 0.5, 67.0, 21.0, 10.5);
        cr.set_line_width(1.2);
        let _ = cr.stroke();

        set_rgb(&cr, theme.accent, 0.98);
        cr.new_path();
        cr.move_to(11.0, 6.5);
        cr.line_to(18.5, 11.0);
        cr.line_to(11.0, 15.5);
        cr.close_path();
        let _ = cr.fill();

        set_rgb(&cr, theme.fg, 0.96);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(10.5);
        cr.move_to(23.0, 14.5);
        let _ = cr.show_text("VIDEO");
    }
    cairo_surface_to_rgba(&mut surf)
}

fn render_empty_state_rgba(theme: &ThemeColors) -> Option<(i32, i32, Vec<u8>)> {
    let scale = 2;
    let box_w = 560.0;
    let box_h = 150.0;
    let w = (box_w as i32) * scale;
    let h = (box_h as i32) * scale;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        cr.scale(scale as f64, scale as f64);

        set_rgb(&cr, theme.surface, 0.90);
        draw_rounded_rect(&cr, 1.0, 1.0, box_w - 2.0, box_h - 2.0, 20.0);
        let _ = cr.fill();

        set_rgb(&cr, theme.border, 0.85);
        draw_rounded_rect(&cr, 1.0, 1.0, box_w - 2.0, box_h - 2.0, 20.0);
        cr.set_line_width(1.5);
        let _ = cr.stroke();

        set_rgb(&cr, theme.fg, 0.95);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(18.0);
        let title = "Обои не найдены в выбранных папках";
        if let Ok(ext) = cr.text_extents(title) {
            cr.move_to((box_w - ext.width()) * 0.5, 64.0);
            let _ = cr.show_text(title);
        }

        set_rgb(&cr, theme.accent, 0.95);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(13.5);
        let sub = "Нажмите ⚙ Настройки (или клавишу S), чтобы добавить папки с фото и видео";
        if let Ok(ext) = cr.text_extents(sub) {
            cr.move_to((box_w - ext.width()) * 0.5, 100.0);
            let _ = cr.show_text(sub);
        }
    }
    cairo_surface_to_rgba(&mut surf)
}

fn cairo_surface_to_rgba(surf: &mut cairo::ImageSurface) -> Option<(i32, i32, Vec<u8>)> {
    surf.flush();
    let w = surf.width();
    let h = surf.height();
    let stride = surf.stride() as usize;
    let data = surf.data().ok()?;
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h as usize {
        let src_row = &data[y * stride..y * stride + (w as usize) * 4];
        let dst_row = &mut out[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
        for (dst, src) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            // Cairo ARgb32 (little-endian BGRA premultiplied) -> RGBA premultiplied
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    Some((w, h, out))
}

fn draw_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

fn set_rgb(cr: &cairo::Context, rgb: Rgb, alpha: f64) {
    cr.set_source_rgba(
        rgb.r as f64 / 255.0,
        rgb.g as f64 / 255.0,
        rgb.b as f64 / 255.0,
        alpha,
    );
}
