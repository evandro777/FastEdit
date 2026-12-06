//! What the window asks of the system: other programs (`xdg-open`, `gio`, `gdbus`, `fc-match`), fontconfig, the
//! desktop's settings portal, and the one file write that is not a document's own (an exported page).
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Starts a program and reaps it on a thread, so it does not stay a zombie.
pub(crate) fn spawn_reaped(command: &mut std::process::Command) {
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("cannot start {:?}: {e}", command.get_program()),
    }
}

/// Moves `path` to the Trash. `gio` asks the Trash portal inside a Flatpak. When it fails nothing is deleted: there
/// is no permanent fallback. Err holds the reason. Blocks, so call it from a thread (a slow mount or a silent portal
/// can take many seconds).
pub(crate) fn trash(path: &Path) -> Result<(), String> {
    match std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .output()
    {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(format!("gio: {e}")),
    }
}

/// What `fc-match` says the family is for `pattern`; None when it cannot say.
fn fc_match(pattern: &str) -> Option<String> {
    std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", pattern])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|f| f.trim().to_string())
        .filter(|f| !f.is_empty())
}

/// The desktop's monospace font. Slint takes one family name, not the generic `monospace`, so ask fontconfig.
pub(crate) fn monospace_family() -> String {
    fc_match("monospace").unwrap_or_else(|| "DejaVu Sans Mono".into())
}

/// The desktop's color emoji font, asked the way Pango does (the emoji language tag), so a user's own choice in
/// fontconfig is honored. Empty when fontconfig cannot say: emoji then use the text font and Slint's fallback.
pub(crate) fn emoji_family() -> String {
    fc_match(":lang=und-zsye").unwrap_or_default()
}

/// The installed monospace families, sorted, for the font picker.
pub(crate) fn mono_families() -> Vec<String> {
    let out = std::process::Command::new("fc-list")
        .args([":spacing=mono", "family"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    // A line is "Family,Alias": the first name is the family.
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.replace("\\-", "-").trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// One `org.gnome.desktop.interface` value from the desktop's settings portal, as gdbus prints it (`(<<'Yaru'>>,)`).
/// Same code as FastApiClient.
pub(crate) fn portal_setting(key: &str) -> Option<String> {
    let out = std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop"])
        .args(["--object-path", "/org/freedesktop/portal/desktop"])
        .args([
            "--method",
            "org.freedesktop.portal.Settings.Read",
            "org.gnome.desktop.interface",
            key,
        ])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let v = match text.split('\'').nth(1) {
        Some(s) => s.to_string(),
        None => text.chars().filter(char::is_ascii_digit).collect(),
    };
    (out.status.success() && !v.is_empty() && v.len() < 64 && !v.contains('/')).then_some(v)
}

/// A `file://` URI with everything that is not plain escaped, so a name cannot end the quoted text `gdbus` is given.
fn file_uri(path: &Path) -> String {
    const KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let bytes = path.as_os_str().as_encoded_bytes();
    format!("file://{}", percent_encoding::percent_encode(bytes, KEEP))
}

/// A folder opens in the file manager; a file is shown selected in its folder (the FileManager1 D-Bus interface).
/// Without that service (or its permission in a sandbox) the folder opens. A file itself is never handed to
/// `xdg-open`: it would open it, or run what handles it.
pub(crate) fn show_in_files(path: PathBuf) {
    std::thread::spawn(move || {
        if !path.is_dir() {
            let shown = std::process::Command::new("gdbus")
                .args(["call", "--session", "--dest", "org.freedesktop.FileManager1"])
                .args(["--object-path", "/org/freedesktop/FileManager1"])
                .args(["--method", "org.freedesktop.FileManager1.ShowItems"])
                .arg(format!("['{}']", file_uri(&path)))
                .arg("")
                .output()
                .is_ok_and(|o| o.status.success());
            if shown {
                return;
            }
        }
        let folder = if path.is_dir() {
            Some(path.as_path())
        } else {
            path.parent()
        };
        if let Some(folder) = folder {
            spawn_reaped(std::process::Command::new("xdg-open").arg(folder));
        }
    });
}

/// Writes an exported page through a temporary file, so a failed write leaves the old page whole. Not
/// `files::write_atomic`, which is for the app's private files and makes the folder 0700.
/// shortcut: a replaced page keeps its permissions, not its owner, ACL or hard links; a symlink is followed.
pub(crate) fn write_page(path: &Path, page: &str) -> std::io::Result<()> {
    use std::io::Write;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = target.with_file_name(format!(
        ".fastedit-export-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Renaming over a protected page would ignore its protection. Asked of the system, as `Doc::write` does.
    use std::os::unix::fs::OpenOptionsExt;
    if let Err(e) = std::fs::OpenOptions::new()
        .write(true)
        // A pipe would wait for a reader for ever.
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(&target)
        && e.kind() == std::io::ErrorKind::PermissionDenied
    {
        return Err(e);
    }
    let mut file = match std::fs::File::create_new(&tmp) {
        Ok(file) => file,
        // A folder that takes no new files may still let this one be written. Any other failure (a full disk) must
        // not: writing in place empties the old page first.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return std::fs::write(&target, page),
        Err(e) => return Err(e),
    };
    let old = std::fs::metadata(&target).ok();
    old.map_or(Ok(()), |m| file.set_permissions(m.permissions()))
        .and_then(|()| file.write_all(page.as_bytes()))
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &target))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_uri_cannot_break_out_of_the_quotes() {
        assert_eq!(file_uri(Path::new("/a b/it's].md")), "file:///a%20b/it%27s%5D.md");
    }

    #[test]
    fn an_export_leaves_the_folder_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fastedit-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_page(&dir.join("a.html"), "x").unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o755);
        // Replacing keeps the page's own permissions and leaves no temporary file.
        let page = dir.join("a.html");
        std::fs::set_permissions(&page, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_page(&page, "y").unwrap();
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "y");
        assert_eq!(std::fs::metadata(&page).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // A read-only page stays. Root may write anything, so there is nothing to check then.
        std::fs::set_permissions(&page, std::fs::Permissions::from_mode(0o440)).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&page).is_err() {
            assert!(write_page(&page, "z").is_err());
            assert_eq!(std::fs::read_to_string(&page).unwrap(), "y");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
