//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first constrains it (its
//! constrained-change routines run), then suspends it (its suspend routines
//! run, and it has a second to save) and then ends the process. Closing the
//! title's window does the same here; a new launch then starts `victory`
//! again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

/// A suspend routine (`quiesced`) or a constrained-change routine
/// (`constrained`): both take a flag and the title's context.
type Routine = extern "system" fn(flag: u8, context: *mut c_void);

/// Registration id, routine and context.
type Registration = (usize, Routine, usize);

/// Each suspend routine.
static ROUTINES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// Each constrained-change routine.
static CONSTRAINED: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn routines() -> MutexGuard<'static, Vec<Registration>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

fn constrained() -> MutexGuard<'static, Vec<Registration>> {
    CONSTRAINED.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

/// Adds `routine` to `list` and writes its registration id.
fn register(
    mut list: MutexGuard<'static, Vec<Registration>>,
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    list.push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(routines(), routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    routines().retain(|&(id, ..)| id != registration);
}

/// The host's own version never calls the routine (a desktop app is never
/// constrained), so a title waiting for it would never suspend.
pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(constrained(), routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    constrained().retain(|&(id, ..)| id != registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("victory.wndproc");

/// Property on a fullscreen title window holding its pillarbox/letterbox backdrop `HWND`.
const BACKDROP_PROP: PCWSTR = w!("victory.backdrop.hwnd");

/// Window class of the pure-black fullscreen backdrop window.
const BACKDROP_CLASS: PCWSTR = w!("victory.backdrop");

/// Fullscreen, the English keyboard and the mouse capture are asked for
/// (`=1`, or the F1 menu): left unset, the window and input stay as before.
pub(super) fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

fn monitor_rect(hwnd: HWND) -> RECT {
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: RECT,
        work: RECT,
        flags: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromWindow(hwnd: HWND, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
    }
    // SAFETY: `MonitorFromWindow` accepts any `HWND`; `info.size` is set to `sizeof(MONITORINFO)`.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !monitor.is_null() {
            let mut info = MonitorInfo {
                size: size_of::<MonitorInfo>() as u32,
                monitor: RECT::default(),
                work: RECT::default(),
                flags: 0,
            };
            if GetMonitorInfoW(monitor, &mut info) != 0
                && info.monitor.right > info.monitor.left
                && info.monitor.bottom > info.monitor.top
            {
                return info.monitor;
            }
        }
        RECT {
            left: 0,
            top: 0,
            right: wm::GetSystemMetrics(wm::SM_CXSCREEN),
            bottom: wm::GetSystemMetrics(wm::SM_CYSCREEN),
        }
    }
}

/// Computes `(fx, fy, fw, fh)` for borderless fullscreen on `monitor`.
/// Preserves `(orig_width, orig_height)` aspect ratio and centers inside
/// `monitor` unless `res` (`VICTORY_FULLSCREEN_RES`) is set or `stretch`
/// (`VICTORY_FULLSCREEN_STRETCH=1`) is requested.
fn fullscreen_bounds(
    monitor: &RECT,
    orig_width: i32,
    orig_height: i32,
    res: Option<(i32, i32)>,
    stretch: bool,
) -> (i32, i32, i32, i32) {
    let mw = monitor.right - monitor.left;
    let mh = monitor.bottom - monitor.top;
    if let Some((rw, rh)) = res {
        return (monitor.left, monitor.top, rw, rh);
    }
    if stretch || orig_width <= 0 || orig_height <= 0 || mw <= 0 || mh <= 0 {
        return (monitor.left, monitor.top, mw, mh);
    }
    let lhs = i64::from(mw) * i64::from(orig_height);
    let rhs = i64::from(mh) * i64::from(orig_width);
    let (fw, fh) = if lhs == rhs {
        (mw, mh)
    } else if lhs > rhs {
        let fw = ((rhs + i64::from(orig_height) / 2) / i64::from(orig_height)) as i32;
        (fw.clamp(1, mw), mh)
    } else {
        let fh = ((lhs + i64::from(orig_width) / 2) / i64::from(orig_width)) as i32;
        (mw, fh.clamp(1, mh))
    };
    let fx = monitor.left + (mw - fw) / 2;
    let fy = monitor.top + (mh - fh) / 2;
    (fx, fy, fw, fh)
}

extern "system" fn backdrop_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    const WM_MOUSEACTIVATE_MSG: u32 = 0x0021;
    const MA_NOACTIVATEANDEAT_RES: LRESULT = 4;
    if message == WM_MOUSEACTIVATE_MSG {
        return MA_NOACTIVATEANDEAT_RES;
    }
    // SAFETY: default procedure for our inert backdrop window.
    unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn create_backdrop(monitor: &RECT) -> HWND {
    const BLACK_BRUSH: i32 = 4;
    #[repr(C)]
    struct WndClassExW {
        size: u32,
        style: u32,
        wnd_proc: Option<extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
        cls_extra: i32,
        wnd_extra: i32,
        instance: HINSTANCE,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu_name: PCWSTR,
        class_name: PCWSTR,
        icon_sm: *mut c_void,
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetStockObject(kind: i32) -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
    }
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        // SAFETY: `WndClassExW` matches Win32 `WNDCLASSEXW` and references a
        // static wide class name and the stock black brush.
        unsafe {
            let wc = WndClassExW {
                size: size_of::<WndClassExW>() as u32,
                style: 0,
                wnd_proc: Some(backdrop_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance: std::ptr::null_mut(),
                icon: std::ptr::null_mut(),
                cursor: std::ptr::null_mut(),
                background: GetStockObject(BLACK_BRUSH),
                menu_name: std::ptr::null(),
                class_name: BACKDROP_CLASS,
                icon_sm: std::ptr::null_mut(),
            };
            let _ = RegisterClassExW(&wc);
        }
    });
    let mw = monitor.right - monitor.left;
    let mh = monitor.bottom - monitor.top;
    // SAFETY: unowned top-level popup (`parent` = null so `GetParent` never
    // returns an owner and `capture_mouse` stays unaffected).
    unsafe {
        wm::CreateWindowExW(
            wm::WS_EX_NOACTIVATE | wm::WS_EX_TOOLWINDOW | wm::WS_EX_TRANSPARENT,
            BACKDROP_CLASS,
            w!(""),
            wm::WS_POPUP,
            monitor.left,
            monitor.top,
            mw,
            mh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    }
}

fn sync_backdrop(hwnd: HWND, show: bool) {
    // SAFETY: runs on the window's thread; `backdrop` is our unowned popup.
    unsafe {
        let backdrop = wm::GetPropW(hwnd, BACKDROP_PROP) as HWND;
        if backdrop.is_null() {
            return;
        }
        if show && wm::IsIconic(hwnd) == 0 {
            let rc = monitor_rect(hwnd);
            wm::SetWindowPos(
                backdrop,
                hwnd,
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
            );
        } else {
            wm::ShowWindow(backdrop, wm::SW_HIDE);
        }
    }
}

fn fullscreen(hwnd: HWND, orig_width: i32, orig_height: i32) {
    if !enabled("VICTORY_FULLSCREEN") {
        return;
    }
    let rc_monitor = monitor_rect(hwnd);
    let mw = rc_monitor.right - rc_monitor.left;
    let mh = rc_monitor.bottom - rc_monitor.top;
    let res = std::env::var("VICTORY_FULLSCREEN_RES")
        .ok()
        .as_deref()
        .and_then(parse_window_limit);
    let stretch = enabled("VICTORY_FULLSCREEN_STRETCH");
    let (fx, fy, fw, fh) = fullscreen_bounds(&rc_monitor, orig_width, orig_height, res, stretch);
    // SAFETY: this thread owns the newly created top-level window.
    unsafe {
        let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongW(hwnd, wm::GWL_EXSTYLE) as u32;
        wm::SetWindowLongW(hwnd, wm::GWL_STYLE, ((style & !wm::WS_OVERLAPPEDWINDOW) | wm::WS_POPUP) as i32);
        wm::SetWindowLongW(hwnd, wm::GWL_EXSTYLE, (ex & !(wm::WS_EX_CLIENTEDGE | wm::WS_EX_WINDOWEDGE | wm::WS_EX_DLGMODALFRAME | wm::WS_EX_STATICEDGE)) as i32);
        wm::SetWindowPos(hwnd, std::ptr::null_mut(), fx, fy, fw, fh,
            wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE);
        if (fw, fh) != (mw, mh) && mw > 0 && mh > 0 && orig_width >= 640 && orig_height >= 360 {
            let backdrop = create_backdrop(&rc_monitor);
            if !backdrop.is_null() {
                wm::SetPropW(hwnd, BACKDROP_PROP, backdrop);
                if wm::IsWindowVisible(hwnd) != 0 {
                    wm::SetWindowPos(
                        backdrop,
                        hwnd,
                        rc_monitor.left,
                        rc_monitor.top,
                        mw,
                        mh,
                        wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
                    );
                }
            }
        }
    }
}

fn english_input() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
    if !enabled("VICTORY_IME_ENGLISH") {
        return;
    }
    // SAFETY: enumerate loaded layouts; activate only on the window's thread.
    unsafe {
        static ENGLISH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let layout = *ENGLISH.get_or_init(|| {
            let mut layouts = vec![std::ptr::null_mut(); kb::GetKeyboardLayoutList(0, std::ptr::null_mut()).max(0) as usize];
            let count = kb::GetKeyboardLayoutList(layouts.len() as i32, layouts.as_mut_ptr()).max(0) as usize;
            let found = layouts.iter().take(count).find(|&&h| h as usize & 0xffff_ffff == 0x0409_0409).copied();
            if found.is_none() { tracing::warn!("en-US keyboard layout unavailable; keeping current input language"); }
            found.unwrap_or(std::ptr::null_mut()) as usize
        });
        if layout != 0 { kb::ActivateKeyboardLayout(layout as kb::HKL, 0); }
    }
}

