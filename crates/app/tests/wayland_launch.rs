use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixListener,
    },
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn launch(runtime: &Path, args: &[&Path], listeners: &[UnixListener]) -> Vec<(usize, String)> {
    let (output, commands) = run_launch(runtime, args, listeners, Some("wayland-test"), false);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    commands
}

fn run_launch(
    runtime: &Path,
    args: &[&Path],
    listeners: &[UnixListener],
    display: Option<&str>,
    legacy: bool,
) -> (Output, Vec<(usize, String)>) {
    let mut launcher = Command::new(env!("CARGO_BIN_EXE_fastedit"));
    if let Some(display) = display {
        launcher
            .env("WAYLAND_DISPLAY", display)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_ACTIVATION_TOKEN", "launcher-token");
    } else {
        launcher
            .env_remove("WAYLAND_DISPLAY")
            .env("XDG_SESSION_TYPE", "x11")
            .env_remove("XDG_ACTIVATION_TOKEN");
    }
    let mut child = launcher
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("FLATPAK_ID")
        .env_remove("FASTEDIT_FIXTURES")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut commands = Vec::new();
    let mut pending_open = None;
    loop {
        let exit = child.try_wait().unwrap();
        for (index, listener) in listeners.iter().enumerate() {
            loop {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => panic!("{error}"),
                };
                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut command = String::new();
                BufReader::new(&stream).read_line(&mut command).unwrap();
                if let Some(path) = command.strip_prefix("existing open ") {
                    assert!(
                        pending_open.is_none(),
                        "probed the next file before the ordinary open was handled"
                    );
                    let owns_tab =
                        (index == 1 && path.ends_with("/first.md\n")) || (index == 2 && path.ends_with("/second.md\n"));
                    stream.write_all(&[u8::from(owns_tab)]).unwrap();
                    if owns_tab {
                        commands.push((index, command));
                    }
                } else {
                    if legacy {
                        assert!(
                            command != "new\n" && !command.starts_with("open "),
                            "an older window would execute {command:?}"
                        );
                    } else if command == "request new\n" || command.starts_with("request open ") {
                        pending_open = Some((stream, Instant::now() + Duration::from_millis(75)));
                    }
                    commands.push((index, command));
                }
            }
        }
        if pending_open.as_ref().is_some_and(|(_, ready)| Instant::now() >= *ready) {
            pending_open.take().unwrap().0.write_all(&[1]).unwrap();
        }
        if exit.is_some() {
            return (child.wait_with_output().unwrap(), commands);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("FastEdit did not hand the launch to an existing window");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn native_wayland_launch_activates_the_window_that_received_the_last_file() {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let runtime = std::env::temp_dir().join(format!("fastedit-{unique:x}"));
    fs::create_dir(&runtime).unwrap();
    let display = runtime.join("wayland-test");
    let compositor = UnixListener::bind(&display).unwrap();
    let display = fs::metadata(display).unwrap();
    let hash = display
        .dev()
        .to_le_bytes()
        .into_iter()
        .chain(display.ino().to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let listeners = ["", "e", "e"]
        .into_iter()
        .enumerate()
        .map(|(index, prefix)| {
            let id = if index == 1 { 0 } else { index };
            let listener =
                UnixListener::bind(runtime.join(format!("fastedit-{prefix}w{hash:016x}_{id}.sock"))).unwrap();
            listener.set_nonblocking(true).unwrap();
            listener
        })
        .collect::<Vec<_>>();
    let first = runtime.join("first.md");
    let second = runtime.join("second.md");
    let unopened = runtime.join("unopened.md");
    assert_eq!(
        launch(&runtime, &[], &listeners),
        [(0, "request new\n".into()), (0, "activate launcher-token\n".into())]
    );
    assert_eq!(
        launch(&runtime, &[&unopened], &listeners),
        [
            (0, format!("request open {}\n", unopened.display())),
            (0, "activate launcher-token\n".into())
        ]
    );
    assert_eq!(
        launch(&runtime, &[&first, &second], &listeners),
        [
            (1, format!("existing open {}\n", first.display())),
            (2, format!("existing open {}\n", second.display())),
            (2, "activate launcher-token\n".into()),
        ]
    );
    assert_eq!(
        launch(&runtime, &[&second, &first], &listeners),
        [
            (2, format!("existing open {}\n", second.display())),
            (1, format!("existing open {}\n", first.display())),
            (1, "activate launcher-token\n".into()),
        ]
    );
    assert_eq!(
        launch(&runtime, &[&unopened, &first], &listeners),
        [
            (0, format!("request open {}\n", unopened.display())),
            (1, format!("existing open {}\n", first.display())),
            (1, "activate launcher-token\n".into()),
        ]
    );
    assert_eq!(
        launch(&runtime, &[&unopened, &unopened], &listeners),
        [
            (0, format!("request open {}\n", unopened.display())),
            (0, "activate launcher-token\n".into()),
        ]
    );
    let alias = runtime.join("alias.md");
    fs::write(&unopened, "text").unwrap();
    symlink(&unopened, &alias).unwrap();
    assert_eq!(
        launch(&runtime, &[&unopened, &alias], &listeners),
        [
            (0, format!("request open {}\n", alias.display())),
            (0, "activate launcher-token\n".into()),
        ]
    );
    assert_eq!(
        launch(&runtime, &[&first, &second, &first], &listeners),
        [
            (2, format!("existing open {}\n", second.display())),
            (1, format!("existing open {}\n", first.display())),
            (1, "activate launcher-token\n".into()),
        ]
    );

    // Leave the display socket path in place so routing still identifies the display.
    // Connecting fails immediately if the launcher falls back to creating its own window.
    drop(compositor);
    let (fallback, commands) = run_launch(&runtime, &[], &listeners[..1], Some("wayland-test"), true);
    assert_eq!(commands, [(0, "request new\n".into())]);
    assert!(!fallback.status.success());
    assert!(String::from_utf8_lossy(&fallback.stderr).contains("cannot start the Slint software renderer"));

    let x11 = ["unused", "fastedit-ex1.sock", "fastedit-ex2.sock"].map(|name| {
        let listener = UnixListener::bind(runtime.join(name)).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    });
    let (output, commands) = run_launch(&runtime, &[&first, &second], &x11, None, false);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        commands,
        [
            (1, format!("existing open {}\n", first.display())),
            (2, format!("existing open {}\n", second.display())),
            (2, "activate\n".into()),
        ]
    );
    fs::remove_dir_all(runtime).unwrap();
}
