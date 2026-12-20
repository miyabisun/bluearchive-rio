//! Cleanup for a previous executable kept aside (`*.old`) during local binary replacement.

use std::path::{Path, PathBuf};

/// Where a previously running executable is kept aside while a new build takes its place.
pub fn aside(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

/// Removes `old` once no process holds it open, retrying briefly while a prior instance exits.
fn remove_aside(old: &Path, attempts: usize, pause: std::time::Duration) -> bool {
    for attempt in 0..attempts {
        if !old.exists() || std::fs::remove_file(old).is_ok() {
            return true;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(pause);
        }
    }
    !old.exists()
}

/// Removes the `.old` executable left beside the running binary after replacement.
pub fn clean_up() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = aside(&exe);
    if !old.exists() {
        return;
    }
    // The prior instance may still be finishing and holding its file handle: retry for a while.
    std::thread::spawn(move || {
        let _ = remove_aside(&old, 60, std::time::Duration::from_millis(500));
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn aside_replaces_the_extension_with_old() {
        assert_eq!(
            aside(Path::new("C:/Programs/bluearchive-rio/bluearchive-rio.exe")),
            PathBuf::from("C:/Programs/bluearchive-rio/bluearchive-rio.old")
        );
    }

    #[test]
    fn remove_aside_deletes_an_existing_old_file_and_ignores_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("rio-update-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let old = aside(&dir.join("bluearchive-rio.exe"));
        assert!(
            remove_aside(&old, 1, Duration::ZERO),
            "missing .old file is a clean no-op"
        );

        std::fs::write(&old, b"old-binary").expect("write dummy .old file");
        assert!(old.exists());
        assert!(
            remove_aside(&old, 3, Duration::from_millis(10)),
            "existing .old file is removed"
        );
        assert!(!old.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
