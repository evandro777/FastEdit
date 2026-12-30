//! Single instance: the first process listens on a Unix socket, later ones send it a command and leave.
//! Based on FastHello's shared instance module, with request replies for FastEdit's file routing.
//! The module knows no command names; each app decides its own ("show" in the plain-window apps).
//! An app that runs one instance per thing (FastEdit: one per project folder) names the thing with a key: `send_keyed`
//! and `claim_keyed` use `<crate>-<key>.sock`, and the unkeyed `send` and `claim` are the same calls with an empty key.
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use std::{
    fs::{File, TryLockError},
    io::{ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Room for a path (PATH_MAX) after a command word.
const MAX_COMMAND: u64 = 4200;

/// `<crate name>.sock` in the runtime directory (`<crate name>-<key>.sock` with a key). None without `XDG_RUNTIME_DIR`:
/// a shared directory such as `/tmp` would let other users block the socket or send commands to it. None too for a key
/// that is not a plain file name, so a key can never point outside the directory.
fn socket_path(key: &str) -> Option<PathBuf> {
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let name = if key.is_empty() {
        format!("{}.sock", env!("CARGO_PKG_NAME"))
    } else {
        format!("{}-{key}.sock", env!("CARGO_PKG_NAME"))
    };
    // Every `flatpak run` gets its own sandbox, and only this per-app directory is shared between them
    // (the rest of the runtime dir is a private tmpfs).
    Some(match std::env::var("FLATPAK_ID") {
        Ok(app) => dir.join("app").join(app).join(name),
        Err(_) => dir.join(name),
    })
}

/// Send `command` to a running instance. Returns false if none is listening.
#[allow(dead_code)] // an app that runs one instance per key uses only the keyed calls
pub fn send(command: &str) -> bool {
    send_keyed("", command)
}

/// `send` to the instance that owns `key`.
#[allow(dead_code)] // only the apps with one instance per key call it
pub fn send_keyed(key: &str, command: &str) -> bool {
    socket_path(key).is_some_and(|path| send_to(&path, command))
}

pub fn startup_lock(prefix: &str) -> Option<File> {
    let lock = File::create(socket_path(&format!("{prefix}start"))?.with_extension("lock")).ok()?;
    lock_until(lock, Instant::now() + Duration::from_secs(2))
}

fn lock_until(lock: File, deadline: Instant) -> Option<File> {
    loop {
        match lock.try_lock() {
            Ok(()) => return Some(lock),
            Err(TryLockError::Error(_)) => return None,
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
        }
    }
}

pub enum Reply {
    Accepted,
    Declined,
    Busy,
}

pub fn request_keyed(key: &str, command: &str, timeout: Duration) -> Reply {
    let Some(path) = socket_path(key) else {
        return Reply::Declined;
    };
    let deadline = Instant::now() + timeout;
    let mut stream = match connect(&path) {
        Ok(stream) => stream,
        Err(e) if e.kind() == ErrorKind::WouldBlock => return Reply::Busy,
        Err(_) => return Reply::Declined,
    };
    let mut reply = [0];
    let mut exchange = || -> std::io::Result<()> {
        write_command(&mut stream, command, deadline)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        stream.read_exact(&mut reply)
    };
    match exchange() {
        Ok(()) if reply == [1] => Reply::Accepted,
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Reply::Busy,
        _ => Reply::Declined,
    }
}

pub fn waiting_for_reply(stream: &UnixStream) -> bool {
    use rustix::net::RecvFlags;
    let mut byte = [0];
    matches!(
        net::recv(stream, &mut byte[..], RecvFlags::PEEK | RecvFlags::DONTWAIT),
        Err(rustix::io::Errno::AGAIN)
    )
}

pub fn request_open(key: &str, command: &str) -> bool {
    matches!(request_keyed(key, command, Duration::from_secs(1)), Reply::Accepted)
}

/// The keys that start with `prefix` and have a socket file. A crashed run leaves one behind: only a send tells.
#[allow(dead_code)] // only the apps with one instance per key call it
pub fn keys(prefix: &str) -> Vec<String> {
    socket_path("")
        .and_then(|path| path.parent().map(|dir| keys_in(dir, prefix)))
        .unwrap_or_default()
}

fn keys_in(dir: &Path, prefix: &str) -> Vec<String> {
    let start = format!("{}-", env!("CARGO_PKG_NAME"));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let key = name.strip_prefix(&start)?.strip_suffix(".sock")?;
            key.starts_with(prefix).then(|| key.to_string())
        })
        .collect()
}

/// Stops being found as the instance for `key`, by removing its files. Only for a key no other start claims
/// (one per window): removing the lock file of a shared key would break the lock.
#[allow(dead_code)] // only the apps with one instance per key call it
pub fn release_keyed(key: &str) {
    if let Some(path) = socket_path(key) {
        let _ = std::fs::remove_file(path.with_extension("lock"));
        let _ = std::fs::remove_file(path);
    }
}

