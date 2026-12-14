#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use engine::UIBridge;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{info, error, warn};

use tao::{
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
    dpi::LogicalSize,
};
use wry::{WebViewBuilder, WebContext};
use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{HotKey, Modifiers, Code},
    GlobalHotKeyEvent,
};
use serde::Deserialize;
use tray_icon::{
    TrayIconBuilder,
    menu::{Menu, MenuItem, MenuEvent},
    TrayIconEvent,
};

fn load_icon_from_memory() -> tray_icon::Icon {
    let icon_bytes = include_bytes!("../assets/logo.png");
    let image = image::load_from_memory(icon_bytes)
        .expect("Failed to load icon from memory")
        .into_rgba8();
    let (width, height) = image.dimensions();
    let rgba = image.into_raw();
    tray_icon::Icon::from_rgba(rgba, width, height).expect("Failed to build icon")
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum IpcMessage {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "search")]
    Search { query: String, #[serde(default)] query_id: u64 },
    #[serde(rename = "select")]
    Select { query: String, path: String },
    #[serde(rename = "search_web")]
    SearchWeb { query: String },
    #[serde(rename = "browse_folder")]
    BrowseFolder { path: String },
    #[serde(rename = "run_as_admin")]
    RunAsAdmin { path: String },
    #[serde(rename = "open_file_location")]
    OpenFileLocation { path: String },
    #[serde(rename = "copy_to_clipboard")]
    CopyToClipboard { text: String },
    #[serde(rename = "system_command")]
    SystemCommand { command: String },
    #[serde(rename = "resize")]
    Resize { height: f64 },
    #[serde(rename = "hide_window")]
    HideWindow,
    #[serde(rename = "get_settings")]
    GetSettings,
    #[serde(rename = "save_settings")]
    SaveSettings { config: Box<engine::config::AppConfig> },
    #[serde(rename = "pick_folder")]
    PickFolder { #[serde(default)] context: String },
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
    MovePaths { sources: Vec<String>, destination: String },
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
    PickFile { #[serde(default)] context: String },
}

#[derive(Debug)]
enum UserEvent {
    Ready,
    GlobalHotkey(global_hotkey::GlobalHotKeyEvent),
    SearchRequest { query: String, query_id: u64 },
    SearchCompleted { query_id: u64, results_json: String, debug_json: Option<String> },
    SelectRequest { query: String, path: String },
    SearchWeb { query: String },
    BrowseFolderRequest { path: String },
    BrowseFolderCompleted { results_json: String },
    RunAsAdminRequest { path: String },
    OpenFileLocationRequest { path: String },
    CopyToClipboardRequest { text: String },
    SystemCommandRequest { command: String },
    ResizeRequest { height: f64 },
    HideWindow,
    GetSettingsRequest,
    SaveSettingsRequest { config: Box<engine::config::AppConfig> },
    PickFolderRequest { context: String },
    FolderPicked { path: Option<String>, context: String },
    PickFileRequest { context: String },
    FilePicked { path: Option<String>, context: String },
    AddExclusionRequest { path: String },
    RemoveExclusionRequest { path: String },
    ReindexRequest,
    ReindexCompleted { count: usize },
    ClearCacheRequest,
    ClearCacheCompleted,
    GetPreviewRequest { path: String },
    PreviewReady { path: String, thumbnail_base64: Option<String> },
    MovePathsRequest { sources: Vec<String>, destination: String },
    MoveCompleted { moved_count: usize, error_msg: Option<String> },
    KillProcessRequest { pid: u32, name: String },
    ProcessKilled { success: bool, message: String },
    GetMediaStateRequest,
    MediaStateReady { state_json: String },
    MediaControlRequest { action: String },
    ExecuteSettingRequest { action: String },
    GetPinnedResultsRequest,
    PinnedResultsReady { results_json: String },
    TogglePinRequest { item: engine::config::PinnedItem },
    TogglePinCompleted {
        is_pinned: bool,
        item_name: String,
        config_json: String,
        pinned_results_json: String,
    },
    TrayIcon(tray_icon::TrayIconEvent),
    MenuEvent(tray_icon::menu::MenuEvent),
}

#[cfg(target_os = "windows")]
unsafe fn get_foreground_window_title() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};
    let hwnd = GetForegroundWindow();
    if hwnd.0 as usize == 0 {
        return "None".to_string();
    }
    let mut buffer = [0u16; 512];
    let len = GetWindowTextW(hwnd, &mut buffer);
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        format!("HWND({:?})", hwnd.0)
    }
}

#[cfg(target_os = "windows")]
unsafe fn center_window_on_active_monitor(window: &tao::window::Window) {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    use windows::Win32::Graphics::Gdi::{
        MonitorFromWindow, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    };

    let hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);
    let foreground_hwnd = GetForegroundWindow();
    
    // Fallback to our own window if no foreground window exists
    let target_hwnd = if foreground_hwnd.0 as usize != 0 {
        foreground_hwnd
    } else {
        hwnd
    };

    let hmonitor = MonitorFromWindow(target_hwnd, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };

    if GetMonitorInfoW(hmonitor, &mut mi).as_bool() {
        let work_left = mi.rcWork.left;
        let work_top = mi.rcWork.top;
        let work_width = mi.rcWork.right - mi.rcWork.left;
        let work_height = mi.rcWork.bottom - mi.rcWork.top;

        let scale_factor = window.scale_factor();
        let kelp_width_phys = (800.0 * scale_factor) as i32;

        let x = work_left + (work_width - kelp_width_phys) / 2;
        let y = work_top + work_height / 5;

        info!(
            "[Monitor] Active Monitor Work Area: left={}, top={}, width={}, height={}. Positioning window at x={}, y={}",
            work_left, work_top, work_width, work_height, x, y
        );

        window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
    } else {
        warn!("[Monitor] Failed to retrieve monitor info for HWND {:?}", target_hwnd.0);
    }
}

#[cfg(target_os = "windows")]
unsafe fn force_set_foreground_window(window: &tao::window::Window) {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SetForegroundWindow, SetWindowPos, HWND_TOPMOST,
        SET_WINDOW_POS_FLAGS,
    };

    let hwnd = windows::Win32::Foundation::HWND(window.hwnd() as *mut _);

    // 1. Log transition details
    let prev_fg = get_foreground_window_title();
    info!(
        "[Window] Showing Kelp window. Previous foreground window: '{}' (HWND: {:?})",
        prev_fg, GetForegroundWindow().0
    );

    // 2. Set visible first
    window.set_visible(true);

    // 3. Make sure it is topmost
    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0, 0, 0, 0,
        SET_WINDOW_POS_FLAGS(0x0002 | 0x0001 | 0x0040), // SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW
    );

    // 4. Force foreground activation.
    // Thanks to AllowSetForegroundWindow called on the hotkey thread, SetForegroundWindow will succeed natively!
    let _ = SetForegroundWindow(hwnd);
    
    // 5. Let Tao set focus cleanly to keep event loop state in sync
    window.set_focus();
    info!("[Window] Visibility and focus set via Tao APIs.");
}

