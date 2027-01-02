use crate::models::{FileMetadata, FileType};
use crate::storage::Storage;
use crate::utilities::{expand_env_vars, resolve_lnk};
use std::collections::HashSet;
use std::path::Path;
use std::time::UNIX_EPOCH;
use tracing::{info, warn, error};
use walkdir::WalkDir;

pub struct Indexer {
    storage: Storage,
    config: crate::config::AppConfig,
}

impl Indexer {
    pub fn new(storage: Storage, config: crate::config::AppConfig) -> Self {
        Self { storage, config }
    }

    /// Default paths to index on Windows
    pub fn default_windows_paths() -> Vec<String> {
        let mut paths = Vec::new();
        
        // Resolve actual paths using Windows Known Folders API
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_PROGRAMS) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_COMMON_PROGRAMS) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_DESKTOP) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_DOCUMENTS) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_DOWNLOADS) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_MUSIC) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_PICTURES) {
            paths.push(p.to_string_lossy().to_string());
        }
        if let Some(p) = crate::utilities::get_known_folder(&crate::utilities::FOLDERID_VIDEOS) {
            paths.push(p.to_string_lossy().to_string());
        }

        // Standard user profile paths as reliable supplements
        let user_dirs = [
            "%ProgramData%\\Microsoft\\Windows\\Start Menu\\Programs",
            "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs",
            "%USERPROFILE%\\Desktop",
            "%USERPROFILE%\\Documents",
            "%USERPROFILE%\\Downloads",
            "%USERPROFILE%\\Music",
            "%USERPROFILE%\\Pictures",
            "%USERPROFILE%\\Videos",
        ];

        for dir in user_dirs {
            let expanded = crate::utilities::expand_env_vars(dir);
            let p = std::path::Path::new(&expanded);
            if p.exists() {
                let s = p.to_string_lossy().to_string();
                if !paths.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
                    paths.push(s);
                }
            }
        }

        // Also include OneDrive folders if configured
        for env_key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Ok(od) = std::env::var(env_key) {
                let p = std::path::Path::new(&od);
                if p.exists() && !paths.iter().any(|existing| existing.eq_ignore_ascii_case(&od)) {
                    paths.push(od);
                }
            }
        }

        // Discover additional top-level user directories (e.g. ~/Projects, ~/Code, ~/Games)
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let skip_profile_dirs = [
                "appdata", "application data", "local settings", "cookies", "nethood",
                "printhood", "recent", "sendto", "start menu", "templates", "my documents",
                "contacts", "favorites", "links", "saved games", "searches", "3d objects",
                ".cargo", ".rustup", ".npm", ".cache", ".nuget", ".m2", ".conda", ".gradle",
                ".vscode", ".cursor", ".gemini", ".ssh", ".gnupg", ".docker", ".aws", ".azure",
                "intelgraphicsprofiles", "microsoftedgebackups", "tracing",
            ];
            if let Ok(entries) = std::fs::read_dir(&profile) {
                for entry in entries.flatten() {
                    let ep = entry.path();
                    if !ep.is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with('.') || skip_profile_dirs.contains(&name.as_str()) {
                        continue;
                    }
                    let s = ep.to_string_lossy().to_string();
                    if !paths.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
                        paths.push(s);
                    }
                }
            }
        }

        // Discover user-created top-level project/workspace folders on system drive (e.g. C:\Antigravity_projects, C:\Projects, C:\dev)
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
            let root_path = format!("{}\\", sys_drive.trim_end_matches('\\'));
            const SKIP_ROOT_DIRS: &[&str] = &[
                "windows",
                "windows.old",
                "program files",
                "program files (x86)",
                "program files (arm)",
                "programdata",
                "users",
                "perflogs",
                "inetpub",
                "recovery",
                "msocache",
                "intel",
                "amd",
                "nvidia",
                "drivers",
                "dell",
                "hp",
                "lenovo",
                "asus",
                "swsetup",
                "esupport",
                "system volume information",
                "$recycle.bin",
                "$windows.~bt",
                "$windows.~ws",
                "$winreagent",
                "onedrivetemp",
                "boot",
                "efi",
                "config.msi",
                "documents and settings",
                "msys64",
                "cygwin",
                "cygwin64",
                "mingw64",
                "tools",
                "xboxgames",
            ];
            if let Ok(entries) = std::fs::read_dir(&root_path) {
                for entry in entries.flatten() {
                    let ep = entry.path();
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if !meta.is_dir() {
                        continue;
                    }
                    // Skip hidden, system, or reparse-point root folders
                    let attrs = meta.file_attributes();
                    if (attrs & 0x2) != 0 || (attrs & 0x4) != 0 || (attrs & 0x400) != 0 {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with('.')
                        || name.starts_with('$')
                        || SKIP_ROOT_DIRS.contains(&name.as_str())
                    {
                        continue;
                    }
                    let s = ep.to_string_lossy().to_string();
                    if !paths.iter().any(|existing| existing.eq_ignore_ascii_case(&s)) {
                        paths.push(s);
                    }
                }
            }
        }
        
        paths
    }

    /// Scans directories, updates new/modified files in SQLite, and cleans up deleted files.
    pub fn index_paths(&self, paths: &[String]) -> Result<usize, String> {
        self.index_paths_inner(paths, false)
    }

    /// Scans directories and forces a fresh UWP / Microsoft Store app sync.
    pub fn index_paths_with_uwp_refresh(&self, paths: &[String]) -> Result<usize, String> {
        self.index_paths_inner(paths, true)
    }

    fn index_paths_inner(&self, paths: &[String], force_refresh_uwp: bool) -> Result<usize, String> {
        let start = std::time::Instant::now();
        info!("Starting parallel delta indexing process across {} root(s)...", paths.len());

        // Snapshot existing DB fingerprints so unchanged files skip COM `.lnk` resolution & SQLite writes!
        let existing_fingerprints = self.storage.load_file_fingerprints().unwrap_or_default();

        // Deduplicate & expand roots so overlapping paths aren't crawled twice
        let mut unique_roots: Vec<String> = Vec::new();
        let mut expanded_roots_lower: Vec<String> = Vec::new();
        for raw in paths {
            let expanded = expand_env_vars(raw);
            let norm = expanded
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase();
            if norm.is_empty() || !Path::new(&expanded).exists() {
                continue;
            }
            if !expanded_roots_lower.iter().any(|r| r == &norm) {
                expanded_roots_lower.push(norm);
                unique_roots.push(expanded);
            }
        }

        // Parallel crawl across roots using scoped threads (capped at 4 workers to keep CPU/disk smooth)
        let worker_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4)
            .min(unique_roots.len().max(1));

        let next_root = std::sync::atomic::AtomicUsize::new(0);
        let config_ref = &self.config;
        let fp_ref = &existing_fingerprints;
        let roots_ref = &unique_roots;

        let worker_outputs: Vec<(HashSet<String>, Vec<FileMetadata>, usize)> =
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(worker_count);
                for _ in 0..worker_count {
                    handles.push(s.spawn(|| {
                        let mut local_seen: HashSet<String> = HashSet::with_capacity(1024);
                        let mut local_changed: Vec<FileMetadata> = Vec::new();
                        let mut local_visited: usize = 0;

                        loop {
                            let idx = next_root.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= roots_ref.len() {
                                break;
                            }
                            let root_str = &roots_ref[idx];
                            let walker = WalkDir::new(Path::new(root_str))
                                .follow_links(false)
                                .into_iter()
                                .filter_entry(|e| {
                                    !crate::utilities::should_exclude_dir_entry(e, config_ref)
                                });

                            for entry in walker.flatten() {
                                let file_path = entry.path();
                                let full_path_str = file_path.to_string_lossy().to_string();
                                let full_path_lower = full_path_str.to_lowercase();
                                local_seen.insert(full_path_lower.clone());
                                local_visited += 1;

                                let is_dir = entry.file_type().is_dir();
                                let Ok(metadata) = entry.metadata() else {
                                    continue;
                                };

                                let modified_date = metadata
                                    .modified()
                                    .ok()
                                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                    .map(|d| d.as_secs() as i64)
                                    .unwrap_or(0);
                                let size = if is_dir { 0 } else { metadata.len() as i64 };

                                // Delta fast path: skip unchanged entries (no COM resolve_lnk, no SQLite write!)
                                if let Some(&(prev_mod, prev_size)) = fp_ref.get(&full_path_lower) {
                                    if prev_mod == modified_date && prev_size == size {
                                        continue;
                                    }
                                }

                                let extension = if is_dir {
                                    String::new()
                                } else {
                                    file_path
                                        .extension()
                                        .map(|ext| ext.to_string_lossy().to_string().to_lowercase())
                                        .unwrap_or_default()
                                };

                                let mut name = file_path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_default();
                                if name.is_empty() {
                                    continue;
                                }

                                if extension == "lnk"
                                    && name.len() >= 4
                                    && name.as_bytes()[name.len() - 4..]
                                        .eq_ignore_ascii_case(b".lnk")
                                {
                                    name.truncate(name.len() - 4);
                                }

                                if !is_dir
                                    && crate::utilities::is_junk_start_menu_entry(
                                        &name,
                                        &full_path_str,
                                    )
                                {
                                    continue;
                                }

                                let parent_folder = file_path
                                    .parent()
                                    .map(|p| p.to_string_lossy().to_string())
                                    .unwrap_or_default();

                                let file_type = if is_dir {
                                    FileType::Folder
                                } else if extension == "exe" {
                                    FileType::Application
                                } else if extension == "lnk" {
                                    if let Some(target) = resolve_lnk(file_path) {
                                        if target.extension().is_some_and(|ext| {
                                            ext.to_string_lossy().eq_ignore_ascii_case("exe")
                                        }) {
                                            FileType::Application
                                        } else {
                                            FileType::Shortcut
                                        }
                                    } else {
                                        FileType::Shortcut
                                    }
                                } else {
                                    FileType::File
                                };

                                local_changed.push(FileMetadata {
                                    id: None,
                                    name,
                                    extension,
                                    parent_folder,
                                    full_path: full_path_str,
                                    modified_date,
                                    size,
                                    file_type,
                                });
                            }
                        }

                        (local_seen, local_changed, local_visited)
                    }));
                }

                handles
                    .into_iter()
                    .filter_map(|h| h.join().ok())
                    .collect()
            });

        let mut seen_paths_lower: HashSet<String> = HashSet::with_capacity(existing_fingerprints.len().max(1024));
        let mut changed_files: Vec<FileMetadata> = Vec::new();
        let mut total_visited: usize = 0;

        for (local_seen, local_changed, local_visited) in worker_outputs {
            seen_paths_lower.extend(local_seen);
            changed_files.extend(local_changed);
            total_visited += local_visited;
        }

        // Batch-write ONLY new or modified files to SQLite
        let changed_count = changed_files.len();
        for chunk in changed_files.chunks(2000) {
            if let Err(e) = self.storage.save_files(chunk) {
                error!("Failed to save batch to DB: {:?}", e);
                return Err(e.to_string());
            }
        }

        // Clean up stale or newly-excluded files in DB using batched deletion
        let mut stale_count = 0usize;
        if let Ok(db_files) = self.storage.load_all_files() {
            let mut stale_paths = Vec::new();
            for db_file in &db_files {
                if db_file.full_path.starts_with("shell:") {
                    continue;
                }
                let db_path_lower = db_file.full_path.replace('/', "\\").to_lowercase();
                if seen_paths_lower.contains(&db_path_lower) {
                    continue;
                }

                let p = Path::new(&db_file.full_path);
                let belongs_to_scanned_dir = expanded_roots_lower.iter().any(|root| {
                    db_path_lower == *root
                        || (db_path_lower.starts_with(root)
                            && db_path_lower.as_bytes().get(root.len()) == Some(&b'\\'))
                });

                let should_delete = if !p.exists() || self.should_exclude(p) {
                    true
                } else {
                    belongs_to_scanned_dir
                };

                if should_delete {
                    stale_paths.push(db_file.full_path.clone());
                }
            }
            if !stale_paths.is_empty() {
                match self.storage.delete_files_batch(&stale_paths) {
                    Ok(deleted_count) => {
                        stale_count = deleted_count;
                        info!(
                            "Cleaned up {} stale/excluded entries from database in batch.",
                            deleted_count
                        );
                    }
                    Err(e) => {
                        warn!("Failed to batch delete stale files from DB: {:?}", e);
                    }
                }
            }

            let stale_set: HashSet<&str> = stale_paths.iter().map(|s| s.as_str()).collect();
            let has_uwp = db_files
                .iter()
                .any(|f| f.full_path.starts_with("shell:AppsFolder"));
            if force_refresh_uwp || !has_uwp {
                match Self::discover_uwp_apps() {
                    Ok(uwp_apps) => {
                        let existing_app_names: HashSet<String> = db_files
                            .iter()
                            .filter(|f| {
                                !stale_set.contains(f.full_path.as_str())
                                    && (f.file_type == FileType::Application
                                        || f.file_type == FileType::Shortcut)
                                    && !f.full_path.starts_with("shell:")
                            })
                            .map(|f| f.name.to_lowercase().trim().to_string())
                            .collect();

                        let deduplicated: Vec<FileMetadata> = uwp_apps
                            .into_iter()
                            .filter(|app| {
                                let name_lower = app.name.to_lowercase().trim().to_string();
                                !existing_app_names.contains(&name_lower)
                            })
                            .collect();

                        let _ = self.storage.delete_all_uwp_apps();

                        let uwp_count = deduplicated.len();
                        if !deduplicated.is_empty() {
                            if let Err(e) = self.storage.save_files(&deduplicated) {
                                warn!("Failed to save UWP apps to DB: {:?}", e);
                            } else {
                                total_visited += uwp_count;
                                info!("Discovered and indexed {} UWP/Store apps.", uwp_count);
                            }
                        }
                    }
                    Err(e) => {
                        warn!("UWP app discovery failed: {}", e);
                    }
                }
            }
        }

        info!(
            "Parallel delta indexing finished in {:?}: visited={}, written={}, removed={}",
            start.elapsed(),
            total_visited,
            changed_count,
            stale_count
        );
        Ok(total_visited)
    }

    /// Discover UWP / Microsoft Store apps via PowerShell Get-StartApps (with 15s timeout guard).
    fn discover_uwp_apps() -> Result<Vec<FileMetadata>, String> {
        use std::process::Stdio;
        let mut cmd = std::process::Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-StartApps | ConvertTo-Json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn PowerShell: {}", e))?;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("PowerShell Get-StartApps timed out after 15s".to_string());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("Failed waiting for PowerShell: {}", e));
                }
            }
        }

        let output = child
            .wait_with_output()
            .map_err(|e| format!("Failed to read PowerShell output: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("PowerShell exited with error: {}", stderr));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let json_val: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|e| format!("Failed to parse Get-StartApps JSON: {}", e))?;

        let apps_array = match json_val {
            serde_json::Value::Array(arr) => arr,
            single @ serde_json::Value::Object(_) => vec![single],
            _ => return Ok(Vec::new()),
        };

        let mut results = Vec::new();
        for app in apps_array {
            let name = app.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let app_id = app.get("AppID").and_then(|v| v.as_str()).unwrap_or("").to_string();

            if name.is_empty() || app_id.is_empty() {
                continue;
            }
            // Skip web-link Start Menu shortcuts (e.g. Git FAQs) masquerading as Store apps
            let app_id_lower = app_id.to_lowercase();
            if app_id_lower.starts_with("http://") || app_id_lower.starts_with("https://") {
                continue;
            }
            if crate::utilities::is_junk_start_menu_entry(&name, "\\Start Menu\\") {
                continue;
            }

            let full_path = format!("shell:AppsFolder\\{}", app_id);

            results.push(FileMetadata {
                id: None,
                name,
                extension: String::new(),
                parent_folder: "UWP Apps".to_string(),
                full_path,
                modified_date: 0,
                size: 0,
                file_type: FileType::Application,
            });
        }

        info!("PowerShell Get-StartApps returned {} apps.", results.len());
        Ok(results)
    }

    /// Exclude typical noisy development or hidden system paths
    fn should_exclude(&self, path: &Path) -> bool {
        crate::utilities::should_exclude_path(path, &self.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_legacy_junction_exclusion() {
        let mut config = crate::config::AppConfig::default();
        config.supported_extensions = vec!["exe".to_string(), "pdf".to_string(), "txt".to_string()];
        
        // Legacy Windows junction points in Documents MUST be excluded
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\Documents\\My Music"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\Documents\\My Pictures"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\Documents\\My Videos"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\My Documents"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\Application Data"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\Users\\user\\Local Settings"), &config));
        
        // Noisy folders MUST be excluded
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\project\\node_modules\\pkg"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\project\\.git\\objects"), &config));
        assert!(crate::utilities::should_exclude_path(Path::new("C:\\project\\target\\debug"), &config));
    }

    #[test]
    fn test_walkdir_entry_pruning() {
        let temp_dir = std::env::temp_dir().join(format!("kelp_test_prune_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let node_modules = temp_dir.join("node_modules").join("nested_pkg");
        std::fs::create_dir_all(&node_modules).unwrap();
        std::fs::write(node_modules.join("file.js"), "content").unwrap();

        let regular_dir = temp_dir.join("src");
        std::fs::create_dir_all(&regular_dir).unwrap();
        std::fs::write(regular_dir.join("main.rs"), "fn main() {}").unwrap();

        let mut config = crate::config::AppConfig::default();
        config.supported_extensions = vec!["rs".to_string(), "js".to_string()];

        let visited_paths: Vec<_> = WalkDir::new(&temp_dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !crate::utilities::should_exclude_dir_entry(e, &config))
            .filter_map(|e| e.ok())
            .map(|e| e.path().to_string_lossy().to_string())
            .collect();

        // Node modules must be completely pruned — no nested files visited
        assert!(!visited_paths.iter().any(|p| p.contains("nested_pkg") || p.contains("file.js")));
        // Regular dir and file must be visited
        assert!(visited_paths.iter().any(|p| p.contains("main.rs")));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_check_music_folder() {
        let paths = Indexer::default_windows_paths();
        assert!(paths.iter().any(|p| p.to_lowercase().ends_with("\\music")));
    }
}
