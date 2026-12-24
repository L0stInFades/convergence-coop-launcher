//! The window: creation, messages, and the frame loop.

// They are const. Clippy misreads what the macro expands to on windows-gnu.
#![allow(clippy::missing_const_for_thread_local)]

mod app;
mod art;
mod clipboard;
mod paint;
mod render;

use std::{cell::RefCell, panic};

use windows::{
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_TIMEOUT, WPARAM,
        },
        Graphics::{
            Dwm::{
                DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_ROUND, DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
            },
            Gdi::{
                BLACK_BRUSH, DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
                GetStockObject, HBRUSH, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
                MonitorFromWindow, ScreenToClient,
            },
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx},
            LibraryLoader::GetModuleHandleW,
            Threading::{CreateMutexW, WaitForSingleObject},
        },
        UI::{
            Controls::{MARGINS, WM_MOUSELEAVE},
            HiDpi::GetDpiForWindow,
            Input::{
                Ime::{HIMC, ImmAssociateContext},
                KeyboardAndMouse::{
                    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_ESCAPE, VK_RETURN, VK_SPACE,
                },
            },
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, Result, w},
};

use crate::engine;
use app::{App, GRIP, Input, SIZE, caption_button};

const CLASS: PCWSTR = w!("ConvergenceCoopLauncher");
const TITLE: PCWSTR = w!("联机法魂二合一 Launcher");

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static INPUTS: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
}

/// Runs the launcher until its window closes.
pub fn run() {
    panic::set_hook(Box::new(|info| engine::note(&engine::vault(), &format!("内部错误 {info}"))));
    if !only_instance() {
        return;
    }
    // For the folder picker. Without it only that one dialog fails to open.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if let Err(error) = open().and_then(pump) {
        let text = HSTRING::from(format!("界面无法显示：{}", error.message()));
        unsafe { MessageBoxW(None, &text, TITLE, MB_ICONERROR) };
    }
}

/// Claims the launcher for this process. If another one is showing, brings it
/// forward instead; if another one is just closing, waits for it to be gone.
fn only_instance() -> bool {
    const FAREWELL_MS: u32 = 8000;
    unsafe {
        // Never released: ending the process gives it up.
        let Ok(claim) = CreateMutexW(None, true, w!(r"Local\ConvergenceCoopLauncher")) else {
            return true;
        };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        if let Ok(window) = FindWindowW(CLASS, None) {
            engine::win::bring_to_front(window);
            return false;
        }
        WaitForSingleObject(claim, FAREWELL_MS) != WAIT_TIMEOUT
    }
}

fn open() -> Result<HWND> {
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        // Resource 1 of app.rc.
        let icon = |metric| {
            let size = GetSystemMetrics(metric);
            LoadImageW(Some(module), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_SHARED)
                .map(|icon| HICON(icon.0))
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: module,
            hIcon: icon(SM_CXICON)?,
            hIconSm: icon(SM_CXSMICON)?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let window = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            TITLE,
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(module),
            None,
        )?;
        decorate(window);
        // The password is plain ASCII; an input method would only get in the way.
        ImmAssociateContext(window, HIMC::default());
        place(window, None);

        let app = App::new(window, refresh_rate())?;
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        Ok(window)
    }
}

