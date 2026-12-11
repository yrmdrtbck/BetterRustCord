//! Linux inline playback through libmpv's software render API. mpv owns the
//! audio clock and decoding; only the newest bounded RGB frame goes to egui.
use super::{Ctl, Shared, MAX_H, MAX_W};
use eframe::egui::{self, ColorImage};
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

// Subset of libmpv client.h/render.h (ABI 1.x/2.x). All handles, commands
// and rendering live on the video worker, not on the egui thread.
type Handle = *mut c_void;
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;
const EVENT_NONE: c_int = 0;
const EVENT_END_FILE: c_int = 7;
const UPDATE_FRAME: u64 = 1;

#[repr(C)]
struct Event {
    id: c_int,
    _error: c_int,
    _reply: u64,
    data: *mut c_void,
}

#[repr(C)]
struct Param(c_int, *mut c_void);
impl Param {
    fn value<T>(kind: c_int, value: &mut T) -> Self {
        Self(kind, (value as *mut T).cast())
    }
    fn string(kind: c_int, value: &CStr) -> Self {
        Self(kind, value.as_ptr().cast_mut().cast())
    }
}

macro_rules! api {
    ($($name:ident: $ty:ty),* $(,)?) => {
        struct Api { _library: libloading::Library, $($name: $ty),* }
        impl Api {
            unsafe fn open(soname: &str) -> Result<Self, libloading::Error> {
                // The SONAME and symbol names are fixed, not media input.
                let library = unsafe { libloading::Library::new(soname)? };
                $(let $name = unsafe { *library.get::<$ty>(stringify!($name).as_bytes())? };)*
                Ok(Self { _library: library, $($name),* })
            }
        }
    };
}

api! {
    mpv_create: unsafe extern "C" fn() -> Handle,
    mpv_initialize: unsafe extern "C" fn(Handle) -> c_int,
    mpv_terminate_destroy: unsafe extern "C" fn(Handle),
    mpv_set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    mpv_set_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    mpv_get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    mpv_command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    mpv_wait_event: unsafe extern "C" fn(Handle, c_double) -> *const Event,
    mpv_render_context_create: unsafe extern "C" fn(*mut Handle, Handle, *mut Param) -> c_int,
    mpv_render_context_update: unsafe extern "C" fn(Handle) -> u64,
    mpv_render_context_render: unsafe extern "C" fn(Handle, *mut Param) -> c_int,
    mpv_render_context_free: unsafe extern "C" fn(Handle),
}

fn check(code: c_int, operation: &str) -> Result<(), String> {
    // Don't include libmpv logs, which can contain signed attachment URLs.
    if code < 0 {
        Err(format!("{operation} (libmpv error {code})"))
    } else {
        Ok(())
    }
}

struct Player {
    api: &'static Api,
    handle: Handle,
    renderer: Handle,
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            if !self.renderer.is_null() {
                (self.api.mpv_render_context_free)(self.renderer);
            }
            (self.api.mpv_terminate_destroy)(self.handle);
        }
    }
}

