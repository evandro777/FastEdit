use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{Read, Write},
    mem::MaybeUninit,
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

use fastedit_core::doc::{DiskVersion, Doc, OpenError, Reload, disk_version};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::OwnedFd,
    fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    io::Errno,
};

use crate::{Event, Main, post};

/// Also the shortest time between two reloads of a file that keeps changing (a log): each reads and wraps all of it.
const COALESCE: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(1);

#[derive(PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub path: PathBuf,
    pub revision: u64,
    pub loaded: Option<DiskVersion>,
    pub limit: u64,
    pub tail: Option<u64>,
    pub read: bool,
    pub manual: bool,
}

pub enum Outcome {
    Unchanged,
    Changed(DiskVersion),
    Missing,
    Failed(Option<DiskVersion>, OpenError),
    Read(Reload),
    Retry,
}

impl Request {
    pub fn targets(&self, doc: &Doc) -> bool {
        self.id == doc.id && doc.path.as_ref() == Some(&self.path) && doc.disk_version == self.loaded
    }

    pub fn can_reload(&self, doc: &Doc, limit: u64, auto_reload: bool) -> bool {
        (!doc.is_dirty() || self.manual)
            && doc.editor.buf.revision() == self.revision
            && limit == self.limit
            && (self.manual || auto_reload)
    }

    fn probe(&self) -> Outcome {
        let version = match disk_version(&self.path) {
            Ok(version) if version == self.loaded => return Outcome::Unchanged,
            Ok(None) => return Outcome::Missing,
            Ok(Some(version)) => version,
            Err(e) => return Outcome::Failed(None, OpenError::Io(e.to_string())),
        };
        if let Err(error) = version.check_reload(self.limit, self.tail) {
            return Outcome::Failed(Some(version), error);
        }
        if !self.read {
            return Outcome::Changed(version);
        }
        match Reload::read(&self.path, version, self.limit, self.tail) {
            Ok(Some(reload)) => Outcome::Read(reload),
            Ok(None) => Outcome::Retry,
            Err(e) => Outcome::Failed(Some(version), e),
        }
    }
}

type Paths = Vec<(u64, PathBuf)>;

enum Command {
    Watch(Paths),
    Probe(Request),
    #[cfg(test)]
    Overflow,
}

pub struct Watcher {
    sender: Sender<Command>,
    wake: UnixStream,
    paths: Paths,
}

impl Watcher {
    pub fn start(weak: slint::Weak<Main>) -> std::io::Result<Self> {
        let (wake, reader) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        reader.set_nonblocking(true)?;
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("fastedit-watch".into())
            .spawn(move || run(reader, receiver, move |event| post(&weak, event)))?;
        Ok(Self {
            sender,
            wake,
            paths: Vec::new(),
        })
    }

    fn send(&self, command: Command) {
        if self.sender.send(command).is_ok() {
            // A full socket already has a pending wake.
            let _ = (&self.wake).write_all(&[0]);
        }
    }

    pub fn watch(&mut self, docs: &[Doc]) {
        let entries = docs.iter().filter_map(|doc| Some((doc.id, doc.path.as_ref()?)));
        if !self.paths.iter().map(|(id, path)| (*id, path)).eq(entries.clone()) {
            let paths: Paths = entries.map(|(id, path)| (id, path.clone())).collect();
            self.send(Command::Watch(paths.clone()));
            self.paths = paths;
        }
    }

    pub fn probe(&self, request: Request) {
        self.send(Command::Probe(request));
    }
}

type Interests = HashMap<i32, Vec<(u64, Option<OsString>)>>;

fn parent_interest(fd: &OwnedFd, interests: &mut Interests, path: &Path, id: u64) -> bool {
    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return false;
    };
    let mask = WatchFlags::CREATE
        | WatchFlags::MOVED_TO
        | WatchFlags::MOVED_FROM
        | WatchFlags::DELETE
        | WatchFlags::CLOSE_WRITE
        | WatchFlags::ATTRIB
        | WatchFlags::DELETE_SELF
        | WatchFlags::MOVE_SELF
        | WatchFlags::ONLYDIR
        | WatchFlags::MASK_ADD;
    match inotify::add_watch(fd, parent, mask) {
        Ok(wd) => {
            interests.entry(wd).or_default().push((id, Some(name.to_os_string())));
            true
        }
        Err(_) => false,
    }
}

