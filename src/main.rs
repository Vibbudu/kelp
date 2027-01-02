#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use engine::UIBridge;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager,
};
use serde::Deserialize;
use tao::{
    dpi::LogicalSize,
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    TrayIconBuilder, TrayIconEvent,
};
use wry::{http, WebContext, WebViewBuilder};

/// Logical width of the native launcher window (DWM draws the outer shadow natively with zero clipping).
const WINDOW_LOGICAL_WIDTH: f64 = 780.0;

fn load_icon_from_memory() -> tray_icon::Icon {
    let icon_bytes = include_bytes!("../assets/logo.png");
    let image = image::load_from_memory(icon_bytes)
        .expect("Failed to load icon from memory")
        .into_rgba8();
    let (width, height) = image.dimensions();
    let rgba = image.into_raw();
    tray_icon::Icon::from_rgba(rgba, width, height).expect("Failed to build icon")
}

/// Acquires a per-user named Windows mutex to guarantee only one Kelp instance runs at a time.
/// If another instance is already running, signals its wake event so the existing window pops up.
#[cfg(target_os = "windows")]
fn acquire_single_instance_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::{
        CreateMutexW, OpenEventW, SetEvent, EVENT_MODIFY_STATE,
    };

    let name: Vec<u16> = "Local\\KelpLauncherSingleInstance_v2\0"
        .encode_utf16()
        .collect();
    unsafe {
        match CreateMutexW(None, false, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    // Wake up the already-running instance so launching kelp.exe shows the window
                    let wake_name: Vec<u16> = "Local\\KelpLauncherWakeEvent_v2\0"
                        .encode_utf16()
                        .collect();
                    if let Ok(evt) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wake_name.as_ptr())) {
                        let _ = SetEvent(evt);
                        let _ = CloseHandle(evt);
                    }
                    None
                } else {
                    Some(handle)
                }
            }
            Err(_) => None,
        }
    }
}

/// Spawns a sleeping background thread that listens for secondary-instance launch wake signals.
#[cfg(target_os = "windows")]
fn spawn_single_instance_wake_listener(proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

    let _ = std::thread::Builder::new()
        .name("kelp-wake-listener".to_string())
        .spawn(move || {
            let wake_name: Vec<u16> = "Local\\KelpLauncherWakeEvent_v2\0"
                .encode_utf16()
                .collect();
            unsafe {
                if let Ok(evt) = CreateEventW(None, false, false, PCWSTR(wake_name.as_ptr())) {
                    loop {
                        let wait = WaitForSingleObject(evt, INFINITE);
                        if wait.0 == 0 {
                            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                                windows::Win32::System::Threading::GetCurrentProcessId(),
                            );
                            if proxy.send_event(UserEvent::WakeAndShow).is_err() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        });
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum IpcMessage {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "search")]
    Search {
        query: String,
        #[serde(default)]
        query_id: u64,
    },
    #[serde(rename = "select")]
    Select { query: String, path: String },
    #[serde(rename = "search_web")]
    SearchWeb { query: String },
    #[serde(rename = "browse_folder")]
    BrowseFolder {
        path: String,
        #[serde(default)]
        browse_id: u64,
    },
    #[serde(rename = "run_as_admin")]
    RunAsAdmin { path: String },
    #[serde(rename = "open_file_location")]
    OpenFileLocation { path: String },
    #[serde(rename = "open_in_terminal")]
    OpenInTerminal { path: String },
    #[serde(rename = "open_in_editor")]
    OpenInEditor { path: String },
    #[serde(rename = "copy_to_clipboard")]
    CopyToClipboard { text: String },
    #[serde(rename = "copy_file_to_clipboard")]
    CopyFileToClipboard { path: String },
    #[serde(rename = "system_command")]
    SystemCommand { command: String },
    #[serde(rename = "resize")]
    Resize { height: f64 },
    #[serde(rename = "hide_window")]
    HideWindow {
        #[serde(default)]
        show_gen: u64,
    },
    #[serde(rename = "get_settings")]
    GetSettings,
    #[serde(rename = "save_settings")]
    SaveSettings {
        config: Box<engine::config::AppConfig>,
    },
    #[serde(rename = "pick_folder")]
    PickFolder {
        #[serde(default)]
        context: String,
    },
    #[serde(rename = "add_exclusion")]
    AddExclusion { path: String },
    #[serde(rename = "remove_exclusion")]
    RemoveExclusion { path: String },
    #[serde(rename = "reindex_now")]
    ReindexNow,
    #[serde(rename = "clear_cache")]
    ClearCache,
    #[serde(rename = "get_preview")]
    GetPreview { path: String },
    #[serde(rename = "move_paths")]
    MovePaths {
        sources: Vec<String>,
        destination: String,
    },
    #[serde(rename = "kill_process")]
    KillProcess { pid: u32, name: String },
    #[serde(rename = "get_media_state")]
    GetMediaState,
    #[serde(rename = "media_control")]
    MediaControl { action: String },
    #[serde(rename = "execute_setting")]
    ExecuteSetting { action: String },
    #[serde(rename = "get_pinned_results")]
    GetPinnedResults,
    #[serde(rename = "toggle_pin")]
    TogglePin { item: engine::config::PinnedItem },
    #[serde(rename = "pick_file")]
    PickFile {
        #[serde(default)]
        context: String,
    },
    #[serde(rename = "get_clipboard_history")]
    GetClipboardHistory,
    #[serde(rename = "clear_clipboard_history")]
    ClearClipboardHistory,
    #[serde(rename = "open_logs_folder")]
    OpenLogsFolder,
}

#[derive(Debug)]
enum UserEvent {
    Ready,
    GlobalHotkey(global_hotkey::GlobalHotKeyEvent),
    SearchRequest { query: String, query_id: u64 },
    SearchCompleted {
        query_id: u64,
        results_json: String,
        debug_json: Option<String>,
    },
    SelectRequest { query: String, path: String },
    SearchWeb { query: String },
    BrowseFolderRequest { path: String, browse_id: u64 },
    BrowseFolderCompleted {
        browse_id: u64,
        results_json: String,
    },
    RunAsAdminRequest { path: String },
    OpenFileLocationRequest { path: String },
    OpenInTerminalRequest { path: String },
    OpenInEditorRequest { path: String },
    CopyToClipboardRequest { text: String },
    CopyFileToClipboardRequest { path: String },
    SystemCommandRequest { command: String },
    ResizeRequest { height: f64 },
    HideWindow { show_gen: u64 },
    GetSettingsRequest,
    SaveSettingsRequest {
        config: Box<engine::config::AppConfig>,
    },
    PickFolderRequest { context: String },
    FolderPicked {
        path: Option<String>,
        context: String,
    },
    PickFileRequest { context: String },
    FilePicked {
        path: Option<String>,
        context: String,
    },
    AddExclusionRequest { path: String },
    RemoveExclusionRequest { path: String },
    ReindexRequest,
    ReindexCompleted { count: usize },
    ClearCacheRequest,
    ClearCacheCompleted,
    GetPreviewRequest { path: String },
    PreviewReady {
        path: String,
        thumbnail_base64: Option<String>,
    },
    MovePathsRequest {
        sources: Vec<String>,
        destination: String,
    },
    MoveCompleted {
        moved_count: usize,
        error_msg: Option<String>,
    },
    KillProcessRequest { pid: u32, name: String },
    ProcessKilled {
        pid: u32,
        success: bool,
        message: String,
    },
    NotifyToast {
        success: bool,
        message: String,
        auto_hide: bool,
    },
    WakeAndShow,
    GetMediaStateRequest,
    MediaStateReady { state_json: String },
    MediaControlRequest { action: String },
    ExecuteSettingRequest { action: String },
    GetPinnedResultsRequest,
    PinnedResultsReady {
        results_json: String,
        recents_json: String,
    },
    IndexingStatusUpdated {
        is_indexing: bool,
        total_files: usize,
    },
    TogglePinRequest { item: engine::config::PinnedItem },
    TogglePinCompleted {
        is_pinned: bool,
        item_name: String,
        config_json: String,
        pinned_results_json: String,
    },
    GetClipboardHistoryRequest,
    ClipboardHistoryReady { entries_json: String },
    ClearClipboardHistoryRequest,
    OpenLogsFolderRequest,
    TrayIcon(tray_icon::TrayIconEvent),
    MenuEvent(tray_icon::menu::MenuEvent),
}

#[cfg(target_os = "windows")]
struct MonitorMetrics {
    work_left: i32,
    work_top: i32,
    work_width: i32,
    work_height: i32,
    scale_factor: f64,
}

#[cfg(target_os = "windows")]
unsafe fn get_active_monitor_metrics(window: &tao::window::Window) -> Option<MonitorMetrics> {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO,
        MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

    let self_hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);
    let fg_hwnd = GetForegroundWindow();

    // Prefer the monitor containing the foreground window; fall back to cursor monitor, then self
    let hmonitor = if fg_hwnd.0 as usize != 0 && fg_hwnd.0 != self_hwnd.0 {
        MonitorFromWindow(fg_hwnd, MONITOR_DEFAULTTOPRIMARY)
    } else {
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromWindow(self_hwnd, MONITOR_DEFAULTTOPRIMARY)
        }
    };

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(hmonitor, &mut mi).as_bool() {
        return None;
    }

    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    let scale_factor = if GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
        && dpi_x >= 96
    {
        dpi_x as f64 / 96.0
    } else {
        window.scale_factor()
    };

    Some(MonitorMetrics {
        work_left: mi.rcWork.left,
        work_top: mi.rcWork.top,
        work_width: mi.rcWork.right - mi.rcWork.left,
        work_height: mi.rcWork.bottom - mi.rcWork.top,
        scale_factor,
    })
}

#[cfg(target_os = "windows")]
unsafe fn center_window_on_active_monitor(window: &tao::window::Window) -> f64 {
    if let Some(m) = get_active_monitor_metrics(window) {
        let kelp_width_phys = (WINDOW_LOGICAL_WIDTH * m.scale_factor).round() as i32;
        let x = m.work_left + (m.work_width - kelp_width_phys) / 2;
        // Place at comfortable upper-fifth of target monitor work area
        let y = m.work_top + (m.work_height as f64 * 0.16).round() as i32;

        window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));

        let max_logical_height = ((m.work_height as f64 / m.scale_factor) - 88.0).clamp(320.0, 780.0);
        max_logical_height
    } else {
        warn!("[Monitor] Failed to retrieve active monitor metrics");
        740.0
    }
}

