//! Asynchronous, buffered rotating file logger subscriber backed by tracing.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::span::{Attributes, Record};
use tracing::{Event, Level, Metadata, Subscriber};

static DEBUG_LOGGING_ENABLED: AtomicBool = AtomicBool::new(false);

/// Enables or disables verbose DEBUG/TRACE file logging at runtime.
pub fn set_debug_logging(enabled: bool) {
    DEBUG_LOGGING_ENABLED.store(enabled, Ordering::Relaxed);
}

enum LogMessage {
    Entry {
        is_err_or_warn: bool,
        channel_file: Option<&'static str>,
        line: String,
    },
}

pub struct FileLogger {
    tx: SyncSender<LogMessage>,
}

impl FileLogger {
    pub fn new() -> Self {
        let log_dir = crate::utilities::get_app_data_dir().join("logs");
        let _ = fs::create_dir_all(&log_dir);

        // Bounded channel prevents unbounded memory growth under log storms
        // while keeping hot search/UI paths completely non-blocking.
        let (tx, rx) = mpsc::sync_channel::<LogMessage>(4096);

        let _ = thread::Builder::new()
            .name("kelp-logger".to_string())
            .spawn(move || {
                const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
                let mut writers: HashMap<&'static str, (BufWriter<File>, u64)> = HashMap::new();
                let mut last_flush = Instant::now();

                let write_line = |writers: &mut HashMap<&'static str, (BufWriter<File>, u64)>,
                                  filename: &'static str,
                                  line: &str,
                                  force_flush: bool| {
                    let filepath = log_dir.join(filename);
                    let needs_rotate = writers
                        .get(filename)
                        .map(|(_, size)| *size > MAX_LOG_BYTES)
                        .unwrap_or(false);

                    if needs_rotate {
                        if let Some((mut w, _)) = writers.remove(filename) {
                            let _ = w.flush();
                        }
                        let backup = log_dir.join(format!("{}.bak", filename));
                        let _ = fs::remove_file(&backup);
                        let _ = fs::rename(&filepath, &backup);
                    }

                    if !writers.contains_key(filename) {
                        if filepath.exists() {
                            if let Ok(meta) = fs::metadata(&filepath) {
                                if meta.len() > MAX_LOG_BYTES {
                                    let backup = log_dir.join(format!("{}.bak", filename));
                                    let _ = fs::remove_file(&backup);
                                    let _ = fs::rename(&filepath, &backup);
                                }
                            }
                        }
                        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&filepath) {
                            let initial_len = file.metadata().map(|m| m.len()).unwrap_or(0);
                            writers.insert(filename, (BufWriter::with_capacity(8192, file), initial_len));
                        }
                    }

                    if let Some((writer, size)) = writers.get_mut(filename) {
                        let trimmed = line.trim_end();
                        if writeln!(writer, "{}", trimmed).is_ok() {
                            *size += (trimmed.len() + 1) as u64;
                            if force_flush {
                                let _ = writer.flush();
                            }
                        }
                    }
                };

                loop {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(LogMessage::Entry {
                            is_err_or_warn,
                            channel_file,
                            line,
                        }) => {
                            if is_err_or_warn {
                                write_line(&mut writers, "errors.log", &line, true);
                            }
                            if let Some(ch) = channel_file {
                                write_line(&mut writers, ch, &line, is_err_or_warn);
                            }
                            write_line(&mut writers, "launcher.log", &line, is_err_or_warn);

                            if last_flush.elapsed() >= Duration::from_millis(500) {
                                for (writer, _) in writers.values_mut() {
                                    let _ = writer.flush();
                                }
                                last_flush = Instant::now();
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            for (writer, _) in writers.values_mut() {
                                let _ = writer.flush();
                            }
                            last_flush = Instant::now();
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            for (writer, _) in writers.values_mut() {
                                let _ = writer.flush();
                            }
                            break;
                        }
                    }
                }
            });

        Self { tx }
    }
}

impl Default for FileLogger {
    fn default() -> Self {
        Self::new()
    }
}

impl Subscriber for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let level = *metadata.level();
        if level <= Level::WARN {
            return true;
        }
        let target = metadata.target();
        let is_internal = target.starts_with("kelp") || target.starts_with("engine");
        if DEBUG_LOGGING_ENABLED.load(Ordering::Relaxed) {
            is_internal || level <= Level::INFO
        } else {
            is_internal && level <= Level::INFO
        }
    }

    fn new_span(&self, _span: &Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        if !self.enabled(metadata) {
            return;
        }

        let level = metadata.level();
        let target = metadata.target();

        let mut msg_visitor = StringVisitor::new();
        event.record(&mut msg_visitor);
        let message = msg_visitor.result;

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let time_str = format_timestamp(now);

        let current_thread = thread::current();
        let thread_name = current_thread.name().unwrap_or("unnamed");

        let formatted = format!(
            "[{}] [{}] [{}] [{}] {}",
            time_str,
            thread_name,
            target,
            level,
            message
        );

        let is_err_or_warn = *level == Level::ERROR || *level == Level::WARN;
        let channel_file = if target.contains("indexer") {
            Some("indexer.log")
        } else if target.contains("search") || target.contains("ranking") {
            Some("search.log")
        } else if target.contains("startup")
            || message.contains("Starting")
            || message.contains("initializing")
        {
            Some("startup.log")
        } else {
            None
        };

        let _ = self.tx.try_send(LogMessage::Entry {
            is_err_or_warn,
            channel_file,
            line: formatted,
        });
    }

    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

struct StringVisitor {
    result: String,
}

impl StringVisitor {
    fn new() -> Self {
        Self {
            result: String::new(),
        }
    }
}

impl tracing::field::Visit for StringVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.result = format!("{:?}", value);
            if self.result.len() >= 2
                && self.result.starts_with('"')
                && self.result.ends_with('"')
            {
                self.result = self.result[1..self.result.len() - 1].to_string();
            }
        }
    }
}

fn format_timestamp(secs: u64) -> String {
    let days = secs / 86400;
    let seconds_in_day = secs % 86400;
    let hour = seconds_in_day / 3600;
    let minute = (seconds_in_day % 3600) / 60;
    let second = seconds_in_day % 60;

    let mut year = 1970;
    let mut day_count = days;
    loop {
        let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
        let days_in_year = if is_leap { 366 } else { 365 };
        if day_count >= days_in_year {
            day_count -= days_in_year;
            year += 1;
        } else {
            break;
        }
    }
    let days_in_month = if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    let mut month = 0;
    for (i, &days) in days_in_month.iter().enumerate() {
        if day_count < days {
            month = i + 1;
            break;
        }
        day_count -= days;
    }
    if month == 0 {
        month = 12;
    }

    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        year,
        month,
        day_count + 1,
        hour,
        minute,
        second
    )
}

/// Global Panic Handler Setup
pub fn setup_panic_handler() {
    std::panic::set_hook(Box::new(|info| {
        let log_dir = crate::utilities::get_app_data_dir().join("logs");
        let _ = fs::create_dir_all(&log_dir);
        let filepath = log_dir.join("panic.log");

        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            *s
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.as_str()
        } else {
            "Unknown panic payload"
        };

        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        let backtrace = format!("{:?}", std::backtrace::Backtrace::force_capture());

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let time_str = format_timestamp(now);

        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&filepath) {
            let _ = writeln!(
                file,
                "==================================================\n[{}] PANIC OCCURRED\nLocation: {}\nPayload: {}\nBacktrace:\n{}\n==================================================",
                time_str, location, payload, backtrace
            );
        }
    }));
}