fn reconcile(fd: Option<&OwnedFd>, paths: &Paths, interests: &mut Interests) -> HashSet<u64> {
    let Some(fd) = fd else {
        return paths.iter().map(|(id, _)| *id).collect();
    };
    let mut next = Interests::new();
    let mut fallback = HashSet::new();
    for (id, path) in paths {
        let mut covered = true;
        // Ancestor entries detect moves of a parent higher than the immediate directory.
        for ancestor in path.ancestors().filter(|p| p.file_name().is_some()) {
            covered &= parent_interest(fd, &mut next, ancestor, *id);
        }
        let resolved = fs::canonicalize(path);
        if let Ok(target) = &resolved
            && target != path
        {
            for ancestor in target.ancestors().filter(|p| p.file_name().is_some()) {
                parent_interest(fd, &mut next, ancestor, *id);
            }
            // Intermediate symlinks outside those paths can be retargeted independently.
            covered = false;
        }
        if resolved.is_ok() {
            let mask = WatchFlags::MODIFY
                | WatchFlags::CLOSE_WRITE
                | WatchFlags::ATTRIB
                | WatchFlags::MOVE_SELF
                | WatchFlags::DELETE_SELF
                | WatchFlags::MASK_ADD;
            match inotify::add_watch(fd, path, mask) {
                Ok(wd) => next.entry(wd).or_default().push((*id, None)),
                Err(_) => covered = false,
            }
        } else if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()) {
            covered = false;
        }
        if !covered {
            fallback.insert(*id);
        }
    }
    for wd in interests.keys().filter(|wd| !next.contains_key(wd)) {
        let _ = inotify::remove_watch(fd, *wd);
    }
    *interests = next;
    fallback
}

/// The tabs being read now, each with the newest request that came meanwhile.
type Readers = Arc<Mutex<HashMap<u64, Option<Request>>>>;

/// Reads for `request` on a thread, one read per tab at a time: a big file that keeps growing would otherwise have
/// several copies in memory at once. A request that arrives during a read replaces the one waiting and runs after it.
fn read_probe<E: Fn(Event) + Send + Sync + 'static>(readers: &Readers, emit: &Arc<E>, request: Request) {
    let id = request.id;
    {
        let mut busy = readers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waiting) = busy.get_mut(&id) {
            *waiting = Some(request);
            return;
        }
        busy.insert(id, None);
    }
    let (readers, emit) = (readers.clone(), emit.clone());
    std::thread::spawn(move || {
        let mut request = request;
        loop {
            let outcome = request.probe();
            emit(Event::DiskProbe(request, outcome));
            let mut busy = readers.lock().unwrap_or_else(|e| e.into_inner());
            match busy.get_mut(&id).and_then(Option::take) {
                Some(next) => request = next,
                None => {
                    busy.remove(&id);
                    return;
                }
            }
        }
    });
}

