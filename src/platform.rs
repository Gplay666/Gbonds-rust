//! Small platform bridges for launching external programs.
//!
//! Keep OS-specific naming rules here so playback diagnostics and the mpv
//! backend use the same lookup everywhere.

use std::env;
use std::path::PathBuf;

/// Puts the directory containing gbonds.exe first in PATH. Portable and
/// installed Windows builds keep mpv, ffmpeg, and ffprobe next to the player,
/// so child processes can find them without changing the system PATH.
pub fn prepend_exe_dir_to_path() {
    let Ok(executable) = env::current_exe() else {
        return;
    };
    let Some(directory) = executable.parent() else {
        return;
    };
    let mut paths = vec![directory.to_path_buf()];
    if let Some(current) = env::var_os("PATH") {
        paths.extend(env::split_paths(&current));
    }
    if let Ok(joined) = env::join_paths(paths) {
        env::set_var("PATH", joined);
    }
}

/// Finds an executable in PATH. On Windows, PATHEXT extensions such as
/// `.exe` are tried when the name has no extension.
pub fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for directory in env::split_paths(&path) {
        for name in program_names(program) {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn program_names(program: &str) -> Vec<String> {
    #[allow(unused_mut)]
    let mut names = vec![program.to_string()];
    #[cfg(windows)]
    {
        if std::path::Path::new(program).extension().is_none() {
            let extensions =
                env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
            for extension in extensions.split(';').filter(|value| !value.is_empty()) {
                names.push(format!("{program}{extension}"));
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_program_that_exists() {
        let program = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(find_in_path(program).is_some());
    }

    #[test]
    fn program_names_include_the_plain_name() {
        assert_eq!(program_names("mpv")[0], "mpv");
    }
}
