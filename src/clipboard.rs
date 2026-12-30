use crate::models::{FileMetadata, FileType, SearchResult};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CLIPBOARD_HISTORY: usize = 50;
const MAX_ENTRY_CHARS: usize = 16384;

#[derive(Debug, Clone, Serialize)]
pub struct ClipboardEntry {
    pub text: String,
    pub timestamp: i64,
}

static CLIPBOARD_HISTORY: OnceLock<Mutex<VecDeque<ClipboardEntry>>> = OnceLock::new();

fn history_store() -> &'static Mutex<VecDeque<ClipboardEntry>> {
    CLIPBOARD_HISTORY.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_CLIPBOARD_HISTORY)))
}

/// Records a text snippet into the in-memory clipboard history ring buffer (deduplicated, newest first).
pub fn record_clipboard_entry(text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }

    let stored_text: String = if text.chars().count() > MAX_ENTRY_CHARS {
        text.chars().take(MAX_ENTRY_CHARS).collect()
    } else {
        text.to_string()
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut guard = match history_store().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    // Fast path: unchanged top item does not need reordering or timestamp churn
    if let Some(front) = guard.front() {
        if front.text == stored_text {
            return;
        }
    }

    // Remove existing duplicate if present
    guard.retain(|item| item.text != stored_text);

    // Push to front (most recent first)
    guard.push_front(ClipboardEntry {
        text: stored_text,
        timestamp: now,
    });

    while guard.len() > MAX_CLIPBOARD_HISTORY {
        guard.pop_back();
    }
}

/// Clears the in-memory clipboard history and system clipboard.
pub fn clear_clipboard_history() {
    let mut guard = match history_store().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.clear();
    drop(guard);

    #[cfg(all(target_os = "windows", not(test)))]
    {
        let _ = win_clip::clear_clipboard_native();
    }
}

/// Synchronizes the current Windows system clipboard text into the in-memory history.
pub fn sync_system_clipboard() {
    if let Some(current) = get_clipboard_text() {
        if !current.trim().is_empty() {
            record_clipboard_entry(&current);
        }
    }
}

/// Returns a snapshot of the clipboard history (newest first).
pub fn get_history_snapshot() -> Vec<ClipboardEntry> {
    let guard = match history_store().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.iter().cloned().collect()
}