#[derive(Default)]
struct MouseCapture {
    window: usize,
    center: (i32, i32),
    reference: Option<(i32, i32)>,
    hidden: i32,
}
static MOUSE_CAPTURE: std::sync::LazyLock<Mutex<MouseCapture>> =
    std::sync::LazyLock::new(|| Mutex::new(MouseCapture::default()));

fn capture_mouse(hwnd: HWND, active: bool) {
    if !enabled("VICTORY_MOUSE_CAPTURE") { return; }
    let mut state = MOUSE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: runs on the window thread; local geometry, balanced cursor count.
    unsafe {
        if active && !wm::GetParent(hwnd).is_null() { return; }
        let active = active && wm::GetForegroundWindow() == hwnd && wm::IsIconic(hwnd) == 0;
        if !active {
            if state.window == hwnd as usize {
                wm::ClipCursor(std::ptr::null());
                for _ in 0..state.hidden { wm::ShowCursor(1); }
                *state = MouseCapture::default();
            }
            return;
        }
        if state.window != 0 && state.window != hwnd as usize { return; }
        let (mut area, mut origin) = (RECT::default(), POINT::default());
        if wm::GetClientRect(hwnd, &mut area) == 0 || ClientToScreen(hwnd, &mut origin) == 0
            || area.right <= 0 || area.bottom <= 0 { return; }
        let center = (origin.x + area.right / 2, origin.y + area.bottom / 2);
        area.left += origin.x; area.right += origin.x;
        area.top += origin.y; area.bottom += origin.y;
        if wm::ClipCursor(&area) == 0 { return; }
        if state.window == 0 {
            state.hidden = 1 + (wm::ShowCursor(0) + 1).max(0);
            for _ in 1..state.hidden { wm::ShowCursor(0); }
        }
        if state.center != center { state.reference = None; }
        state.window = hwnd as usize;
        state.center = center;
    }
}

