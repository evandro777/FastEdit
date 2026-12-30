//! The command line: which window opens each file and folder named on it.

use super::*;
use instance::Reply;
use std::collections::HashSet;

/// The files and folders on the command line: options are skipped, and after `--` everything is a name.
pub(super) fn file_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<PathBuf> {
    let mut only_names = false;
    args.filter(|a| {
        if only_names {
            return true;
        }
        only_names = a == "--";
        !a.as_encoded_bytes().starts_with(b"-")
    })
    .map(PathBuf::from)
    .collect()
}

/// What asks another window to open `file`. None for a name that would not arrive whole: a command is one line of
/// UTF-8.
pub(super) fn open_command(file: &Path) -> Option<String> {
    let name = file.to_str().filter(|n| !n.contains(['\n', '\r']))?;
    Some(format!("open {name}"))
}

pub(super) fn keep_unforwarded(files: &mut Vec<PathBuf>, send: impl Fn(&str) -> bool) {
    files.retain(|file| !open_command(file).is_some_and(|command| send(&command)));
}

/// Whether this window opens `file` itself. `offer` hands it to the window of a folder and says whether one took it.
/// A file of the folder this window is about to open belongs here, so it is offered to nobody.
fn keep_here(file: &Path, dir: Option<&Path>, offer: impl FnMut(&Path) -> bool) -> bool {
    dir.is_some_and(|d| file.starts_with(d)) || !file.ancestors().skip(1).any(offer)
}

/// A file goes with the nearest of the `folders` (canonical) that holds it. Returns the files of this start (the first
/// folder's and those of none) and then, for each other folder, its own.
fn split_by_folder(folders: &[PathBuf], files: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<Vec<PathBuf>>) {
    let mut own = Vec::new();
    let mut others = vec![Vec::new(); folders.len().saturating_sub(1)];
    for file in files {
        let real = canonical(&file);
        let nearest = (0..folders.len())
            .filter(|&i| real.starts_with(&folders[i]))
            .max_by_key(|&i| folders[i].components().count());
        match nearest {
            Some(i) if i > 0 => others[i - 1].push(file),
            _ => own.push(file),
        }
    }
    (own, others)
}

/// What to do about the files and folders named on the command line. Returns the ones this window must open itself
/// (None to quit: another window has taken them all).
pub(super) fn route_arguments(
    args: &[PathBuf],
    wayland: bool,
    xwayland: bool,
    wayland_prefix: Option<&str>,
) -> Option<(Option<PathBuf>, Vec<PathBuf>)> {
    let (dirs, files): (Vec<_>, Vec<_>) = args
        .iter()
        .map(|a| std::path::absolute(a).unwrap_or_else(|_| a.clone()))
        .partition(|a| a.is_dir());
    let mut folders: Vec<PathBuf> = Vec::new();
    for dir in dirs.iter().map(|d| canonical(d)) {
        if !folders.contains(&dir) {
            folders.push(dir);
        }
    }
    // Each additional folder is a start of its own, with its own files.
    let (mut files, others) = split_by_folder(&folders, files);
    for (folder, theirs) in folders.iter().skip(1).zip(others) {
        if let Ok(exe) = std::env::current_exe() {
            spawn_reaped(std::process::Command::new(exe).arg(folder).args(theirs));
        }
    }
    if folders.is_empty() && !files.is_empty() {
        // Keep the last mention so the last requested file still determines the active tab.
        let mut seen = HashSet::new();
        files.reverse();
        files.retain(|file| seen.insert(file.clone()));
        files.reverse();

        let native = wayland_prefix.filter(|_| !xwayland);
        let mut keys = if let Some(prefix) = native {
            instance::keys(&format!("e{prefix}"))
        } else {
            desktop::existing_x11_keys()
        };
        if let Some(prefix) = native {
            keys.extend(instance::keys(prefix));
        }
        let last_destination = std::cell::RefCell::new(None);
        files = forward_files_to_existing_windows(
            files,
            &keys,
            |key, command, timeout| {
                if !key.starts_with('e') {
                    return Reply::Declined;
                }
                let reply = instance::request_keyed(key, command, timeout);
                if matches!(reply, Reply::Accepted) {
                    last_destination.replace(Some(key.to_owned()));
                }
                reply
            },
            |key, command| {
                if native.is_some() && !key.starts_with('e') && instance::request_open(key, command) {
                    last_destination.replace(Some(key.to_owned()));
                    return true;
                }
                false
            },
        );
        if native.is_some()
            && files.is_empty()
            && let Some(key) = last_destination.into_inner()
        {
            instance::activate_forwarded(&key);
        }
        if native.is_some() || files.is_empty() {
            return (!files.is_empty()).then_some((None, files));
        }
    }
    route_files(
        folders.into_iter().next(),
        files,
        args.is_empty(),
        wayland,
        instance::send_keyed,
        |commands| desktop::reuse_window(commands, wayland, xwayland, wayland_prefix),
    )
}