#[cfg(target_os = "windows")]
unsafe fn apply_native_dwm_styling(window: &tao::window::Window) {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
        DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows::Win32::UI::WindowsAndMessaging::{SetClassLongPtrW, GCLP_HBRBACKGROUND};

    let hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);

    // 0. Replace default white Win32 WNDCLASS background brush with #171718 (BGR 0x00181717)
    // so the host HWND can never flash white during show, hide, or resize.
    let dark_brush = CreateSolidBrush(COLORREF(0x00181717));
    if !dark_brush.is_invalid() {
        let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, dark_brush.0 as isize);
    }

    // 1. Disable Windows 11 DWM close/open window transition animations so pressing Esc never
    // triggers the jarring OS shrink/white-flash closing animation.
    let disable_transitions: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_TRANSITIONS_FORCEDISABLED,
        &disable_transitions as *const _ as *const _,
        std::mem::size_of::<i32>() as u32,
    );

    // 2. Dark mode window chrome so the native shadow & 1px frame match #171718
    let dark_mode: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark_mode as *const _ as *const _,
        std::mem::size_of::<i32>() as u32,
    );

    // 3. Native Windows 11 rounded corners
    let corner_pref = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner_pref as *const _ as *const _,
        std::mem::size_of_val(&corner_pref) as u32,
    );

    // 4. Subtle dark hairline border (#2B2B2E in BGR COLORREF = 0x002E2B2B)
    let border_color: u32 = 0x002E2B2B;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border_color as *const _ as *const _,
        std::mem::size_of::<u32>() as u32,
    );

    // 5. Match caption color to #171718 (BGR = 0x00181717) so there is never a light top strip
    let caption_color: u32 = 0x00181717;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR,
        &caption_color as *const _ as *const _,
        std::mem::size_of::<u32>() as u32,
    );
}

#[cfg(target_os = "windows")]
unsafe fn force_set_foreground_window(window: &tao::window::Window, always_on_top: bool) {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, SetWindowPos, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST,
        SET_WINDOW_POS_FLAGS, SW_SHOW,
    };

    let hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);
    let _ = ShowWindow(hwnd, SW_SHOW);
    window.set_visible(true);

    let insert_after = if always_on_top {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    let _ = SetWindowPos(
        hwnd,
        insert_after,
        0,
        0,
        0,
        0,
        SET_WINDOW_POS_FLAGS(0x0002 | 0x0001 | 0x0040), // SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW
    );
    let _ = SetForegroundWindow(hwnd);
    window.set_focus();
    // Force a fresh compositor repaint so WebView2 surfaces never stall blank
    let _ = RedrawWindow(
        hwnd,
        None,
        None,
        RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
    );
}

/// Shows the host window, synchronizes WebView2 visibility & programmatic focus,
/// and pulses the DirectComposition surface so Chromium never stalls blank or skips frames.
#[cfg(target_os = "windows")]
unsafe fn show_launcher_window(
    window: &tao::window::Window,
    webview: &wry::WebView,
    always_on_top: bool,
) -> f64 {
    let max_h = center_window_on_active_monitor(window);
    let _ = webview.set_visible(true);
    force_set_foreground_window(window, always_on_top);

    // 1px synthetic resize pulse wakes WebView2's DirectComposition compositor & WM_SIZE bounds
    let scale = window.scale_factor().max(1.0);
    let cur = window.inner_size();
    let cur_h = (cur.height as f64 / scale).clamp(60.0, max_h);
    window.set_inner_size(LogicalSize::new(WINDOW_LOGICAL_WIDTH, cur_h + 1.0));
    window.set_inner_size(LogicalSize::new(WINDOW_LOGICAL_WIDTH, cur_h));

    let _ = webview.focus();
    max_h
}