fn connect(path: &Path) -> std::io::Result<UnixStream> {
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )?;
    // Linux reports a full Unix-socket queue as WouldBlock here instead of waiting for an accept.
    net::connect(&socket, &SocketAddrUnix::new(path)?)?;
    Ok(socket.into())
}

fn write_command(stream: &mut UnixStream, command: &str, deadline: Instant) -> std::io::Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    stream.set_write_timeout(Some(remaining))?;
    stream.set_nonblocking(false)?;
    stream.write_all(format!("{command}\n").as_bytes())
}

fn send_to(path: &Path, command: &str) -> bool {
    let deadline = Instant::now() + Duration::from_millis(250);
    connect(path)
        .and_then(|mut stream| write_command(&mut stream, command, deadline))
        .is_ok()
}

/// Become the running instance. `on_command` is called on a background thread for each command.
/// Returns true when another instance already owns the socket (two starts can race past `send`): `command` has been
/// forwarded to it and the caller must just return. Any other failure is logged and false is returned, so the app
/// still starts (a second copy is then possible, but an app that works beats one that never shows).
#[allow(dead_code)] // an app that runs one instance per key uses only the keyed calls
pub fn claim(command: &str, on_command: impl Fn(String) + Send + 'static) -> bool {
    claim_keyed("", command, on_command)
}

/// `claim` the instance for `key`.
#[allow(dead_code)] // only the apps with one instance per key call it
pub fn claim_keyed(key: &str, command: &str, on_command: impl Fn(String) + Send + 'static) -> bool {
    claim_keyed_with_reply(key, command, move |command, _| on_command(command))
}

pub fn claim_keyed_with_reply(
    key: &str,
    command: &str,
    on_command: impl Fn(String, UnixStream) + Send + 'static,
) -> bool {
    let result = socket_path(key)
        .ok_or_else(|| std::io::Error::other("XDG_RUNTIME_DIR is not set or the key is not a plain name"))
        .and_then(|path| claim_at(&path, command, on_command));
    match result {
        Ok(forwarded) => forwarded,
        Err(e) => {
            eprintln!("single-instance socket unavailable ({e}); running without single-instance mode");
            false
        }
    }
}

fn claim_at(
    path: &Path,
    command: &str,
    on_command: impl Fn(String, UnixStream) + Send + 'static,
) -> std::io::Result<bool> {
    match listen_at(path, on_command) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == ErrorKind::AddrInUse && send_to(path, command) => Ok(true),
        Err(e) => Err(e),
    }
}

fn listen_at(path: &Path, on_command: impl Fn(String, UnixStream) + Send + 'static) -> std::io::Result<()> {
    // Held until the bind is settled: without it, a second start could delete the socket a first one just bound.
    let lock = std::fs::File::create(path.with_extension("lock"))?;
    lock.lock()?;
    let listener = match UnixListener::bind(path) {
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            if !matches!(connect(path), Err(probe) if probe.kind() == ErrorKind::ConnectionRefused) {
                return Err(e);
            }
            // Nobody answers: stale socket from a crashed run. If another start removes and binds
            // it first, this bind fails with AddrInUse too, and the caller forwards as above.
            let _ = std::fs::remove_file(path);
            UnixListener::bind(path)?
        }
        other => other?,
    };
    drop(lock);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // One slow or silent client must not block the others (a hung `--toggle` is useless);
            // commands are short (a word, maybe a path), so cap the length and the total time too: a timeout per
            // read alone lets a client that drips one byte at a time hold this thread for minutes.
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let end = Instant::now() + Duration::from_secs(1);
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 512]);
            let complete = loop {
                if buf.len() as u64 >= MAX_COMMAND || Instant::now() >= end {
                    break false;
                }
                match stream.read(&mut chunk) {
                    Ok(0) => break false,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.contains(&b'\n') {
                            break true;
                        }
                    }
                    Err(_) => break false,
                }
            };
            let line = String::from_utf8(buf).unwrap_or_default();
            // Not trimmed: the end of `open <path>` may be a space that belongs to the file's name.
            let command = line.lines().next().unwrap_or("");
            // A start's liveness probe connects and sends nothing: an empty command, dropped here.
            if complete && !command.is_empty() {
                on_command(command.to_string(), stream);
            }
        }
    });
    Ok(())
}

