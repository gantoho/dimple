//! Small local file logger with size-based rotation.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};
use thiserror::Error;

const DEFAULT_MAX_LOG_BYTES: u64 = 1024 * 1024;
const ARCHIVE_COUNT: u32 = 3;

#[derive(Debug, Error)]
pub enum LogInitError {
    #[error("failed to prepare log file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("a logger is already installed: {0}")]
    AlreadyInstalled(String),
}

pub fn init(log_file: &Path) -> Result<(), LogInitError> {
    let result = init_with_limit(log_file, DEFAULT_MAX_LOG_BYTES);
    if result.is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
    result
}

fn init_with_limit(log_file: &Path, max_bytes: u64) -> Result<(), LogInitError> {
    if let Some(parent) = log_file.parent() {
        fs::create_dir_all(parent).map_err(|source| LogInitError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }

    let logger = FileLogger::new(log_file, max_bytes).map_err(|source| LogInitError::Io {
        path: log_file.to_owned(),
        source,
    })?;

    log::set_boxed_logger(Box::new(logger))
        .map_err(|error| LogInitError::AlreadyInstalled(error.to_string()))
}

struct FileState {
    file: File,
    written: u64,
}

struct FileLogger {
    path: PathBuf,
    max_bytes: u64,
    state: Mutex<Option<FileState>>,
}

impl FileLogger {
    fn new(path: &Path, max_bytes: u64) -> io::Result<Self> {
        let state = open_state(path)?;
        Ok(Self {
            path: path.to_owned(),
            max_bytes,
            state: Mutex::new(Some(state)),
        })
    }

    fn write_line(&self, line: &[u8]) {
        let mut guard = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let needs_rotation = guard.as_ref().is_some_and(|state| {
            state.written > 0
                && state
                    .written
                    .saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX))
                    > self.max_bytes
        });

        if needs_rotation && let Err(error) = self.rotate(&mut guard) {
            eprintln!("Dimple log rotation failed: {error}");
        }

        if guard.is_none() {
            match open_state(&self.path) {
                Ok(state) => *guard = Some(state),
                Err(error) => {
                    eprintln!("Dimple could not reopen log: {error}");
                    return;
                }
            }
        }

        if let Some(state) = guard.as_mut() {
            if let Err(error) = state.file.write_all(line) {
                eprintln!("Dimple log write failed: {error}");
                return;
            }
            let _ = state.file.flush();
            state.written = state
                .written
                .saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX));
        }
    }

    fn rotate(&self, state: &mut Option<FileState>) -> io::Result<()> {
        // Close the current file before renaming it (required on Windows).
        *state = None;

        for generation in (2..=ARCHIVE_COUNT).rev() {
            let from = archive_path(&self.path, generation - 1);
            let to = archive_path(&self.path, generation);
            if from.exists() {
                remove_if_exists(&to)?;
                fs::rename(&from, &to)?;
            }
        }

        if self.path.exists() {
            let first_archive = archive_path(&self.path, 1);
            remove_if_exists(&first_archive)?;
            fs::rename(&self.path, &first_archive)?;
        }

        *state = Some(open_state(&self.path)?);
        Ok(())
    }
}

impl Log for FileLogger {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        let line = format!(
            "{} {:<5} {}: {}\n",
            dimple_win::os::local_timestamp(),
            record.level(),
            record.target(),
            record.args()
        );
        self.write_line(line.as_bytes());
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(state) = guard.as_mut()
        {
            let _ = state.file.flush();
        }
    }
}

fn open_state(path: &Path) -> io::Result<FileState> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let written = file.metadata()?.len();
    Ok(FileState { file, written })
}

fn archive_path(path: &Path, generation: u32) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{generation}"));
    PathBuf::from(name)
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        // See the config tests: test persistence must stay inside the workspace
        // because the development sandbox may deny other write locations.
        let root = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("target")
                    .join("test-tmp")
            });
        let path = root.join(format!(
            "dimple-log-test-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test directory");
        path
    }

    fn write_record(logger: &FileLogger, message: &str) {
        // Keep `format_args!` in the call expression: its temporary arguments
        // cannot outlive a local binding on older compilers (MSRV 1.88).
        logger.log(
            &Record::builder()
                .args(format_args!("{message}"))
                .level(log::Level::Info)
                .target("dimple-test")
                .build(),
        );
    }

    #[test]
    fn writes_log_lines() {
        let dir = test_dir("write");
        let path = dir.join("dimple.log");
        let logger = FileLogger::new(&path, 1024 * 1024).expect("create logger");

        write_record(&logger, "hello");
        write_record(&logger, "世界");

        let content = fs::read_to_string(&path).expect("read log");
        assert!(content.contains("INFO  dimple-test: hello"));
        assert!(content.contains("INFO  dimple-test: 世界"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rotates_when_size_limit_is_reached() {
        let dir = test_dir("rotate");
        let path = dir.join("dimple.log");
        let logger = FileLogger::new(&path, 80).expect("create logger");

        for _ in 0..12 {
            write_record(&logger, "this line makes the file grow past the limit");
        }

        assert!(path.exists());
        assert!(archive_path(&path, 1).exists());

        let _ = fs::remove_dir_all(dir);
    }
}