/// Synchronously hides the host Win32 window FIRST, then detaches WebView2 visibility.
/// Hiding the parent HWND before WebView2 prevents any frame where the bare host background could flash.
fn hide_launcher_window(window: &tao::window::Window, webview: &wry::WebView) {
    #[cfg(target_os = "windows")]
    unsafe {
        use tao::platform::windows::WindowExtWindows;
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
        let hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    window.set_visible(false);
    let _ = webview.set_visible(false);
}

/// Decodes a percent-encoded query parameter value (UTF-8 safe).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts query parameters from a URL query string.
fn parse_query_params(query: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

#[tokio::main]
async fn main() {
    // 1. Install Global Panic Hook
    engine::logger::setup_panic_handler();

    // 2. Initialize Structured Non-Blocking File Logger
    let logger = engine::logger::FileLogger::new();
    if let Err(e) = tracing::subscriber::set_global_default(logger) {
        eprintln!("Failed to set global structured logger: {:?}", e);
    }

    // 3. Single-Instance Guard
    #[cfg(target_os = "windows")]
    let _single_instance_guard = match acquire_single_instance_mutex() {
        Some(handle) => handle,
        None => {
            warn!("Another Kelp instance is already running. Exiting cleanly.");
            return;
        }
    };

    info!("Starting Kelp Launcher v{}...", env!("CARGO_PKG_VERSION"));

    // Configure WebView2 user data folder and dark default backing surface BEFORE WebView2 init
    let webview_cache_dir = engine::utilities::get_app_data_dir().join("webview_data");
    let _ = std::fs::create_dir_all(&webview_cache_dir);
    std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &webview_cache_dir);
    std::env::set_var("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", "FF171718");

    // 4. Initialize Windows COM library for Shell APIs
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }

    // 5. Start zero-polling Windows clipboard format listener
    engine::clipboard::start_background_clipboard_listener();

    // 6. Resolve database location (with legacy migration)
    let db_path = engine::utilities::get_app_data_dir().join("kelp.db");
    if !db_path.exists() {
        if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
            let old_db = std::path::PathBuf::from(local_appdata)
                .join("Nova Launcher")
                .join("search_engine.db");
            if old_db.exists() {
                let _ = std::fs::copy(&old_db, &db_path);
                info!("Migrated legacy database from Nova Launcher to Kelp.");
            }
        }
    }

    // 7. Initialize search engine bridge (non-blocking background scan)
    let default_paths = engine::indexer::Indexer::default_windows_paths();
    let engine = match UIBridge::initialize(&db_path, &default_paths).await {
        Ok(e) => Arc::new(e),
        Err(e) => {
            error!("FATAL: Failed to initialize Search Engine Bridge: {}", e);
            let crash_path = engine::utilities::get_app_data_dir()
                .join("logs")
                .join("startup_crash.log");
            let _ = std::fs::create_dir_all(
                crash_path.parent().unwrap_or(std::path::Path::new(".")),
            );
            let _ = std::fs::write(
                &crash_path,
                format!(
                    "Startup failed: {}\nTimestamp: {:?}\n",
                    e,
                    std::time::SystemTime::now()
                ),
            );
            return;
        }
    };

    let mut current_config = engine.get_config();
    engine::logger::set_debug_logging(current_config.debug_logging);

    // 8. Create Tao Event Loop
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let event_loop_proxy = event_loop.create_proxy();

    #[cfg(target_os = "windows")]
    spawn_single_instance_wake_listener(event_loop_proxy.clone());

    // 9. Register Dynamic Global Hotkey (graceful error handling, never panics)
    let hotkey_manager = match GlobalHotKeyManager::new() {
        Ok(mgr) => mgr,
        Err(e) => {
            error!("FATAL: Failed to create global hotkey manager: {:?}", e);
            return;
        }
    };
    let mut current_hotkey = parse_hotkey_str(&current_config.hotkey)
        .unwrap_or_else(|| HotKey::new(Some(Modifiers::ALT), Code::Space));
    let hotkey_registered = match hotkey_manager.register(current_hotkey) {
        Ok(()) => true,
        Err(e) => {
            warn!(
                "Failed to register initial hotkey '{}' ({:?}): {:?}",
                current_config.hotkey, current_hotkey, e
            );
            false
        }
    };
    let mut current_hotkey_id = current_hotkey.id();

    info!(
        "[Startup] Ready — {} files in RAM, watcher={}, learning={}, hotkey_registered={}",
        engine.total_files(),
        engine.is_watcher_running(),
        engine.is_learning_ready(),
        hotkey_registered
    );

    // Spawn background hotkey receiver thread
    let hotkey_proxy = event_loop_proxy.clone();
    let _ = std::thread::Builder::new()
        .name("kelp-hotkey".to_string())
        .spawn(move || {
            let receiver = GlobalHotKeyEvent::receiver();
            while let Ok(hotkey_event) = receiver.recv() {
                #[cfg(target_os = "windows")]
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                        windows::Win32::System::Threading::GetCurrentProcessId(),
                    );
                }
                let _ = hotkey_proxy.send_event(UserEvent::GlobalHotkey(hotkey_event));
            }
        });

    // 10. Build borderless native-shadow launcher window (opaque + DWM rounded corners & shadow = zero clipping!)
    let is_first_run = current_config.first_run;
    let initial_height = if is_first_run { 480.0 } else { 220.0 };
    let mut builder = WindowBuilder::new()
        .with_title("Kelp")
        .with_decorations(false)
        .with_transparent(false)
        .with_resizable(false)
        .with_visible(false)
        .with_always_on_top(current_config.always_on_top)
        .with_inner_size(LogicalSize::new(WINDOW_LOGICAL_WIDTH, initial_height));

    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        builder = builder.with_undecorated_shadow(true).with_skip_taskbar(true);
    }

    let window = match builder.build(&event_loop) {
        Ok(w) => w,
        Err(e) => {
            error!("FATAL: Failed to create application window: {:?}", e);
            return;
        }
    };

    #[cfg(target_os = "windows")]
    unsafe {
        apply_native_dwm_styling(&window);
    }

    let mut max_window_logical_height = unsafe { center_window_on_active_monitor(&window) };

    // 11. Initialize System Tray
    let tray_menu = Menu::new();
    let show_item = MenuItem::new("Show Kelp", true, None);
    let settings_item = MenuItem::new("Settings...", true, None);
    let exit_item = MenuItem::new("Exit Kelp", true, None);
    let _ = tray_menu.append(&show_item);
    let _ = tray_menu.append(&settings_item);
    let _ = tray_menu.append(&exit_item);

    let show_item_id = show_item.id().clone();
    let settings_item_id = settings_item.id().clone();
    let exit_item_id = exit_item.id().clone();

    let tray_icon = match TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("Kelp Launcher")
        .with_icon(load_icon_from_memory())
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            error!("FATAL: Failed to create system tray icon: {:?}", e);
            return;
        }
    };

    let tray_proxy = event_loop_proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = tray_proxy.send_event(UserEvent::TrayIcon(event));
    }));

    let menu_proxy = event_loop_proxy.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::MenuEvent(event));
    }));

    // 12. Attach transparent Wry WebView served via custom async `kelp://` protocol
    // Serves ui.html at kelp://localhost/, bundled Inter variable font at /fonts/...,
    // high-DPI icons at /icon?..., and previews at /thumb?...
    let html_bytes: &'static [u8] = include_bytes!("ui.html");
    let inter_font_bytes: &'static [u8] = include_bytes!("../assets/fonts/Inter-Variable.woff2");
    let webview_data_dir = engine::utilities::get_app_data_dir().join("webview_data");
    let _ = std::fs::create_dir_all(&webview_data_dir);
    let mut web_context = WebContext::new(Some(webview_data_dir));

    let webview = match WebViewBuilder::new(&window)
        .with_web_context(&mut web_context)
        .with_transparent(false)
        .with_background_color((23, 23, 24, 255))
        .with_asynchronous_custom_protocol("kelp".to_string(), move |request, responder| {
            let uri = request.uri();
            let path = uri.path();
            let query_str = uri.query().unwrap_or("");

            if path == "/" || path == "/index.html" {
                let resp = http::Response::builder()
                    .status(200)
                    .header("Content-Type", "text/html; charset=utf-8")
                    .header("Cache-Control", "no-cache")
                    .body(Cow::Borrowed(html_bytes))
                    .unwrap();
                responder.respond(resp);
                return;
            }

            if path == "/fonts/Inter-Variable.woff2" {
                let resp = http::Response::builder()
                    .status(200)
                    .header("Content-Type", "font/woff2")
                    .header("Cache-Control", "public, max-age=31536000, immutable")
                    .body(Cow::Borrowed(inter_font_bytes))
                    .unwrap();
                responder.respond(resp);
                return;
            }

            if path == "/icon" {
                let params = parse_query_params(query_str);
                let target_path = params.get("p").cloned().unwrap_or_default();
                let ext = params.get("e").cloned().unwrap_or_default();
                let file_type = params
                    .get("t")
                    .and_then(|s| s.parse::<engine::models::FileType>().ok())
                    .unwrap_or(engine::models::FileType::File);

                tokio::task::spawn_blocking(move || {
                    if let Some(png_arc) =
                        engine::utilities::get_icon_png_bytes(&target_path, file_type, &ext)
                    {
                        let resp = http::Response::builder()
                            .status(200)
                            .header("Content-Type", "image/png")
                            .header("Cache-Control", "public, max-age=3600")
                            .body(Cow::Owned((*png_arc).clone()))
                            .unwrap();
                        responder.respond(resp);
                    } else {
                        let resp = http::Response::builder()
                            .status(404)
                            .body(Cow::Borrowed(&[][..]))
                            .unwrap();
                        responder.respond(resp);
                    }
                });
                return;
            }

            if path == "/thumb" {
                let params = parse_query_params(query_str);
                let target_path = params.get("p").cloned().unwrap_or_default();

                tokio::task::spawn_blocking(move || {
                    match engine::utilities::generate_image_thumbnail_png(&target_path, 480, 360) {
                        Ok(png_bytes) => {
                            let resp = http::Response::builder()
                                .status(200)
                                .header("Content-Type", "image/png")
                                .header("Cache-Control", "public, max-age=600")
                                .body(Cow::Owned(png_bytes))
                                .unwrap();
                            responder.respond(resp);
                        }
                        Err(_) => {
                            let resp = http::Response::builder()
                                .status(404)
                                .body(Cow::Borrowed(&[][..]))
                                .unwrap();
                            responder.respond(resp);
                        }
                    }
                });
                return;
            }

            let resp = http::Response::builder()
                .status(404)
                .body(Cow::Borrowed(&b"Not Found"[..]))
                .unwrap();
            responder.respond(resp);
        })
        .with_url("kelp://localhost/")
        .with_ipc_handler({
            let proxy = event_loop_proxy.clone();
            move |request| {
                let msg_str = request.body();
                match serde_json::from_str::<IpcMessage>(msg_str) {
                    Ok(msg) => {
                        let event = match msg {
                            IpcMessage::Ready => UserEvent::Ready,
                            IpcMessage::Search { query, query_id } => {
                                UserEvent::SearchRequest { query, query_id }
                            }
                            IpcMessage::Select { query, path } => {
                                UserEvent::SelectRequest { query, path }
                            }
                            IpcMessage::SearchWeb { query } => UserEvent::SearchWeb { query },
                            IpcMessage::BrowseFolder { path, browse_id } => {
                                UserEvent::BrowseFolderRequest { path, browse_id }
                            }
                            IpcMessage::RunAsAdmin { path } => {
                                UserEvent::RunAsAdminRequest { path }
                            }
                            IpcMessage::OpenFileLocation { path } => {
                                UserEvent::OpenFileLocationRequest { path }
                            }
                            IpcMessage::OpenInTerminal { path } => {
                                UserEvent::OpenInTerminalRequest { path }
                            }
                            IpcMessage::OpenInEditor { path } => {
                                UserEvent::OpenInEditorRequest { path }
                            }
                            IpcMessage::CopyToClipboard { text } => {
                                UserEvent::CopyToClipboardRequest { text }
                            }
                            IpcMessage::CopyFileToClipboard { path } => {
                                UserEvent::CopyFileToClipboardRequest { path }
                            }
                            IpcMessage::SystemCommand { command } => {
                                UserEvent::SystemCommandRequest { command }
                            }
                            IpcMessage::Resize { height } => UserEvent::ResizeRequest { height },
                            IpcMessage::HideWindow { show_gen } => {
                                UserEvent::HideWindow { show_gen }
                            }
                            IpcMessage::GetSettings => UserEvent::GetSettingsRequest,
                            IpcMessage::SaveSettings { config } => {
                                UserEvent::SaveSettingsRequest { config }
                            }
                            IpcMessage::PickFolder { context } => {
                                UserEvent::PickFolderRequest { context }
                            }
                            IpcMessage::AddExclusion { path } => {
                                UserEvent::AddExclusionRequest { path }
                            }
                            IpcMessage::RemoveExclusion { path } => {
                                UserEvent::RemoveExclusionRequest { path }
                            }
                            IpcMessage::ReindexNow => UserEvent::ReindexRequest,
                            IpcMessage::ClearCache => UserEvent::ClearCacheRequest,
                            IpcMessage::GetPreview { path } => {
                                UserEvent::GetPreviewRequest { path }
                            }
                            IpcMessage::MovePaths {
                                sources,
                                destination,
                            } => UserEvent::MovePathsRequest {
                                sources,
                                destination,
                            },
                            IpcMessage::KillProcess { pid, name } => {
                                UserEvent::KillProcessRequest { pid, name }
                            }
                            IpcMessage::GetMediaState => UserEvent::GetMediaStateRequest,
                            IpcMessage::MediaControl { action } => {
                                UserEvent::MediaControlRequest { action }
                            }
                            IpcMessage::ExecuteSetting { action } => {
                                UserEvent::ExecuteSettingRequest { action }
                            }
                            IpcMessage::GetPinnedResults => UserEvent::GetPinnedResultsRequest,
                            IpcMessage::TogglePin { item } => UserEvent::TogglePinRequest { item },
                            IpcMessage::PickFile { context } => {
                                UserEvent::PickFileRequest { context }
                            }
                            IpcMessage::GetClipboardHistory => {
                                UserEvent::GetClipboardHistoryRequest
                            }
                            IpcMessage::ClearClipboardHistory => {
                                UserEvent::ClearClipboardHistoryRequest
                            }
                            IpcMessage::OpenLogsFolder => UserEvent::OpenLogsFolderRequest,
                        };
                        let _ = proxy.send_event(event);
                    }
                    Err(e) => {
                        warn!("Failed to parse IPC message: {} — raw: {}", e, msg_str);
                    }
                }
            }
        })
        .build()
    {
        Ok(w) => w,
        Err(e) => {
            error!("FATAL: Failed to create WebView: {:?}", e);
            let crash_path = engine::utilities::get_app_data_dir()
                .join("logs")
                .join("webview_crash.log");
            let _ = std::fs::write(&crash_path, format!("Kelp failed to create WebView: {:?}\n", e));
            return;
        }
    };

    // Watch startup background indexing completion and notify frontend cleanly
    {
        let proxy_idx = event_loop_proxy.clone();
        let engine_idx = engine.clone();
        tokio::spawn(async move {
            while engine_idx.is_indexing() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let _ = proxy_idx.send_event(UserEvent::IndexingStatusUpdated {
                is_indexing: false,
                total_files: engine_idx.total_files(),
            });
        });
    }

    // 13. Run Event Loop
    let _web_context_keep_alive = web_context;
    let _tray_keep_alive = tray_icon;
    let hotkey_mgr = hotkey_manager;
    let latest_query_id = Arc::new(AtomicU64::new(0));
    let latest_browse_id = Arc::new(AtomicU64::new(0));
    let modal_dialog_open = Arc::new(AtomicBool::new(false));
    let mut last_blur_hide_at: Option<Instant> = None;
    let mut last_show_at: Option<Instant> = None;
    // Show immediately on manual launch; stay quiet in tray when started via Windows Startup (--background)
    let start_in_background = std::env::args()
        .any(|a| a.eq_ignore_ascii_case("--background") || a.eq_ignore_ascii_case("--autostart"));
    let mut frontend_ready = false;
    let mut pending_show = !start_in_background;
    let mut pending_settings = false;
    let mut show_gen: u64 = 0;

    event_loop.run(move |event, _, control_flow| {
        let _ = (&_tray_keep_alive, &_web_context_keep_alive);
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => {
                info!("Kelp Launcher event loop started.");
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                show_gen = show_gen.wrapping_add(1);
                hide_launcher_window(&window, &webview);
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => {
                if focused {
                    let _ = webview.evaluate_script("if (window.cancelHide) { window.cancelHide(); }");
                } else {
                    // Ignore spurious blur events immediately after showing the window
                    let just_shown = last_show_at
                        .map(|t| t.elapsed() < Duration::from_millis(320))
                        .unwrap_or(false);
                    if !just_shown
                        && current_config.auto_hide_on_blur
                        && !modal_dialog_open.load(Ordering::SeqCst)
                        && window.is_visible()
                    {
                        last_blur_hide_at = Some(Instant::now());
                        let _ = webview.evaluate_script(&format!(
                            "if (window.hideLauncher) {{ window.hideLauncher({}); }}",
                            show_gen
                        ));
                    }
                }
            }
            Event::UserEvent(user_event) => match user_event {
                UserEvent::Ready => {
                    info!("Frontend WebView is ready.");
                    frontend_ready = true;
                    let config_json =
                        serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                    let stats_json = build_stats_json(&engine, &current_config, hotkey_registered);
                    let script = format!(
                        "if (window.setSettings) {{ window.setSettings({}, {}); }}",
                        sanitize_json_for_js(&config_json),
                        sanitize_json_for_js(&stats_json)
                    );
                    let _ = webview.evaluate_script(&script);

                    // Push initial pinned items (icons loaded asynchronously by WebView protocol)
                    let proxy_pin = event_loop_proxy.clone();
                    let engine_pin = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let pinned = engine_pin.get_pinned_search_results_with_icons(false);
                        let recents = engine_pin.get_recent_search_results(6);
                        let json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let recents_json =
                            serde_json::to_string(&recents).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady {
                            results_json: json,
                            recents_json,
                        });
                    });

                    let debug_startup = std::env::var("DEBUG_STARTUP")
                        .map(|v| v.to_lowercase() == "true")
                        .unwrap_or(false);
                    if pending_settings {
                        pending_settings = false;
                        pending_show = false;
                        show_gen = show_gen.wrapping_add(1);
                        last_show_at = Some(Instant::now());
                        unsafe {
                            max_window_logical_height =
                                show_launcher_window(&window, &webview, current_config.always_on_top);
                        }
                        let _ = webview.evaluate_script(&format!(
                            "if (window.showSettings) {{ window.showSettings(); }} if (window.showLauncher) {{ window.showLauncher({}); }}",
                            show_gen
                        ));
                    } else if pending_show || debug_startup || current_config.first_run {
                        pending_show = false;
                        show_gen = show_gen.wrapping_add(1);
                        last_show_at = Some(Instant::now());
                        unsafe {
                            max_window_logical_height =
                                show_launcher_window(&window, &webview, current_config.always_on_top);
                        }
                        if current_config.first_run {
                            let _ = webview.evaluate_script(&format!(
                                "if (window.showOnboarding) {{ window.showOnboarding({}); }} else if (window.showLauncher) {{ window.showLauncher({}); }}",
                                show_gen, show_gen
                            ));
                        } else {
                            let _ = webview.evaluate_script(&format!(
                                "if (window.showLauncher) {{ window.showLauncher({}); }}",
                                show_gen
                            ));
                        }
                    }
                }
                UserEvent::WakeAndShow => {
                    if !frontend_ready {
                        pending_show = true;
                        return;
                    }
                    show_gen = show_gen.wrapping_add(1);
                    last_show_at = Some(Instant::now());
                    unsafe {
                        max_window_logical_height =
                            show_launcher_window(&window, &webview, current_config.always_on_top);
                    }
                    let _ = webview.evaluate_script(&format!(
                        "if (window.showLauncher) {{ window.showLauncher({}); }}",
                        show_gen
                    ));
                    let proxy_bg = event_loop_proxy.clone();
                    let engine_bg = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        engine::clipboard::sync_system_clipboard();
                        let pinned = engine_bg.get_pinned_search_results_with_icons(false);
                        let recents = engine_bg.get_recent_search_results(6);
                        let pinned_json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let recents_json =
                            serde_json::to_string(&recents).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy_bg.send_event(UserEvent::PinnedResultsReady {
                            results_json: pinned_json,
                            recents_json,
                        });
                    });
                }
                UserEvent::GlobalHotkey(hotkey_event) => {
                    if hotkey_event.id == current_hotkey_id
                        && hotkey_event.state == global_hotkey::HotKeyState::Pressed
                    {
                        if !frontend_ready {
                            pending_show = true;
                            return;
                        }
                        if window.is_visible() {
                            let _ = webview.evaluate_script(&format!(
                                "if (window.hideLauncher) {{ window.hideLauncher({}); }}",
                                show_gen
                            ));
                        } else {
                            show_gen = show_gen.wrapping_add(1);
                            last_show_at = Some(Instant::now());
                            unsafe {
                                max_window_logical_height = show_launcher_window(
                                    &window,
                                    &webview,
                                    current_config.always_on_top,
                                );
                            }
                            let _ = webview.evaluate_script(&format!(
                                "if (window.showLauncher) {{ window.showLauncher({}); }}",
                                show_gen
                            ));
                            let proxy_bg = event_loop_proxy.clone();
                            let engine_bg = engine.clone();
                            tokio::task::spawn_blocking(move || {
                                engine::clipboard::sync_system_clipboard();
                                let pinned = engine_bg.get_pinned_search_results_with_icons(false);
                                let recents = engine_bg.get_recent_search_results(6);
                                let pinned_json = serde_json::to_string(&pinned)
                                    .unwrap_or_else(|_| "[]".to_string());
                                let recents_json = serde_json::to_string(&recents)
                                    .unwrap_or_else(|_| "[]".to_string());
                                let _ = proxy_bg.send_event(UserEvent::PinnedResultsReady {
                                    results_json: pinned_json,
                                    recents_json,
                                });
                                let state =
                                    engine::media_control::get_current_media_state().unwrap_or_default();
                                let json = serde_json::to_string(&state)
                                    .unwrap_or_else(|_| "{}".to_string());
                                let _ = proxy_bg
                                    .send_event(UserEvent::MediaStateReady { state_json: json });
                            });
                        }
                    }
                }
                UserEvent::SearchRequest { query, query_id } => {
                    latest_query_id.store(query_id, Ordering::SeqCst);
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    let latest_qid = Arc::clone(&latest_query_id);
                    tokio::task::spawn_blocking(move || {
                        if latest_qid.load(Ordering::Relaxed) != query_id {
                            return;
                        }

                        let trimmed = query.trim();
                        if trimmed.is_empty() {
                            let _ = proxy.send_event(UserEvent::SearchCompleted {
                                query_id,
                                results_json: "[]".to_string(),
                                debug_json: None,
                            });
                            return;
                        }

                        let Some((results, search_time_ms, rank_time_ms)) = engine_c
                            .search_with_metrics_cancellable(
                                &query,
                                Some(&latest_qid),
                                query_id,
                                false,
                            )
                        else {
                            return;
                        };

                        if latest_qid.load(Ordering::Relaxed) != query_id {
                            return;
                        }

                        let results_json =
                            serde_json::to_string(&results).unwrap_or_else(|_| "[]".to_string());

                        let debug_json = if cfg!(debug_assertions) {
                            let mem_mb =
                                engine::utilities::get_memory_usage() as f64 / (1024.0 * 1024.0);
                            let info = serde_json::json!({
                                "files_count": engine_c.total_files(),
                                "search_time_ms": search_time_ms,
                                "rank_time_ms": rank_time_ms,
                                "cache_hits": engine_c.cache.hits.load(Ordering::Relaxed),
                                "cache_misses": engine_c.cache.misses.load(Ordering::Relaxed),
                                "memory_mb": mem_mb,
                            });
                            Some(info.to_string())
                        } else {
                            None
                        };

                        let _ = proxy.send_event(UserEvent::SearchCompleted {
                            query_id,
                            results_json,
                            debug_json,
                        });
                    });
                }
                UserEvent::SearchCompleted {
                    query_id,
                    results_json,
                    debug_json,
                } => {
                    if query_id >= latest_query_id.load(Ordering::Relaxed) {
                        let safe_results = sanitize_json_for_js(&results_json);
                        let script = if let Some(ref dbg) = debug_json {
                            let safe_dbg = sanitize_json_for_js(dbg);
                            format!("if (window.setResults) {{ window.setResults({}, {}); }}", safe_results, safe_dbg)
                        } else {
                            format!("if (window.setResults) {{ window.setResults({}, null); }}", safe_results)
                        };
                        if let Err(e) = webview.evaluate_script(&script) {
                            error!("Failed to push results to webview: {:?}", e);
                        }
                    }
                }
                UserEvent::SelectRequest { query, path } => {
                    if path == "kill_cmd_hint"
                        || path == "clipboard_empty_hint"
                        || path == "win_cmd_hint"
                        || path == "__empty_folder_hint__"
                    {
                        return;
                    }
                    if let Some(copy_text) = path.strip_prefix("copy:") {
                        let text_owned = copy_text.to_string();
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let res = engine::clipboard::copy_to_clipboard(&text_owned);
                            let (success, message) = match res {
                                Ok(_) => (true, "Copied to clipboard".to_string()),
                                Err(e) => (false, format!("Clipboard error: {}", e)),
                            };
                            let _ = proxy.send_event(UserEvent::NotifyToast {
                                success,
                                message,
                                auto_hide: success,
                            });
                        });
                        return;
                    }
                    if let Some(hwnd_str) = path.strip_prefix("focus://") {
                        if let Ok(hwnd) = hwnd_str.parse::<isize>() {
                            tokio::task::spawn_blocking(move || {
                                let _ = engine::process::focus_window(hwnd);
                            });
                        }
                        return;
                    }
                    if let Some(pid_str) = path.strip_prefix("kill://") {
                        if let Ok(pid) = pid_str.parse::<u32>() {
                            let proxy = event_loop_proxy.clone();
                            tokio::task::spawn_blocking(move || {
                                let res = engine::process::terminate_process(pid);
                                let (success, message) = match res {
                                    Ok(_) => (true, format!("Closed PID {}", pid)),
                                    Err(e) => (false, e),
                                };
                                let _ = proxy.send_event(UserEvent::ProcessKilled {
                                    pid,
                                    success,
                                    message,
                                });
                            });
                        }
                        return;
                    }
                    // Hide launcher right away so the launched app (or single-instance app it wakes)
                    // immediately receives clean foreground focus without fighting HWND_TOPMOST.
                    show_gen = show_gen.wrapping_add(1);
                    hide_launcher_window(&window, &webview);

                    let engine_c = engine.clone();
                    let path_clone = path.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = engine_c.select_result(&query, &path_clone) {
                            error!("Failed to save learning selection: {}", e);
                        }
                    });
                    let path_launch = path.clone();
                    let proxy_launch = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = launch_file(&path_launch) {
                            warn!("Failed to launch '{}': {}", path_launch, e);
                            let _ = proxy_launch.send_event(UserEvent::NotifyToast {
                                success: false,
                                message: e,
                                auto_hide: false,
                            });
                        }
                    });
                }
                UserEvent::SearchWeb { query } => {
                    let engine_name = current_config.default_web_engine.clone();
                    tokio::task::spawn_blocking(move || {
                        launch_url_with_engine(&query, &engine_name);
                    });
                }
                UserEvent::BrowseFolderRequest { path, browse_id } => {
                    let effective_id = if browse_id == 0 {
                        latest_browse_id.fetch_add(1, Ordering::SeqCst) + 1
                    } else {
                        latest_browse_id.store(browse_id, Ordering::SeqCst);
                        browse_id
                    };
                    let proxy = event_loop_proxy.clone();
                    let latest_bid = Arc::clone(&latest_browse_id);
                    tokio::task::spawn_blocking(move || {
                        if latest_bid.load(Ordering::Relaxed) != effective_id {
                            return;
                        }
                        let dir = match std::fs::read_dir(&path) {
                            Ok(d) => d,
                            Err(e) => {
                                warn!(
                                    "Cannot enumerate directory '{}': {}. Opening in Explorer as fallback.",
                                    path, e
                                );
                                let _ = launch_file(&path);
                                let _ = proxy.send_event(UserEvent::BrowseFolderCompleted {
                                    browse_id: effective_id,
                                    results_json: "[]".to_string(),
                                });
                                return;
                            }
                        };

                        let mut dirs_list: Vec<(String, std::path::PathBuf, std::fs::Metadata)> =
                            Vec::new();
                        let mut files_list: Vec<(String, std::path::PathBuf, std::fs::Metadata)> =
                            Vec::new();

                        for entry in dir.flatten() {
                            if latest_bid.load(Ordering::Relaxed) != effective_id {
                                return;
                            }
                            let entry_path = entry.path();
                            let Ok(meta) = entry.metadata() else {
                                continue;
                            };

                            #[cfg(target_os = "windows")]
                            {
                                use std::os::windows::fs::MetadataExt;
                                let attrs = meta.file_attributes();
                                if (attrs & 0x2) != 0 || (attrs & 0x4) != 0 {
                                    continue;
                                }
                            }

                            let name_lower = entry_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_lowercase())
                                .unwrap_or_default();
                            if name_lower.is_empty()
                                || engine::utilities::is_junk_filename(&name_lower)
                            {
                                continue;
                            }

                            if meta.is_dir() {
                                dirs_list.push((name_lower, entry_path, meta));
                            } else {
                                files_list.push((name_lower, entry_path, meta));
                            }
                        }

                        dirs_list.sort_by(|a, b| a.0.cmp(&b.0));
                        files_list.sort_by(|a, b| a.0.cmp(&b.0));

                        const MAX_BROWSE_ENTRIES: usize = 120;
                        let mut entries: Vec<engine::models::SearchResult> = Vec::new();
                        for (_, entry_path, meta) in
                            dirs_list.into_iter().chain(files_list.into_iter()).take(MAX_BROWSE_ENTRIES)
                        {
                            let is_dir = meta.is_dir();
                            let extension = if is_dir {
                                String::new()
                            } else {
                                entry_path
                                    .extension()
                                    .map(|e| e.to_string_lossy().to_string().to_lowercase())
                                    .unwrap_or_default()
                            };
                            let mut name = entry_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            if extension == "lnk"
                                && name.len() >= 4
                                && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".lnk")
                            {
                                name.truncate(name.len() - 4);
                            }
                            let file_type = if is_dir {
                                engine::models::FileType::Folder
                            } else if extension == "exe" {
                                engine::models::FileType::Application
                            } else if extension == "lnk" {
                                if let Some(target) = engine::utilities::resolve_lnk(&entry_path) {
                                    if target
                                        .extension()
                                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                                    {
                                        engine::models::FileType::Application
                                    } else {
                                        engine::models::FileType::Shortcut
                                    }
                                } else {
                                    engine::models::FileType::Shortcut
                                }
                            } else {
                                engine::models::FileType::File
                            };
                            let modified_date = meta
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_secs() as i64)
                                .unwrap_or(0);
                            let size = if is_dir { 0 } else { meta.len() as i64 };
                            let full_path = entry_path.to_string_lossy().to_string();
                            let parent_folder = entry_path
                                .parent()
                                .map(|p| p.to_string_lossy().to_string())
                                .unwrap_or_default();

                            entries.push(engine::models::SearchResult {
                                metadata: engine::models::FileMetadata {
                                    id: None,
                                    name,
                                    extension,
                                    parent_folder,
                                    full_path,
                                    modified_date,
                                    size,
                                    file_type,
                                },
                                score: 1.0,
                                match_type: file_type.as_str().to_string(),
                                icon_base64: None,
                            });
                        }

                        let results_json =
                            serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy.send_event(UserEvent::BrowseFolderCompleted {
                            browse_id: effective_id,
                            results_json,
                        });
                    });
                }
                UserEvent::BrowseFolderCompleted {
                    browse_id,
                    results_json,
                } => {
                    if browse_id >= latest_browse_id.load(Ordering::Relaxed) {
                        let script = format!(
                            "if (window.setFolderContents) {{ window.setFolderContents({}); }}",
                            sanitize_json_for_js(&results_json)
                        );
                        if let Err(e) = webview.evaluate_script(&script) {
                            error!("Failed to push folder contents to webview: {:?}", e);
                        }
                    }
                }
                UserEvent::RunAsAdminRequest { path } => {
                    tokio::task::spawn_blocking(move || {
                        let _com = ComStaGuard::new();
                        allow_launched_app_foreground();
                        let dir = std::path::Path::new(&path)
                            .parent()
                            .map(|p| p.to_string_lossy().to_string());
                        if let Err(e) = shell_execute_checked(&path, Some("runas"), None, dir.as_deref()) {
                            warn!("Run as admin failed for '{}': {}", path, e);
                        }
                    });
                }
                UserEvent::OpenFileLocationRequest { path } => {
                    tokio::task::spawn_blocking(move || {
                        let _com = ComStaGuard::new();
                        allow_launched_app_foreground();
                        let clean_path = path.replace('"', "");
                        let args = format!("/select,\"{}\"", clean_path);
                        if let Err(e) = shell_execute_checked("explorer.exe", None, Some(&args), None) {
                            warn!("Open file location failed for '{}': {}", path, e);
                        }
                    });
                }
                UserEvent::OpenInTerminalRequest { path } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        let p = std::path::Path::new(&path);
                        let dir = if p.is_dir() {
                            p.to_path_buf()
                        } else {
                            p.parent().map(|pp| pp.to_path_buf()).unwrap_or_else(|| p.to_path_buf())
                        };
                        let dir_str = dir.to_string_lossy().to_string();
                        let launched = std::process::Command::new("wt.exe")
                            .args(["-d", &dir_str])
                            .spawn()
                            .or_else(|_| {
                                std::process::Command::new("powershell.exe")
                                    .current_dir(&dir)
                                    .args(["-NoExit"])
                                    .spawn()
                            });
                        if let Err(e) = launched {
                            let _ = proxy.send_event(UserEvent::NotifyToast {
                                success: false,
                                message: format!("Could not open terminal: {}", e),
                                auto_hide: false,
                            });
                        }
                    });
                }
                UserEvent::OpenInEditorRequest { path } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        #[cfg(target_os = "windows")]
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x08000000;
                        let launched = std::process::Command::new("cmd.exe")
                            .args(["/C", "code", &path])
                            .creation_flags(CREATE_NO_WINDOW)
                            .spawn();
                        if let Err(e) = launched {
                            let _ = proxy.send_event(UserEvent::NotifyToast {
                                success: false,
                                message: format!("Could not open editor: {}", e),
                                auto_hide: false,
                            });
                        }
                    });
                }
                UserEvent::CopyToClipboardRequest { text } => {
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = engine::clipboard::copy_to_clipboard(&text) {
                            std::thread::sleep(Duration::from_millis(25));
                            if let Err(e2) = engine::clipboard::copy_to_clipboard(&text) {
                                warn!("Native clipboard copy failed: {} (retry: {})", e, e2);
                            }
                        }
                    });
                }
                UserEvent::CopyFileToClipboardRequest { path } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        match engine::clipboard::copy_file_to_clipboard(&path) {
                            Ok(()) => {
                                let name = std::path::Path::new(&path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "item".to_string());
                                let _ = proxy.send_event(UserEvent::NotifyToast {
                                    success: true,
                                    message: format!("Copied \"{}\"", name),
                                    auto_hide: true,
                                });
                            }
                            Err(e) => {
                                warn!("Failed to copy file '{}' to clipboard: {}", path, e);
                                let _ = proxy.send_event(UserEvent::NotifyToast {
                                    success: false,
                                    message: format!("Could not copy item: {}", e),
                                    auto_hide: false,
                                });
                            }
                        }
                    });
                }
                UserEvent::SystemCommandRequest { command } => {
                    tokio::task::spawn_blocking(move || {
                        execute_safe_system_command(&command);
                    });
                }
                UserEvent::ResizeRequest { height } => {
                    let clamped = height.clamp(60.0, max_window_logical_height);
                    window.set_inner_size(LogicalSize::new(WINDOW_LOGICAL_WIDTH, clamped));
                }
                UserEvent::HideWindow { show_gen: req_gen } => {
                    // Ignore stale hide IPC from an older session if the window was reopened
                    if req_gen == 0 || req_gen >= show_gen {
                        let just_shown = last_show_at
                            .map(|t| t.elapsed() < Duration::from_millis(180))
                            .unwrap_or(false);
                        if !just_shown {
                            hide_launcher_window(&window, &webview);
                        }
                    }
                }
                UserEvent::TrayIcon(tray_event) => {
                    if let tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        ..
                    } = tray_event
                    {
                        if !frontend_ready {
                            pending_show = true;
                            return;
                        }
                        // Guard against blur-hide firing right before tray click arrives
                        let just_hid_from_blur = last_blur_hide_at
                            .map(|t| t.elapsed() < Duration::from_millis(280))
                            .unwrap_or(false);
                        if just_hid_from_blur {
                            last_blur_hide_at = None;
                            return;
                        }

                        if window.is_visible() {
                            let _ = webview.evaluate_script(&format!(
                                "if (window.hideLauncher) {{ window.hideLauncher({}); }}",
                                show_gen
                            ));
                        } else {
                            show_gen = show_gen.wrapping_add(1);
                            last_show_at = Some(Instant::now());
                            unsafe {
                                max_window_logical_height = show_launcher_window(
                                    &window,
                                    &webview,
                                    current_config.always_on_top,
                                );
                            }
                            let _ = webview.evaluate_script(&format!(
                                "if (window.showLauncher) {{ window.showLauncher({}); }}",
                                show_gen
                            ));
                            tokio::task::spawn_blocking(move || {
                                engine::clipboard::sync_system_clipboard();
                            });
                        }
                    }
                }
                UserEvent::MenuEvent(menu_event) => {
                    if menu_event.id == show_item_id {
                        if !frontend_ready {
                            pending_show = true;
                            return;
                        }
                        show_gen = show_gen.wrapping_add(1);
                        last_show_at = Some(Instant::now());
                        unsafe {
                            max_window_logical_height =
                                show_launcher_window(&window, &webview, current_config.always_on_top);
                        }
                        let _ = webview.evaluate_script(&format!(
                            "if (window.showLauncher) {{ window.showLauncher({}); }}",
                            show_gen
                        ));
                        let proxy_pin = event_loop_proxy.clone();
                        let engine_pin = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            engine::clipboard::sync_system_clipboard();
                            let pinned = engine_pin.get_pinned_search_results_with_icons(false);
                            let recents = engine_pin.get_recent_search_results(6);
                            let json = serde_json::to_string(&pinned)
                                .unwrap_or_else(|_| "[]".to_string());
                            let recents_json = serde_json::to_string(&recents)
                                .unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady {
                                results_json: json,
                                recents_json,
                            });
                        });
                    } else if menu_event.id == settings_item_id {
                        if !frontend_ready {
                            pending_settings = true;
                            return;
                        }
                        show_gen = show_gen.wrapping_add(1);
                        last_show_at = Some(Instant::now());
                        unsafe {
                            max_window_logical_height =
                                show_launcher_window(&window, &webview, current_config.always_on_top);
                        }
                        let _ = webview.evaluate_script(&format!(
                            "if (window.showSettings) {{ window.showSettings(); }} if (window.showLauncher) {{ window.showLauncher({}); }}",
                            show_gen
                        ));
                    } else if menu_event.id == exit_item_id {
                        info!("Exiting Kelp cleanly via Tray Menu.");
                        let _ = hotkey_mgr.unregister(current_hotkey);
                        engine.shutdown();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                UserEvent::GetSettingsRequest => {
                    let config_json =
                        serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                    let stats_json = build_stats_json(&engine, &current_config, hotkey_registered);
                    let script = format!(
                        "if (window.setSettings) {{ window.setSettings({}, {}); }}",
                        sanitize_json_for_js(&config_json),
                        sanitize_json_for_js(&stats_json)
                    );
                    let _ = webview.evaluate_script(&script);

                    let proxy_pin = event_loop_proxy.clone();
                    let engine_pin = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let pinned = engine_pin.get_pinned_search_results_with_icons(false);
                        let recents = engine_pin.get_recent_search_results(6);
                        let json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let recents_json =
                            serde_json::to_string(&recents).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady {
                            results_json: json,
                            recents_json,
                        });
                    });
                }
                UserEvent::SaveSettingsRequest { config } => {
                    let mut new_cfg = *config;
                    let mut hotkey_error: Option<String> = None;

                    // 1. Hotkey rebind with safe rollback on conflict
                    if new_cfg.hotkey != current_config.hotkey {
                        if let Some(new_hk) = parse_hotkey_str(&new_cfg.hotkey) {
                            let _ = hotkey_mgr.unregister(current_hotkey);
                            if let Err(e) = hotkey_mgr.register(new_hk) {
                                warn!(
                                    "Failed to register new hotkey '{}': {:?}. Restoring previous hotkey '{}'.",
                                    new_cfg.hotkey, e, current_config.hotkey
                                );
                                let _ = hotkey_mgr.register(current_hotkey);
                                hotkey_error = Some(format!(
                                    "Could not bind {} (already in use). Reverted to {}.",
                                    new_cfg.hotkey, current_config.hotkey
                                ));
                                new_cfg.hotkey = current_config.hotkey.clone();
                            } else {
                                info!("Re-bound global hotkey to: {}", new_cfg.hotkey);
                                current_hotkey = new_hk;
                                current_hotkey_id = new_hk.id();
                            }
                        } else {
                            hotkey_error = Some(format!(
                                "Invalid hotkey '{}'. Use a modifier like Alt+Space.",
                                new_cfg.hotkey
                            ));
                            new_cfg.hotkey = current_config.hotkey.clone();
                        }
                    }

                    // 2. Always-on-top live sync
                    if new_cfg.always_on_top != current_config.always_on_top {
                        window.set_always_on_top(new_cfg.always_on_top);
                    }

                    // 3. Autostart registry sync
                    if new_cfg.launch_at_startup != current_config.launch_at_startup {
                        let _ = set_autostart_registry(new_cfg.launch_at_startup);
                    }

                    // 4. Persist & propagate
                    let cfg_path = engine::utilities::get_app_data_dir().join("config.json");
                    let _ = new_cfg.save(&cfg_path);
                    engine.update_config(new_cfg.clone());
                    current_config = new_cfg;

                    if let Some(err_msg) = hotkey_error {
                        let msg_json =
                            serde_json::to_string(&err_msg).unwrap_or_else(|_| "\"\"".to_string());
                        let cfg_json = serde_json::to_string(&current_config)
                            .unwrap_or_else(|_| "{}".to_string());
                        let script = format!(
                            "if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }} if (window.showToast) {{ window.showToast({}, false, false); }}",
                            sanitize_json_for_js(&cfg_json),
                            sanitize_json_for_js(&msg_json),
                        );
                        let _ = webview.evaluate_script(&script);
                    } else {
                        let _ = webview.evaluate_script(
                            "if (window.onSettingsSaved) { window.onSettingsSaved(true); }",
                        );
                    }

                    let proxy_pin = event_loop_proxy.clone();
                    let engine_pin = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let pinned = engine_pin.get_pinned_search_results_with_icons(false);
                        let recents = engine_pin.get_recent_search_results(6);
                        let json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let recents_json =
                            serde_json::to_string(&recents).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady {
                            results_json: json,
                            recents_json,
                        });
                    });
                }
                UserEvent::PickFolderRequest { context } => {
                    modal_dialog_open.store(true, Ordering::SeqCst);
                    let proxy = event_loop_proxy.clone();
                    let dialog_flag = Arc::clone(&modal_dialog_open);
                    #[cfg(target_os = "windows")]
                    let owner_hwnd = {
                        use tao::platform::windows::WindowExtWindows;
                        window.hwnd() as isize
                    };
                    tokio::task::spawn_blocking(move || {
                        #[cfg(target_os = "windows")]
                        let picked = pick_folder_dialog(owner_hwnd);
                        #[cfg(not(target_os = "windows"))]
                        let picked = None;
                        dialog_flag.store(false, Ordering::SeqCst);
                        let _ = proxy.send_event(UserEvent::FolderPicked {
                            path: picked,
                            context,
                        });
                    });
                }
                UserEvent::FolderPicked { path, context } => {
                    unsafe {
                        force_set_foreground_window(&window, current_config.always_on_top);
                    }
                    let path_json =
                        serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string());
                    let ctx_json =
                        serde_json::to_string(&context).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.onFolderPicked) {{ window.onFolderPicked({}, {}); }}",
                        sanitize_json_for_js(&path_json),
                        sanitize_json_for_js(&ctx_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::PickFileRequest { context } => {
                    modal_dialog_open.store(true, Ordering::SeqCst);
                    let proxy = event_loop_proxy.clone();
                    let dialog_flag = Arc::clone(&modal_dialog_open);
                    #[cfg(target_os = "windows")]
                    let owner_hwnd = {
                        use tao::platform::windows::WindowExtWindows;
                        window.hwnd() as isize
                    };
                    tokio::task::spawn_blocking(move || {
                        #[cfg(target_os = "windows")]
                        let picked = pick_file_dialog(owner_hwnd);
                        #[cfg(not(target_os = "windows"))]
                        let picked = None;
                        dialog_flag.store(false, Ordering::SeqCst);
                        let _ = proxy.send_event(UserEvent::FilePicked {
                            path: picked,
                            context,
                        });
                    });
                }
                UserEvent::FilePicked { path, context } => {
                    unsafe {
                        force_set_foreground_window(&window, current_config.always_on_top);
                    }
                    let path_json =
                        serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string());
                    let ctx_json =
                        serde_json::to_string(&context).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.onFilePicked) {{ window.onFilePicked({}, {}); }}",
                        sanitize_json_for_js(&path_json),
                        sanitize_json_for_js(&ctx_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::AddExclusionRequest { path } => {
                    let _ = engine.add_exclusion(&path);
                    current_config = engine.get_config();
                    let config_json =
                        serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                    let script = format!(
                        "if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }}",
                        sanitize_json_for_js(&config_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::RemoveExclusionRequest { path } => {
                    let _ = engine.remove_exclusion(&path);
                    current_config = engine.get_config();
                    let config_json =
                        serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                    let script = format!(
                        "if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }}",
                        sanitize_json_for_js(&config_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::ReindexRequest => {
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    let paths = current_config.search_paths.clone();
                    tokio::task::spawn_blocking(move || {
                        let count = engine_c.reindex_blocking(&paths).unwrap_or(0);
                        let _ = proxy.send_event(UserEvent::ReindexCompleted { count });
                    });
                }
                UserEvent::ReindexCompleted { count } => {
                    let script = format!(
                        "if (window.onReindexComplete) {{ window.onReindexComplete({}); }}",
                        count
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::ClearCacheRequest => {
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = engine_c.clear_learning_cache();
                        let _ = proxy.send_event(UserEvent::ClearCacheCompleted);
                    });
                }
                UserEvent::ClearCacheCompleted => {
                    let _ = webview
                        .evaluate_script("if (window.onCacheCleared) { window.onCacheCleared(); }");
                }
                UserEvent::GetPreviewRequest { path } => {
                    let proxy = event_loop_proxy.clone();
                    let p = path.clone();
                    tokio::task::spawn_blocking(move || {
                        let thumb =
                            engine::utilities::generate_image_thumbnail_base64(&p, 480, 360).ok();
                        let _ = proxy.send_event(UserEvent::PreviewReady {
                            path: p,
                            thumbnail_base64: thumb,
                        });
                    });
                }
                UserEvent::PreviewReady {
                    path,
                    thumbnail_base64,
                } => {
                    let path_json =
                        serde_json::to_string(&path).unwrap_or_else(|_| "\"\"".to_string());
                    let thumb_json = serde_json::to_string(&thumbnail_base64)
                        .unwrap_or_else(|_| "null".to_string());
                    let script = format!(
                        "if (window.setPreviewThumbnail) {{ window.setPreviewThumbnail({}, {}); }}",
                        sanitize_json_for_js(&path_json),
                        sanitize_json_for_js(&thumb_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::MovePathsRequest {
                    sources,
                    destination,
                } => {
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let summary = engine::fs_ops::move_entries(&sources, &destination);
                        let moved_count = summary.moved.len();
                        let error_msg = if !summary.failed.is_empty() {
                            Some(
                                summary
                                    .failed
                                    .iter()
                                    .map(|(p, err)| format!("{}: {}", p, err))
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            )
                        } else {
                            None
                        };
                        // Incremental index update instead of re-crawling the entire disk
                        engine_c.apply_moved_paths(&summary.moved_pairs);
                        let _ = proxy.send_event(UserEvent::MoveCompleted {
                            moved_count,
                            error_msg,
                        });
                    });
                }
                UserEvent::MoveCompleted {
                    moved_count,
                    error_msg,
                } => {
                    let (msg, success) = match error_msg {
                        Some(err) => (format!("Moved {} item(s). Errors: {}", moved_count, err), false),
                        None => (format!("Moved {} item(s)", moved_count), true),
                    };
                    let msg_json =
                        serde_json::to_string(&msg).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.showToast) {{ window.showToast({}, {}); }}",
                        sanitize_json_for_js(&msg_json),
                        success
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::KillProcessRequest { pid, name } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        let res = engine::process::terminate_process(pid);
                        let (success, message) = match res {
                            Ok(_) => (true, format!("Closed {}", name)),
                            Err(e) => (false, e),
                        };
                        let _ = proxy.send_event(UserEvent::ProcessKilled {
                            pid,
                            success,
                            message,
                        });
                    });
                }
                UserEvent::ProcessKilled {
                    pid,
                    success,
                    message,
                } => {
                    // Keep Kelp active & focused so the user can terminate multiple apps in a row
                    if window.is_visible() {
                        let _ = webview.focus();
                    }
                    let msg_json =
                        serde_json::to_string(&message).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.onProcessKilled) {{ window.onProcessKilled({}, {}, {}); }}",
                        pid,
                        success,
                        sanitize_json_for_js(&msg_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::NotifyToast {
                    success,
                    message,
                    auto_hide,
                } => {
                    let msg_json =
                        serde_json::to_string(&message).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.showToast) {{ window.showToast({}, {}, {}); }}",
                        sanitize_json_for_js(&msg_json),
                        success,
                        auto_hide
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::GetMediaStateRequest => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        let state =
                            engine::media_control::get_current_media_state().unwrap_or_default();
                        let json =
                            serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
                        let _ = proxy.send_event(UserEvent::MediaStateReady { state_json: json });
                    });
                }
                UserEvent::MediaControlRequest { action } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        let state =
                            engine::media_control::send_media_command(&action).unwrap_or_default();
                        let json =
                            serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
                        let _ = proxy.send_event(UserEvent::MediaStateReady { state_json: json });
                    });
                }
                UserEvent::MediaStateReady { state_json } => {
                    let script = format!(
                        "if (window.setMediaState) {{ window.setMediaState({}); }}",
                        sanitize_json_for_js(&state_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::ExecuteSettingRequest { action } => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || match engine::windows_settings::execute_setting(&action) {
                        Ok(Some(msg)) => {
                            let _ = proxy.send_event(UserEvent::NotifyToast {
                                success: true,
                                message: msg,
                                auto_hide: true,
                            });
                        }
                        Ok(None) => {}
                        Err(e) => {
                            warn!("Failed to execute setting '{}': {}", action, e);
                            let _ = proxy.send_event(UserEvent::NotifyToast {
                                success: false,
                                message: e,
                                auto_hide: false,
                            });
                        }
                    });
                }
                UserEvent::GetPinnedResultsRequest => {
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    tokio::task::spawn_blocking(move || {
                        let pinned = engine_c.get_pinned_search_results_with_icons(false);
                        let recents = engine_c.get_recent_search_results(6);
                        let results_json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let recents_json =
                            serde_json::to_string(&recents).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy.send_event(UserEvent::PinnedResultsReady {
                            results_json,
                            recents_json,
                        });
                    });
                }
                UserEvent::PinnedResultsReady {
                    results_json,
                    recents_json,
                } => {
                    let script = format!(
                        "if (window.setPinnedResults) {{ window.setPinnedResults({}, {}); }}",
                        sanitize_json_for_js(&results_json),
                        sanitize_json_for_js(&recents_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::IndexingStatusUpdated {
                    is_indexing,
                    total_files,
                } => {
                    let script = format!(
                        "if (window.onIndexingStatus) {{ window.onIndexingStatus({}, {}); }}",
                        is_indexing, total_files
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::TogglePinRequest { item } => {
                    let proxy = event_loop_proxy.clone();
                    let engine_c = engine.clone();
                    let item_name = item.name.clone();
                    tokio::task::spawn_blocking(move || {
                        let (is_pinned, updated_cfg) = engine_c.toggle_pin(item);
                        let config_json = serde_json::to_string(&updated_cfg)
                            .unwrap_or_else(|_| "{}".to_string());
                        let pinned = engine_c.get_pinned_search_results_with_icons(false);
                        let pinned_results_json =
                            serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                        let _ = proxy.send_event(UserEvent::TogglePinCompleted {
                            is_pinned,
                            item_name,
                            config_json,
                            pinned_results_json,
                        });
                    });
                }
                UserEvent::TogglePinCompleted {
                    is_pinned,
                    item_name,
                    config_json,
                    pinned_results_json,
                } => {
                    current_config = engine.get_config();
                    let msg = if is_pinned {
                        format!("Pinned \"{}\" to Home", item_name)
                    } else {
                        format!("Unpinned \"{}\"", item_name)
                    };
                    let msg_json =
                        serde_json::to_string(&msg).unwrap_or_else(|_| "\"\"".to_string());
                    let script = format!(
                        "if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }} if (window.setPinnedResults) {{ window.setPinnedResults({}); }} if (window.showToast) {{ window.showToast({}, true, false); }}",
                        sanitize_json_for_js(&config_json),
                        sanitize_json_for_js(&pinned_results_json),
                        sanitize_json_for_js(&msg_json),
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::GetClipboardHistoryRequest => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        engine::clipboard::sync_system_clipboard();
                        let entries = engine::clipboard::get_history_snapshot();
                        let entries_json =
                            serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
                        let _ =
                            proxy.send_event(UserEvent::ClipboardHistoryReady { entries_json });
                    });
                }
                UserEvent::ClipboardHistoryReady { entries_json } => {
                    let script = format!(
                        "if (window.setClipboardHistory) {{ window.setClipboardHistory({}); }}",
                        sanitize_json_for_js(&entries_json)
                    );
                    let _ = webview.evaluate_script(&script);
                }
                UserEvent::ClearClipboardHistoryRequest => {
                    let proxy = event_loop_proxy.clone();
                    tokio::task::spawn_blocking(move || {
                        engine::clipboard::clear_clipboard_history();
                        let _ = proxy.send_event(UserEvent::ClipboardHistoryReady {
                            entries_json: "[]".to_string(),
                        });
                        let _ = proxy.send_event(UserEvent::NotifyToast {
                            success: true,
                            message: "Clipboard history cleared".to_string(),
                            auto_hide: false,
                        });
                    });
                }
                UserEvent::OpenLogsFolderRequest => {
                    let log_dir = engine::utilities::get_app_data_dir().join("logs");
                    let _ = std::fs::create_dir_all(&log_dir);
                    let log_path = log_dir.to_string_lossy().to_string();
                    tokio::task::spawn_blocking(move || {
                        let _ = launch_file(&log_path);
                    });
                }
            },
            _ => (),
        }
    });
}