#[tokio::main]
async fn main() {
    // 1. Install Global Panic Hook
    engine::logger::setup_panic_handler();

    // 2. Initialize Structured Logging
    let logger = engine::logger::FileLogger::new();
    if let Err(e) = tracing::subscriber::set_global_default(logger) {
        eprintln!("Failed to set global structured logger: {:?}", e);
    }
    info!("Starting Kelp Search Engine Launcher...");

    // Set WebView2 user data folder globally before any WebView2 initialization
    let webview_cache_dir = engine::utilities::get_app_data_dir().join("webview_data");
    let _ = std::fs::create_dir_all(&webview_cache_dir);
    std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &webview_cache_dir);

    // 3. Initialize Windows COM library for Shell link resolving
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }

    // 4. Resolve database location (saved in Local AppData folder)
    let db_path = engine::utilities::get_app_data_dir().join("kelp.db");

    // Automatic database migration from legacy Nova Launcher database
    if !db_path.exists() {
        if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
            let old_db = std::path::PathBuf::from(local_appdata)
                .join("Nova Launcher")
                .join("search_engine.db");
            if old_db.exists() {
                let _ = std::fs::copy(&old_db, &db_path);
                info!("Successfully migrated legacy database from Nova Launcher to Kelp.");
            }
        }
    }

    // 5. Default Windows paths to crawl
    let watch_paths = engine::indexer::Indexer::default_windows_paths();

    // 6. Initialize search engine bridge
    info!("[Startup] Phase 6: Initializing search engine bridge...");
    let engine = match UIBridge::initialize(&db_path, &watch_paths).await {
        Ok(e) => Arc::new(e),
        Err(e) => {
            error!("FATAL: Failed to initialize Search Engine Bridge: {}", e);
            eprintln!("Kelp failed to start: {}", e);
            // Write error to a crash file that can be inspected
            let crash_path = engine::utilities::get_app_data_dir().join("logs").join("startup_crash.log");
            let _ = std::fs::create_dir_all(crash_path.parent().unwrap_or(std::path::Path::new(".")));
            let _ = std::fs::write(&crash_path, format!("Startup failed: {}\nTimestamp: {:?}", e, std::time::SystemTime::now()));
            return;
        }
    };

    // 7. Create Tao Event Loop
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let event_loop_proxy = event_loop.create_proxy();

    // 8. Register Dynamic Global Hotkey (with error recovery)
    let hotkey_manager = match GlobalHotKeyManager::new() {
        Ok(mgr) => mgr,
        Err(e) => {
            error!("Failed to create global hotkey manager: {:?}", e);
            panic!("Cannot create hotkey manager");
        }
    };
    let mut current_config = engine.get_config();
    let mut current_hotkey = parse_hotkey_str(&current_config.hotkey)
        .unwrap_or_else(|| HotKey::new(Some(Modifiers::ALT), Code::Space));
    let mut hotkey_registered = false;
    if let Err(e) = hotkey_manager.register(current_hotkey) {
        warn!("Failed to register initial hotkey {:?}: {:?}", current_hotkey, e);
    } else {
        hotkey_registered = true;
    }
    let mut current_hotkey_id = current_hotkey.id();

    // Run Startup Self-Validation and Search-Validation
    run_self_validation(&engine, hotkey_registered);

    // Spawn background hotkey polling thread to ensure sleep-proof global wakeups
    let hotkey_proxy = event_loop_proxy.clone();
    std::thread::spawn(move || {
        let receiver = GlobalHotKeyEvent::receiver();
        while let Ok(hotkey_event) = receiver.recv() {
            // Delegate foreground activation permission to this process before sending event
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                    windows::Win32::System::Threading::GetCurrentProcessId()
                );
            }
            let _ = hotkey_proxy.send_event(UserEvent::GlobalHotkey(hotkey_event));
        }
    });

    // 8. Build borderless, transparent Window centered elevated on monitor (show immediately if first_run)
    let is_first_run = current_config.first_run;
    let initial_height = if is_first_run { 560.0 } else { 96.0 };
    let mut builder = WindowBuilder::new()
        .with_title("Kelp")
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_visible(is_first_run) // Show immediately for onboarding; keep hidden if background daemon
        .with_always_on_top(true)
        .with_inner_size(LogicalSize::new(800.0, initial_height));

    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        builder = builder.with_undecorated_shadow(false).with_skip_taskbar(true);
    }

    let window = match builder.build(&event_loop) {
        Ok(w) => w,
        Err(e) => {
            error!("FATAL: Failed to create application window: {:?}", e);
            eprintln!("Kelp failed to create window: {:?}", e);
            return;
        }
    };

    // Center window horizontally and place at top third of screen
    if let Some(monitor) = window.current_monitor() {
        let monitor_size = monitor.size();
        let monitor_pos = monitor.position();
        let scale_factor = window.scale_factor();

        let win_width_phys = (800.0 * scale_factor) as i32;

        let x = monitor_pos.x + (monitor_size.width as i32 - win_width_phys) / 2;
        let y = monitor_pos.y + (monitor_size.height as i32) / 5;
        window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
    }

    if is_first_run {
        unsafe {
            force_set_foreground_window(&window);
        }
    }

    // 9. Initialize System Tray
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
        .with_tooltip("Kelp Search")
        .with_icon(load_icon_from_memory())
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            error!("FATAL: Failed to create system tray icon: {:?}", e);
            eprintln!("Kelp failed to create tray icon: {:?}", e);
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

    // 10. Attach transparent Wry WebView hosting the embedded HTML client
    let html_content = include_str!("ui.html");
    let webview_data_dir = engine::utilities::get_app_data_dir().join("webview_data");
    let _ = std::fs::create_dir_all(&webview_data_dir);
    let mut web_context = WebContext::new(Some(webview_data_dir));

    let webview = match WebViewBuilder::new(&window)
        .with_web_context(&mut web_context)
        .with_transparent(true)
        .with_html(html_content)
        .with_ipc_handler({
            let proxy = event_loop_proxy.clone();
            move |request| {
                let msg_str = request.body();
                match serde_json::from_str::<IpcMessage>(msg_str) {
                    Ok(msg) => {
                        let event = match msg {
                            IpcMessage::Ready => UserEvent::Ready,
                            IpcMessage::Search { query, query_id } => UserEvent::SearchRequest { query, query_id },
                            IpcMessage::Select { query, path } => UserEvent::SelectRequest { query, path },
                            IpcMessage::SearchWeb { query } => UserEvent::SearchWeb { query },
                            IpcMessage::BrowseFolder { path } => UserEvent::BrowseFolderRequest { path },
                            IpcMessage::RunAsAdmin { path } => UserEvent::RunAsAdminRequest { path },
                            IpcMessage::OpenFileLocation { path } => UserEvent::OpenFileLocationRequest { path },
                            IpcMessage::CopyToClipboard { text } => UserEvent::CopyToClipboardRequest { text },
                            IpcMessage::SystemCommand { command } => UserEvent::SystemCommandRequest { command },
                            IpcMessage::Resize { height } => UserEvent::ResizeRequest { height },
                            IpcMessage::HideWindow => UserEvent::HideWindow,
                            IpcMessage::GetSettings => UserEvent::GetSettingsRequest,
                            IpcMessage::SaveSettings { config } => UserEvent::SaveSettingsRequest { config },
                            IpcMessage::PickFolder { context } => UserEvent::PickFolderRequest { context },
                            IpcMessage::AddExclusion { path } => UserEvent::AddExclusionRequest { path },
                            IpcMessage::RemoveExclusion { path } => UserEvent::RemoveExclusionRequest { path },
                            IpcMessage::ReindexNow => UserEvent::ReindexRequest,
                            IpcMessage::ClearCache => UserEvent::ClearCacheRequest,
                            IpcMessage::GetPreview { path } => UserEvent::GetPreviewRequest { path },
                            IpcMessage::MovePaths { sources, destination } => UserEvent::MovePathsRequest { sources, destination },
                            IpcMessage::KillProcess { pid, name } => UserEvent::KillProcessRequest { pid, name },
                            IpcMessage::GetMediaState => UserEvent::GetMediaStateRequest,
                            IpcMessage::MediaControl { action } => UserEvent::MediaControlRequest { action },
                            IpcMessage::ExecuteSetting { action } => UserEvent::ExecuteSettingRequest { action },
                            IpcMessage::GetPinnedResults => UserEvent::GetPinnedResultsRequest,
                            IpcMessage::TogglePin { item } => UserEvent::TogglePinRequest { item },
                            IpcMessage::PickFile { context } => UserEvent::PickFileRequest { context },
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
            eprintln!("Kelp failed to create WebView: {:?}", e);
            let crash_path = engine::utilities::get_app_data_dir().join("logs").join("webview_crash.log");
            let _ = std::fs::write(&crash_path, format!("Kelp failed to create WebView: {:?}\n", e));
            return;
        }
    };

    // 10. Run Event Loop
    let _web_context_keep_alive = web_context;
    let _tray_keep_alive = tray_icon;
    let hotkey_mgr = hotkey_manager;
    let latest_query_id = Arc::new(AtomicU64::new(0));
    event_loop.run(move |event, _, control_flow| {
        let _ = (&_tray_keep_alive, &_web_context_keep_alive); // Force moving into closure to keep tray and context registered forever
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => {
                info!("Kelp Search Launcher event loop started.");
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                window.set_visible(false);
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(focused),
                ..
            } => {
                info!("[Window] Focus changed: focused={}", focused);
                if focused {
                    let _ = webview.evaluate_script("cancelHide()");
                } else {
                    // Premium Auto-Hide on blur
                    let _ = webview.evaluate_script("hideLauncher()");
                }
            }
            Event::UserEvent(user_event) => {
                match user_event {
                    UserEvent::Ready => {
                        info!("Frontend WebView is ready and listening.");
                        let config_json = serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                        let mem_bytes = engine::utilities::get_memory_usage();
                        let mem_mb = mem_bytes as f64 / (1024.0 * 1024.0);
                        let stats_json = serde_json::json!({
                            "total_files": engine.total_files(),
                            "memory_mb": mem_mb,
                            "version": env!("CARGO_PKG_VERSION"),
                            "autostart": is_autostart_enabled(),
                            "hotkey": current_config.hotkey,
                            "is_indexing": engine.is_indexing(),
                        }).to_string();
                        let script = format!("if (window.setSettings) {{ window.setSettings({}, {}); }}", sanitize_json_for_js(&config_json), sanitize_json_for_js(&stats_json));
                        let _ = webview.evaluate_script(&script);

                        // Push initial hydrated pinned items
                        let proxy_pin = event_loop_proxy.clone();
                        let engine_pin = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            let pinned = engine_pin.get_pinned_search_results();
                            let json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady { results_json: json });
                        });

                        let debug_startup = std::env::var("DEBUG_STARTUP")
                            .map(|v| v.to_lowercase() == "true")
                            .unwrap_or(false);
                        if debug_startup || current_config.first_run {
                            info!("First run or DEBUG_STARTUP detected. Showing window for onboarding.");
                            unsafe {
                                center_window_on_active_monitor(&window);
                                force_set_foreground_window(&window);
                            }
                            if current_config.first_run {
                                let _ = webview.evaluate_script("if (window.showOnboarding) { window.showOnboarding(); } else { showLauncher(); }");
                            } else {
                                let _ = webview.evaluate_script("showLauncher()");
                            }
                        }
                    }
                    UserEvent::GlobalHotkey(hotkey_event) => {
                        if hotkey_event.id == current_hotkey_id && hotkey_event.state == global_hotkey::HotKeyState::Pressed {
                            let is_visible = window.is_visible();
                            info!("[Hotkey] Pressed. Current Kelp window visibility: {}", is_visible);
                            if is_visible {
                                let _ = webview.evaluate_script("hideLauncher()");
                            } else {
                                unsafe {
                                    center_window_on_active_monitor(&window);
                                    force_set_foreground_window(&window);
                                }
                                let _ = webview.evaluate_script("showLauncher()");
                                let proxy_media = event_loop_proxy.clone();
                                let engine_pin = engine.clone();
                                tokio::task::spawn_blocking(move || {
                                    engine::clipboard::sync_system_clipboard();
                                    let pinned = engine_pin.get_pinned_search_results();
                                    let pinned_json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                                    let _ = proxy_media.send_event(UserEvent::PinnedResultsReady { results_json: pinned_json });
                                    let state = engine::media_control::get_current_media_state().unwrap_or_default();
                                    let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
                                    let _ = proxy_media.send_event(UserEvent::MediaStateReady { state_json: json });
                                });
                            }
                        }
                    }
                    UserEvent::SearchRequest { query, query_id } => {
                        // Update the latest query ID atomically — any in-flight search with
                        // a lower ID will be dropped when its result arrives.
                        latest_query_id.store(query_id, Ordering::SeqCst);
                        let proxy = event_loop_proxy.clone();
                        let engine_c = engine.clone();
                        let latest_qid = Arc::clone(&latest_query_id);
                        tokio::task::spawn_blocking(move || {
                            // Early exit: if a newer query has already been issued, skip this work
                            if latest_qid.load(Ordering::SeqCst) != query_id {
                                return;
                            }

                            let trimmed = query.trim();
                            if trimmed.is_empty() {
                                let _ = proxy.send_event(UserEvent::SearchCompleted { query_id, results_json: "[]".to_string(), debug_json: None });
                                return;
                            }

                            let (results, search_time_ms, rank_time_ms) = engine_c.search_with_metrics(&query);
                            let results_json = serde_json::to_string(&results).unwrap_or_else(|_| "[]".to_string());

                            let debug_json = if cfg!(debug_assertions) {
                                let mem_bytes = engine::utilities::get_memory_usage();
                                let mem_mb = mem_bytes as f64 / (1024.0 * 1024.0);
                                let info = serde_json::json!({
                                    "files_count": engine_c.total_files(),
                                    "search_time_ms": search_time_ms,
                                    "rank_time_ms": rank_time_ms,
                                    "cache_hits": engine_c.cache.hits.load(Ordering::SeqCst),
                                    "cache_misses": engine_c.cache.misses.load(Ordering::SeqCst),
                                    "memory_mb": mem_mb,
                                });
                                Some(info.to_string())
                            } else {
                                None
                            };

                            let _ = proxy.send_event(UserEvent::SearchCompleted { query_id, results_json, debug_json });
                        });
                    }
                    UserEvent::SearchCompleted { query_id, results_json, debug_json } => {
                        // Drop stale results from superseded queries
                        if query_id < latest_query_id.load(Ordering::SeqCst) {
                            info!("[Search] Dropping stale search result for query_id={}", query_id);
                            // Don't push results to webview — a newer query is in progress
                        } else {
                            let safe_results = sanitize_json_for_js(&results_json);
                            let script = if let Some(ref dbg) = debug_json {
                                let safe_dbg = sanitize_json_for_js(dbg);
                                format!("setResults({}, {})", safe_results, safe_dbg)
                            } else {
                                format!("setResults({}, null)", safe_results)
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
                                    Ok(_) => (true, "Copied to clipboard!".to_string()),
                                    Err(e) => (false, format!("Clipboard error: {}", e)),
                                };
                                let _ = proxy.send_event(UserEvent::ProcessKilled { success, message });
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
                        if path.starts_with("kill://") {
                            let pid_str = path.trim_start_matches("kill://");
                            if let Ok(pid) = pid_str.parse::<u32>() {
                                let proxy = event_loop_proxy.clone();
                                tokio::task::spawn_blocking(move || {
                                    let res = engine::process::terminate_process(pid);
                                    let (success, message) = match res {
                                        Ok(_) => (true, format!("Successfully terminated PID {}", pid)),
                                        Err(e) => (false, e),
                                    };
                                    let _ = proxy.send_event(UserEvent::ProcessKilled { success, message });
                                });
                            }
                            return;
                        }
                        let engine_c = engine.clone();
                        let path_clone = path.clone();
                        // Asynchronously record selection to database
                        tokio::task::spawn_blocking(move || {
                            if let Err(e) = engine_c.select_result(&query, &path_clone) {
                                error!("Failed to save learning selection: {}", e);
                            }
                        });
                        // Asynchronously execute target file shell launch to prevent event loop blocking
                        let path_launch = path.clone();
                        tokio::task::spawn_blocking(move || {
                            launch_file(&path_launch);
                        });
                    }
                    UserEvent::SearchWeb { query } => {
                        let engine_name = current_config.default_web_engine.clone();
                        tokio::task::spawn_blocking(move || {
                            launch_url_with_engine(&query, &engine_name);
                        });
                    }
                    UserEvent::BrowseFolderRequest { path } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let mut entries: Vec<serde_json::Value> = Vec::new();
                            let dir = match std::fs::read_dir(&path) {
                                Ok(d) => d,
                                Err(e) => {
                                    // Permission denied or other access error:
                                    // Fall back to opening the folder in Windows Explorer instead
                                    // of showing empty results. This handles protected user folders
                                    // like Music, Pictures, Videos, and OneDrive-redirected paths.
                                    warn!("Cannot enumerate directory '{}': {}. Opening in Explorer as fallback.", path, e);
                                    let path_w = windows::core::HSTRING::from(path.as_str());
                                    unsafe {
                                        let _ = windows::Win32::UI::Shell::ShellExecuteW(
                                            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                                            windows::core::PCWSTR(std::ptr::null()),
                                            windows::core::PCWSTR(path_w.as_ptr()),
                                            windows::core::PCWSTR(std::ptr::null()),
                                            windows::core::PCWSTR(std::ptr::null()),
                                            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                                        );
                                    }
                                    let _ = proxy.send_event(UserEvent::BrowseFolderCompleted {
                                        results_json: "[]".to_string(),
                                    });
                                    return;
                                }
                            };

                            let mut dirs_list: Vec<(String, std::path::PathBuf, std::fs::Metadata)> = Vec::new();
                            let mut files_list: Vec<(String, std::path::PathBuf, std::fs::Metadata)> = Vec::new();

                            for entry in dir {
                                let entry = match entry {
                                    Ok(e) => e,
                                    Err(_) => continue,
                                };
                                let entry_path = entry.path();
                                let meta = match entry.metadata() {
                                    Ok(m) => m,
                                    Err(_) => continue,
                                };

                                // Skip hidden/system files on Windows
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
                                if name_lower.is_empty() {
                                    continue;
                                }

                                if meta.is_dir() {
                                    dirs_list.push((name_lower, entry_path, meta));
                                } else {
                                    files_list.push((name_lower, entry_path, meta));
                                }
                            }

                            // Sort: directories first (alphabetically), then files (alphabetically)
                            dirs_list.sort_by(|a, b| a.0.cmp(&b.0));
                            files_list.sort_by(|a, b| a.0.cmp(&b.0));

                            // Truncate BEFORE extracting icons so large folders (Downloads, Desktop) stay instant
                            const MAX_BROWSE_ENTRIES: usize = 120;
                            let kept = dirs_list
                                .into_iter()
                                .chain(files_list.into_iter())
                                .take(MAX_BROWSE_ENTRIES);

                            for (_, entry_path, meta) in kept {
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
                                if extension == "lnk" && name.to_lowercase().ends_with(".lnk") {
                                    name = name[..name.len() - 4].to_string();
                                }
                                let file_type = if is_dir {
                                    engine::models::FileType::Folder
                                } else if extension == "exe" {
                                    engine::models::FileType::Application
                                } else if extension == "lnk" {
                                    if let Some(target) = engine::utilities::resolve_lnk(&entry_path) {
                                        if target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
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
                                let full_path_str = entry_path.to_string_lossy().to_string();
                                let parent_folder = entry_path
                                    .parent()
                                    .map(|p| p.to_string_lossy().to_string())
                                    .unwrap_or_default();

                                let file_meta = engine::models::FileMetadata {
                                    id: None,
                                    name,
                                    extension,
                                    parent_folder,
                                    full_path: full_path_str,
                                    modified_date,
                                    size,
                                    file_type,
                                };

                                let icon = engine::utilities::get_icon_cached(&file_meta);
                                let match_type = file_type.as_str();

                                entries.push(serde_json::json!({
                                    "metadata": file_meta,
                                    "score": 1.0,
                                    "match_type": match_type,
                                    "icon_base64": icon,
                                }));
                            }

                            let results_json = serde_json::to_string(&entries)
                                .unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy.send_event(UserEvent::BrowseFolderCompleted { results_json });
                        });
                    }
                    UserEvent::BrowseFolderCompleted { results_json } => {
                        let script = format!("setFolderContents({})", sanitize_json_for_js(&results_json));
                        if let Err(e) = webview.evaluate_script(&script) {
                            error!("Failed to push folder contents to webview: {:?}", e);
                        }
                    }
                    UserEvent::RunAsAdminRequest { path } => {
                        info!("[Launch] Run as administrator: '{}'", path);
                        tokio::task::spawn_blocking(move || {
                            let path_w = windows::core::HSTRING::from(path.as_str());
                            let verb_w = windows::core::HSTRING::from("runas");
                            unsafe {
                                let res = windows::Win32::UI::Shell::ShellExecuteW(
                                    windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                                    windows::core::PCWSTR(verb_w.as_ptr()),
                                    windows::core::PCWSTR(path_w.as_ptr()),
                                    windows::core::PCWSTR(std::ptr::null()),
                                    windows::core::PCWSTR(std::ptr::null()),
                                    windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                                );
                                info!("[Launch] RunAsAdmin ShellExecuteW result: {:?}", res);
                            }
                        });
                    }
                    UserEvent::OpenFileLocationRequest { path } => {
                        info!("[Launch] Open file location: '{}'", path);
                        tokio::task::spawn_blocking(move || {
                            let clean_path = path.replace('"', "");
                            let explorer_w = windows::core::HSTRING::from("explorer.exe");
                            let args = format!("/select,\"{}\"", clean_path);
                            let args_w = windows::core::HSTRING::from(args.as_str());
                            unsafe {
                                let _ = windows::Win32::UI::Shell::ShellExecuteW(
                                    windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                                    windows::core::PCWSTR(std::ptr::null()),
                                    windows::core::PCWSTR(explorer_w.as_ptr()),
                                    windows::core::PCWSTR(args_w.as_ptr()),
                                    windows::core::PCWSTR(std::ptr::null()),
                                    windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                                );
                            }
                        });
                    }
                    UserEvent::CopyToClipboardRequest { text } => {
                        info!("[Clipboard] Copying text ({} chars)", text.len());
                        tokio::task::spawn_blocking(move || {
                            if let Err(e) = engine::clipboard::copy_to_clipboard(&text) {
                                // Attempt one retry in case clipboard was momentarily held open by another process
                                std::thread::sleep(std::time::Duration::from_millis(25));
                                if let Err(e2) = engine::clipboard::copy_to_clipboard(&text) {
                                    warn!("Native clipboard copy failed: {} (retry: {})", e, e2);
                                }
                            }
                        });
                    }
                    UserEvent::SystemCommandRequest { command } => {
                        info!("[System] Executing safe system command: '{}'", command);
                        tokio::task::spawn_blocking(move || {
                            execute_safe_system_command(&command);
                        });
                    }
                    UserEvent::ResizeRequest { height } => {
                        let clamped = height.clamp(80.0, 800.0);
                        window.set_inner_size(LogicalSize::new(800.0, clamped));
                    }
                    UserEvent::HideWindow => {
                        info!("[Window] Hiding Kelp window.");
                        window.set_visible(false);
                    }
                    UserEvent::TrayIcon(tray_event) => {
                        if let tray_icon::TrayIconEvent::Click {
                            button: tray_icon::MouseButton::Left,
                            ..
                        } = tray_event
                        {
                            let is_visible = window.is_visible();
                            if is_visible {
                                let _ = webview.evaluate_script("hideLauncher()");
                            } else {
                                unsafe {
                                    center_window_on_active_monitor(&window);
                                    force_set_foreground_window(&window);
                                }
                                let _ = webview.evaluate_script("showLauncher()");
                                tokio::task::spawn_blocking(move || {
                                    engine::clipboard::sync_system_clipboard();
                                });
                            }
                        }
                    }
                    UserEvent::MenuEvent(menu_event) => {
                        if menu_event.id == show_item_id {
                            unsafe {
                                center_window_on_active_monitor(&window);
                                force_set_foreground_window(&window);
                            }
                            let _ = webview.evaluate_script("showLauncher()");
                            let proxy_pin = event_loop_proxy.clone();
                            let engine_pin = engine.clone();
                            tokio::task::spawn_blocking(move || {
                                engine::clipboard::sync_system_clipboard();
                                let pinned = engine_pin.get_pinned_search_results();
                                let json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                                let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady { results_json: json });
                            });
                        } else if menu_event.id == settings_item_id {
                            unsafe {
                                center_window_on_active_monitor(&window);
                                force_set_foreground_window(&window);
                            }
                            let _ = webview.evaluate_script("showSettings()");
                        } else if menu_event.id == exit_item_id {
                            info!("Exiting Kelp via Tray Icon Exit command.");
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    UserEvent::GetSettingsRequest => {
                        let config_json = serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                        let mem_bytes = engine::utilities::get_memory_usage();
                        let mem_mb = mem_bytes as f64 / (1024.0 * 1024.0);
                        let stats_json = serde_json::json!({
                            "total_files": engine.total_files(),
                            "memory_mb": mem_mb,
                            "version": env!("CARGO_PKG_VERSION"),
                            "autostart": is_autostart_enabled(),
                            "hotkey": current_config.hotkey,
                            "is_indexing": engine.is_indexing(),
                        }).to_string();
                        let script = format!("if (window.setSettings) {{ window.setSettings({}, {}); }}", sanitize_json_for_js(&config_json), sanitize_json_for_js(&stats_json));
                        let _ = webview.evaluate_script(&script);

                        // Push initial hydrated pinned items
                        let proxy_pin = event_loop_proxy.clone();
                        let engine_pin = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            let pinned = engine_pin.get_pinned_search_results();
                            let json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady { results_json: json });
                        });
                    }
                    UserEvent::SaveSettingsRequest { config } => {
                        let new_cfg = *config;
                        info!("[Settings] Updating configuration: {:?}", new_cfg);
                        // 1. Check if hotkey changed
                        if new_cfg.hotkey != current_config.hotkey {
                            if let Some(new_hk) = parse_hotkey_str(&new_cfg.hotkey) {
                                let _ = hotkey_mgr.unregister(current_hotkey);
                                if let Err(e) = hotkey_mgr.register(new_hk) {
                                    warn!("Failed to register new hotkey {:?}: {:?}", new_hk, e);
                                } else {
                                    info!("Successfully re-bound global hotkey to: {}", new_cfg.hotkey);
                                    current_hotkey = new_hk;
                                    current_hotkey_id = new_hk.id();
                                }
                            }
                        }
                        // 2. Check if autostart changed
                        if new_cfg.launch_at_startup != current_config.launch_at_startup {
                            let _ = set_autostart_registry(new_cfg.launch_at_startup);
                        }
                        // 3. Save to disk
                        let cfg_path = engine::utilities::get_app_data_dir().join("config.json");
                        let _ = new_cfg.save(&cfg_path);
                        engine.update_config(new_cfg.clone());
                        current_config = new_cfg;
                        let _ = webview.evaluate_script("if (window.onSettingsSaved) { window.onSettingsSaved(true); }");

                        // 4. Refresh hydrated pinned items
                        let proxy_pin = event_loop_proxy.clone();
                        let engine_pin = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            let pinned = engine_pin.get_pinned_search_results();
                            let json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy_pin.send_event(UserEvent::PinnedResultsReady { results_json: json });
                        });
                    }
                    UserEvent::PickFolderRequest { context } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let picked = pick_folder_dialog();
                            let _ = proxy.send_event(UserEvent::FolderPicked { path: picked, context });
                        });
                    }
                    UserEvent::FolderPicked { path, context } => {
                        let path_json = serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string());
                        let ctx_json = serde_json::to_string(&context).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!("if (window.onFolderPicked) {{ window.onFolderPicked({}, {}); }}", sanitize_json_for_js(&path_json), sanitize_json_for_js(&ctx_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::PickFileRequest { context } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let picked = pick_file_dialog();
                            let _ = proxy.send_event(UserEvent::FilePicked { path: picked, context });
                        });
                    }
                    UserEvent::FilePicked { path, context } => {
                        let path_json = serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string());
                        let ctx_json = serde_json::to_string(&context).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!("if (window.onFilePicked) {{ window.onFilePicked({}, {}); }}", sanitize_json_for_js(&path_json), sanitize_json_for_js(&ctx_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::AddExclusionRequest { path } => {
                        let _ = engine.add_exclusion(&path);
                        current_config = engine.get_config();
                        let config_json = serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                        let script = format!("if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }}", sanitize_json_for_js(&config_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::RemoveExclusionRequest { path } => {
                        let _ = engine.remove_exclusion(&path);
                        current_config = engine.get_config();
                        let config_json = serde_json::to_string(&current_config).unwrap_or_else(|_| "{}".to_string());
                        let script = format!("if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }}", sanitize_json_for_js(&config_json));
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
                        let script = format!("if (window.onReindexComplete) {{ window.onReindexComplete({}); }}", count);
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
                        let script = "if (window.onCacheCleared) { window.onCacheCleared(); }";
                        let _ = webview.evaluate_script(script);
                    }
                    UserEvent::GetPreviewRequest { path } => {
                        let proxy = event_loop_proxy.clone();
                        let p = path.clone();
                        tokio::task::spawn_blocking(move || {
                            let thumb = engine::utilities::generate_image_thumbnail_base64(&p, 480, 360).ok();
                            let _ = proxy.send_event(UserEvent::PreviewReady { path: p, thumbnail_base64: thumb });
                        });
                    }
                    UserEvent::PreviewReady { path, thumbnail_base64 } => {
                        let path_json = serde_json::to_string(&path).unwrap_or_else(|_| "\"\"".to_string());
                        let thumb_json = serde_json::to_string(&thumbnail_base64).unwrap_or_else(|_| "null".to_string());
                        let script = format!("if (window.setPreviewThumbnail) {{ window.setPreviewThumbnail({}, {}); }}", sanitize_json_for_js(&path_json), sanitize_json_for_js(&thumb_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::MovePathsRequest { sources, destination } => {
                        let proxy = event_loop_proxy.clone();
                        let engine_c = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            let summary = engine::fs_ops::move_entries(&sources, &destination);
                            let moved_count = summary.moved.len();
                            let error_msg = if !summary.failed.is_empty() {
                                Some(summary.failed.iter().map(|(p, err)| format!("{}: {}", p, err)).collect::<Vec<_>>().join("; "))
                            } else {
                                None
                            };
                            let paths = engine_c.get_config().search_paths;
                            let _ = engine_c.reindex_blocking(&paths);
                            let _ = proxy.send_event(UserEvent::MoveCompleted { moved_count, error_msg });
                        });
                    }
                    UserEvent::MoveCompleted { moved_count, error_msg } => {
                        let (msg, success) = match error_msg {
                            Some(err) => (format!("Moved {} item(s). Errors: {}", moved_count, err), false),
                            None => (format!("Successfully moved {} item(s)!", moved_count), true),
                        };
                        let msg_json = serde_json::to_string(&msg).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!("if (window.showToast) {{ window.showToast({}, {}); }}", sanitize_json_for_js(&msg_json), success);
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::KillProcessRequest { pid, name } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let res = engine::process::terminate_process(pid);
                            let (success, message) = match res {
                                Ok(_) => (true, format!("Successfully terminated {} (PID {})", name, pid)),
                                Err(e) => (false, e),
                            };
                            let _ = proxy.send_event(UserEvent::ProcessKilled { success, message });
                        });
                    }
                    UserEvent::ProcessKilled { success, message } => {
                        let msg_json = serde_json::to_string(&message).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!("if (window.showToast) {{ window.showToast({}, {}); }}", sanitize_json_for_js(&msg_json), success);
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::GetMediaStateRequest => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let state = engine::media_control::get_current_media_state().unwrap_or_default();
                            let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
                            let _ = proxy.send_event(UserEvent::MediaStateReady { state_json: json });
                        });
                    }
                    UserEvent::MediaControlRequest { action } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            let state = engine::media_control::send_media_command(&action).unwrap_or_default();
                            let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
                            let _ = proxy.send_event(UserEvent::MediaStateReady { state_json: json });
                        });
                    }
                    UserEvent::MediaStateReady { state_json } => {
                        let script = format!("if (window.setMediaState) {{ window.setMediaState({}); }}", sanitize_json_for_js(&state_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::ExecuteSettingRequest { action } => {
                        let proxy = event_loop_proxy.clone();
                        tokio::task::spawn_blocking(move || {
                            match engine::windows_settings::execute_setting(&action) {
                                Ok(Some(msg)) => {
                                    let _ = proxy.send_event(UserEvent::ProcessKilled { success: true, message: msg });
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    warn!("Failed to execute setting '{}': {}", action, e);
                                    let _ = proxy.send_event(UserEvent::ProcessKilled { success: false, message: e });
                                }
                            }
                        });
                    }
                    UserEvent::GetPinnedResultsRequest => {
                        let proxy = event_loop_proxy.clone();
                        let engine_c = engine.clone();
                        tokio::task::spawn_blocking(move || {
                            let pinned = engine_c.get_pinned_search_results();
                            let results_json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
                            let _ = proxy.send_event(UserEvent::PinnedResultsReady { results_json });
                        });
                    }
                    UserEvent::PinnedResultsReady { results_json } => {
                        let script = format!("if (window.setPinnedResults) {{ window.setPinnedResults({}); }}", sanitize_json_for_js(&results_json));
                        let _ = webview.evaluate_script(&script);
                    }
                    UserEvent::TogglePinRequest { item } => {
                        let proxy = event_loop_proxy.clone();
                        let engine_c = engine.clone();
                        let item_name = item.name.clone();
                        tokio::task::spawn_blocking(move || {
                            let (is_pinned, updated_cfg) = engine_c.toggle_pin(item);
                            let config_json = serde_json::to_string(&updated_cfg).unwrap_or_else(|_| "{}".to_string());
                            let pinned = engine_c.get_pinned_search_results();
                            let pinned_results_json = serde_json::to_string(&pinned).unwrap_or_else(|_| "[]".to_string());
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
                        let msg_json = serde_json::to_string(&msg).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!(
                            "if (window.onConfigUpdated) {{ window.onConfigUpdated({}); }} if (window.setPinnedResults) {{ window.setPinnedResults({}); }} if (window.showToast) {{ window.showToast({}, true, false); }}",
                            sanitize_json_for_js(&config_json),
                            sanitize_json_for_js(&pinned_results_json),
                            sanitize_json_for_js(&msg_json),
                        );
                        let _ = webview.evaluate_script(&script);
                    }
                }
            }
            _ => (),
        }
    });
}