fn run(mut wake: UnixStream, receiver: Receiver<Command>, emit: impl Fn(Event) + Send + Sync + 'static) {
    let emit = Arc::new(emit);
    let readers = Readers::default();
    let init = || inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok();
    let mut fd = init();
    let mut paths = Paths::new();
    let mut interests = Interests::new();
    let mut fallback = HashSet::new();
    let mut pending = HashSet::new();
    let mut flush = None;
    let mut retry = Instant::now() + RETRY;
    let mut buf = [MaybeUninit::uninit(); 8192];

    loop {
        let next = flush.into_iter().chain((!fallback.is_empty()).then_some(retry)).min();
        let timeout = next.map(|at: Instant| {
            let delay = at.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: delay.as_secs() as _,
                tv_nsec: delay.subsec_nanos().into(),
            }
        });
        let mut fds = vec![PollFd::new(&wake, PollFlags::IN)];
        if let Some(fd) = &fd {
            fds.push(PollFd::new(fd, PollFlags::IN));
        }
        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(_) => return,
        }
        let commands = !fds[0].revents().is_empty();
        let events = fds.get(1).is_some_and(|fd| !fd.revents().is_empty());
        let mut rebuild = false;
        let mut overflow = false;
        if events && let Some(fd) = &fd {
            let mut reader = inotify::Reader::new(fd, &mut buf);
            loop {
                let event = match reader.next() {
                    Ok(event) => event,
                    Err(Errno::AGAIN) => break,
                    Err(Errno::INTR) => continue,
                    Err(_) => {
                        overflow = true;
                        break;
                    }
                };
                let flags = event.events();
                if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                    overflow = true;
                    continue;
                }
                let Some(entries) = interests.get(&event.wd()) else {
                    continue;
                };
                let name = event.file_name().map(|n| std::ffi::OsStr::from_bytes(n.to_bytes()));
                for (id, entry) in entries {
                    if name.is_none() || entry.as_deref() == name {
                        pending.insert(*id);
                        rebuild |= flags.intersects(
                            ReadFlags::CREATE
                                | ReadFlags::MOVED_TO
                                | ReadFlags::MOVED_FROM
                                | ReadFlags::DELETE
                                | ReadFlags::DELETE_SELF
                                | ReadFlags::MOVE_SELF
                                | ReadFlags::IGNORED
                                | ReadFlags::UNMOUNT,
                        );
                    }
                }
            }
        }
        if commands {
            let mut bytes = [0; 256];
            loop {
                match wake.read(&mut bytes) {
                    Ok(0) => return,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
            for command in receiver.try_iter() {
                match command {
                    Command::Watch(next) => {
                        pending.extend(next.iter().filter(|entry| !paths.contains(entry)).map(|(id, _)| *id));
                        paths = next;
                        rebuild = true;
                    }
                    // A read of a big file takes seconds: not here, where every open file's events wait.
                    Command::Probe(request) if request.read => read_probe(&readers, &emit, request),
                    Command::Probe(request) => {
                        let outcome = request.probe();
                        emit(Event::DiskProbe(request, outcome));
                    }
                    #[cfg(test)]
                    Command::Overflow => overflow = true,
                }
            }
        }
        if overflow {
            fd = init();
            interests.clear();
            pending.extend(paths.iter().map(|(id, _)| *id));
            rebuild = true;
        }
        let now = Instant::now();
        if !fallback.is_empty() && now >= retry {
            pending.extend(fallback.iter());
            if fd.is_none() {
                fd = init();
            }
            rebuild = true;
            retry = now + RETRY;
        }
        if rebuild {
            fallback = reconcile(fd.as_ref(), &paths, &mut interests);
        }
        if !pending.is_empty() {
            let at = *flush.get_or_insert(now + COALESCE);
            if now >= at {
                emit(Event::DiskChanged(pending.drain().collect()));
                flush = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_has_one_read_at_a_time_and_the_newest_request_runs_after_it() {
        let path = std::env::temp_dir().join(format!("fastedit-readers-{}", std::process::id()));
        fs::write(&path, "text").unwrap();
        let request = |revision| Request {
            id: 1,
            path: path.clone(),
            revision,
            loaded: None,
            limit: 1000,
            tail: None,
            read: true,
            manual: false,
        };
        let (seen, answers) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let emit = Arc::new(move |event: Event| {
            let Event::DiskProbe(request, _) = event else { panic!() };
            let _ = seen.send(request.revision);
            // The first answer waits here, so the read is still "running" while the others arrive.
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(2));
        });
        let readers = Readers::default();
        read_probe(&readers, &emit, request(1));
        assert_eq!(answers.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        read_probe(&readers, &emit, request(2));
        read_probe(&readers, &emit, request(3));
        release.send(()).unwrap();
        assert_eq!(
            answers.recv_timeout(Duration::from_secs(2)).unwrap(),
            3,
            "2 was replaced by 3"
        );
        release.send(()).unwrap();
        assert!(
            answers.recv_timeout(Duration::from_millis(300)).is_err(),
            "nothing else runs"
        );
        assert!(
            readers.lock().unwrap().is_empty() || {
                std::thread::sleep(Duration::from_millis(200));
                readers.lock().unwrap().is_empty()
            }
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_load_result_is_invalidated_by_changes_to_the_tab() {
        let path = Path::new("original.txt");
        let mut doc = Doc::new_file(path, 80);
        let request = Request {
            id: doc.id,
            path: path.into(),
            revision: doc.editor.buf.revision(),
            loaded: doc.disk_version,
            limit: 100,
            tail: None,
            read: true,
            manual: false,
        };
        assert!(request.targets(&doc) && request.can_reload(&doc, 100, true));
        assert!(!request.can_reload(&doc, 100, false));
        doc.editor.insert("new edits");
        assert!(!request.can_reload(&doc, 100, true));
        doc.editor.buf.mark_saved();
        assert!(!request.can_reload(&doc, 100, true));
        doc.path = Some("renamed.txt".into());
        assert!(!request.targets(&doc));
        assert!(!request.targets(&Doc::new_file(path, 80)));
    }

    #[test]
    fn a_replaced_file_is_watched_again_and_overflow_rechecks_every_tab() {
        let dir = std::env::temp_dir().join(format!("fastedit-watch-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a");
        let b = dir.join("b");
        let replacement = dir.join("replacement");
        fs::write(&a, "old").unwrap();
        fs::write(&b, "untouched").unwrap();
        let (wake, reader) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        reader.set_nonblocking(true).unwrap();
        let (sender, commands) = mpsc::channel();
        let (events, received) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            run(reader, commands, move |event| {
                let _ = events.send(event);
            })
        });
        let watcher = Watcher {
            sender,
            wake,
            paths: Vec::new(),
        };
        let ids = || {
            let Event::DiskChanged(mut ids) = received.recv_timeout(Duration::from_secs(3)).unwrap() else {
                panic!("expected invalidated tabs");
            };
            ids.sort_unstable();
            ids
        };
        watcher.send(Command::Watch(vec![(1, a.clone()), (2, b)]));
        assert_eq!(ids(), [1, 2]);
        fs::write(&replacement, "new").unwrap();
        fs::rename(&replacement, &a).unwrap();
        assert_eq!(ids(), [1]);

        let alias = dir.join("alias");
        fs::hard_link(&a, &alias).unwrap();
        assert_eq!(ids(), [1]);
        fs::write(&alias, "through alias").unwrap();
        assert_eq!(ids(), [1]);

        watcher.send(Command::Overflow);
        assert_eq!(ids(), [1, 2]);
        drop(watcher);
        worker.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