fn build_stats_json(
    engine: &UIBridge,
    config: &engine::config::AppConfig,
    hotkey_registered: bool,
) -> String {
    let mem_mb = engine::utilities::get_memory_usage() as f64 / (1024.0 * 1024.0);
    let logs_dir = engine::utilities::get_app_data_dir()
        .join("logs")
        .to_string_lossy()
        .to_string();
    let drives: Vec<String> = (b'A'..=b'Z')
        .map(|letter| format!("{}:\\", letter as char))
        .filter(|root| std::path::Path::new(root).exists())
        .collect();
    serde_json::json!({
        "total_files": engine.total_files(),
        "memory_mb": mem_mb,
        "version": env!("CARGO_PKG_VERSION"),
        "autostart": is_autostart_enabled(),
        "hotkey": config.hotkey,
        "hotkey_registered": hotkey_registered,
        "watcher_running": engine.is_watcher_running(),
        "is_indexing": engine.is_indexing(),
        "logs_dir": logs_dir,
        "drives": drives,
    })
    .to_string()
}

/// RAII guard ensuring STA COM initialization on worker threads calling Shell/UWP APIs.
struct ComStaGuard {
    initialized: bool,
}

impl ComStaGuard {
    fn new() -> Self {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows::Win32::System::Com::{
                CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            };
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            Self {
                initialized: hr.is_ok(),
            }
        }
        #[cfg(not(target_os = "windows"))]
        Self { initialized: false }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if self.initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// Grants foreground activation permission to newly launched apps (and existing single-instance apps
/// that a launched binary signals, such as Monolith or VantaTerminal).
fn allow_launched_app_foreground() {
    #[cfg(target_os = "windows")]
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
        );
    }
}