/// Shadow, rounded corners and a dim gold outline from the compositor.
fn decorate(window: HWND) {
    fn set<T>(window: HWND, attribute: DWMWINDOWATTRIBUTE, value: T) {
        // Cosmetic: older systems simply lack some of these.
        let _ = unsafe {
            DwmSetWindowAttribute(window, attribute, (&raw const value).cast(), size_of::<T>() as u32)
        };
    }
    const OUTLINE: u32 = 0x00_2E_46_55; // 0x00BBGGRR
    set(window, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL(1));
    set(window, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    set(window, DWMWA_BORDER_COLOR, OUTLINE);
    let sheet = MARGINS { cyBottomHeight: 1, ..Default::default() };
    let _ = unsafe { DwmExtendFrameIntoClientArea(window, &sheet) };
}

/// Sizes the window for its monitor, shrinking when the interface would not
/// fit. Without a corner it is centred.
fn place(window: HWND, corner: Option<(i32, i32)>) {
    unsafe {
        let monitor = match corner {
            Some(_) => MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY),
            None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let area = info.rcWork;
        let (room_x, room_y) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
        let scale =
            (GetDpiForWindow(window) as f32 / 96.0).min(room_x * 0.96 / SIZE.0).min(room_y * 0.96 / SIZE.1);
        let (width, height) = ((SIZE.0 * scale).round(), (SIZE.1 * scale).round());
        let (x, y) = corner.unwrap_or((
            area.left + ((room_x - width) / 2.0) as i32,
            area.top + ((room_y - height) / 2.0) as i32,
        ));
        let _ = SetWindowPos(
            window,
            None,
            x,
            y,
            width as i32,
            height as i32,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn refresh_rate() -> u32 {
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let known = unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    if known { mode.dmDisplayFrequency } else { 60 }
}

fn pump(window: HWND) -> Result<()> {
    let mut message = MSG::default();
    loop {
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    APP.with(|cell| cell.borrow_mut().take());
                    return Ok(());
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if IsWindow(Some(window)).as_bool() && !tick()? {
                let _ = WaitMessage();
            }
        }
    }
}

/// One frame. Also reached from inside modal loops (dragging the window), when
/// the outer call may still hold the app; then this frame is skipped.
fn tick() -> Result<bool> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut app) => match app.as_mut() {
            Some(app) => app.tick(INPUTS.with(|inputs| inputs.take())),
            None => Ok(false),
        },
        Err(_) => Ok(true),
    })
}

fn push(input: Input) -> LRESULT {
    INPUTS.with(|inputs| inputs.borrow_mut().push(input));
    LRESULT(0)
}

fn to_dips(window: HWND, x: i32, y: i32) -> (f32, f32) {
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(window, &mut client) };
    let scale = SIZE.0 / client.right.max(1) as f32;
    (x as f32 * scale, y as f32 * scale)
}

fn point(lparam: LPARAM) -> (i32, i32) {
    (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32)
}

extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const DRAG_TIMER: usize = 1;
    unsafe {
        match message {
            // The whole window is client area; the compositor still shadows it.
            WM_NCCALCSIZE if wparam.0 != 0 => LRESULT(0),
            WM_NCHITTEST => {
                let (x, y) = point(lparam);
                let mut at = POINT { x, y };
                let _ = ScreenToClient(window, &mut at);
                let (x, y) = to_dips(window, at.x, at.y);
                let grip = y < GRIP && caption_button(x, y).is_none();
                LRESULT(if grip { HTCAPTION } else { HTCLIENT } as isize)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    ..Default::default()
                };
                let _ = TrackMouseEvent(&mut track);
                let (x, y) = point(lparam);
                let (x, y) = to_dips(window, x, y);
                push(Input::Move(x, y))
            }
            WM_MOUSELEAVE => push(Input::Leave),
            WM_LBUTTONDOWN => {
                let (x, y) = point(lparam);
                let (x, y) = to_dips(window, x, y);
                push(Input::Press(x, y))
            }
            WM_KEYDOWN => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                // Holding a key down moves on and on, but it presses one button only.
                let held = lparam.0 >> 30 & 1 == 1;
                if held && [VK_RETURN, VK_SPACE, VK_ESCAPE].contains(&key) {
                    LRESULT(0)
                } else {
                    push(Input::Key(key))
                }
            }
            WM_CHAR => match char::from_u32(wparam.0 as u32) {
                Some(c) => push(Input::Char(c)),
                None => LRESULT(0),
            },
            WM_DEVICECHANGE => {
                if [DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE].contains(&(wparam.0 as u32)) {
                    push(Input::Drives);
                }
                DefWindowProcW(window, message, wparam, lparam)
            }
            WM_ACTIVATE => {
                push(Input::Focus(wparam.0 as u32 & 0xFFFF != WA_INACTIVE));
                DefWindowProcW(window, message, wparam, lparam)
            }
            WM_DPICHANGED => {
                let suggested = &*(lparam.0 as *const RECT);
                place(window, Some((suggested.left, suggested.top)));
                LRESULT(0)
            }
            // Dragging runs its own message loop; a timer keeps the picture alive.
            WM_ENTERSIZEMOVE => {
                SetTimer(Some(window), DRAG_TIMER, 15, None);
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                let _ = KillTimer(Some(window), DRAG_TIMER);
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = tick();
                LRESULT(0)
            }
            WM_CLOSE => push(Input::Close),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}