pub(super) fn captured_mouse_delta() -> Option<(i64, i64)> {
    if !enabled("VICTORY_MOUSE_CAPTURE") { return None; }
    let mut state = MOUSE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: sampling and warping serialize with capture/focus messages.
    unsafe {
        if state.window == 0 || wm::GetForegroundWindow() as usize != state.window { return None; }
        let mut point = POINT::default();
        if wm::GetCursorPos(&mut point) == 0 { state.reference = None; return None; }
        let point = (point.x, point.y);
        let warp = std::env::var_os("VICTORY_MOUSE_WARP").is_some_and(|v| v == "1");
        let warped = (warp && wm::SetCursorPos(state.center.0, state.center.1) != 0)
            .then_some(state.center);
        Some(mouse_motion(&mut state.reference, point, warped))
    }
}

fn mouse_motion(reference: &mut Option<(i32, i32)>, point: (i32, i32), warped: Option<(i32, i32)>) -> (i64, i64) {
    let delta = reference.map_or((0, 0), |(x, y)|
        (i64::from(point.0) - i64::from(x), i64::from(point.1) - i64::from(y)));
    *reference = Some(warped.unwrap_or(point));
    delta
}

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let frame = window_frame(style, ex_style, !menu.is_null());
    let (orig_width, orig_height) = client_size_of_request(width, height, frame);
    let (x, y, width, height) = fit(parent, frame, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd, orig_width, orig_height);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let frame = window_frame(style, ex_style, !menu.is_null());
    let (orig_width, orig_height) = client_size_of_request(width, height, frame);
    let (x, y, width, height) = fit(parent, frame, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd, orig_width, orig_height);
    hwnd
}