/// Searches clipboard history when query starts with `clip`, `clipboard`, or `cb`.
pub fn search_clipboard_query(raw_query: &str) -> Option<Vec<SearchResult>> {
    let trimmed = raw_query.trim();
    let lower = trimmed.to_lowercase();

    let filter_term = if matches!(
        lower.as_str(),
        "clip" | "clipboard" | "clipboard history" | "paste" | "cb"
    ) {
        ""
    } else if let Some(rest) = lower.strip_prefix("clip ") {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix("clipboard ") {
        rest.trim()
    } else {
        lower.strip_prefix("cb ")?.trim()
    };

    if matches!(filter_term, "clear" | "reset" | "wipe" | "empty") {
        return Some(vec![SearchResult {
            metadata: FileMetadata {
                id: None,
                name: "Clear Clipboard History".to_string(),
                extension: "WindowsSetting".to_string(),
                parent_folder: "Erase saved clipboard history and empty the Windows clipboard".to_string(),
                full_path: "action:clear_clipboard_history".to_string(),
                modified_date: 0,
                size: 0,
                file_type: FileType::Shortcut,
            },
            score: 2.0,
            match_type: "WindowsSetting".to_string(),
            icon_base64: None,
        }]);
    }

    // Sync current system clipboard first so the latest copied item is always visible in production
    #[cfg(not(test))]
    sync_system_clipboard();

    let snapshot = get_history_snapshot();
    if snapshot.is_empty() {
        return Some(vec![SearchResult {
            metadata: FileMetadata {
                id: None,
                name: "Clipboard History is Empty".to_string(),
                extension: "Clipboard".to_string(),
                parent_folder: "Copy any text in Windows and type 'clip' to search recent items".to_string(),
                full_path: "clipboard_empty_hint".to_string(),
                modified_date: 0,
                size: 0,
                file_type: FileType::Shortcut,
            },
            score: 1.0,
            match_type: "ClipboardHint".to_string(),
            icon_base64: None,
        }]);
    }

    let mut results = Vec::new();
    for (idx, item) in snapshot.iter().enumerate() {
        if !filter_term.is_empty() && !item.text.to_lowercase().contains(filter_term) {
            continue;
        }

        // Collapse newlines and extra spaces for single-line preview title
        let single_line: String = item
            .text
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ↵ ");
        let display_name = if single_line.chars().count() > 80 {
            format!("{}…", single_line.chars().take(80).collect::<String>())
        } else if single_line.is_empty() {
            item.text.clone()
        } else {
            single_line
        };

        let char_count = item.text.chars().count();
        let line_count = item.text.lines().count().max(1);
        let subtitle = if idx == 0 {
            format!("Latest Clipboard • {} chars, {} line(s) - Press Enter to copy", char_count, line_count)
        } else {
            format!("Clipboard #{} • {} chars, {} line(s) - Press Enter to copy", idx + 1, char_count, line_count)
        };

        results.push(SearchResult {
            metadata: FileMetadata {
                id: None,
                name: display_name,
                extension: "Clipboard".to_string(),
                parent_folder: subtitle,
                full_path: format!("copy:{}", item.text),
                modified_date: item.timestamp,
                size: item.text.len() as i64,
                file_type: FileType::Shortcut,
            },
            score: 1.8 - (idx as f64 * 0.02),
            match_type: "ClipboardItem".to_string(),
            icon_base64: None,
        });
    }

    if results.is_empty() && !filter_term.is_empty() {
        results.push(SearchResult {
            metadata: FileMetadata {
                id: None,
                name: format!("No clipboard items matching '{}'", filter_term),
                extension: "Clipboard".to_string(),
                parent_folder: "Try a different keyword or type 'clip' to view all recent items".to_string(),
                full_path: "clipboard_empty_hint".to_string(),
                modified_date: 0,
                size: 0,
                file_type: FileType::Shortcut,
            },
            score: 1.0,
            match_type: "ClipboardHint".to_string(),
            icon_base64: None,
        });
    }

    Some(results)
}

#[cfg(target_os = "windows")]
mod win_clip {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const GMEM_ZEROINIT: u32 = 0x0040;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt: Point,
        f_nc: i32,
        f_wide: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hWndNewOwner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(uFormat: u32, hMem: *mut c_void) -> *mut c_void;
        fn GetClipboardData(uFormat: u32) -> *mut c_void;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> *mut c_void;
        fn GlobalLock(hMem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hMem: *mut c_void) -> i32;
        fn GlobalFree(hMem: *mut c_void) -> *mut c_void;
        fn GlobalSize(hMem: *mut c_void) -> usize;
    }

    unsafe fn open_clipboard_retry() -> bool {
        for _ in 0..4 {
            if OpenClipboard(null_mut()) != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    #[allow(dead_code)]
    pub fn clear_clipboard_native() -> Result<(), String> {
        unsafe {
            if !open_clipboard_retry() {
                return Err("Failed to open Windows clipboard".to_string());
            }
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
            Ok(())
        }
    }

    pub fn set_clipboard_text_native(text: &str) -> Result<(), String> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * std::mem::size_of::<u16>();

        unsafe {
            if !open_clipboard_retry() {
                return Err("Failed to open Windows clipboard".to_string());
            }

            let _ = EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem.is_null() {
                let _ = CloseClipboard();
                return Err("GlobalAlloc failed for clipboard data".to_string());
            }

            let locked = GlobalLock(hmem) as *mut u16;
            if locked.is_null() {
                let _ = GlobalFree(hmem);
                let _ = CloseClipboard();
                return Err("GlobalLock failed for clipboard data".to_string());
            }

            std::ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
            let _ = GlobalUnlock(hmem);

            let res = SetClipboardData(CF_UNICODETEXT, hmem);
            if res.is_null() {
                let _ = GlobalFree(hmem);
                let _ = CloseClipboard();
                return Err("SetClipboardData failed".to_string());
            }

            let _ = CloseClipboard();
            Ok(())
        }
    }

    /// Places one or more filesystem paths onto the Windows clipboard as `CF_HDROP`
    /// so Ctrl+V in File Explorer, Discord, Slack, WhatsApp, or Email pastes the real item.
    pub fn set_clipboard_files_native(paths: &[&str]) -> Result<(), String> {
        if paths.is_empty() {
            return Err("No file paths provided".to_string());
        }

        // Build double-null-terminated UTF-16 multi-string: path1\0path2\0\0
        let mut wide_paths: Vec<u16> = Vec::new();
        for p in paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            wide_paths.extend(trimmed.encode_utf16());
            wide_paths.push(0);
        }
        if wide_paths.is_empty() {
            return Err("No valid file paths provided".to_string());
        }
        wide_paths.push(0); // final list terminator

        let header_size = std::mem::size_of::<DropFiles>();
        let data_size = wide_paths.len() * std::mem::size_of::<u16>();
        let total_size = header_size + data_size;

        unsafe {
            if !open_clipboard_retry() {
                return Err("Failed to open Windows clipboard".to_string());
            }

            let _ = EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_size);
            if hmem.is_null() {
                let _ = CloseClipboard();
                return Err("GlobalAlloc failed for CF_HDROP".to_string());
            }

            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                let _ = CloseClipboard();
                return Err("GlobalLock failed for CF_HDROP".to_string());
            }

            let drop_files = DropFiles {
                p_files: header_size as u32,
                pt: Point { x: 0, y: 0 },
                f_nc: 0,
                f_wide: 1, // UTF-16
            };
            std::ptr::write_unaligned(ptr as *mut DropFiles, drop_files);
            std::ptr::copy_nonoverlapping(
                wide_paths.as_ptr() as *const u8,
                ptr.add(header_size),
                data_size,
            );
            let _ = GlobalUnlock(hmem);

            let res = SetClipboardData(CF_HDROP, hmem);
            if res.is_null() {
                let _ = GlobalFree(hmem);
                let _ = CloseClipboard();
                return Err("SetClipboardData(CF_HDROP) failed".to_string());
            }

            let _ = CloseClipboard();
            Ok(())
        }
    }

    pub fn get_clipboard_text_native() -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return None;
            }
            if !open_clipboard_retry() {
                return None;
            }

            let hdata = GetClipboardData(CF_UNICODETEXT);
            if hdata.is_null() {
                let _ = CloseClipboard();
                return None;
            }

            let alloc_bytes = GlobalSize(hdata);
            if alloc_bytes < 2 {
                let _ = CloseClipboard();
                return None;
            }

            let ptr = GlobalLock(hdata) as *const u16;
            if ptr.is_null() {
                let _ = CloseClipboard();
                return None;
            }

            const MAX_SCAN: usize = 65536;
            let max_u16 = (alloc_bytes / std::mem::size_of::<u16>()).min(MAX_SCAN);
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }

            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);

            let _ = GlobalUnlock(hdata);
            let _ = CloseClipboard();
            Some(text)
        }
    }
}