impl Player {
    fn open(muted: bool) -> Result<Self, String> {
        // Keep the process-wide library loaded. Some of its dependencies have
        // global state; only the player and its render context are per video.
        static API: OnceLock<Option<Api>> = OnceLock::new();
        let api = API.get_or_init(|| unsafe {
            Api::open("libmpv.so.2").or_else(|_| Api::open("libmpv.so.1")).ok()
        }).as_ref().ok_or("Inline video requires libmpv (libmpv2 or libmpv1). See the Linux setup instructions.")?;
        let handle = unsafe { (api.mpv_create)() };
        if handle.is_null() {
            return Err("Couldn't create the Linux video player.".into());
        }
        let mut player = Self {
            api,
            handle,
            renderer: ptr::null_mut(),
        };
        for (key, value) in [
            (c"vo", c"libmpv"),
            (c"terminal", c"no"),
            (c"config", c"no"),
            (c"ytdl", c"no"),
            (c"load-scripts", c"no"),
            (c"autoload-files", c"no"),
            (c"access-references", c"no"),
            (c"tls-verify", c"yes"),
            (c"sub", c"no"),
            (c"network-timeout", c"10"),
            (c"demuxer-max-bytes", c"24MiB"),
            (c"demuxer-max-back-bytes", c"8MiB"),
            // Bound decoder surfaces as well as the render buffer (up to 8K).
            (c"vd-lavc-o", c"max_pixels=33177600"),
            (c"keep-open", c"yes"),
            (c"keep-open-pause", c"no"),
            (c"audio-fallback-to-null", c"yes"),
            (c"mute", if muted { c"yes" } else { c"no" }),
        ] {
            check(
                unsafe { (api.mpv_set_option_string)(handle, key.as_ptr(), value.as_ptr()) },
                key.to_str().unwrap_or("Couldn't configure Linux playback"),
            )?;
        }
        check(
            unsafe { (api.mpv_initialize)(handle) },
            "Couldn't initialize Linux playback",
        )?;
        // MPV_RENDER_PARAM_API_TYPE, end marker.
        let mut params = [Param::string(1, c"sw"), Param(0, ptr::null_mut())];
        check(
            unsafe {
                (api.mpv_render_context_create)(&mut player.renderer, handle, params.as_mut_ptr())
            },
            "Couldn't initialize Linux video rendering",
        )?;
        Ok(player)
    }

    fn command(&self, args: &[&CStr], error: &str) -> Result<(), String> {
        let args: Vec<_> = args
            .iter()
            .map(|arg| arg.as_ptr())
            .chain([ptr::null()])
            .collect();
        check(
            unsafe { (self.api.mpv_command)(self.handle, args.as_ptr()) },
            error,
        )
    }

    fn set_flag(&self, name: &CStr, value: bool) -> Result<(), String> {
        let mut value = c_int::from(value);
        check(
            unsafe {
                (self.api.mpv_set_property)(
                    self.handle,
                    name.as_ptr(),
                    FORMAT_FLAG,
                    (&mut value as *mut c_int).cast(),
                )
            },
            "Couldn't update video playback",
        )
    }

    fn flag(&self, name: &CStr) -> bool {
        let mut value: c_int = 0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                name.as_ptr(),
                FORMAT_FLAG,
                (&mut value as *mut c_int).cast(),
            )
        };
        rc >= 0 && value != 0
    }

    fn number(&self, name: &CStr) -> Option<f64> {
        let mut value: c_double = 0.0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                name.as_ptr(),
                FORMAT_DOUBLE,
                (&mut value as *mut c_double).cast(),
            )
        };
        (rc >= 0 && value.is_finite() && value >= 0.0).then_some(value)
    }

    fn frame(&self, rgba: &mut Vec<u8>) -> Result<Option<ColorImage>, String> {
        if unsafe { (self.api.mpv_render_context_update)(self.renderer) } & UPDATE_FRAME == 0 {
            return Ok(None);
        }
        let (Some(w), Some(h)) = (self.number(c"dwidth"), self.number(c"dheight")) else {
            return Ok(None);
        };
        if w < 1.0 || h < 1.0 {
            return Ok(None);
        }
        let scale = (MAX_W as f64 / w).min(MAX_H as f64 / h).min(1.0);
        let mut size = [
            (w * scale).round().max(1.0) as c_int,
            (h * scale).round().max(1.0) as c_int,
        ];
        let (w, h) = (size[0] as usize, size[1] as usize);
        // Pad scanlines and align the start to what libmpv's scaler prefers.
        let mut stride = (w * 4).next_multiple_of(64);
        rgba.resize(stride * h + 63, 0);
        let offset = rgba.as_ptr().align_offset(64);
        let pixels = &mut rgba[offset..offset + stride * h];
        // SW_SIZE, SW_FORMAT, SW_STRIDE, SW_POINTER, INVALID.
        let mut params = [
            Param::value(17, &mut size),
            Param::string(18, c"rgb0"),
            Param::value(19, &mut stride),
            Param(20, pixels.as_mut_ptr().cast()),
            Param(0, ptr::null_mut()),
        ];
        check(
            unsafe { (self.api.mpv_render_context_render)(self.renderer, params.as_mut_ptr()) },
            "Couldn't render the video frame",
        )?;
        let pixels = pixels
            .chunks_exact(stride)
            .flat_map(|row| row[..w * 4].chunks_exact(4))
            .map(|px| egui::Color32::from_rgb(px[0], px[1], px[2]))
            .collect();
        Ok(Some(ColorImage {
            size: [w, h],
            pixels,
        }))
    }

    fn event(&self, timeout: f64) -> Result<bool, String> {
        // The event and its payload are owned by this handle and valid until
        // the next call to mpv_wait_event; END_FILE starts with reason, error.
        let event = unsafe { &*(self.api.mpv_wait_event)(self.handle, timeout) };
        if event.id == EVENT_END_FILE {
            let fields = unsafe { &*event.data.cast::<[c_int; 2]>() };
            check(fields[1], "Couldn't decode the video")?;
            // With keep-open, reaching normal video EOF is a property change,
            // not an END_FILE event. Remaining cases cannot play inline.
            return Err("The link did not contain a playable video.".into());
        }
        Ok(event.id != EVENT_NONE)
    }
}