fn window_frame(style: u32, ex_style: u32, has_menu: bool) -> (i32, i32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AdjustWindowRectEx(rect: *mut RECT, style: u32, menu: i32, ex_style: u32) -> i32;
    }
    if style & wm::WS_POPUP != 0 {
        return (0, 0);
    }
    let mut frame = RECT::default();
    // SAFETY: `frame` is a zeroed stack `RECT`.
    if unsafe { AdjustWindowRectEx(&mut frame, style, i32::from(has_menu), ex_style) } == 0 {
        return (0, 0);
    }
    ((frame.right - frame.left).max(0), (frame.bottom - frame.top).max(0))
}

fn client_size_of_request(width: i32, height: i32, (fw, fh): (i32, i32)) -> (i32, i32) {
    if (fw > 0 || fh > 0) && width > fw && height > fh {
        let (cw, ch) = (width - fw, height - fh);
        let unadjusted_standard = i64::from(width) * 9 == i64::from(height) * 16
            || i64::from(width) * 3 == i64::from(height) * 4;
        let adjusted_standard = i64::from(cw) * 9 == i64::from(ch) * 16
            || i64::from(cw) * 3 == i64::from(ch) * 4;
        if adjusted_standard && !unadjusted_standard {
            return (cw, ch);
        }
    }
    (width, height)
}