/// Launch selected file/folder using standard default association on Windows
fn launch_file(path: &str) {
    if path.is_empty() {
        return;
    }
    info!("[Launch] Request to execute: '{}'", path);
    if let Some(copy_text) = path.strip_prefix("copy:") {
        let _ = engine::clipboard::copy_to_clipboard(copy_text);
        return;
    }
    if let Some(hwnd_str) = path.strip_prefix("focus://") {
        if let Ok(hwnd) = hwnd_str.parse::<isize>() {
            let _ = engine::process::focus_window(hwnd);
        }
        return;
    }
    if path.starts_with("action:")
        || path.starts_with("ms-settings:")
        || path.starts_with("ms-screenclip:")
        || (path.starts_with("shell:") && !path.starts_with("shell:AppsFolder\\"))
        || path.ends_with(".msc")
        || path.contains(".cpl")
    {
        if let Err(e) = engine::windows_settings::execute_setting(path) {
            warn!("Failed to execute setting '{}': {}", path, e);
        }
        return;
    }
    if path.starts_with("shell:AppsFolder\\") {
        let exe_w = windows::core::HSTRING::from("explorer.exe");
        let args_w = windows::core::HSTRING::from(path);
        unsafe {
            let res = windows::Win32::UI::Shell::ShellExecuteW(
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                windows::core::PCWSTR(std::ptr::null()),
                windows::core::PCWSTR(exe_w.as_ptr()),
                windows::core::PCWSTR(args_w.as_ptr()),
                windows::core::PCWSTR(std::ptr::null()),
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
            );
            info!("[Launch] UWP App ShellExecuteW result for '{}': {:?}", path, res);
        }
        return;
    }
    let path_w = windows::core::HSTRING::from(path);
    unsafe {
        let res = windows::Win32::UI::Shell::ShellExecuteW(
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            windows::core::PCWSTR(std::ptr::null()),
            windows::core::PCWSTR(path_w.as_ptr()),
            windows::core::PCWSTR(std::ptr::null()),
            windows::core::PCWSTR(std::ptr::null()),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
        );
        info!("[Launch] ShellExecuteW result for '{}': {:?}", path, res);
    }
}