/// Before the first `show()`: the saved size, position (`None` lets the window manager choose) and maximized state.
/// shortcut: a position on a monitor that is gone goes to the WM as-is (most X11 WMs pull it back on screen);
/// clamp to the monitors if one does not. Wayland has no window positions, so there it is ignored.
#[allow(dead_code)]
pub fn place(window: &slint::Window, size: (u32, u32), pos: Option<(i32, i32)>, maximized: bool) {
    window.set_size(slint::LogicalSize::new(size.0 as f32, size.1 as f32));
    if let Some((x, y)) = pos {
        window.set_position(slint::PhysicalPosition::new(x, y));
    }
    window.set_maximized(maximized);
}

/// Size (logical) and position of the window as the user left it, or `None` while maximized or minimized
/// (then the last normal geometry stays), and while hidden. Call before the window is hidden or closed.
#[allow(dead_code)]
pub fn normal_geometry(window: &slint::Window) -> Option<(u32, u32, i32, i32)> {
    if !window.is_visible() || window.is_maximized() || window.is_minimized() {
        return None;
    }
    let size = window.size().to_logical(window.scale_factor());
    let pos = window.position();
    Some((size.width.round() as u32, size.height.round() as u32, pos.x, pos.y))
}

/// After `show()`: make the window the active one. winit's X11 focus request does nothing until the window is
/// mapped, which it is not right after `show()`, so ask once a moment later.
#[allow(dead_code)]
pub fn activate_when_mapped<T: slint::ComponentHandle + 'static>(ui: &T) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(200), move || {
        weak.upgrade().iter().for_each(|ui| raise(ui.window()));
    });
}

/// Brings a plain window back in front of the others: un-minimize, show, and ask the window manager for focus.
/// On X11 it also switches to the window's workspace (needs the `x11rb` crate).
/// The popups (FastClipboard, FastMoji) have their own focus handling and never call it.
#[allow(dead_code)]
pub fn raise(window: &slint::Window) {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    // A hidden window (in the tray) comes up where the user is, not on the workspace it was hidden on.
    let was_shown = window.is_visible();
    window.set_minimized(false);
    let _ = window.show();
    let x11 = window.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    });
    // winit asks as an ordinary application, which does nothing for a window on another workspace.
    if x11.flatten().filter(|_| was_shown).and_then(activate_x11).is_none() {
        window.with_winit_window(|w| w.focus_window());
    }
}

pub fn activate_forwarded(key: &str) {
    let command = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty() && !token.chars().any(char::is_whitespace))
        .map_or_else(|| "activate".to_owned(), |token| format!("activate {token}"));
    send_keyed(key, &command);
}

pub fn raise_forwarded(
    window: &slint::Window,
    token: &str,
    activation: &std::cell::OnceCell<Option<WaylandActivation>>,
) {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::{
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
            window::UserAttentionType,
        },
    };
    raise(window);
    window.with_winit_window(|window| {
        if matches!(
            window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::Wayland(_))
        ) && (token.is_empty()
            || activation
                .get_or_init(|| WaylandActivation::new(window))
                .as_ref()
                .and_then(|activation| activation.activate(window, token))
                .is_none())
        {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }
    });
}

