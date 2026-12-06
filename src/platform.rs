//! Operating-system integration: file manager, trash naming, and how updates are delivered.

use std::path::Path;
#[cfg(not(windows))]
use std::process::{Command, Stdio};

/// What the platform calls the place deleted files go.
pub const TRASH_NAME: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

/// What the platform calls its file browser.
#[allow(dead_code)]
pub const FILE_MANAGER_NAME: &str = if cfg!(windows) {
    "Explorer"
} else if cfg!(target_os = "macos") {
    "Finder"
} else {
    "file manager"
};

/// Whether the app can download and run its own installer. Elsewhere updates come from the
/// package manager (pacman, AUR helpers, etc.) or a manual download, so we only link to them.
pub const SELF_UPDATE_SUPPORTED: bool = cfg!(windows);

/// Whether to ask GitHub for new releases at startup.
///
/// Distro packages are updated by the package manager, so a copy installed under `/usr` stays
/// quiet. `SPECTRAL_VIEWER_NO_UPDATE_CHECK=1` turns the check off anywhere.
pub fn update_check_enabled() -> bool {
    if std::env::var_os("SPECTRAL_VIEWER_NO_UPDATE_CHECK").is_some_and(|value| value != "0") {
        return false;
    }
    if cfg!(all(unix, not(target_os = "macos"))) {
        let managed = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.canonicalize().ok())
            .is_some_and(|exe| exe.starts_with("/usr") || exe.starts_with("/app"));
        return !managed;
    }
    true
}

/// Open the platform file manager with `path` selected (or at least its folder open).
pub fn show_in_file_manager(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer wants the quotes after the comma, so build the argument by hand.
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .arg("-R")
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let path = path.to_owned();
        // D-Bus activation can take a moment to start the file manager; keep the UI responsive.
        let _ = std::thread::Builder::new()
            .name("spectral-show-in-folder".to_owned())
            .spawn(move || {
                if !freedesktop_show_items(&path) {
                    if let Some(parent) = path.parent() {
                        let _ = Command::new("xdg-open")
                            .arg(parent)
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
            });
    }
}

/// Ask the session's file manager (Dolphin, Nautilus, Nemo, Thunar, ...) to select the file
/// through the `org.freedesktop.FileManager1` D-Bus interface.
#[cfg(all(unix, not(target_os = "macos")))]
fn freedesktop_show_items(path: &Path) -> bool {
    Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{}", file_uri(path)))
        .arg("string:")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Build a `file://` URI. Everything outside the unreserved set is escaped, which also keeps
/// commas out of `dbus-send`'s comma-separated array syntax.
#[cfg(unix)]
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;

    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(all(test, unix))]
mod tests {
    use super::file_uri;
    use std::path::Path;

    #[test]
    fn file_uri_escapes_spaces_commas_and_unicode() {
        assert_eq!(
            file_uri(Path::new("/home/me/My Pics/a,b é.png")),
            "file:///home/me/My%20Pics/a%2Cb%20%C3%A9.png"
        );
    }
}
