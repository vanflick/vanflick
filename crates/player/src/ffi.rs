//! Bindings to the Objective-C presenter (presenter.m) and the few system calls the app needs.
use std::ffi::{CString, c_char, c_int, c_long, c_void};

pub type PixelBuffer = *mut c_void; // CVPixelBufferRef
pub type EventFn = extern "C" fn(event: c_int, value: f64);

pub const EV_CLOSE: c_int = 1;
pub const EV_TOGGLE: c_int = 2;
pub const EV_SEEK_BY: c_int = 3;
pub const EV_QUIT: c_int = 4;
pub const EV_LAUNCHED: c_int = 5;
pub const EV_REOPEN: c_int = 6;
pub const EV_SEARCH: c_int = 7;
pub const EV_FEED: c_int = 9;
pub const EV_HISTORY: c_int = 10;
pub const EV_WATCH_LATER: c_int = 11;
/// The list was scrolled near its end while another page can be loaded (presenter.m).
pub const EV_MORE: c_int = 20;
/// The app's video window was closed (stops the video).
pub const EV_VIDEO_CLOSE: c_int = 12;
/// The app's video view changed size, scale or visibility (read it with `video_view`).
pub const EV_VIDEO_VIEW: c_int = 13;
/// Player: the picture's shape (value: width over height), with its first frame and when it changes.
pub const EV_SHAPE: c_int = 14;
pub type CommandFn = extern "C" fn(cmd: *const c_char);
pub type OutputFn = extern "C" fn(device: u32);

