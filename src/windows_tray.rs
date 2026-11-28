use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread;

use windows::core::{w, Error, Result, HSTRING};
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Console::{
    AllocConsole, AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{run_audio, Args};

pub fn open_console() {
    unsafe {
        // A shortcut has no parent console. A redirected invocation may already
        // have output handles and doesn't need a new window.
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err()
            && GetStdHandle(STD_OUTPUT_HANDLE).is_err()
            && GetStdHandle(STD_ERROR_HANDLE).is_err()
        {
            let _ = AllocConsole();
        }
    }
}

pub fn prepare_cli_output(error: &clap::Error) {
    if !std::env::args_os().skip(1).any(|arg| arg == "--tray") {
        open_console();
        return;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        let output = if error.use_stderr() {
            STD_ERROR_HANDLE
        } else {
            STD_OUTPUT_HANDLE
        };
        if GetStdHandle(output).is_err() {
            let style = if error.use_stderr() {
                MB_ICONERROR
            } else {
                MB_ICONINFORMATION
            };
            MessageBoxW(
                None,
                &HSTRING::from(error.to_string()),
                w!("vban-mini"),
                style,
            );
        }
    }
}

pub fn show_error(message: &str) {
    eprintln!("vban-mini: {message}");
    unsafe { MessageBoxW(None, &HSTRING::from(message), w!("vban-mini"), MB_ICONERROR) };
}

const TRAY_EVENT: u32 = WM_APP + 1;
const EXIT: usize = 1;
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

// CreateIconFromResourceEx expects DWORD-aligned image data.
#[repr(align(4))]
struct IconResource<const N: usize>([u8; N]);
const TRAY_ICON: &[u8] = &IconResource(*include_bytes!("../assets/tray-wave.png")).0;

fn icon_id(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    }
}

unsafe fn add_icon(window: HWND) -> Result<()> {
    let icon = CreateIconFromResourceEx(
        TRAY_ICON,
        true,
        0x0003_0000,
        GetSystemMetrics(SM_CXSMICON),
        GetSystemMetrics(SM_CYSMICON),
        LR_DEFAULTCOLOR,
    )?;
    let mut tip = [0; 128];
    let len = GetWindowTextW(window, &mut tip) as usize;
    if len > 0 && (0xd800..=0xdbff).contains(&tip[len - 1]) {
        tip[len - 1] = 0;
    }
    let mut data = NOTIFYICONDATAW {
        uFlags: NIF_ICON | NIF_TIP | NIF_SHOWTIP | NIF_MESSAGE,
        uCallbackMessage: TRAY_EVENT,
        hIcon: icon,
        szTip: tip,
        ..icon_id(window)
    };
    let added = Shell_NotifyIconW(NIM_ADD, &data);
    let _ = DestroyIcon(icon);
    if !added.as_bool() {
        return Err(Error::new(
            E_FAIL,
            "Could not add the vban-mini notification icon.",
        ));
    }
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    Shell_NotifyIconW(NIM_SETVERSION, &data).ok()
}

unsafe fn show_menu(window: HWND) -> Result<()> {
    let rect = Shell_NotifyIconGetRect(&NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    })?;
    let menu = CreatePopupMenu()?;
    if AppendMenuW(menu, MF_STRING, EXIT, w!("Exit vban-mini")).is_ok() {
        let _ = SetForegroundWindow(window);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, rect.left, rect.top, 0, window, None);
        let _ = PostMessageW(window, WM_NULL, WPARAM(0), LPARAM(0));
    }
    DestroyMenu(menu)
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        TRAY_EVENT if lp.0 as u16 == WM_CONTEXTMENU as u16 => {
            let _ = show_menu(window);
        }
        WM_COMMAND if wp.0 == EXIT => PostQuitMessage(0),
        WM_CLOSE => PostQuitMessage(0),
        msg if TASKBAR_CREATED.get() == Some(&msg) => {
            // Explorer recreates the notification area when the taskbar restarts.
            let _ = add_icon(window);
        }
        _ => return DefWindowProcW(window, msg, wp, lp),
    }
    LRESULT(0)
}

struct TrayWindow {
    handle: HWND,
}

impl Drop for TrayWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_id(self.handle));
            let _ = DestroyWindow(self.handle);
        }
    }
}

impl TrayWindow {
    fn new(title: &str) -> Result<Self> {
        unsafe {
            if *TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated"))) == 0 {
                return Err(Error::from_win32());
            }
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("VbanMiniTray"),
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_win32());
            }
            // Hidden top-level windows receive TaskbarCreated broadcasts.
            let handle = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.lpszClassName,
                &HSTRING::from(title),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                class.hInstance,
                None,
            )?;
            let window = Self { handle };
            add_icon(handle)?;
            Ok(window)
        }
    }
}

fn message_loop() -> Result<()> {
    unsafe {
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(Error::from_win32()),
                0 => return Ok(()),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

pub fn run(args: Args) -> Result<()> {
    let mode = if args.transmit_ip.is_some() {
        "Transmit"
    } else {
        "Receive"
    };
    let tray = TrayWindow::new(&format!("vban-mini — {mode} mode — {}", args.stream_name))?;
    let stop = AtomicBool::new(false);
    let window = tray.handle.0 as usize;

    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let result = std::panic::catch_unwind(|| run_audio(args, &stop));
            // The UI owns the HWND and keeps it alive until this worker joins.
            unsafe {
                let _ = PostMessageW(HWND(window as _), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            result
        });
        let ui_result = message_loop();
        stop.store(true, Ordering::Relaxed);
        if let Err(panic) = worker.join().unwrap() {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("The audio stream stopped unexpectedly.");
            return Err(Error::new(E_FAIL, message));
        }
        ui_result
    })
}