use wayland_client::{
    Connection, Dispatch, Proxy,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

pub struct WaylandActivation {
    connection: Connection,
    activation: XdgActivationV1,
}

wayland_client::delegate_noop!(WaylandActivation: ignore XdgActivationV1);
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandActivation {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

impl WaylandActivation {
    fn new(window: &slint::winit_030::winit::window::Window) -> Option<Self> {
        use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        // Winit owns the display. The app drops this cache before dropping its window.
        let backend =
            unsafe { wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<Self>(&connection).ok()?;
        let activation = globals.bind(&queue.handle(), 1..=1, ()).ok();
        globals.destroy();
        Some(Self {
            connection,
            activation: activation?,
        })
    }

    fn activate(&self, window: &slint::winit_030::winit::window::Window, token: &str) -> Option<()> {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Wayland(surface) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // The surface belongs to this display and the window holds it live during the request.
        let id = unsafe {
            wayland_backend::client::ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast())
        }
        .ok()?;
        let surface = WlSurface::from_id(&self.connection, id).ok()?;
        self.activation.activate(token.to_owned(), &surface);
        self.connection.flush().ok()
    }
}

impl Drop for WaylandActivation {
    fn drop(&mut self) {
        self.activation.destroy();
        let _ = self.connection.flush();
    }
}

/// Asks the window manager what a pager (`wmctrl -a`) asks: go to the window's workspace, then focus it.
#[allow(dead_code)]
fn activate_x11(window: u32) -> Option<()> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask},
    };
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = |name: &str| Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom);
    let ask = |target: u32, name: &str, value: u32| {
        let event = ClientMessageEvent::new(32, target, atom(name)?, [value, 0, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        conn.send_event(false, root, mask, event).ok()?.check().ok()
    };
    let desktop = conn
        .get_property(false, window, atom("_NET_WM_DESKTOP")?, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()
        .and_then(|mut v| v.next());
    // u32::MAX: the window is on every workspace.
    if let Some(desktop) = desktop.filter(|&d| d != u32::MAX) {
        ask(root, "_NET_CURRENT_DESKTOP", desktop)?;
    }
    // 2: the request comes from a pager, which window managers obey.
    ask(window, "_NET_ACTIVE_WINDOW", 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_socket(name: &str) -> PathBuf {
        let app = env!("CARGO_PKG_NAME");
        let dir = std::env::temp_dir().join(format!("{app}-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{app}.sock"))
    }

    #[test]
    fn startup_can_proceed_after_the_lock_deadline() {
        let path = temp_socket("startup-deadline").with_extension("lock");
        let first = File::create(&path).unwrap();
        first.lock().unwrap();
        let second = File::open(&path).unwrap();
        assert!(lock_until(second, Instant::now() + Duration::from_millis(30)).is_none());
        first.unlock().unwrap();
        assert!(lock_until(File::open(path).unwrap(), Instant::now()).is_some());
    }

    #[test]
    fn a_full_socket_queue_refuses_commands_without_replacing_the_listener() {
        let path = temp_socket("full-queue");
        let listener = net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None).unwrap();
        net::bind(&listener, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        net::listen(&listener, 0).unwrap();
        let _queued = connect(&path).unwrap();
        assert_eq!(connect(&path).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(!send_to(&path, "show"));
        assert_eq!(
            claim_at(&path, "show", |_, _| {}).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        assert_eq!(connect(&path).unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn second_listener_is_refused_and_commands_reach_the_first() {
        let path = temp_socket("busy");
        let (tx, rx) = mpsc::channel();
        listen_at(&path, move |c, _| tx.send(c).unwrap()).unwrap();
        assert!(claim_at(&path, "toggle", |_, _| {}).unwrap());
        // The second start's probe sent nothing, so the first command seen is the real one.
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "toggle");
    }

    #[test]
    fn simultaneous_starts_after_a_crash_leave_one_live_instance() {
        let path = temp_socket("race");
        drop(UnixListener::bind(&path).unwrap()); // stale file
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let starts: Vec<_> = (0..8)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    listen_at(&path, |_, _| {})
                })
            })
            .collect();
        let results: Vec<_> = starts.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
        assert!(
            results.iter().flatten().count() == 1 && send_to(&path, "show"),
            "the winner must stay reachable"
        );
    }

    #[test]
    fn a_command_keeps_the_spaces_at_the_end_of_a_path() {
        let path = temp_socket("spaces");
        let (tx, rx) = mpsc::channel();
        listen_at(&path, move |c, _| tx.send(c).unwrap()).unwrap();
        let mut incomplete = UnixStream::connect(&path).unwrap();
        incomplete.write_all(b"open /x/partial").unwrap();
        drop(incomplete);
        assert!(send_to(&path, "open /x/a.txt "));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "open /x/a.txt ");
    }

    #[test]
    fn a_key_names_its_own_socket_and_cannot_leave_the_runtime_directory() {
        // The environment is shared by the tests of the process, so only the name is checked here.
        let name = |key: &str| socket_path(key).map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
            let app = env!("CARGO_PKG_NAME");
            assert_eq!(name(""), Some(format!("{app}.sock")));
            assert_eq!(name("ab12"), Some(format!("{app}-ab12.sock")));
        }
        for bad in ["../x", "a/b", "a.b", "a b", "é"] {
            assert_eq!(socket_path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn instances_with_different_keys_do_not_hear_each_other() {
        let (a, b) = (temp_socket("key-a"), temp_socket("key-b"));
        let (tx, rx) = mpsc::channel();
        listen_at(&a, move |c, _| tx.send(c).unwrap()).unwrap();
        listen_at(&b, |_, _| {}).unwrap();
        assert!(send_to(&a, "show"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "show");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn only_sockets_whose_key_starts_with_the_prefix_are_listed() {
        let dir = temp_socket("list").parent().unwrap().to_path_buf();
        let app = env!("CARGO_PKG_NAME");
        for name in ["-w1.sock", "-w1.lock", "-x2.sock", ".sock"] {
            std::fs::write(dir.join(format!("{app}{name}")), "").unwrap();
        }
        assert_eq!(keys_in(&dir, "w"), ["w1"]);
        assert_eq!(keys_in(&dir, "x"), ["x2"]);
    }

    #[test]
    fn stale_socket_file_is_replaced() {
        let path = temp_socket("stale");
        drop(UnixListener::bind(&path).unwrap()); // a crashed run leaves the file behind
        assert!(!send_to(&path, "show"), "nobody listens on a stale socket");
        let (tx, rx) = mpsc::channel();
        listen_at(&path, move |c, _| tx.send(c).unwrap()).unwrap();
        assert!(send_to(&path, "show"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "show");
    }
}