unsafe extern "C" {
    fn vf_app_init(app_name: *const c_char, w: c_int, h: c_int, handler: EventFn, accessory: c_int);
    fn vf_offer_signin(on: c_int);
    fn vf_browser_name(name: *const c_char);
    fn vf_activate_app(bundle_id: *const c_char);
    fn vf_library_enable();
    fn vf_library_query() -> *mut c_char;
    fn vf_library_enabled() -> c_int;
    fn vf_table_source(s: *const crate::tableview::Source);
    fn vf_library_sync(query: *const c_char);
    fn vf_library_focus_rows();
    fn vf_library_cells(generation: u64, row: u32, fields: u64);
    fn vf_library_status(json: *const c_char);
    fn vf_library_info(text: *const c_char);
    fn vf_yield_activation(pid: c_int);
    fn vf_app_run();
    fn vf_app_quit();
    fn vf_window_show(title: *const c_char);
    fn vf_window_set_size(w: c_int, h: c_int);
    fn vf_hw_decode_supported(codec: u32) -> c_int;
    fn vf_window_number() -> c_long;
    fn vf_window_on_screen() -> c_int;
    fn vf_window_visible() -> c_int;
    fn vf_window_message(text: *const c_char);
    fn vf_clipboard_text() -> *mut c_char;
    fn vf_free(p: *mut c_char);
    fn vf_presenter_ready() -> c_int;
    fn vf_presenter_status() -> c_int;
    fn vf_presenter_requires_flush() -> c_int;
    fn vf_presenter_error() -> *mut c_char;
    fn vf_presenter_enqueue(pb: PixelBuffer, pts_ns: i64) -> c_int;
    fn vf_presenter_set_time(ns: i64, rate: f64);
    fn vf_presenter_set_rate(rate: f64);
    fn vf_presenter_time_ns() -> i64;
    fn vf_presenter_flush();
    fn vf_presenter_prepare();
    fn vf_presenter_release();
    fn vf_presenter_replace();
    fn vf_presenter_replaced() -> c_int;
    fn vf_presenter_metrics(total: *mut c_long, dropped: *mut c_long, optimized: *mut c_long);
    fn vf_presenter_watch(on_screen: *mut c_int, metrics_age_ms: *mut i64);
    fn vf_pixelbuffer_from_nv12(w: c_int, h: c_int, y: *const u8, ys: usize, uv: *const u8, uvs: usize) -> PixelBuffer;
    fn vf_pixelbuffer_has_iosurface(pb: PixelBuffer) -> c_int;
    fn vf_remote_context_id() -> u32;
    fn vf_remote_set_view(w: f64, h: f64, scale: f64, on_screen: c_int);
    fn vf_set_placer(p: *const crate::place::Placer);
    fn vf_video_open(title: *const c_char, aspect: f64);
    fn vf_video_show(ctx: u32, title: *const c_char, aspect: f64);
    fn vf_video_shape(aspect: f64);
    fn vf_video_hide();
    fn vf_video_message(text: *const c_char);
    fn vf_video_notice(text: *const c_char, sound: c_int, signin: c_int);
    fn vf_activate(pid: c_int);
    fn vf_key_display() -> u32;
    fn vf_signin_frame(display: u32, frame: *mut f64);
    fn vf_video_sound(state: c_int);
    fn vf_video_on_top(on: c_int);
    fn vf_bar_at(at_s: f64, length_s: f64, from_s: f64, to_s: f64);
    fn vf_bar_state(state: c_int, speed: f64);
    fn vf_bar_about(json: *const c_char);
    fn vf_video_jump(text: *const c_char, forward: c_int);
    fn vf_language_name(code: *const c_char) -> *mut c_char;
    fn vf_video_view(w: *mut f64, h: *mut f64, scale: *mut f64, on_screen: *mut c_int);
    fn vf_video_window_number() -> c_long;
    fn vf_set_command_handler(f: CommandFn);
    fn vf_menu_state(json: *const c_char);
    fn vf_default_output_device() -> u32;
    fn vf_audio_device_name(dev: u32) -> *mut c_char;
    fn vf_watch_default_output(f: OutputFn);
    fn vf_output_follow(dev: u32);
    fn vf_output_delay_ns() -> i64;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferRetain(pb: PixelBuffer) -> PixelBuffer;
    fn CVPixelBufferRelease(pb: PixelBuffer);
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Set up NSApplication, the menu and the (hidden) window. Main thread only, before `run`. `accessory`: no Dock icon
/// (the player process).
pub fn app_init(name: &str, w: i32, h: i32, handler: EventFn, accessory: bool) {
    let n = cstr(name);
    unsafe { vf_app_init(n.as_ptr(), w, h, handler, accessory as c_int) }
}
/// The browser that "Open in ..." means, in the menus and on the bar (before `app_init`).
pub fn browser_name(name: &str) {
    let n = cstr(name);
    unsafe { vf_browser_name(n.as_ptr()) }
}
/// Let another app come to the front, when this one is there.
pub fn activate_app(bundle_id: &str) {
    let b = cstr(bundle_id);
    unsafe { vf_activate_app(b.as_ptr()) }
}
/// Whether the menus have what only an account can do (before `app_init`).
pub fn offer_signin(on: bool) {
    unsafe { vf_offer_signin(on as c_int) }
}
/// Add the search field and the list of videos to the app's window (the app process only).
pub fn library_enable() {
    unsafe { vf_library_enable() }
}
/// The text in the search field.
pub fn library_query() -> Option<String> {
    let p = unsafe { vf_library_query() };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { vf_free(p) };
    Some(s)
}
/// Whether the app's window has its search field and table (they are built when it is first shown).
pub fn library_enabled() -> bool {
    unsafe { vf_library_enabled() != 0 }
}
/// Where the window's table reads its rows from (tableview.rs), before the window is built.
pub fn table_source(s: &'static crate::tableview::Source) {
    unsafe { vf_table_source(s) }
}
/// The table changed: the window reads its columns, sort, filter and row order again. `query`, when given, goes into the
/// search field. Returns at once.
pub fn library_sync(query: Option<&str>) {
    let q = query.map(cstr);
    unsafe { vf_library_sync(q.as_ref().map_or(std::ptr::null(), |c| c.as_ptr())) }
}
/// Move the keyboard from the search field to the table, so Return plays the selected row.
pub fn library_focus_rows() {
    unsafe { vf_library_focus_rows() }
}
/// Redraw these cells of one row (one bit per field) of the list with this generation.
pub fn library_cells(generation: u64, row: u32, fields: u64) {
    unsafe { vf_library_cells(generation, row, fields) }
}
/// What the window says around the table (app.rs `window_status`), as JSON.
pub fn library_status(json: &str) {
    let t = cstr(json);
    unsafe { vf_library_status(t.as_ptr()) }
}
/// A short line above the table (the answer to a button or a menu item).
pub fn library_info(text: &str) {
    let t = cstr(text);
    unsafe { vf_library_info(t.as_ptr()) }
}
/// Let the player process come to the front (cooperative activation).
pub fn yield_activation(pid: u32) {
    unsafe { vf_yield_activation(pid as c_int) }
}
/// Run AppKit on this (the main) thread until the app terminates.
pub fn app_run() {
    unsafe { vf_app_run() }
}
pub fn app_quit() {
    unsafe { vf_app_quit() }
}
pub fn window_show(title: &str) {
    let t = cstr(title);
    unsafe { vf_window_show(t.as_ptr()) }
}
pub fn window_set_size(w: i32, h: i32) {
    unsafe { vf_window_set_size(w, h) }
}
pub fn window_visible() -> bool {
    unsafe { vf_window_visible() != 0 }
}
/// Show a short line of text in the window (empty hides it).
pub fn window_message(text: &str) {
    let t = cstr(text);
    unsafe { vf_window_message(t.as_ptr()) }
}
unsafe extern "C" {
    fn vf_system_proxy(url: *const c_char, out: *mut c_char, outlen: usize, how: *mut c_char, howlen: usize) -> c_int;
}

/// The proxy macOS's network settings give for `url` (proxy.m): Ok((proxy URL, empty for a direct connection, how it
/// was decided)), or Err(why it could not be decided, such as a PAC file that does not answer).
pub fn system_proxy(url: &str) -> Result<(String, String), String> {
    let u = CString::new(url).map_err(|_| "not an address".to_string())?;
    let mut out = vec![0u8; 1024];
    let mut how = vec![0u8; 1024];
    // SAFETY: both buffers are writable for their length; proxy.m writes NUL-terminated strings within them.
    let ok = unsafe {
        vf_system_proxy(
            u.as_ptr(),
            out.as_mut_ptr() as *mut c_char,
            out.len(),
            how.as_mut_ptr() as *mut c_char,
            how.len(),
        )
    };
    let text = |b: &[u8]| String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned();
    if ok == 1 { Ok((text(&out), text(&how))) } else { Err(text(&how)) }
}

/// The clipboard's plain text. Must not be called on the main thread while it waits on this thread.
pub fn clipboard_text() -> Option<String> {
    let p = unsafe { vf_clipboard_text() };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { vf_free(p) };
    Some(s)
}
/// The window's number (CGWindowID) while it is on screen, for `screencapture -l`.
pub fn window_id() -> Option<i64> {
    let n = unsafe { vf_window_number() } as i64;
    (n > 0).then_some(n)
}
/// Whether any part of the window is visible (macOS stops drawing covered windows, which lowers their cost).
pub fn window_on_screen() -> bool {
    unsafe { vf_window_on_screen() != 0 }
}
pub fn hw_decode_supported(fourcc: &[u8; 4]) -> bool {
    unsafe { vf_hw_decode_supported(u32::from_be_bytes(*fourcc)) != 0 }
}
pub fn presenter_ready() -> bool {
    unsafe { vf_presenter_ready() != 0 }
}
pub fn presenter_failed() -> bool {
    unsafe { vf_presenter_status() == 2 }
}
pub fn presenter_requires_flush() -> bool {
    unsafe { vf_presenter_requires_flush() != 0 }
}
/// The renderer's error description when it failed.
pub fn presenter_error() -> Option<String> {
    let p = unsafe { vf_presenter_error() };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { vf_free(p) };
    Some(s)
}
pub fn presenter_enqueue(pb: PixelBuffer, pts_ns: i64) -> bool {
    unsafe { vf_presenter_enqueue(pb, pts_ns) == 0 }
}
pub fn presenter_set_time(ns: i64, rate: f64) {
    unsafe { vf_presenter_set_time(ns, rate) }
}
pub fn presenter_set_rate(rate: f64) {
    unsafe { vf_presenter_set_rate(rate) }
}
pub fn presenter_time_ns() -> i64 {
    unsafe { vf_presenter_time_ns() }
}
pub fn presenter_flush() {
    unsafe { vf_presenter_flush() }
}
/// Create the display layer for a new video (main thread, synchronous).
pub fn presenter_prepare() {
    unsafe { vf_presenter_prepare() }
}
/// Release the display layer, its frames and its clock. Only after enqueueing has stopped.
pub fn presenter_release() {
    unsafe { vf_presenter_release() }
}
/// Ask the main thread to replace a wedged display layer with a new one (its clock stopped at 0); the frame counters go
/// on. Returns at once; `presenter_replaced` counts replacements done. From the thread that enqueues frames.
pub fn presenter_replace() {
    unsafe { vf_presenter_replace() }
}
pub fn presenter_replaced() -> i32 {
    unsafe { vf_presenter_replaced() }
}

/// The layer's own counters: (frames total, dropped, shown on the optimised compositing path); -1 before the first.
pub fn presenter_metrics() -> (i64, i64, i64) {
    let (mut t, mut d, mut o): (c_long, c_long, c_long) = (0, 0, 0);
    unsafe { vf_presenter_metrics(&mut t, &mut d, &mut o) };
    (t, d, o)
}

/// For the freeze watchdog: (window on screen at the last poll, age of the layer's counters in ms or -1). Any thread.
pub fn presenter_watch() -> (bool, i64) {
    let (mut on, mut age): (c_int, i64) = (0, -1);
    unsafe { vf_presenter_watch(&mut on, &mut age) };
    (on != 0, age)
}

/// Player: the id of the Core Animation context the app hosts, or None when the player shows its own window.
pub fn remote_context_id() -> Option<u32> {
    let id = unsafe { vf_remote_context_id() };
    (id != 0).then_some(id)
}
/// Player: the app's view changed; the display layer follows its size and scale, and the freeze watchdog its visibility.
pub fn remote_set_view(w: f64, h: f64, scale: f64, on_screen: bool) {
    unsafe { vf_remote_set_view(w, h, scale, on_screen as c_int) }
}
/// App: where the video window goes, before the first video.
pub fn set_placer(p: &'static crate::place::Placer) {
    unsafe { vf_set_placer(p) }
}
/// App: a video is starting: its window opens (or stays, when open) and comes to the front. An empty title keeps the
/// window's; `aspect` is the video's width over its height, when known.
pub fn video_open(title: &str, aspect: Option<f64>) {
    let t = cstr(title);
    unsafe { vf_video_open(t.as_ptr(), aspect.unwrap_or(0.0)) }
}
/// App: the video window hosts the player's context (0 keeps the current one).
pub fn video_show(ctx: u32, title: &str, aspect: Option<f64>) {
    let t = cstr(title);
    unsafe { vf_video_show(ctx, t.as_ptr(), aspect.unwrap_or(0.0)) }
}
pub fn video_shape(aspect: f64) {
    unsafe { vf_video_shape(aspect) }
}
/// App: close the video window; what the player drew is let go with it.
pub fn video_hide() {
    unsafe { vf_video_hide() }
}
pub fn video_message(text: &str) {
    let t = cstr(text);
    unsafe { vf_video_message(t.as_ptr()) }
}
/// App: a line under the video window's title, with a button for the sound's languages (empty takes it away;
/// None too, for a new video, where a line the person closed may come back).
pub fn video_notice(text: Option<&str>, sound: bool, signin: bool) {
    let t = text.map(cstr);
    unsafe { vf_video_notice(t.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), sound.into(), signin.into()) }
}
/// Bring another app's process to the front, when macOS allows it.
pub fn activate(pid: u32) {
    unsafe { vf_activate(pid as c_int) }
}
/// App: the display of the window with the keyboard (its CoreGraphics id), 0 without one.
pub fn key_display() -> u32 {
    unsafe { vf_key_display() }
}
/// Where the sign-in window goes on `display`, or on the built-in one for 0: x, y, width and height in points, from the
/// main display's top left. Any process.
pub fn signin_frame(display: u32) -> (i64, i64, i64, i64) {
    let mut f = [0f64; 4];
    unsafe { vf_signin_frame(display, f.as_mut_ptr()) };
    (f[0] as i64, f[1] as i64, f[2] as i64, f[3] as i64)
}
/// App: keep the video window on top of all others, now and for the videos to come.
pub fn video_on_top(on: bool) {
    unsafe { vf_video_on_top(on.into()) }
}
/// App, for the bar: where the video is, its length (0: not known) and what is loaded, in seconds.
pub fn bar_at(at_s: f64, length_s: f64, from_s: f64, to_s: f64) {
    unsafe { vf_bar_at(at_s, length_s, from_s, to_s) }
}
/// App, for the bar: what the video does, and its speed. An empty state is no video.
pub fn bar_state(state: &str, speed: f64) {
    let n = match state {
        "playing" => 1,
        "paused" => 2,
        "ended" => 3,
        "loading" => 4,
        _ => 0,
    };
    unsafe { vf_bar_state(n, speed) }
}
/// App, for the bar: a new video's length, chapters and whether it is live, as JSON.
pub fn bar_about(json: &str) {
    let j = cstr(json);
    unsafe { vf_bar_about(j.as_ptr()) }
}
/// App: how far a jump went, over the picture for a moment ("+30 s").
pub fn video_jump(text: &str, forward: bool) {
    let t = cstr(text);
    unsafe { vf_video_jump(t.as_ptr(), forward.into()) }
}
/// App: the sign over the picture: "off" (a button that turns the sound on), "no_track", anything else none.
pub fn video_sound(state: &str) {
    let n = match state {
        "off" => 1,
        "no_track" => 2,
        _ => 0,
    };
    unsafe { vf_video_sound(n) }
}
/// A language's name in the system's language ("pt-BR": "Portuguese (Brazil)").
pub fn language_name(code: &str) -> Option<String> {
    let c = cstr(code);
    let p = unsafe { vf_language_name(c.as_ptr()) };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { vf_free(p) };
    Some(s)
}
/// App: the video view's (width, height) in points, backing scale, and whether any of it is on screen. Any thread.
pub fn video_view() -> (f64, f64, f64, bool) {
    let (mut w, mut h, mut s, mut on) = (0.0, 0.0, 0.0, 0);
    unsafe { vf_video_view(&mut w, &mut h, &mut s, &mut on) };
    (w, h, s, on != 0)
}
pub fn video_window_id() -> Option<i64> {
    let n = unsafe { vf_video_window_number() } as i64;
    (n > 0).then_some(n)
}
/// App: where the menus send their commands ("toggle", "seek:-10", "set:quality=720", "menu:open", "menu:close").
pub fn set_command_handler(f: CommandFn) {
    unsafe { vf_set_command_handler(f) }
}
/// App: the menus' state as JSON (options, titles, Stats lines); applied on the main thread.
pub fn menu_state(json: &str) {
    let t = cstr(json);
    unsafe { vf_menu_state(t.as_ptr()) }
}
/// The system's default output device (Core Audio id), when there is one.
pub fn default_output_device() -> Option<u32> {
    let d = unsafe { vf_default_output_device() };
    (d != 0).then_some(d)
}
/// A Core Audio device's name, as Sound settings shows it.
pub fn audio_device_name(dev: u32) -> Option<String> {
    let p = unsafe { vf_audio_device_name(dev) };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { vf_free(p) };
    Some(s)
}
/// Call `f` (on a background thread) whenever the system's default output device changes.
pub fn watch_default_output(f: OutputFn) {
    unsafe { vf_watch_default_output(f) }
}