fn forward_files_to_existing_windows(
    files: Vec<PathBuf>,
    keys: &[String],
    open_existing: impl Fn(&str, &str, Duration) -> Reply,
    open: impl Fn(&str, &str) -> bool,
) -> Vec<PathBuf> {
    let retry_deadline = Instant::now() + Duration::from_secs(1);
    let mut busy = HashSet::new();
    let mut unresponsive = HashSet::new();
    files
        .into_iter()
        .filter(|file| {
            let Some(command) = open_command(file) else { return true };
            let existing = format!("existing {command}");
            for key in keys {
                if busy.contains(key.as_str()) || unresponsive.contains(key.as_str()) {
                    continue;
                }
                match open_existing(key, &existing, Duration::from_millis(250)) {
                    Reply::Accepted => return false,
                    Reply::Busy => {
                        busy.insert(key.as_str());
                    }
                    Reply::Declined => {}
                }
            }
            for key in keys {
                if !busy.remove(key.as_str()) {
                    continue;
                }
                let remaining = retry_deadline.saturating_duration_since(Instant::now());
                let reply = if remaining.is_zero() {
                    Reply::Busy
                } else {
                    open_existing(key, &existing, remaining)
                };
                match reply {
                    Reply::Accepted => return false,
                    Reply::Declined => {}
                    Reply::Busy => {
                        unresponsive.insert(key.as_str());
                    }
                }
            }
            !keys.iter().any(|key| {
                !unresponsive.contains(key.as_str())
                    && !unresponsive
                        .iter()
                        .any(|stalled| stalled.strip_prefix('e') == Some(key.as_str()))
                    && open(key, &command)
            })
        })
        .collect()
}