fn fit_framed(
    area: &RECT,
    width: i32,
    height: i32,
    frame: (i32, i32),
    limit: Option<(i32, i32)>,
) -> (i32, i32) {
    let base = fit_with_limit(area, width, height, limit);
    let (fw, fh) = frame;
    if base == (width, height) || (fw == 0 && fh == 0) {
        return base;
    }
    let client_area = RECT {
        left: area.left,
        top: area.top,
        right: area.right - fw,
        bottom: area.bottom - fh,
    };
    if client_area.right <= client_area.left || client_area.bottom <= client_area.top {
        return base;
    }
    let (cw, ch) = client_size_of_request(width, height, frame);
    let max_w = limit.map_or(client_area.right - client_area.left, |(lw, _)| {
        (client_area.right - client_area.left).min((lw - fw).max(1))
    });
    let max_h = limit.map_or(client_area.bottom - client_area.top, |(_, lh)| {
        (client_area.bottom - client_area.top).min((lh - fh).max(1))
    });
    if cw <= 0 || ch <= 0 {
        return base;
    }
    if cw <= max_w && ch <= max_h {
        return (cw + fw, ch + fh);
    }
    let (fitted_cw, fitted_ch) = if i64::from(max_w) * i64::from(ch) <= i64::from(max_h) * i64::from(cw) {
        (max_w, ((i64::from(ch) * i64::from(max_w)) / i64::from(cw)).max(1) as i32)
    } else {
        (((i64::from(cw) * i64::from(max_h)) / i64::from(ch)).max(1) as i32, max_h)
    };
    (fitted_cw + fw, fitted_ch + fh)
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its client area's proportions, and centred; what it shows is scaled to it
/// (the swap chain stretches). `VICTORY_WINDOW_MAX=WIDTHxHEIGHT` applies a
/// smaller limit without changing the title's render targets.
fn fit(
    parent: HWND,
    frame: (i32, i32),
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let limit = window_limit();
    let fitted = fit_framed(&area, width, height, frame, limit);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::info!(width, height, to = ?fitted, ?frame, ?limit, "title window fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

fn parse_window_limit(value: &str) -> Option<(i32, i32)> {
    let (width, height) = value.trim().split_once(['x', 'X'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn window_limit() -> Option<(i32, i32)> {
    static LIMIT: std::sync::OnceLock<Option<(i32, i32)>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let value = std::env::var_os("VICTORY_WINDOW_MAX")?;
        let parsed = value.to_str().and_then(parse_window_limit);
        if parsed.is_none() {
            tracing::warn!(
                ?value,
                "ignoring invalid VICTORY_WINDOW_MAX; expected positive WIDTHxHEIGHT"
            );
        }
        parsed
    })
}

fn fit_with_limit(
    area: &RECT,
    width: i32,
    height: i32,
    limit: Option<(i32, i32)>,
) -> (i32, i32) {
    let Some((max_width, max_height)) = limit else {
        return fit_into(area, width, height);
    };
    let bounded = RECT {
        left: 0,
        top: 0,
        right: (area.right - area.left).min(max_width),
        bottom: (area.bottom - area.top).min(max_height),
    };
    fit_into(&bounded, width, height)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Ensures the main top-level title window claims foreground focus once on its
/// owning thread so NVIDIA's background-window Present limiter (~18.9 FPS) does
/// not throttle gameplay when launched from a console or script.
fn ensure_initial_foreground(hwnd: HWND) {
    static FOCUSED_ONCE: AtomicBool = AtomicBool::new(false);
    // SAFETY: only called from `hook` and `window_proc`, both on `hwnd`'s own thread.
    unsafe {
        if hwnd.is_null()
            || !wm::GetParent(hwnd).is_null()
            || wm::IsWindowVisible(hwnd) == 0
            || wm::IsIconic(hwnd) != 0
        {
            return;
        }
        let mut rc = RECT::default();
        if wm::GetClientRect(hwnd, &mut rc) == 0
            || rc.right - rc.left < 640
            || rc.bottom - rc.top < 360
        {
            return;
        }
        if !FOCUSED_ONCE.swap(true, Ordering::Relaxed) {
            let _ = wm::AllowSetForegroundWindow(wm::ASFW_ANY);
            let _ = wm::BringWindowToTop(hwnd);
            if wm::GetForegroundWindow() != hwnd {
                let _ = wm::SetForegroundWindow(hwnd);
            }
        }
    }
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND, orig_width: i32, orig_height: i32) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        const BLACK_BRUSH: i32 = 4;
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn GetStockObject(kind: i32) -> *mut c_void;
        }
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
        if wm::GetParent(hwnd).is_null() {
            let black = GetStockObject(BLACK_BRUSH);
            wm::SetClassLongPtrW(hwnd, wm::GCLP_HBRBACKGROUND, black as isize);
            fullscreen(hwnd, orig_width, orig_height);
            ensure_initial_foreground(hwnd);
            english_input();
            capture_mouse(hwnd, true);
        }
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == wm::WM_SETFOCUS {
        english_input();
    }
    match message {
        wm::WM_KILLFOCUS | wm::WM_NCDESTROY => capture_mouse(hwnd, false),
        wm::WM_ACTIVATE => {
            let active = wparam & 0xffff != wm::WA_INACTIVE as usize;
            sync_backdrop(hwnd, active);
            capture_mouse(hwnd, active);
        }
        wm::WM_SIZE => {
            if wparam == wm::SIZE_MINIMIZED as usize {
                sync_backdrop(hwnd, false);
            }
            capture_mouse(hwnd, true);
        }
        wm::WM_SHOWWINDOW => {
            sync_backdrop(hwnd, wparam != 0);
        }
        wm::WM_SETFOCUS | wm::WM_MOVE => capture_mouse(hwnd, true),
        wm::WM_ERASEBKGND => {
            const BLACK_BRUSH: i32 = 4;
            #[link(name = "gdi32")]
            unsafe extern "system" {
                fn GetStockObject(kind: i32) -> *mut c_void;
            }
            #[link(name = "user32")]
            unsafe extern "system" {
                fn FillRect(hdc: *mut c_void, rc: *const RECT, brush: *mut c_void) -> i32;
            }
            let mut rect = RECT::default();
            // SAFETY: `hwnd` is a valid window on this thread and `wparam` is the erase HDC.
            unsafe {
                if wm::GetClientRect(hwnd, &mut rect) != 0 {
                    FillRect(wparam as *mut c_void, &rect, GetStockObject(BLACK_BRUSH));
                }
            }
            return 1;
        }
        _ => {}
    }
    // A user close (close button, Alt+F4, window or taskbar menu); a
    // console title never sees one, nor a WM_CLOSE from it.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
            let backdrop = wm::GetPropW(hwnd, BACKDROP_PROP);
            if !backdrop.is_null() {
                wm::RemovePropW(hwnd, BACKDROP_PROP);
                wm::DestroyWindow(backdrop as HWND);
            }
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        let res = wm::CallWindowProcW(title, hwnd, message, wparam, lparam);
        if (message == wm::WM_SHOWWINDOW && wparam != 0) || message == wm::WM_WINDOWPOSCHANGED {
            ensure_initial_foreground(hwnd);
            capture_mouse(hwnd, true);
        }
        res
    }
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let constrain = constrained().clone();
    let suspend = routines().clone();
    tracing::info!(
        constrained = constrain.len(),
        routines = suspend.len(),
        "{why}: suspending the title"
    );
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("{how}; ending the title");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        constrain_then_suspend(&constrain, &suspend);
        finish("title suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("title did not finish suspending in time");
    });
}

/// Runs the constrained-change routines (constrained), then the suspend
/// routines (quiesced), as the console does when it suspends a title.
/// Grand Theft Auto VI's suspend routine waits for a state that only its
/// constrained routine brings about; called alone it never returns.
fn constrain_then_suspend(constrain: &[Registration], suspend: &[Registration]) {
    for &(_, routine, context) in constrain.iter().chain(suspend) {
        routine(1, context as *mut c_void);
    }
}

/// Set in the environment of a relaunched `victory`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "VICTORY_RELAUNCHED_FROM";

/// Starts `victory` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunched"),
        Err(e) => tracing::warn!(%e, "relaunch failed; the title just ends"),
    }
}

