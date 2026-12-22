#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Theme, WebviewWindow};

/// Currently registered global hotkey: "Alt+Space", "Ctrl+Shift+Space" or "Unavailable".
struct HotkeyState(Mutex<String>);

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[tauri::command]
fn set_window_theme(window: WebviewWindow, theme: String) -> Result<(), String> {
    let target = match theme.trim().to_ascii_lowercase().as_str() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    };
    window.set_theme(target).map_err(|err| err.to_string())
}

/// Show, unminimize and focus the main window.
fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn open_quick_command(app: &AppHandle) {
    show_main_window(app);
    let _ = app.emit("jarvis:quick-command", ());
}

#[cfg(target_os = "windows")]
fn query_autostart() -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("reg.exe")
        .args(["query", RUN_KEY, "/v", "Jarvis"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn query_autostart() -> bool {
    false
}

#[tauri::command]
fn get_autostart() -> Result<bool, String> {
    Ok(query_autostart())
}

#[cfg(target_os = "windows")]
#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("reg.exe");
    if enabled {
        let exe = std::env::current_exe().map_err(|err| err.to_string())?;
        let value = format!("\"{}\"", exe.display());
        cmd.args(["add", RUN_KEY, "/v", "Jarvis", "/t", "REG_SZ", "/d"])
            .arg(value)
            .arg("/f");
    } else {
        cmd.args(["delete", RUN_KEY, "/v", "Jarvis", "/f"]);
    }
    let output = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() && enabled {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    // Deleting a value that does not exist is not an error for the caller.
    Ok(query_autostart())
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
fn set_autostart(_enabled: bool) -> Result<bool, String> {
    Ok(false)
}

#[tauri::command]
fn get_desktop_status(state: tauri::State<HotkeyState>) -> Result<serde_json::Value, String> {
    let hotkey = state
        .0
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_else(|_| "Unavailable".to_string());
    Ok(serde_json::json!({
        "hotkey": hotkey,
        "autostart": query_autostart(),
        "is_desktop": true,
    }))
}

#[cfg(target_os = "windows")]
mod hotkey {
    use super::{open_quick_command, HotkeyState};
    use std::ffi::c_void;
    use tauri::{AppHandle, Manager};

    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_NOREPEAT: u32 = 0x4000;
    const VK_SPACE: u32 = 0x20;
    const WM_HOTKEY: u32 = 0x0312;
    const HOTKEY_ID: i32 = 1;

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    }

    /// Spawns a background thread that owns the hotkey registration and message loop.
    pub fn spawn(app: AppHandle) {
        std::thread::spawn(move || {
            let null = std::ptr::null_mut();
            // SAFETY: plain Win32 calls with a null HWND (thread-level hotkey).
            let active = unsafe {
                if RegisterHotKey(null, HOTKEY_ID, MOD_ALT | MOD_NOREPEAT, VK_SPACE) != 0 {
                    "Alt+Space"
                } else if RegisterHotKey(
                    null,
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    VK_SPACE,
                ) != 0
                {
                    "Ctrl+Shift+Space"
                } else {
                    "Unavailable"
                }
            };
            if let Ok(mut guard) = app.state::<HotkeyState>().0.lock() {
                *guard = active.to_string();
            }
            if active == "Unavailable" {
                return;
            }

            let mut msg = Msg {
                hwnd: std::ptr::null_mut(),
                message: 0,
                wparam: 0,
                lparam: 0,
                time: 0,
                pt_x: 0,
                pt_y: 0,
            };
            // SAFETY: msg is a valid MSG-compatible buffer for the duration of the loop.
            unsafe {
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY {
                        open_quick_command(&app);
                    }
                }
                UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
            }
        });
    }
}

/// Release builds: make sure the bundled daemon is running so a plain double-click works.
#[cfg(all(not(debug_assertions), target_os = "windows"))]
fn ensure_daemon_running() {
    use std::net::{SocketAddr, TcpStream};
    use std::os::windows::process::CommandExt;
    use std::time::Duration;

    let addr: SocketAddr = ([127, 0, 0, 1], 4789).into();
    if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let candidates = [
        dir.join("jarvisd.exe"),
        dir.join("resources").join("jarvisd.exe"),
    ];
    if let Some(daemon) = candidates.iter().find(|path| path.is_file()) {
        let _ = std::process::Command::new(daemon)
            .arg("run")
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(HotkeyState(Mutex::new("Unavailable".to_string())))
        .invoke_handler(tauri::generate_handler![
            set_window_theme,
            get_autostart,
            set_autostart,
            get_desktop_status
        ])
        .setup(|app| {
            #[cfg(all(not(debug_assertions), target_os = "windows"))]
            ensure_daemon_running();

            #[cfg(target_os = "windows")]
            hotkey::spawn(app.handle().clone());

            let quick_item = MenuItem::with_id(
                app,
                "quick_command",
                "Quick Command (Alt+Space)",
                true,
                None::<&str>,
            )?;
            let today_item =
                MenuItem::with_id(app, "today", "Today Briefing", true, None::<&str>)?;
            let show_item = MenuItem::with_id(app, "show", "Open Jarvis", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Jarvis", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&quick_item, &today_item, &show_item, &quit_item],
            )?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quick_command" => open_quick_command(app),
                    "today" => {
                        show_main_window(app);
                        let _ = app.emit("jarvis:navigate", "today");
                    }
                    "show" => show_main_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let _tray = tray_builder.build(app)?;

            Ok(())
        })
        .on_window_event(|window, event| {
            // Minimize to system tray on close so the UI stays instant while jarvisd keeps running
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Jarvis Tauri desktop shell");
}