/// Executes a file, folder, URL, or verb via `ShellExecuteExW` with proper working directory
/// and structured Win32 error reporting (never silently swallows failures).
fn shell_execute_checked(
    target: &str,
    verb: Option<&str>,
    params: Option<&str>,
    working_dir: Option<&str>,
) -> Result<(), u32> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{GetLastError, HWND};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file_w = HSTRING::from(target);
    let verb_w = verb.map(HSTRING::from);
    let params_w = params.map(HSTRING::from);
    let dir_w = working_dir.map(HSTRING::from);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        hwnd: HWND(std::ptr::null_mut()),
        lpVerb: verb_w
            .as_ref()
            .map(|s| PCWSTR(s.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: params_w
            .as_ref()
            .map(|s| PCWSTR(s.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        lpDirectory: dir_w
            .as_ref()
            .map(|s| PCWSTR(s.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe {
        if ShellExecuteExW(&mut sei).is_ok() {
            Ok(())
        } else {
            Err(GetLastError().0)
        }
    }
}

/// Activates a UWP / MSIX Store application natively via `IApplicationActivationManager`.
fn activate_uwp_app(aumid: &str) -> Result<u32, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_LOCAL_SERVER};
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, AO_NONE,
    };

    unsafe {
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                .map_err(|e| format!("CoCreateInstance(ApplicationActivationManager): {}", e))?;
        let aumid_w = HSTRING::from(aumid);
        let pid = manager
            .ActivateApplication(PCWSTR(aumid_w.as_ptr()), PCWSTR::null(), AO_NONE)
            .map_err(|e| format!("ActivateApplication({}): {}", aumid, e))?;
        Ok(pid)
    }
}

/// Launch selected app, file, folder, UWP package, or URL reliably on Windows.
/// Guarantees STA COM init, foreground permission, proper working directory, UWP activation,
/// automatic elevation retry (ERROR_ELEVATION_REQUIRED), and `.lnk`/`.exe` fallbacks.
fn launch_file(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Ok(());
    }
    if let Some(copy_text) = path.strip_prefix("copy:") {
        return engine::clipboard::copy_to_clipboard(copy_text);
    }
    if let Some(hwnd_str) = path.strip_prefix("focus://") {
        if let Ok(hwnd) = hwnd_str.parse::<isize>() {
            return engine::process::focus_window(hwnd);
        }
        return Ok(());
    }
    if path.starts_with("action:")
        || path.starts_with("ms-settings:")
        || path.starts_with("ms-screenclip:")
        || (path.starts_with("shell:") && !path.starts_with("shell:AppsFolder\\"))
        || path.ends_with(".msc")
        || path.contains(".cpl")
    {
        return engine::windows_settings::execute_setting(path).map(|_| ());
    }

    let _com = ComStaGuard::new();
    allow_launched_app_foreground();

    // 1. UWP / MSIX / Store Apps: activate natively via IApplicationActivationManager
    if let Some(aumid) = path.strip_prefix("shell:AppsFolder\\") {
        if aumid.starts_with("http://") || aumid.starts_with("https://") {
            return shell_execute_checked(aumid, None, None, None)
                .map_err(|code| format!("Could not open link (Win32 error {})", code));
        }
        if activate_uwp_app(aumid).is_ok() {
            return Ok(());
        }
        // Fallback for legacy GUID-based AppsFolder entries (e.g. `{1AC14E77-...}\cleanmgr.exe`)
        return shell_execute_checked("explorer.exe", None, Some(path), None)
            .map_err(|code| format!("Could not launch app '{}' (Win32 error {})", aumid, code));
    }

    // 2. Web URLs / URI schemes
    if path.starts_with("http://") || path.starts_with("https://") || path.starts_with("mailto:") {
        return shell_execute_checked(path, None, None, None)
            .map_err(|code| format!("Could not open URL (Win32 error {})", code));
    }

    // 3. Local filesystem apps, shortcuts, files, and folders
    let p = std::path::Path::new(path);
    if !p.exists() {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string());
        return Err(format!("\"{}\" was moved or deleted", name));
    }

    let ext_lower = p
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let parent_dir = p.parent().map(|pp| pp.to_string_lossy().to_string());

    // For `.lnk`, leave lpDirectory NULL so Windows honors the shortcut's own WorkingDirectory;
    // for `.exe` and other files, set lpDirectory to the item's parent folder so relative assets work!
    let exec_dir = if ext_lower == "lnk" || p.is_dir() {
        None
    } else {
        parent_dir.as_deref()
    };

    match shell_execute_checked(path, None, None, exec_dir) {
        Ok(()) => Ok(()),
        Err(740) => {
            // ERROR_ELEVATION_REQUIRED -> automatically prompt via UAC "runas"
            shell_execute_checked(path, Some("runas"), None, exec_dir)
                .map_err(|code| format!("Elevation failed (Win32 error {})", code))
        }
        Err(err_code) => {
            // Fallback A: broken/quirky `.lnk` -> resolve target and launch directly
            if ext_lower == "lnk" {
                if let Some(target) = engine::utilities::resolve_lnk(p) {
                    if target.exists() {
                        let target_str = target.to_string_lossy().to_string();
                        let target_dir = target.parent().map(|d| d.to_string_lossy().to_string());
                        if shell_execute_checked(&target_str, None, None, target_dir.as_deref())
                            .is_ok()
                        {
                            return Ok(());
                        }
                    }
                }
            }

            // Fallback B: direct `CreateProcess` spawn for standalone `.exe` binaries
            if ext_lower == "exe" {
                let mut cmd = std::process::Command::new(p);
                if let Some(ref d) = parent_dir {
                    cmd.current_dir(d);
                }
                if cmd.spawn().is_ok() {
                    return Ok(());
                }
            }

            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string());
            Err(format!("Could not open \"{}\" (error {})", name, err_code))
        }
    }
}

