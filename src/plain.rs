//! Windows only: keeps the system from decorating the overlay window, and hides
//! it from screen copies while those are used to read the chosen window. Also
//! deals with players that put themselves on top of everything in full screen.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GW_HWNDPREV, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, IsIconic, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowDisplayAffinity, SetWindowPos, WDA_EXCLUDEFROMCAPTURE, WS_EX_TOPMOST,
};

/// The overlay window, once there is one.
static OVERLAY: AtomicIsize = AtomicIsize::new(0);
static HIDE: AtomicBool = AtomicBool::new(false);
static HIDING_FAILED: AtomicBool = AtomicBool::new(false);

fn is_topmost(window: HWND) -> bool {
    // SAFETY: a handle that is no longer valid only makes the call fail.
    unsafe { GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0 }
}

/// Puts the overlay back above the window it belongs to. Some players, such as
/// MPC-BE, go on top of all other windows in full screen, and once more every
/// time they are clicked.
pub fn keep_above(window: isize) {
    raise(OVERLAY.load(Ordering::Relaxed) as HWND, window as HWND);
}

/// Lifts `overlay` over `window` if it is under it. Returns whether it was.
fn raise(overlay: HWND, window: HWND) -> bool {
    // SAFETY: handles that are no longer valid only make these calls fail.
    unsafe {
        // The overlay is always above windows that are not topmost themselves.
        if overlay.is_null() || IsWindowVisible(overlay) == 0 || !is_topmost(window) {
            return false;
        }
        let mut above = GetWindow(window, GW_HWNDPREV);
        // The order can change meanwhile, so this must not go on forever.
        for _ in 0..1000 {
            if above == overlay {
                return false;
            }
            if above.is_null() {
                break;
            }
            above = GetWindow(above, GW_HWNDPREV);
        }
        let only_order = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
        SetWindowPos(overlay, HWND_TOPMOST, 0, 0, 0, 0, only_order) != 0
    }
}

struct Search {
    process: u32,
    except: HWND,
    found: HWND,
}

/// A separate window that a player opened to fill a whole screen, on top of
/// everything and instead of its main window.
pub fn full_screen_window(process: u32, except: isize) -> Option<isize> {
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: `search` is the one below, which outlives the enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut process = 0;
        // SAFETY: the window is valid during this call.
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        if process == search.process && window != search.except && is_topmost(window) && fills_a_screen(window) {
            search.found = window;
            return 0;
        }
        1
    }
    let mut search = Search { process, except: except as HWND, found: std::ptr::null_mut() };
    // SAFETY: `search` outlives the call. Stopping early counts as a failure,
    // so the result says nothing.
    unsafe { EnumWindows(Some(look), &raw mut search as LPARAM) };
    (!search.found.is_null()).then_some(search.found as isize)
}

fn fills_a_screen(window: HWND) -> bool {
    let mut at = RECT::default();
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: both structures are live, and the size of the second is set.
    unsafe {
        IsWindowVisible(window) != 0
            && IsIconic(window) == 0
            && GetWindowRect(window, &mut at) != 0
            && GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut monitor) != 0
    }
    .then(|| {
        let screen = monitor.rcMonitor;
        (at.left, at.top, at.right, at.bottom) == (screen.left, screen.top, screen.right, screen.bottom)
    })
    .unwrap_or(false)
}

/// Whether a program has the screen to itself, so that no other window shows.
pub fn screen_is_taken() -> bool {
    let mut state = 0;
    // SAFETY: `state` is live during the call.
    unsafe { SHQueryUserNotificationState(&mut state) >= 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN }
}

/// Asks for the overlay to be left out of screen copies from now on. Returns
/// false if Windows refused, in which case the app would read its own furigana.
pub fn hide_from_capture() -> bool {
    HIDE.store(true, Ordering::Relaxed);
    !HIDING_FAILED.load(Ordering::Relaxed)
}

/// Removes the thin border, rounded corners and shadow from a window.
pub fn apply(title: &str) {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    // SAFETY: `title` ends in a zero and outlives the call.
    let window: HWND = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if window.is_null() {
        return;
    }
    OVERLAY.store(window as isize, Ordering::Relaxed);
    const NO_BORDER: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
    let looks = [
        (DWMWA_BORDER_COLOR, NO_BORDER),
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND as u32),
        (DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED as u32),
    ];
    for (attribute, value) in looks {
        // Windows 10 does not know the first two and has no border to remove.
        // SAFETY: the pointer and size describe one live u32.
        unsafe {
            DwmSetWindowAttribute(window, attribute as u32, (&raw const value).cast::<c_void>(), 4);
        }
    }
    if HIDE.load(Ordering::Relaxed) {
        // SAFETY: a plain call on a window of this process.
        let hidden = unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) } != 0;
        HIDING_FAILED.store(!hidden, Ordering::Relaxed);
    }
}

/// The command that a program was started with.
pub fn command_line(process: u32) -> Option<String> {
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    use windows_sys::Win32::Foundation::{CloseHandle, UNICODE_STRING};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    const COMMAND_LINE: i32 = 60;
    // Aligned for the UNICODE_STRING at its start; the text follows it.
    let mut buffer = vec![0u64; 8192 + 2];
    // SAFETY: the handle is closed below, and the buffer's size is passed along.
    let status = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return None;
        }
        let size = (buffer.len() * 8) as u32;
        let status =
            NtQueryInformationProcess(handle, COMMAND_LINE, buffer.as_mut_ptr().cast(), size, std::ptr::null_mut());
        CloseHandle(handle);
        status
    };
    if status < 0 {
        return None;
    }
    // SAFETY: on success the buffer starts with a UNICODE_STRING whose text
    // lies in the same buffer.
    let text = unsafe {
        let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(text.Buffer, text.Length as usize / 2)
    };
    Some(String::from_utf16_lossy(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_NOTOPMOST, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };

    fn window(style: u32, w: i32, h: i32) -> HWND {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let style = style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let none = std::ptr::null_mut();
        // SAFETY: the class name ends in a zero.
        unsafe { CreateWindowExW(style, class.as_ptr(), class.as_ptr(), WS_POPUP | WS_VISIBLE, 0, 0, w, h, none, none, none, std::ptr::null()) }
    }

    #[test]
    fn stays_above_a_player_that_goes_on_top() {
        let overlay = window(WS_EX_TOPMOST, 100, 100);
        let player = window(0, 100, 100);
        assert!(!raise(overlay, player));
        let order = |window: HWND, place: HWND| unsafe {
            SetWindowPos(window, place, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
        };
        // Full screen, and then a click on the player.
        for _ in 0..2 {
            order(player, HWND_NOTOPMOST);
            order(player, HWND_TOPMOST);
            assert!(raise(overlay, player));
            assert!(!raise(overlay, player), "still under the player");
        }

        // A second window of the player over the whole screen.
        let process = std::process::id();
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe { GetMonitorInfoW(MonitorFromWindow(player, MONITOR_DEFAULTTONEAREST), &mut screen) };
        assert_eq!(full_screen_window(process, player as isize), None);
        let full = window(WS_EX_TOPMOST, screen.rcMonitor.right, screen.rcMonitor.bottom);
        assert_eq!(full_screen_window(process, player as isize), Some(full as isize));
        assert_eq!(full_screen_window(process, full as isize), None);
        for window in [overlay, player, full] {
            unsafe { DestroyWindow(window) };
        }
    }
}