/// Follow how long this output device takes to make a sample heard (None: no delay); `output_delay_ns` has it from then on.
pub fn output_follow(dev: Option<u32>) {
    unsafe { vf_output_follow(dev.unwrap_or(0)) }
}
/// The followed device's delay now: device plus stream latency, as Core Audio reports them. Any thread.
pub fn output_delay_ns() -> i64 {
    unsafe { vf_output_delay_ns() }
}

/// An owned CVPixelBuffer reference.
pub struct OwnedPixelBuffer(PixelBuffer);
unsafe impl Send for OwnedPixelBuffer {}
impl OwnedPixelBuffer {
    /// Take a new reference to a buffer someone else owns.
    ///
    /// # Safety
    /// `pb` must be a valid CVPixelBufferRef.
    pub unsafe fn retain(pb: PixelBuffer) -> Self {
        Self(unsafe { CVPixelBufferRetain(pb) })
    }
    pub fn copy_nv12(w: i32, h: i32, y: &[u8], ys: usize, uv: &[u8], uvs: usize) -> Option<Self> {
        let pb = unsafe { vf_pixelbuffer_from_nv12(w, h, y.as_ptr(), ys, uv.as_ptr(), uvs) };
        (!pb.is_null()).then_some(Self(pb))
    }
    pub fn ptr(&self) -> PixelBuffer {
        self.0
    }
    pub fn has_iosurface(&self) -> bool {
        unsafe { vf_pixelbuffer_has_iosurface(self.0) != 0 }
    }
}
impl Drop for OwnedPixelBuffer {
    fn drop(&mut self) {
        unsafe { CVPixelBufferRelease(self.0) }
    }
}

/// Physical footprint now and the lifetime peak of a process, in bytes (the counters `footprint` reports).
pub fn footprint(pid: i32) -> Option<(u64, u64)> {
    // rusage_info_v4 is 37 u64 words in <sys/resource.h>: ri_phys_footprint is word 9, ri_lifetime_max_phys_footprint 30.
    let mut buf = [0u64; 64];
    let rc = unsafe { proc_pid_rusage(pid, 4, buf.as_mut_ptr() as *mut c_void) };
    (rc == 0).then(|| (buf[9], buf[30]))
}
unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}