/// Escapes JavaScript line-terminating characters (\u2028 and \u2029) inside JSON strings.
fn sanitize_json_for_js(json: &str) -> String {
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Percent-encodes query string characters for use in browser search URLs.
fn url_encode_query(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char);
            }
            b' ' => encoded.push('+'),
            _ => {
                use std::fmt::Write;
                let _ = write!(encoded, "%{:02X}", b);
            }
        }
    }
    encoded
}

/// Encodes query parameters safely and triggers search in the configured default browser engine.
fn launch_url_with_engine(query: &str, engine_name: &str) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let _ = launch_file(trimmed);
        return;
    }
    let encoded = url_encode_query(trimmed);
    let url = match engine_name.to_lowercase().as_str() {
        "duckduckgo" | "ddg" => format!("https://duckduckgo.com/?q={}", encoded),
        "bing" => format!("https://www.bing.com/search?q={}", encoded),
        "brave" => format!("https://search.brave.com/search?q={}", encoded),
        "yahoo" => format!("https://search.yahoo.com/search?p={}", encoded),
        _ => format!("https://www.google.com/search?q={}", encoded),
    };
    let _ = launch_file(&url);
}

/// Securely executes only recognized, strictly whitelisted Windows system commands.
fn execute_safe_system_command(command: &str) {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.is_empty() {
            return;
        }

        let cmd_name = tokens[0].to_lowercase();
        if cmd_name == "shutdown" || cmd_name == "shutdown.exe" {
            let mut safe_args: Vec<String> = Vec::new();
            let mut i = 1;
            let mut valid = true;
            while i < tokens.len() {
                let token = tokens[i];
                let token_lower = token.to_lowercase();
                if matches!(token_lower.as_str(), "/s" | "/r" | "/l" | "/a" | "/f") {
                    safe_args.push(token_lower);
                    i += 1;
                } else if token_lower == "/t" {
                    safe_args.push("/t".to_string());
                    i += 1;
                    if i < tokens.len() && tokens[i].parse::<u32>().is_ok() {
                        safe_args.push(tokens[i].to_string());
                        i += 1;
                    } else {
                        valid = false;
                        break;
                    }
                } else {
                    valid = false;
                    break;
                }
            }

            if valid {
                let _ = std::process::Command::new("shutdown.exe")
                    .args(&safe_args)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            } else {
                warn!("Blocked unsafe shutdown command: {}", command);
            }
            return;
        }

        if trimmed.eq_ignore_ascii_case("rundll32.exe user32.dll,LockWorkStation")
            || trimmed.eq_ignore_ascii_case("lockworkstation")
        {
            #[link(name = "user32")]
            extern "system" {
                fn LockWorkStation() -> i32;
            }
            unsafe {
                let _ = LockWorkStation();
            }
            return;
        }

        if trimmed.eq_ignore_ascii_case("rundll32.exe powrprof.dll,SetSuspendState 0,1,0")
            || trimmed.eq_ignore_ascii_case("setsuspendstate")
        {
            let _ = std::process::Command::new("rundll32.exe")
                .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            return;
        }

        warn!("Rejected unsupported system command: {}", command);
    }
}

