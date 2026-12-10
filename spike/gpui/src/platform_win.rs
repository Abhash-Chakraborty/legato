//! The Win32 calls GPUI doesn't make for us: a recording bar that never takes focus,
//! capture exclusion, and the probes the self-test uses to check both.
//!
//! GPUI's `WindowKind::PopUp` already creates the window with `WS_EX_TOOLWINDOW |
//! WS_EX_TOPMOST` (no taskbar button, above other windows), and `focus: false` shows it
//! with `SW_SHOWNOACTIVATE`. Two things are missing at the pinned revision: the window
//! lacks `WS_EX_NOACTIVATE`, and GPUI's window procedure answers `WM_MOUSEACTIVATE` with
//! `MA_ACTIVATE`, so a click would still bring it to the front and take the keyboard
//! from the app being dictated into. This module adds the style and wraps the window
//! procedure to answer `MA_NOACTIVATE`.

use serde::Serialize;

/// What was done to the bar's window, for the self-test report.
#[derive(Clone, Debug, Default, Serialize)]
pub struct BarWindowReport {
    pub hwnd: isize,
    pub ex_style_before: u32,
    pub ex_style_after: u32,
    pub no_activate: bool,
    pub tool_window: bool,
    pub topmost: bool,
    pub exclude_from_capture_requested: bool,
    /// What `GetWindowDisplayAffinity` reports afterwards (0x11 is excluded).
    pub display_affinity: Option<u32>,
    pub errors: Vec<String>,
}

#[cfg(windows)]
mod imp {
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicIsize, Ordering},
    };

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
                SendInput,
            },
            WindowsAndMessaging::{
                CallWindowProcW, GWL_EXSTYLE, GWLP_WNDPROC, GetForegroundWindow,
                GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
                MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SetCursorPos, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
                WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_MOUSEACTIVATE, WNDPROC, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            },
        },
    };

    use super::BarWindowReport;

    /// GPUI's own window procedure, which the bar's wrapper forwards everything else to.
    /// Every GPUI window shares the same class procedure, so one slot is enough.
    static GPUI_WNDPROC: AtomicIsize = AtomicIsize::new(0);

    pub fn hwnd_of(window: &gpui::Window) -> Option<HWND> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
            _ => None,
        }
    }

    unsafe extern "system" fn bar_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_MOUSEACTIVATE {
            // Take the click without becoming the active window.
            return LRESULT(MA_NOACTIVATE as isize);
        }
        let previous = GPUI_WNDPROC.load(Ordering::Acquire);
        // SAFETY: `previous` is the procedure GetWindowLongPtrW returned for this class,
        // stored before the wrapper was installed.
        let previous: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(previous) };
        unsafe { CallWindowProcW(previous, hwnd, msg, wparam, lparam) }
    }

    pub fn make_non_activating(
        window: &gpui::Window,
        exclude_from_capture: bool,
    ) -> BarWindowReport {
        let mut report = BarWindowReport {
            exclude_from_capture_requested: exclude_from_capture,
            ..Default::default()
        };
        let Some(hwnd) = hwnd_of(window) else {
            report
                .errors
                .push("GPUI gave no Win32 window handle".into());
            return report;
        };
        report.hwnd = hwnd.0 as isize;
        unsafe {
            let before = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            report.ex_style_before = before;
            let after = before | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, after as isize);

            let current = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
            if current != bar_wndproc as usize as isize {
                GPUI_WNDPROC.store(current, Ordering::Release);
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, bar_wndproc as usize as isize);
            }
            // Apply the style change without moving, resizing or activating the window.
            if let Err(e) = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            ) {
                report.errors.push(format!("SetWindowPos: {e}"));
            }
            if exclude_from_capture {
                if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    report.errors.push(format!("SetWindowDisplayAffinity: {e}"));
                }
            } else {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE);
            }
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            report.ex_style_after = style;
            report.no_activate = style & WS_EX_NOACTIVATE.0 != 0;
            report.tool_window = style & WS_EX_TOOLWINDOW.0 != 0;
            report.topmost = style & WS_EX_TOPMOST.0 != 0;
            let mut affinity = 0u32;
            if GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok() {
                report.display_affinity = Some(affinity);
            }
        }
        report
    }

    pub fn foreground_window() -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    pub fn window_hwnd(window: &gpui::Window) -> isize {
        hwnd_of(window).map_or(0, |h| h.0 as isize)
    }

    /// The window's rectangle in physical screen pixels.
    pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(HWND(hwnd as *mut c_void), &mut rect).ok()? };
        Some((rect.left, rect.top, rect.right, rect.bottom))
    }

    /// A real left click at a screen point, through the same input queue a mouse uses.
    pub fn click_at(x: i32, y: i32) -> Result<(), String> {
        unsafe {
            SetCursorPos(x, y).map_err(|e| format!("SetCursorPos: {e}"))?;
            let input = |flags| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let inputs = [input(MOUSEEVENTF_LEFTDOWN), input(MOUSEEVENTF_LEFTUP)];
            let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            if sent as usize != inputs.len() {
                return Err(format!("SendInput sent {sent} of {} events", inputs.len()));
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::BarWindowReport;

    pub fn make_non_activating(
        _window: &gpui::Window,
        exclude_from_capture: bool,
    ) -> BarWindowReport {
        BarWindowReport {
            exclude_from_capture_requested: exclude_from_capture,
            errors: vec!["The bar's window styles are Windows only".into()],
            ..Default::default()
        }
    }

    pub fn foreground_window() -> isize {
        0
    }

    pub fn window_hwnd(_window: &gpui::Window) -> isize {
        0
    }

    pub fn window_rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub fn click_at(_x: i32, _y: i32) -> Result<(), String> {
        Err("Windows only".into())
    }
}

pub use imp::{click_at, foreground_window, make_non_activating, window_hwnd, window_rect};