/// Copies UTF-8 text to the system clipboard and records it in the in-memory history.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        win_clip::set_clipboard_text_native(text)?;
    }
    record_clipboard_entry(text);
    Ok(())
}

/// Copies a real file or folder item to the Windows clipboard (`CF_HDROP`) so Ctrl+V pastes the file itself.
pub fn copy_file_to_clipboard(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Empty path".to_string());
    }
    if !std::path::Path::new(trimmed).exists() {
        return Err("Item does not exist on disk".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        win_clip::set_clipboard_files_native(&[trimmed])?;
    }
    Ok(())
}

/// Reads the current system clipboard UTF-8 text if available.
pub fn get_clipboard_text() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        win_clip::get_clipboard_text_native()
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Starts a lightweight Windows message-only window listening for `WM_CLIPBOARDUPDATE`
/// so Kelp captures clipboard copies in the background with zero polling CPU overhead.
pub fn start_background_clipboard_listener() {
    #[cfg(target_os = "windows")]
    {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("kelp-clipboard-listener".to_string())
                .spawn(|| {
                    use std::ffi::c_void;
                    use windows::core::PCWSTR;
                    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
                    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
                        RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE,
                        WINDOW_STYLE, WNDCLASSW,
                    };

                    const WM_CLIPBOARDUPDATE: u32 = 0x031D;

                    #[link(name = "user32")]
                    extern "system" {
                        fn AddClipboardFormatListener(hwnd: *mut c_void) -> i32;
                    }

                    unsafe extern "system" fn wnd_proc(
                        hwnd: HWND,
                        msg: u32,
                        wparam: WPARAM,
                        lparam: LPARAM,
                    ) -> LRESULT {
                        if msg == WM_CLIPBOARDUPDATE {
                            sync_system_clipboard();
                            return LRESULT(0);
                        }
                        DefWindowProcW(hwnd, msg, wparam, lparam)
                    }

                    unsafe {
                        // Seed current clipboard content once on startup
                        sync_system_clipboard();

                        let class_name: Vec<u16> = "KelpClipboardListenerClass\0"
                            .encode_utf16()
                            .collect();
                        let hinstance = GetModuleHandleW(None).unwrap_or_default();
                        let wc = WNDCLASSW {
                            lpfnWndProc: Some(wnd_proc),
                            hInstance: hinstance.into(),
                            lpszClassName: PCWSTR(class_name.as_ptr()),
                            ..Default::default()
                        };
                        let _ = RegisterClassW(&wc);

                        if let Ok(hwnd) = CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(class_name.as_ptr()),
                            PCWSTR::null(),
                            WINDOW_STYLE(0),
                            0,
                            0,
                            0,
                            0,
                            HWND_MESSAGE,
                            None,
                            hinstance,
                            None,
                        ) {
                            let _ = AddClipboardFormatListener(hwnd.0);
                            let mut msg = MSG::default();
                            while GetMessageW(&mut msg, hwnd, 0, 0).as_bool() {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                        }
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clipboard_history_dedup_and_order() {
        clear_clipboard_history();
        record_clipboard_entry("first item");
        record_clipboard_entry("second item");
        record_clipboard_entry("first item"); // duplicate should move to front

        let snap = get_history_snapshot();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].text, "first item");
        assert_eq!(snap[1].text, "second item");

        let matches = search_clipboard_query("clip second").unwrap();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].metadata.name.contains("second item"));

        let cb_matches = search_clipboard_query("cb first").unwrap();
        assert_eq!(cb_matches.len(), 1);
        assert!(cb_matches[0].metadata.name.contains("first item"));

        let clear_cmd = search_clipboard_query("clip clear").unwrap();
        assert_eq!(clear_cmd.len(), 1);
        assert_eq!(clear_cmd[0].metadata.full_path, "action:clear_clipboard_history");

        let empty_filter = search_clipboard_query("cb nonexistent_xyz").unwrap();
        assert_eq!(empty_filter.len(), 1);
        assert_eq!(empty_filter[0].match_type, "ClipboardHint");
        assert_eq!(empty_filter[0].metadata.full_path, "clipboard_empty_hint");
    }

    #[test]
    fn test_non_clipboard_query_returns_none() {
        assert!(search_clipboard_query("chrome").is_none());
        assert!(search_clipboard_query("clipping.pdf").is_none());
    }
}