fn route_files(
    dir: Option<PathBuf>,
    mut files: Vec<PathBuf>,
    blank: bool,
    wayland: bool,
    send: impl Fn(&str, &str) -> bool,
    reuse: impl FnOnce(&[String]) -> usize,
) -> Option<(Option<PathBuf>, Vec<PathBuf>)> {
    // Project sockets identify a folder without identifying the workspace of its window.
    if !wayland && let Some(dir) = &dir {
        let key = project_key(dir);
        if send(&key, "show") {
            keep_unforwarded(&mut files, |command| send(&key, command));
            return (!files.is_empty()).then_some((None, files));
        }
    }
    let mut local = Vec::new();
    for file in files {
        if wayland {
            local.push(file);
            continue;
        }
        let command = open_command(&file);
        let offer = |owner: &Path| command.as_ref().is_some_and(|c| send(&project_key(owner), c));
        // Route by the target's project but keep the link path for opening and watching.
        if keep_here(&canonical(&file), dir.as_deref(), offer) {
            local.push(file);
        }
    }
    if dir.is_none() && local.is_empty() && !blank {
        return None;
    }
    // None when a name cannot be sent: then all the files open here.
    let commands: Option<Vec<String>> = if blank {
        Some(vec!["new".into()])
    } else {
        local.iter().map(|f| open_command(f)).collect()
    };
    if dir.is_none()
        && let Some(commands) = commands
    {
        let sent = reuse(&commands);
        if sent == commands.len() {
            return None;
        }
        local.drain(..sent);
    }
    Some((dir, local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_window_is_also_skipped_for_ordinary_opens() {
        let remaining = forward_files_to_existing_windows(
            vec![PathBuf::from("/new.md")],
            &["ew1".into(), "w1".into(), "w2".into()],
            |key, _, _| if key == "ew1" { Reply::Busy } else { Reply::Declined },
            |key, command| {
                assert_eq!((key, command), ("w2", "open /new.md"));
                true
            },
        );
        assert!(remaining.is_empty());
    }

    #[test]
    fn an_open_tab_on_another_workspace_wins_over_a_local_open() {
        let files = vec![PathBuf::from("/project/open.md")];
        let remaining = forward_files_to_existing_windows(
            files,
            &["ex1".into(), "ex2".into()],
            |key, command, _| {
                assert_eq!(command, "existing open /project/open.md");
                if key == "ex2" { Reply::Accepted } else { Reply::Declined }
            },
            |_, _| panic!("opened a duplicate tab"),
        );
        assert!(remaining.is_empty());
    }

    #[test]
    fn native_wayland_prefers_the_window_with_each_file_already_open() {
        let sent = RefCell::new(Vec::new());
        let remaining = forward_files_to_existing_windows(
            ["/first.md", "/second.md", "/new.md", "/bad\nname.md"]
                .map(PathBuf::from)
                .to_vec(),
            &["w1".into(), "w2".into()],
            |key, command, _| {
                let owns = matches!(
                    (key, command),
                    ("w1", "existing open /first.md") | ("w2", "existing open /second.md")
                );
                if owns {
                    sent.borrow_mut().push((key.to_owned(), command.to_owned()));
                    Reply::Accepted
                } else {
                    Reply::Declined
                }
            },
            |key, command| {
                sent.borrow_mut().push((key.to_owned(), command.to_owned()));
                true
            },
        );
        assert_eq!(remaining, [PathBuf::from("/bad\nname.md")]);
        assert_eq!(
            sent.into_inner(),
            [
                ("w1".into(), "existing open /first.md".into()),
                ("w2".into(), "existing open /second.md".into()),
                ("w1".into(), "open /new.md".into()),
            ]
        );
    }

    #[test]
    fn native_wayland_retries_a_busy_window_before_opening_a_copy() {
        let attempts = std::cell::Cell::new(0);
        let remaining = forward_files_to_existing_windows(
            vec![PathBuf::from("/open.md")],
            &["w1".into(), "w2".into()],
            |key, _, _| {
                if key == "w1" {
                    return Reply::Declined;
                }
                let previous = attempts.replace(attempts.get() + 1);
                if previous == 0 { Reply::Busy } else { Reply::Accepted }
            },
            |_, _| panic!("opened a second copy"),
        );
        assert!(remaining.is_empty());
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn native_wayland_does_not_wait_for_a_stalled_window_for_every_file() {
        let attempts = std::cell::Cell::new(0);
        let remaining = forward_files_to_existing_windows(
            ["/existing.md", "/new.md", "/existing.md"].map(PathBuf::from).to_vec(),
            &["w1".into(), "w2".into()],
            |key, command, _| match (key, command) {
                ("w1", _) => {
                    attempts.set(attempts.get() + 1);
                    Reply::Busy
                }
                ("w2", "existing open /existing.md") => Reply::Accepted,
                _ => Reply::Declined,
            },
            |key, command| {
                assert_eq!((key, command), ("w2", "open /new.md"));
                true
            },
        );
        assert!(remaining.is_empty());
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn wayland_keeps_explicit_projects_and_offers_file_batches_only_to_loose_windows() {
        let dir = PathBuf::from("/project");
        let files = [dir.join("a.md"), dir.join("b.md")].to_vec();
        let no_project = |_: &str, _: &str| panic!("contacted a project socket");
        assert_eq!(
            route_files(Some(dir.clone()), files.clone(), false, true, no_project, |_| panic!(
                "offered a project"
            )),
            Some((Some(dir), files.clone()))
        );
        for sent in 0..=files.len() {
            assert_eq!(
                route_files(None, files.clone(), false, true, no_project, |commands| {
                    assert_eq!(commands, ["open /project/a.md", "open /project/b.md"]);
                    sent
                }),
                (sent < files.len()).then(|| (None, files[sent..].to_vec()))
            );
        }
        assert_eq!(
            route_files(None, vec![], true, true, no_project, |commands| {
                assert_eq!(commands, ["new"]);
                0
            }),
            Some((None, vec![]))
        );
    }

    #[test]
    fn x11_folderless_handoff_only_opens_the_unsent_suffix() {
        let files = ["/a.md", "/b.md", "/c.md"].map(PathBuf::from);
        assert_eq!(
            route_files(
                None,
                files.to_vec(),
                false,
                false,
                |_, _| false,
                |commands| {
                    assert_eq!(commands, ["open /a.md", "open /b.md", "open /c.md"]);
                    1
                }
            ),
            Some((None, files[1..].to_vec()))
        );
    }

    #[test]
    fn standalone_x11_still_forwards_explicit_and_ancestor_projects() {
        let dir = PathBuf::from("/project");
        let files = vec![dir.join("a.md")];
        let key = project_key(&dir);
        for explicit in [None, Some(dir)] {
            let commands = RefCell::new(Vec::new());
            let has_folder = explicit.is_some();
            assert_eq!(
                route_files(
                    explicit,
                    files.clone(),
                    false,
                    false,
                    |target, command| {
                        assert_eq!(target, key);
                        commands.borrow_mut().push(command.to_owned());
                        true
                    },
                    |_| panic!("offered a project file to a folderless window")
                ),
                None
            );
            let expected = if has_folder {
                vec!["show", "open /project/a.md"]
            } else {
                vec!["open /project/a.md"]
            };
            assert_eq!(commands.into_inner(), expected);
        }
    }

    #[test]
    fn x11_project_handoff_keeps_files_that_could_not_be_sent() {
        let dir = PathBuf::from("/project");
        let files = [dir.join("sent.md"), dir.join("retry.md"), dir.join("line\nbreak.md")];
        let key = project_key(&dir);
        assert_eq!(
            route_files(
                Some(dir),
                files.to_vec(),
                false,
                false,
                |target, command| {
                    assert_eq!(target, key);
                    matches!(command, "show" | "open /project/sent.md")
                },
                |_| panic!("tried to forward the files again"),
            ),
            Some((None, files[1..].to_vec()))
        );
    }

    #[test]
    fn only_names_that_arrive_whole_are_sent_to_another_window() {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(open_command(Path::new("/a/é .md")).as_deref(), Some("open /a/é .md"));
        for bad in [&b"/a/\xe9"[..], b"/a\nb", b"/a\r"] {
            assert_eq!(open_command(Path::new(std::ffi::OsStr::from_bytes(bad))), None);
        }
    }

    #[test]
    fn names_that_start_with_a_dash_open_after_two_dashes() {
        let args = ["--x", "a", "--", "-b", "--"].map(Into::into);
        assert_eq!(file_args(args.into_iter()), ["a", "-b", "--"].map(PathBuf::from));
    }

    #[test]
    fn each_file_goes_with_the_nearest_folder_named() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let folders = paths(&["/no/a", "/no/b", "/no/a/sub"]);
        let files = paths(&["/no/b/x", "/no/a/y", "/no/a/sub/z", "/no/other"]);
        let (own, others) = split_by_folder(&folders, files);
        assert_eq!(own, paths(&["/no/a/y", "/no/other"]));
        assert_eq!(others, [paths(&["/no/b/x"]), paths(&["/no/a/sub/z"])]);
        assert_eq!(split_by_folder(&[], paths(&["/no/f"])), (paths(&["/no/f"]), Vec::new()));
    }

    #[test]
    fn a_file_of_the_folder_being_opened_is_offered_to_no_other_window() {
        let file = Path::new("/n/sub/x.md");
        assert!(keep_here(file, Some(Path::new("/n/sub")), |_| panic!("offered")));
        assert!(!keep_here(file, None, |d| d == Path::new("/n")), "taken by its window");
        assert!(keep_here(file, Some(Path::new("/other")), |_| false), "nobody took it");
    }
}
