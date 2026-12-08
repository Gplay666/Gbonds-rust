use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes a file atomically: a unique temporary file in the target directory,
/// then `rename`. A crash never leaves a half-written library behind.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data".to_string());
    let temp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), counter));

    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)?;
    Ok(())
}

pub fn append_log(path: &Path, text: &str) -> io::Result<()> {
    let _ = rotate_file(path, LOG_ROTATE_BYTES, LOG_BACKUPS);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        file.write_all(b"\n")?;
    }
    Ok(())
}

/// Text logs grow slowly but never stop. Once `max_bytes` is reached the
/// current file becomes `.1`, older generations shift up, and the oldest is
/// dropped. This keeps a useful history without unbounded disk use.
pub const LOG_ROTATE_BYTES: u64 = 2 * 1024 * 1024;
pub const LOG_BACKUPS: usize = 3;

pub fn rotate_file(path: &Path, max_bytes: u64, keep: usize) -> io::Result<bool> {
    let length = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if length < max_bytes || keep == 0 {
        return Ok(false);
    }
    let _ = fs::remove_file(generation_path(path, keep));
    for index in (1..keep).rev() {
        let from = generation_path(path, index);
        let to = generation_path(path, index + 1);
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    fs::rename(path, generation_path(path, 1))?;
    Ok(true)
}

fn generation_path(path: &Path, index: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

/// Copies a data file once per day into `backup_dir`. Backups are named with
/// a date so a crash loop cannot fill the disk, and only the newest `keep`
/// copies of each file are retained.
pub fn daily_backup(path: &Path, backup_dir: &Path, keep: usize) -> io::Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    fs::create_dir_all(backup_dir)?;
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data".to_string());
    let stamp = chrono::Local::now().format("%Y-%m-%d").to_string();
    let target = backup_dir.join(format!("{base}.{stamp}.bak"));
    if !target.exists() {
        let partial = backup_dir.join(format!("{base}.{stamp}.part"));
        fs::copy(path, &partial)?;
        if fs::rename(&partial, &target).is_err() {
            let _ = fs::copy(&partial, &target);
            let _ = fs::remove_file(&partial);
        }
    }

    let prefix = format!("{base}.");
    let mut backups: Vec<PathBuf> = fs::read_dir(backup_dir)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .file_name()
                .map(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with(&prefix) && name.ends_with(".bak")
                })
                .unwrap_or(false)
        })
        .collect();
    backups.sort();
    while backups.len() > keep.max(1) {
        let oldest = backups.remove(0);
        let _ = fs::remove_file(oldest);
    }
    Ok(Some(target))
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "gbonds-util-{name}-{}-{unique}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn log_rotation_keeps_the_configured_number_of_copies() {
        let dir = scratch_dir("rotate");
        let path = dir.join("gbonds.log");
        fs::write(&path, "first").unwrap();
        assert!(rotate_file(&path, 2, 2).unwrap());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(dir.join("gbonds.log.1")).unwrap(),
            "first"
        );

        fs::write(&path, "second").unwrap();
        assert!(rotate_file(&path, 2, 2).unwrap());
        assert_eq!(
            fs::read_to_string(dir.join("gbonds.log.1")).unwrap(),
            "second"
        );
        assert_eq!(
            fs::read_to_string(dir.join("gbonds.log.2")).unwrap(),
            "first"
        );

        fs::write(&path, "third").unwrap();
        assert!(rotate_file(&path, 2, 2).unwrap());
        assert_eq!(
            fs::read_to_string(dir.join("gbonds.log.1")).unwrap(),
            "third"
        );
        assert_eq!(
            fs::read_to_string(dir.join("gbonds.log.2")).unwrap(),
            "second"
        );
        assert!(!dir.join("gbonds.log.3").exists());

        fs::write(&path, "small").unwrap();
        assert!(!rotate_file(&path, 2 * 1024 * 1024, 2).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn daily_backups_are_created_once_and_old_copies_are_pruned() {
        let dir = scratch_dir("backup");
        let source = dir.join("library.json");
        let backups = dir.join("backups");
        fs::write(&source, "current").unwrap();
        fs::create_dir_all(&backups).unwrap();
        for date in ["2000-01-01", "2000-01-02", "2000-01-03"] {
            fs::write(backups.join(format!("library.json.{date}.bak")), date).unwrap();
        }

        let target = daily_backup(&source, &backups, 2).unwrap().unwrap();
        assert!(target.exists());
        let count = fs::read_dir(&backups)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("library.json.")
            })
            .count();
        assert_eq!(count, 2);

        fs::write(&source, "changed").unwrap();
        daily_backup(&source, &backups, 2).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "current");
        let _ = fs::remove_dir_all(&dir);
    }
}
