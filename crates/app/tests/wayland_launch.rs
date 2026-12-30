use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::{fs::MetadataExt, net::UnixListener},
    path::Path,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn launch(runtime: &Path, args: &[&Path], listeners: &[UnixListener]) -> Vec<(usize, String)> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fastedit"))
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_ACTIVATION_TOKEN", "launcher-token")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("FLATPAK_ID")
        .env_remove("FASTEDIT_FIXTURES")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut commands = Vec::new();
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
                    let owns_tab =
                        (index == 1 && path.ends_with("/first.md\n")) || (index == 2 && path.ends_with("/second.md\n"));
                    stream.write_all(&[u8::from(owns_tab)]).unwrap();
                } else {
                    commands.push((index, command));
                }
            }
        }
        if let Some(status) = exit {
            assert!(status.success());
            return commands;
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
    let _display = UnixListener::bind(&display).unwrap();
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
            let listener =
                UnixListener::bind(runtime.join(format!("fastedit-{prefix}w{hash:016x}_{index}.sock"))).unwrap();
            listener.set_nonblocking(true).unwrap();
            listener
        })
        .collect::<Vec<_>>();
    let first = runtime.join("first.md");
    let second = runtime.join("second.md");
    let unopened = runtime.join("unopened.md");
    assert_eq!(
        launch(&runtime, &[], &listeners),
        [(0, "new\n".into()), (0, "activate launcher-token\n".into())]
    );
    assert_eq!(
        launch(&runtime, &[&unopened], &listeners),
        [
            (0, format!("open {}\n", unopened.display())),
            (0, "activate launcher-token\n".into())
        ]
    );
    assert_eq!(
        launch(&runtime, &[&first, &second], &listeners),
        [(2, "activate launcher-token\n".into())]
    );
    assert_eq!(
        launch(&runtime, &[&second, &first], &listeners),
        [(1, "activate launcher-token\n".into())]
    );
    fs::remove_dir_all(runtime).unwrap();
}