/// Escapes JavaScript line-terminating characters (\u2028 and \u2029) inside JSON strings
/// so they do not cause SyntaxError when evaluated as part of a JS expression in WebView.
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

/// Encodes query parameters safely and triggers search in the configured default browser engine
fn launch_url_with_engine(query: &str, engine_name: &str) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        launch_file(trimmed);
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
    launch_file(&url);
}

/// Securely executes only recognized, strictly whitelisted Windows system commands
/// without invoking cmd.exe or arbitrary shell interpreters.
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
            // Whitelist allowed flags: /s, /r, /l, /a, /f, /t <seconds>
            let mut safe_args: Vec<String> = Vec::new();
            let mut i = 1;
            let mut valid = true;
            while i < tokens.len() {
                let token = tokens[i];
                let token_lower = token.to_lowercase();
                if token_lower == "/s" || token_lower == "/r" || token_lower == "/l" || token_lower == "/a" || token_lower == "/f" {
                    safe_args.push(token_lower);
                    i += 1;
                } else if token_lower == "/t" {
                    safe_args.push("/t".to_string());
                    i += 1;
                    if i < tokens.len() {
                        let sec_str = tokens[i];
                        if let Ok(sec) = sec_str.parse::<u32>() {
                            safe_args.push(sec.to_string());
                            i += 1;
                        } else {
                            warn!("Invalid /t value for shutdown: {}", sec_str);
                            valid = false;
                            break;
                        }
                    } else {
                        valid = false;
                        break;
                    }
                } else {
                    warn!("Disallowed shutdown flag: {}", token);
                    valid = false;
                    break;
                }
            }

            if valid {
                info!("[System] Spawning safe shutdown command: {:?}", safe_args);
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
            info!("[System] Executing LockWorkStation");
            let _ = std::process::Command::new("rundll32.exe")
                .args(["user32.dll,LockWorkStation"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            return;
        }

        if trimmed.eq_ignore_ascii_case("rundll32.exe powrprof.dll,SetSuspendState 0,1,0")
            || trimmed.eq_ignore_ascii_case("setsuspendstate")
        {
            info!("[System] Executing SetSuspendState");
            let _ = std::process::Command::new("rundll32.exe")
                .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            return;
        }

        warn!("Rejected unsupported system command: {}", command);
    }
}