/// Parses a human-readable hotkey string (e.g. "Alt+Space", "Ctrl+Space", "Win+K") into a HotKey.
fn parse_hotkey_str(s: &str) -> Option<HotKey> {
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods = Modifiers::empty();
    let mut code = None;

    for part in parts {
        match part.to_lowercase().as_str() {
            "alt" | "opt" | "option" => mods |= Modifiers::ALT,
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "shift" => mods |= Modifiers::SHIFT,
            "win" | "cmd" | "super" | "meta" => mods |= Modifiers::SUPER,
            "space" => code = Some(Code::Space),
            "enter" | "return" => code = Some(Code::Enter),
            "tab" => code = Some(Code::Tab),
            "escape" | "esc" => code = Some(Code::Escape),
            "backspace" => code = Some(Code::Backspace),
            "f1" => code = Some(Code::F1),
            "f2" => code = Some(Code::F2),
            "f3" => code = Some(Code::F3),
            "f4" => code = Some(Code::F4),
            "f5" => code = Some(Code::F5),
            "f6" => code = Some(Code::F6),
            "f7" => code = Some(Code::F7),
            "f8" => code = Some(Code::F8),
            "f9" => code = Some(Code::F9),
            "f10" => code = Some(Code::F10),
            "f11" => code = Some(Code::F11),
            "f12" => code = Some(Code::F12),
            "a" => code = Some(Code::KeyA),
            "b" => code = Some(Code::KeyB),
            "c" => code = Some(Code::KeyC),
            "d" => code = Some(Code::KeyD),
            "e" => code = Some(Code::KeyE),
            "f" => code = Some(Code::KeyF),
            "g" => code = Some(Code::KeyG),
            "h" => code = Some(Code::KeyH),
            "i" => code = Some(Code::KeyI),
            "j" => code = Some(Code::KeyJ),
            "k" => code = Some(Code::KeyK),
            "l" => code = Some(Code::KeyL),
            "m" => code = Some(Code::KeyM),
            "n" => code = Some(Code::KeyN),
            "o" => code = Some(Code::KeyO),
            "p" => code = Some(Code::KeyP),
            "q" => code = Some(Code::KeyQ),
            "r" => code = Some(Code::KeyR),
            "s" => code = Some(Code::KeyS),
            "t" => code = Some(Code::KeyT),
            "u" => code = Some(Code::KeyU),
            "v" => code = Some(Code::KeyV),
            "w" => code = Some(Code::KeyW),
            "x" => code = Some(Code::KeyX),
            "y" => code = Some(Code::KeyY),
            "z" => code = Some(Code::KeyZ),
            "0" => code = Some(Code::Digit0),
            "1" => code = Some(Code::Digit1),
            "2" => code = Some(Code::Digit2),
            "3" => code = Some(Code::Digit3),
            "4" => code = Some(Code::Digit4),
            "5" => code = Some(Code::Digit5),
            "6" => code = Some(Code::Digit6),
            "7" => code = Some(Code::Digit7),
            "8" => code = Some(Code::Digit8),
            "9" => code = Some(Code::Digit9),
            _ => {}
        }
    }

    let c = code?;
    let is_f_key = matches!(
        c,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
    );

    if !is_f_key && mods.is_empty() {
        warn!(
            "Invalid global hotkey '{}': must contain at least one modifier",
            s
        );
        return None;
    }

    Some(HotKey::new(if mods.is_empty() { None } else { Some(mods) }, c))
}

