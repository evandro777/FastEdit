//! Like xed: a start with no folder goes to a window without one on the current workspace. Each such
//! window listens on a socket named after it: `x<X window id>` on X11, `w<unique>` on Wayland.
use crate::instance;
use slint::winit_030::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt},
};

/// `_NET_WM_DESKTOP` of a window that is on every workspace.
const ALL_DESKTOPS: u32 = u32::MAX;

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

/// The socket key of this window. None until the event loop has created it.
pub fn window_key(window: &slint::Window) -> Option<String> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(h) => Some(format!("x{}", h.window)),
            RawWindowHandle::Xcb(h) => Some(format!("x{}", h.window.get())),
            // Not the PID alone: every Flatpak run has its own PID namespace.
            RawWindowHandle::Wayland(_) => {
                let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_nanos();
                Some(format!("w{}{now}", std::process::id()))
            }
            _ => None,
        })
        .flatten()
}

/// Sends `commands`, all to one open window. False when there is none to take them.
pub fn reuse_window(commands: &[String]) -> bool {
    let Some((first, rest)) = commands.split_first() else {
        return false;
    };
    let mut keys = match windows_here() {
        Some(ids) => ids.iter().map(|id| format!("x{id}")).collect(),
        // No workspace to go by (Wayland, or no window manager): any of them.
        None => instance::keys("x"),
    };
    // Wayland windows never say where they are.
    keys.extend(instance::keys("w"));
    keys.iter()
        .find(|key| instance::send_keyed(key, first))
        .is_some_and(|key| rest.iter().all(|c| instance::send_keyed(key, c)))
}

/// The X windows on the current workspace, top-most first. None when there is no X server or it names no workspace.
fn windows_here() -> Option<Vec<u32>> {
    // winit's rule for a Wayland window. Connecting there would start Xwayland for nothing.
    if !use_xwayland()
        && ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let property = |window: u32, name: &str| -> Option<Vec<u32>> {
        let atom = conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
        let reply = conn.get_property(false, window, atom, AtomEnum::ANY, 0, 4096);
        Some(reply.ok()?.reply().ok()?.value32()?.collect())
    };
    let current = *property(root, "_NET_CURRENT_DESKTOP")?.first()?;
    let stacking = property(root, "_NET_CLIENT_LIST_STACKING")?;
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
