use crate::models::{FileMetadata, FileType};
use rusqlite::{params, Connection, Result};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    /// Opens the SQLite database connection and runs migrations.
    pub fn new(db_path: &Path) -> Result<Self> {
        // Create parent directories if they don't exist
        if let Some(parent) = db_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent).unwrap_or_else(|e| {
                    warn!("Failed to create database directory: {:?}", e);
                });
            }
        }

        let conn = Connection::open(db_path)?;
        
        // Enable WAL mode, memory temp store, mmap, and larger page cache for fast startup & indexing
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA mmap_size = 67108864;
             PRAGMA cache_size = -16000;
             PRAGMA busy_timeout = 5000;",
        )?;

        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        storage.init_schema()?;
        Ok(storage)
    }

    /// Acquires the database connection, recovering from poison if needed.
    fn get_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        match self.conn.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("Storage Mutex poisoned, recovering");
                poisoned.into_inner()
            }
        }
    }

    /// Initializes the SQLite tables if they do not exist.
    pub fn init_schema(&self) -> Result<()> {
        let conn = self.get_conn();
        
        conn.execute(
            "CREATE TABLE IF NOT EXISTS files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                extension TEXT NOT NULL,
                parent_folder TEXT NOT NULL,
                full_path TEXT NOT NULL UNIQUE COLLATE NOCASE,
                modified_date INTEGER NOT NULL,
                size INTEGER NOT NULL,
                file_type TEXT NOT NULL
            );",
            [],
        )?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_files_path ON files(full_path);",
            [],
        )?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_files_name ON files(name);",
            [],
        )?;

        // Search history for selection logging
        conn.execute(
            "CREATE TABLE IF NOT EXISTS search_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                query TEXT NOT NULL,
                selected_path TEXT NOT NULL,
                timestamp INTEGER NOT NULL
            );",
            [],
        )?;

        // Frequencies for selection counts
        conn.execute(
            "CREATE TABLE IF NOT EXISTS query_frequencies (
                query TEXT NOT NULL,
                selected_path TEXT NOT NULL,
                selection_count INTEGER NOT NULL DEFAULT 1,
                last_selected_at INTEGER NOT NULL,
                PRIMARY KEY (query, selected_path)
            );",
            [],
        )?;

        info!("SQLite database schema initialized.");
        Ok(())
    }

    /// Saves a batch of files into the database.
    pub fn save_files(&self, files: &[FileMetadata]) -> Result<()> {
        let mut conn = self.get_conn();
        let tx = conn.transaction()?;
        
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO files (name, extension, parent_folder, full_path, modified_date, size, file_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
            )?;
            
            for file in files {
                stmt.execute(params![
                    file.name,
                    file.extension,
                    file.parent_folder,
                    file.full_path,
                    file.modified_date,
                    file.size,
                    file.file_type.as_str()
                ])?;
            }
        }
        
        tx.commit()?;
        Ok(())
    }

    /// Saves a single file to the database.
    pub fn save_file(&self, file: &FileMetadata) -> Result<()> {
        let conn = self.get_conn();
        conn.execute(
            "INSERT OR REPLACE INTO files (name, extension, parent_folder, full_path, modified_date, size, file_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                file.name,
                file.extension,
                file.parent_folder,
                file.full_path,
                file.modified_date,
                file.size,
                file.file_type.as_str()
            ],
        )?;
        Ok(())
    }

    /// Deletes a file from the database.
    pub fn delete_file(&self, path: &str) -> Result<()> {
        let conn = self.get_conn();
        conn.execute("DELETE FROM files WHERE full_path = ?1", params![path])?;
        Ok(())
    }

    /// Escapes SQL LIKE wildcards (`!`, `%`, `_`) using `!` so Windows backslashes stay intact.
    fn escape_like_literal(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '!' | '%' | '_' => {
                    out.push('!');
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        out
    }

    /// Recursively deletes files starting with a folder path (for folder deletes).
    pub fn delete_folder_recursive(&self, folder_path: &str) -> Result<()> {
        let conn = self.get_conn();
        let trimmed = folder_path.trim_end_matches('\\');
        let folder_prefix = format!("{}\\", Self::escape_like_literal(trimmed));
        conn.execute(
            "DELETE FROM files WHERE full_path = ?1 OR full_path LIKE ?2 ESCAPE '!'",
            params![trimmed, format!("{}%", folder_prefix)],
        )?;
        Ok(())
    }

    /// Recursively deletes multiple folder paths in a single SQLite transaction.
    pub fn delete_folders_batch(&self, folder_paths: &[String]) -> Result<()> {
        if folder_paths.is_empty() {
            return Ok(());
        }
        let mut conn = self.get_conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM files WHERE full_path = ?1 OR full_path LIKE ?2 ESCAPE '!'",
            )?;
            for folder_path in folder_paths {
                let trimmed = folder_path.trim_end_matches('\\');
                let folder_prefix = format!("{}\\", Self::escape_like_literal(trimmed));
                stmt.execute(params![trimmed, format!("{}%", folder_prefix)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Checkpoints SQLite WAL cleanly on application shutdown.
    pub fn checkpoint_wal(&self) {
        let conn = self.get_conn();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    /// Deletes all UWP / Store application entries from the database.
    pub fn delete_all_uwp_apps(&self) -> Result<()> {
        let conn = self.get_conn();
        conn.execute("DELETE FROM files WHERE full_path LIKE 'shell:AppsFolder%'", [])?;
        Ok(())
    }

    /// Clears all learning and query selection history from the database.
    pub fn clear_learning_data(&self) -> Result<()> {
        let conn = self.get_conn();
        conn.execute("DELETE FROM search_history", [])?;
        conn.execute("DELETE FROM query_frequencies", [])?;
        Ok(())
    }

    /// Loads all file metadata from the database into memory.
    pub fn load_all_files(&self) -> Result<Vec<FileMetadata>> {
        let conn = self.get_conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, extension, parent_folder, full_path, modified_date, size, file_type FROM files"
        )?;
        
        let rows = stmt.query_map([], |row| {
            let file_type_str: String = row.get(7)?;
            let file_type = file_type_str.parse::<FileType>().unwrap_or(FileType::File);
            Ok(FileMetadata {
                id: Some(row.get(0)?),
                name: row.get(1)?,
                extension: row.get(2)?,
                parent_folder: row.get(3)?,
                full_path: row.get(4)?,
                modified_date: row.get(5)?,
                size: row.get(6)?,
                file_type,
            })
        })?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// Loads lightweight `(lowercase_path -> (modified_date, size))` fingerprints for fast delta indexing.
    pub fn load_file_fingerprints(&self) -> Result<std::collections::HashMap<String, (i64, i64)>> {
        let conn = self.get_conn();
        let mut stmt = conn.prepare("SELECT full_path, modified_date, size FROM files")?;
        let rows = stmt.query_map([], |row| {
            let path: String = row.get(0)?;
            let modified: i64 = row.get(1)?;
            let size: i64 = row.get(2)?;
            Ok((path, modified, size))
        })?;
        let mut map = std::collections::HashMap::with_capacity(8192);
        for row in rows {
            let (path, modified, size) = row?;
            map.insert(path.to_lowercase(), (modified, size));
        }
        Ok(map)
    }

    /// Records that a user selected a specific path for a query.
    pub fn record_selection(&self, query: &str, path: &str, timestamp: i64) -> Result<()> {
        let conn = self.get_conn();
        
        // Log to history
        conn.execute(
            "INSERT INTO search_history (query, selected_path, timestamp) VALUES (?1, ?2, ?3)",
            params![query, path, timestamp],
        )?;

        // Update or insert into query_frequencies
        conn.execute(
            "INSERT INTO query_frequencies (query, selected_path, selection_count, last_selected_at)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(query, selected_path) DO UPDATE SET
                selection_count = selection_count + 1,
                last_selected_at = ?3",
            params![query, path, timestamp],
        )?;

        Ok(())
    }

    /// Retrieves all query frequencies data.
    pub fn get_learning_data(&self) -> Result<Vec<(String, String, i64, i64)>> {
        let conn = self.get_conn();
        let mut stmt = conn.prepare(
            "SELECT query, selected_path, selection_count, last_selected_at FROM query_frequencies"
        )?;
        
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// Deletes a batch of files by full_path within a single transaction.
    pub fn delete_files_batch(&self, paths: &[String]) -> Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut conn = self.get_conn();
        let tx = conn.transaction()?;
        let mut deleted = 0;
        {
            let mut stmt = tx.prepare_cached("DELETE FROM files WHERE full_path = ?1")?;
            for path in paths {
                deleted += stmt.execute(params![path])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clear_learning_data() {
        let temp_dir = std::env::temp_dir().join(format!("kelp_test_storage_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let db_path = temp_dir.join("test.db");
        let storage = Storage::new(&db_path).expect("Failed to create test storage");

        // Insert learning records
        storage.record_selection("test query", "C:\\test\\file.txt", 1000).expect("Failed to record selection");
        let data = storage.get_learning_data().expect("Failed to get learning data");
        assert_eq!(data.len(), 1);

        // Clear learning data
        storage.clear_learning_data().expect("clear_learning_data failed");
        let data_after = storage.get_learning_data().expect("Failed to get learning data after clear");
        assert_eq!(data_after.len(), 0);

        // Cleanup
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_delete_files_batch() {
        let temp_dir = std::env::temp_dir().join(format!("kelp_test_batch_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let db_path = temp_dir.join("test_batch.db");
        let storage = Storage::new(&db_path).expect("Failed to create test storage");

        let files = vec![
            FileMetadata {
                id: None,
                name: "file1.txt".to_string(),
                extension: "txt".to_string(),
                parent_folder: "C:\\test".to_string(),
                full_path: "C:\\test\\file1.txt".to_string(),
                modified_date: 0,
                size: 10,
                file_type: FileType::File,
            },
            FileMetadata {
                id: None,
                name: "file2.txt".to_string(),
                extension: "txt".to_string(),
                parent_folder: "C:\\test".to_string(),
                full_path: "C:\\test\\file2.txt".to_string(),
                modified_date: 0,
                size: 20,
                file_type: FileType::File,
            },
        ];

        storage.save_files(&files).expect("Failed to save files");
        assert_eq!(storage.load_all_files().unwrap().len(), 2);

        let paths_to_delete = vec!["C:\\test\\file1.txt".to_string()];
        let deleted = storage.delete_files_batch(&paths_to_delete).expect("delete_files_batch failed");
        assert_eq!(deleted, 1);

        let remaining = storage.load_all_files().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].full_path, "C:\\test\\file2.txt");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_delete_folder_recursive_escapes_like_wildcards() {
        let temp_dir = std::env::temp_dir().join(format!(
            "kelp_test_like_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db_path = temp_dir.join("test_like.db");
        let storage = Storage::new(&db_path).expect("Failed to create test storage");

        let files = vec![
            FileMetadata {
                id: None,
                name: "a.txt".to_string(),
                extension: "txt".to_string(),
                parent_folder: "C:\\project_1".to_string(),
                full_path: "C:\\project_1\\a.txt".to_string(),
                modified_date: 0,
                size: 10,
                file_type: FileType::File,
            },
            FileMetadata {
                id: None,
                name: "b.txt".to_string(),
                extension: "txt".to_string(),
                parent_folder: "C:\\projectA1".to_string(),
                full_path: "C:\\projectA1\\b.txt".to_string(),
                modified_date: 0,
                size: 10,
                file_type: FileType::File,
            },
        ];

        storage.save_files(&files).unwrap();
        storage.delete_folder_recursive("C:\\project_1").unwrap();

        let remaining = storage.load_all_files().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].full_path, "C:\\projectA1\\b.txt");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
