//! Folderless windows listen on `x<X window id>` on X11 or `w<display>_<unique>` on Wayland.
use crate::instance;
use slint::winit_030::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt},
};

/// `_NET_WM_DESKTOP` of a window that is on every workspace.
const ALL_DESKTOPS: u32 = u32::MAX;

pub fn wayland_session() -> bool {
    std::env::var_os("XDG_SESSION_TYPE").is_some_and(|s| s == "wayland")
        || ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()))
}

/// Cinnamon's Wayland compositor can flicker with software-rendered windows on mixed-scale monitors.
pub fn use_xwayland() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|s| !s.is_empty())
        && std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("X-Cinnamon") || name.eq_ignore_ascii_case("Cinnamon"))
        })
        // Flatpak can advertise DISPLAY even when the XWayland socket cannot be reached.
        && x11rb::connect(None).is_ok()
}

/// The socket key of an X window. None until the event loop has created it.
pub fn window_key(window: &slint::Window) -> Option<String> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(h) => Some(format!("x{}", h.window)),
            RawWindowHandle::Xcb(h) => Some(format!("x{}", h.window.get())),
            _ => None,
        })
        .flatten()
}

pub fn wayland_socket_prefix() -> Option<String> {
    // An inherited connection has no trustworthy display name to share with other launches.
    if std::env::var_os("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let display = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY")?);
    let path = if display.is_absolute() {
        display
    } else {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        if !runtime.is_absolute() {
            return None;
        }
        runtime.join(display)
    };
    socket_prefix(&path)
}

fn socket_prefix(path: &Path) -> Option<String> {
    // Bind mounts and symlinks can name the same compositor socket differently.
    let socket = path.metadata().ok()?;
    socket.file_type().is_socket().then(|| {
        let id = crate::key_hash(socket.dev().to_le_bytes().into_iter().chain(socket.ino().to_le_bytes()));
        format!("w{id}_")
    })
}

pub fn wayland_window_key(prefix: &str) -> Option<String> {
    // Every Flatpak run has its own PID namespace, so include the timestamp.
    let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_nanos();
    Some(format!("{prefix}{:x}_{now:x}", std::process::id()))
}

/// Sends commands to one window and returns the length of the delivered prefix.
pub fn reuse_window(commands: &[String], wayland: bool, xwayland: bool, wayland_prefix: Option<&str>) -> usize {
    let Some((first, rest)) = commands.split_first() else {
        return 0;
    };
    let windows = (!wayland || xwayland).then(windows_here).flatten();
    let keys = window_keys(wayland, windows, wayland_prefix, instance::keys);
    let send = |key: &str, command: &str| {
        if key.starts_with('w') {
            instance::request_open(key, command)
        } else {
            instance::send_keyed(key, command)
        }
    };
    let Some(key) = keys.iter().find(|key| send(key, first)) else {
        return 0;
    };
    let sent = 1 + rest.iter().take_while(|command| send(key, command)).count();
    if sent == commands.len() && key.starts_with('w') {
        instance::activate_forwarded(key);
    }
    sent
}

fn window_keys(
    wayland: bool,
    windows: Option<Vec<u32>>,
    wayland_prefix: Option<&str>,
    keys_with_prefix: impl Fn(&str) -> Vec<String>,
) -> Vec<String> {
    match windows {
        Some(ids) => ids.iter().map(|id| format!("x{id}")).collect(),
        None if wayland => wayland_prefix.map(keys_with_prefix).unwrap_or_default(),
        None => keys_with_prefix("x"),
    }
}

/// The X windows on the current workspace, top-most first. None when there is no X server or it names no workspace.
fn windows_here() -> Option<Vec<u32>> {
    x11_windows(true)
}

pub fn existing_x11_keys() -> Vec<String> {
    x11_windows(false).map_or_else(
        || instance::keys("ex"),
        |windows| windows.iter().map(|id| format!("ex{id}")).collect(),
    )
}

fn x11_windows(current_only: bool) -> Option<Vec<u32>> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let property = |window: u32, name: &str| -> Option<Vec<u32>> {
        let atom = conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        let reply = conn.get_property(false, window, atom, AtomEnum::ANY, 0, 4096);
        Some(reply.ok()?.reply().ok()?.value32()?.collect())
    };
    let mut stacking = property(root, "_NET_CLIENT_LIST_STACKING")?;
    if !current_only {
        stacking.reverse();
        return Some(stacking);
    }
    let current = *property(root, "_NET_CURRENT_DESKTOP")?.first()?;
    Some(on_desktop(current, &stacking, |w| {
        property(w, "_NET_WM_DESKTOP")?.first().copied()
    }))
}

/// `stacking` is bottom to top, as the window manager lists it.
fn on_desktop(current: u32, stacking: &[u32], desktop_of: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    stacking
        .iter()
        .rev()
        .copied()
        .filter(|&w| desktop_of(w).is_some_and(|d| d == current || d == ALL_DESKTOPS))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_offers_files_to_native_windows_when_workspace_is_unknown() {
        let sockets = |prefix: &str| vec![format!("{prefix}99")];
        assert!(window_keys(true, None, None, sockets).is_empty());
        assert_eq!(window_keys(true, None, Some("w123_"), sockets), ["w123_99"]);
        assert_eq!(
            window_keys(true, Some(vec![2, 1]), Some("w123_"), sockets),
            ["x2", "x1"]
        );
        assert!(window_keys(true, Some(vec![]), Some("w123_"), sockets).is_empty());
        assert_eq!(window_keys(false, None, None, sockets), ["x99"]);
        assert_eq!(window_keys(false, Some(vec![2]), None, sockets), ["x2"]);
    }

    #[test]
    fn wayland_socket_identity_follows_aliases_but_separates_displays() {
        use std::os::unix::{fs::symlink, net::UnixListener};
        let dir = std::env::temp_dir().join(format!("fastedit-displays-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let first = dir.join("wayland-0");
        let second = dir.join("wayland-1");
        let alias = dir.join("alias");
        let _first = UnixListener::bind(&first).unwrap();
        let _second = UnixListener::bind(&second).unwrap();
        symlink(&first, &alias).unwrap();
        let first_prefix = socket_prefix(&first).unwrap();
        let second_prefix = socket_prefix(&second).unwrap();
        assert_eq!(socket_prefix(&alias).as_deref(), Some(first_prefix.as_str()));
        assert!(!wayland_window_key(&second_prefix).unwrap().starts_with(&first_prefix));
        assert!(socket_prefix(&dir).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_windows_on_this_workspace_are_offered_top_most_first() {
        let desktop_of = |w| match w {
            1 => Some(0),
            2 => Some(1),
            3 => Some(ALL_DESKTOPS),
            4 => Some(0),
            _ => None,
        };
        assert_eq!(on_desktop(0, &[1, 2, 3, 4, 5], desktop_of), [4, 3, 1]);
        assert_eq!(on_desktop(2, &[1, 2], desktop_of), [0u32; 0]);
    }
}