#[cfg(target_os = "windows")]
fn pick_folder_dialog(owner_hwnd: isize) -> Option<String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetOptions(FOS_PICKFOLDERS);
        let hwnd = windows::Win32::Foundation::HWND(owner_hwnd as *mut _);
        if dialog.Show(hwnd).is_ok() {
            if let Ok(item) = dialog.GetResult() {
                if let Ok(display_name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    let result = display_name.to_string().ok();
                    CoTaskMemFree(Some(display_name.0 as *const _));
                    return result;
                }
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn pick_file_dialog(owner_hwnd: isize) -> Option<String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS,
        SIGDN_FILESYSPATH,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_NODEREFERENCELINKS);
        let hwnd = windows::Win32::Foundation::HWND(owner_hwnd as *mut _);
        if dialog.Show(hwnd).is_ok() {
            if let Ok(item) = dialog.GetResult() {
                if let Ok(display_name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    let result = display_name.to_string().ok();
                    CoTaskMemFree(Some(display_name.0 as *const _));
                    return result;
                }
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn set_autostart_registry(enable: bool) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    let subkey = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let val_name = HSTRING::from("KelpLauncher");

    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err("Failed to open Registry Run subkey".to_string());
        }

        if enable {
            let exe_path = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    let _ = RegCloseKey(hkey);
                    return Err(e.to_string());
                }
            };
            let path_str = format!("\"{}\" --background", exe_path.to_string_lossy());
            let path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            let set_res = RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    path_w.as_ptr() as *const u8,
                    path_w.len() * 2,
                )),
            );
            let _ = RegCloseKey(hkey);
            if set_res.is_err() {
                return Err("Failed to set autostart registry value".to_string());
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn set_autostart_registry(_enable: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "windows")]
fn is_autostart_enabled() -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let subkey = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let val_name = HSTRING::from("KelpLauncher");

    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let status = RegQueryValueExW(hkey, PCWSTR(val_name.as_ptr()), None, None, None, None);
            let _ = RegCloseKey(hkey);
            return status.is_ok();
        }
    }
    false
}

#[cfg(not(target_os = "windows"))]
fn is_autostart_enabled() -> bool {
    false
}