/// In a relaunched `victory`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // A pad left rumbling would run on until it is switched off.
    crate::modules::gameinput::stop_rumble();
    // Compiled host pipelines kept for the next run.
    #[cfg(windows)]
    victory_gpu::pipeline::save_pipeline_cache();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_reference_handles_focus_reset_and_warp() {
        if !enabled("VICTORY_MOUSE_CAPTURE") { assert_eq!(captured_mouse_delta(), None); }
        let mut reference = None;
        assert_eq!(mouse_motion(&mut reference, (480, 390), None), (0, 0));
        assert_eq!(mouse_motion(&mut reference, (500, 400), None), (20, 10));
        reference = None; // Refocus never reports motion from another application.
        assert_eq!(mouse_motion(&mut reference, (500, 400), Some((960, 540))), (0, 0));
        assert_eq!(mouse_motion(&mut reference, (970, 535), Some((960, 540))), (10, -5));
        assert_eq!(mouse_motion(&mut reference, (960, 540), None), (0, 0));
        assert_eq!(reference, Some((960, 540))); // Failed/disabled warp uses the sample.
    }

    extern "system" fn noop(_: u8, _: *mut c_void) {}

    #[test]
    fn registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        UnregisterAppStateChangeNotification(a);
        let left: Vec<_> = routines().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    #[test]
    fn constrained_registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(None, std::ptr::null_mut(), &mut a),
            ERROR_INVALID_PARAMETER
        );
        UnregisterAppConstrainedChangeNotification(a);
        let left: Vec<_> = constrained().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    /// What `recording_routine` saw: (context, flag) per call, in order.
    static CALLS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());

    extern "system" fn recording_routine(flag: u8, context: *mut c_void) {
        CALLS.lock().unwrap().push((context as usize, flag));
    }

    #[test]
    fn constrained_routines_run_before_suspend_routines() {
        let r: Routine = recording_routine;
        constrain_then_suspend(&[(1, r, 10), (2, r, 11)], &[(3, r, 20), (4, r, 21)]);
        assert_eq!(*CALLS.lock().unwrap(), [(10, 1), (11, 1), (20, 1), (21, 1)]);
    }

    #[test]
    fn oversized_windows_shrink_to_the_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(
            fit_into(&area, wm::CW_USEDEFAULT, 0),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_fits_4k_into_1080p() {
        let area = RECT {
            left: 100,
            top: 50,
            right: 2660,
            bottom: 1490,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((1920, 1080))), (1920, 1080));
        assert_eq!(fit_with_limit(&area, 640, 480, Some((1920, 1080))), (640, 480));
        assert_eq!(fit_with_limit(&area, 3840, 2160, None), (2560, 1440));
    }

    #[test]
    fn configured_window_limit_still_respects_the_work_area() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((2560, 1440))), (1848, 1040));
        assert_eq!(
            fit_with_limit(&area, wm::CW_USEDEFAULT, 0, Some((1920, 1080))),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_preserves_non_widescreen_proportions() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(fit_with_limit(&area, 1600, 1200, Some((1920, 1080))), (1440, 1080));
    }

    #[test]
    fn window_limit_requires_two_positive_dimensions() {
        assert_eq!(parse_window_limit("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_window_limit(" 1920 X 1080 "), Some((1920, 1080)));
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "-1x1080",
            "1920x-1",
            "1920x1080x2",
            "2147483648x1080",
        ] {
            assert_eq!(parse_window_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn hooked_windows_still_reach_the_title_procedure() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("before"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        let mut text = [0u16; 16];
        // SAFETY: our window; the buffer holds 16 characters.
        unsafe {
            assert_eq!(wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32 & wm::WS_POPUP != 0, enabled("VICTORY_FULLSCREEN"));
            wm::SetWindowTextW(hwnd, w!("after"));
            let n = wm::GetWindowTextW(hwnd, text.as_mut_ptr(), 16);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "after");
            assert!(!wm::GetPropW(hwnd, TITLE_PROC).is_null());
            wm::DestroyWindow(hwnd);
        }
    }

    thread_local! {
        /// The system commands `recording` received, low four bits cleared.
        static COMMANDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for a title's procedure: notes system commands and acts
    /// on none of them (no menu loop, no minimising).
    extern "system" fn recording(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_SYSCOMMAND {
            COMMANDS.with(|c| c.borrow_mut().push(wparam & 0xFFF0));
            return 0;
        }
        // SAFETY: the system's default procedure, called as the system would.
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn the_keyboard_menu_never_reaches_the_title() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("menu"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        // SAFETY: our window, owned by this thread, so each message is
        // handled before SendMessageW returns. `recording` stands in for the
        // title's procedure and the original is put back before the window
        // is destroyed.
        unsafe {
            let title = wm::GetPropW(hwnd, TITLE_PROC);
            wm::SetPropW(hwnd, TITLE_PROC, recording as *const () as *mut c_void);
            let command = |c: u32, key: u8| {
                wm::SendMessageW(hwnd, wm::WM_SYSCOMMAND, c as usize, LPARAM::from(key))
            };
            command(wm::SC_KEYMENU, 0); // Alt or F10
            command(wm::SC_KEYMENU, b' '); // Alt+Space
            command(wm::SC_KEYMENU | 1, 0); // the low bits are the system's
            command(wm::SC_MINIMIZE, 0);
            wm::SetPropW(hwnd, TITLE_PROC, title);
            wm::DestroyWindow(hwnd);
        }
        let seen = COMMANDS.with(|c| c.borrow().clone());
        assert_eq!(seen, [wm::SC_MINIMIZE as usize]);
    }

    #[test]
    fn ultrawide_fullscreen_preserves_aspect_ratio_and_centers() {
        let ultrawide = RECT { left: 0, top: 0, right: 3440, bottom: 1440 };
        assert_eq!(fullscreen_bounds(&ultrawide, 3840, 2160, None, false), (440, 0, 2560, 1440));
        assert_eq!(fullscreen_bounds(&ultrawide, 2560, 1440, None, false), (440, 0, 2560, 1440));
        assert_eq!(fullscreen_bounds(&ultrawide, 3840, 2160, None, true), (0, 0, 3440, 1440));
        assert_eq!(fullscreen_bounds(&ultrawide, 3840, 2160, Some((2560, 1440)), false), (0, 0, 2560, 1440));

        let uhd = RECT { left: 0, top: 0, right: 3840, bottom: 2160 };
        assert_eq!(fullscreen_bounds(&uhd, 2560, 1440, None, false), (0, 0, 3840, 2160));

        let tall = RECT { left: 0, top: 0, right: 1920, bottom: 1200 };
        assert_eq!(fullscreen_bounds(&tall, 3840, 2160, None, false), (0, 60, 1920, 1080));

        let secondary = RECT { left: -3440, top: 0, right: 0, bottom: 1440 };
        assert_eq!(fullscreen_bounds(&secondary, 3840, 2160, None, false), (-3000, 0, 2560, 1440));
    }

    #[test]
    fn framed_window_fit_preserves_client_aspect_ratio() {
        let area = RECT { left: 0, top: 0, right: 3440, bottom: 1400 };
        let frame = (16, 39);
        let (w, h) = fit_framed(&area, 3840, 2160, frame, None);
        assert_eq!((w, h), (2435, 1400));
        assert_eq!((w - frame.0, h - frame.1), (2419, 1361));
        assert_eq!(fit_framed(&area, 3856, 2199, frame, None), (2435, 1400));
        assert_eq!(fit_framed(&area, 1280, 720, frame, None), (1280, 720));
    }
}