/// Run startup self-validation diagnostics and search engine checks
fn run_self_validation(engine: &UIBridge, hotkey_registered: bool) {
    info!("==================== STARTUP SELF-VALIDATION ====================");
    
    // 1. Check if database exists
    let db_path = engine::utilities::get_app_data_dir().join("kelp.db");
    if db_path.exists() {
        info!("✓ [Self-Validation] SQLite Database exists: {:?}", db_path);
    } else {
        warn!("✗ [Self-Validation] SQLite Database file not found at {:?}", db_path);
    }

    // 2. Check if index is loaded
    let file_count = engine.total_files();
    if file_count > 0 {
        info!("✓ [Self-Validation] Memory Index loaded successfully: {} files in RAM.", file_count);
    } else {
        warn!("✗ [Self-Validation] Memory Index is empty.");
    }

    // 3. Check if hotkey is registered
    if hotkey_registered {
        info!("✓ [Self-Validation] Global Alt+Space hotkey registered successfully.");
    } else {
        error!("✗ [Self-Validation] Global Alt+Space hotkey registration failed! Hotkey may be in use by another app.");
    }

    // 4. Check if Watcher is active
    if engine.is_watcher_running() {
        info!("✓ [Self-Validation] FileWatcher is running in the background.");
    } else {
        warn!("✗ [Self-Validation] FileWatcher is not running.");
    }

    // 5. Check if Learning Engine is ready
    if engine.is_learning_ready() {
        info!("✓ [Self-Validation] Learning Database cache loaded successfully.");
    } else {
        warn!("✗ [Self-Validation] Learning Database cache is not initialized.");
    }
    
    // 6. Search Validation Checks
    info!("Running search validation checks...");
    
    let (res_resume, _) = engine.search("resume");
    if res_resume.iter().any(|r| r.metadata.name.to_lowercase().contains("resume")) {
        info!("✓ [Search-Validation] Searching 'resume' successfully returns Resume matches.");
    } else {
        warn!("✗ [Search-Validation] Searching 'resume' did not return any Resume matches.");
    }

    let extensions_to_test = ["pdf", "png", "rs", "exe", "lnk"];
    for ext in &extensions_to_test {
        let (res_ext, _) = engine.search(&format!(".{}", ext));
        if res_ext.iter().any(|r| r.metadata.extension.to_lowercase() == *ext) {
            info!("✓ [Search-Validation] Searching '.{}' successfully returns {} files.", ext, ext.to_uppercase());
        } else {
            warn!("✗ [Search-Validation] Searching '.{}' returned no results.", ext);
        }
    }

    let (res_aadhar, _) = engine.search("aadhar");
    info!("[Search-Validation] Query 'aadhar' returned {} results:", res_aadhar.len());
    for r in &res_aadhar {
        info!("  - name='{}', score={}, match_type={}", r.metadata.name, r.score, r.match_type);
    }

    info!("=================================================================");
}