pub(super) fn run(
    url: &str,
    shared: &Mutex<Shared>,
    ctl: &Ctl,
    ctx: &egui::Context,
) -> Result<(), String> {
    let source = url::Url::parse(url).map_err(|_| "Invalid video address.")?;
    if !(url.starts_with("http://") || url.starts_with("https://")) || source.host().is_none() {
        return Err("Inline video needs an HTTP or HTTPS address.".into());
    }
    // Parse to validate the protocol, but pass the original bytes so the
    // signed CDN query is not reserialized.
    let source = CString::new(url).map_err(|_| "Invalid video address.")?;
    let (mut paused, mut muted) = (false, ctl.muted.load(Ordering::Relaxed));
    let player = Player::open(muted)?;
    player.command(&[c"loadfile", &source], "Couldn't open the video")?;
    let mut rgba = Vec::new();
    let mut was_finished = false;
    let mut started = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while !ctl.stop.load(Ordering::Relaxed) {
        let next_muted = ctl.muted.load(Ordering::Relaxed);
        if next_muted != muted {
            player.set_flag(c"mute", next_muted)?;
            muted = next_muted;
        }
        let next_paused = ctl.paused.load(Ordering::Relaxed);
        if next_paused != paused {
            player.set_flag(c"pause", next_paused)?;
            paused = next_paused;
        }
        let seek = ctl.seek.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(position) = seek {
            let position = CString::new(position.to_string()).expect("numeric position");
            player.command(
                &[c"seek", &position, c"absolute+exact"],
                "Couldn't seek in the video",
            )?;
        }
        let frame = player.frame(&mut rgba)?;
        let finished = player.flag(c"eof-reached");
        if frame.is_some() || finished != was_finished {
            let position = player.number(c"time-pos");
            let duration = player.number(c"duration");
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(frame) = frame {
                    s.frame = Some(frame);
                    s.loading = false;
                    started = true;
                }
                if let Some(position) = position {
                    s.position = position;
                }
                s.duration = duration.or(s.duration);
                s.finished = finished;
            }
            was_finished = finished;
            ctx.request_repaint();
        }
        if !started && (finished || std::time::Instant::now() > deadline) {
            return Err("No video frames could be loaded.".into());
        }
        let timeout = if paused || finished { 0.025 } else { 0.008 };
        if player.event(timeout)? {
            // Drain messages on the player thread, including early load errors.
            while player.event(0.0)? {}
        }
    }
    Ok(())
}