/// Parses a human-readable hotkey string (e.g. "Alt+Space", "Ctrl+Space", "Win+K") into a HotKey
fn parse_hotkey_str(s: &str) -> Option<HotKey> {
    use global_hotkey::hotkey::{Code, Modifiers};
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods = Modifiers::empty();
    let mut code = None;

    for part in parts {
        let p_lower = part.to_lowercase();
        match p_lower.as_str() {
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

    // Enforce safety: non-F keys MUST have at least one modifier key
    if !is_f_key && mods.is_empty() {
        warn!("Invalid global hotkey '{}': Global shortcuts must contain at least one modifier (Alt, Ctrl, Shift, Win)", s);
        return None;
    }

    Some(HotKey::new(if mods.is_empty() { None } else { Some(mods) }, c))
}

#[cfg(target_os = "windows")]
fn pick_folder_dialog() -> Option<String> {
    use windows::Win32::UI::Shell::{IFileOpenDialog, FileOpenDialog, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, CoInitializeEx, COINIT_APARTMENTTHREADED};
    
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = match CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) {
            Ok(d) => d,
            Err(_) => return None,
        };
        let _ = dialog.SetOptions(FOS_PICKFOLDERS);
        if dialog.Show(windows::Win32::Foundation::HWND(std::ptr::null_mut())).is_ok() {
            if let Ok(item) = dialog.GetResult() {
                if let Ok(display_name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    return Some(display_name.to_string().unwrap_or_default());
                }
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn pick_file_dialog() -> Option<String> {
    use windows::Win32::UI::Shell::{IFileOpenDialog, FileOpenDialog, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS, SIGDN_FILESYSPATH};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, CoInitializeEx, COINIT_APARTMENTTHREADED};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = match CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) {
            Ok(d) => d,
            Err(_) => return None,
        };
        let _ = dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_NODEREFERENCELINKS);
        if dialog.Show(windows::Win32::Foundation::HWND(std::ptr::null_mut())).is_ok() {
            if let Ok(item) = dialog.GetResult() {
                if let Ok(display_name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    return Some(display_name.to_string().unwrap_or_default());
                }
            }
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
fn pick_folder_dialog() -> Option<String> {
    None
}

#[cfg(not(target_os = "windows"))]
fn pick_file_dialog() -> Option<String> {
    None
}

#[cfg(target_os = "windows")]
fn set_autostart_registry(enable: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        RegOpenKeyExW, RegSetValueExW, RegDeleteValueW, RegCloseKey,
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ
    };
    use windows::core::{HSTRING, PCWSTR};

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
            let path_str = format!("\"{}\"", exe_path.to_string_lossy());
            let path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            let set_res = RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(path_w.as_ptr() as *const u8, path_w.len() * 2)),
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
    use windows::Win32::System::Registry::{
        RegOpenKeyExW, RegQueryValueExW, RegCloseKey,
        HKEY_CURRENT_USER, KEY_QUERY_VALUE
    };
    use windows::core::{HSTRING, PCWSTR};

    let subkey = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let val_name = HSTRING::from("KelpLauncher");

    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), 0, KEY_QUERY_VALUE, &mut hkey).is_ok() {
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
