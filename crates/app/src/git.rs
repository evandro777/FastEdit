//! Git through the `git` program: the list of changed files, stage, unstage, discard, commit and one file's diff.
//! Every call runs on a thread and comes back as an `Event`. No library: it keeps the binary small, and it is the
//! user's own git, with their config and hooks.
use super::{
    App, ChangeItem, ComponentHandle, Event, Main, Pending, SharedString, Tr, model, notice, open_path, post, project,
    system, toned,
};
use fastedit_core::git::{Change, parse_branch, parse_status};
use std::cell::RefCell;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;

#[derive(Debug)]
pub(crate) enum GitError {
    /// No `git` program.
    Missing,
    NotRepo,
    /// The repository's own config names filter programs, and git status would run them: not done until the person
    /// opens Source control (see `State::trusted`).
    Untrusted,
    /// A file too big to compare (the same limit as the manual compare's).
    TooBig,
    Failed(String),
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Repo {
    /// The first answer has not come yet.
    #[default]
    Unknown,
    Yes,
    No,
    Missing,
}

#[derive(Default)]
pub(crate) struct State {
    pub changes: Vec<Change>,
    /// The branch checked out; empty for a detached head or no repository.
    pub branch: String,
    pub repo: Repo,
    /// Opening Source control is the person's yes to this folder's filter programs (a `clean` filter in
    /// `.git/config` runs inside `git status`). Until then the status that runs by itself skips such a repository.
    trusted: bool,
    /// A status is on its way: asking again only sets `again`, so quick focus changes do not pile up processes.
    running: bool,
    again: bool,
    /// The status asked for last: an older answer is dropped.
    generation: u64,
}

/// What a button asks for. Paths are below the project folder.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    Stage(String),
    Unstage(String),
    StageAll,
    UnstageAll,
    Discard(String),
    Commit(String),
}

impl Action {
    fn args(&self) -> Vec<&str> {
        match self {
            Action::Stage(rel) => vec!["add", "--", rel],
            Action::Unstage(rel) => vec!["restore", "--staged", "--", rel],
            Action::StageAll => vec!["add", "-A", "--", "."],
            Action::UnstageAll => vec!["restore", "--staged", "--", "."],
            Action::Discard(rel) => vec!["restore", "--", rel],
            Action::Commit(message) => vec!["commit", "-m", message],
        }
    }
}

/// Runs git in `dir`. `core.fsmonitor` is off on every call: a status runs by itself when the window gets the focus, so
/// a downloaded folder's own `.git/config` must not be able to start a program just by being open.
fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = Command::new("git")
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(dir)
        // A password or signing question would wait for ever on a terminal that is not there. `GIT_OPTIONAL_LOCKS`
        // keeps a status from fighting another program's index lock.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        // A file named `*.md` or `[a].txt` must be that file, not a pattern: Discard would reach others.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                GitError::Missing
            } else {
                GitError::Failed(e.to_string())
            }
        })?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(GitError::Failed(if why.is_empty() {
            format!("git {}", args[0])
        } else {
            why
        }))
    }
}

fn status(root: &Path, trusted: bool) -> Result<(Vec<Change>, String), GitError> {
    let prefix = git(root, &["rev-parse", "--show-prefix"]).map_err(|e| match e {
        GitError::Failed(_) => GitError::NotRepo,
        other => other,
    })?;
    let prefix = String::from_utf8_lossy(&prefix).trim().to_string();
    // Reading the config runs nothing. Not `--local`: that skips `include.path`, and git status does not.
    if !trusted
        && git(root, &["config", "--show-scope", "--get-regexp", r"^filter\."])
            .is_ok_and(|o| filters_from_the_folder(&o))
    {
        return Err(GitError::Untrusted);
    }
    let out = git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "--branch",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            ".",
        ],
    )?;
    Ok((parse_status(&out, &prefix), parse_branch(&out)))
}

/// Asks for the status again; `Event::GitStatus` brings it. Does nothing for a folder that is not on disk (the
/// snapshot fixtures') or a window without one.
pub(super) fn refresh(app: &mut App, weak: &slint::Weak<Main>) {
    let Some(p) = app.project.as_ref().filter(|p| p.root.is_dir()) else {
        return;
    };
    if app.git.running {
        app.git.again = true;
        return;
    }
    app.git.running = true;
    app.git.generation += 1;
    let (root, generation, trusted, weak) = (p.root.clone(), app.git.generation, app.git.trusted, weak.clone());
    std::thread::spawn(move || {
        post(
            &weak,
            Event::GitStatus {
                generation,
                result: status(&root, trusted),
            },
        )
    });
}

pub(super) fn status_arrived(
    app: &mut App,
    ui: &Main,
    generation: u64,
    result: Result<(Vec<Change>, String), GitError>,
) {
    app.git.running = false;
    // Asked again while this one ran: its answer is old already.
    if std::mem::take(&mut app.git.again) {
        return refresh(app, &ui.as_weak());
    }
    if generation != app.git.generation {
        return;
    }
    match result {
        Ok((changes, branch)) => {
            (app.git.repo, app.git.changes, app.git.branch) = (Repo::Yes, changes, branch);
        }
        Err(GitError::Missing) => {
            (app.git.repo, app.git.changes, app.git.branch) = (Repo::Missing, Vec::new(), String::new())
        }
        // A status that failed in a repository (a lock, a broken index) keeps the list and says why.
        Err(GitError::Failed(why)) => return notice(ui, ui.global::<Tr>().invoke_git_failed(why.into())),
        Err(GitError::NotRepo) => {
            (app.git.repo, app.git.changes, app.git.branch) = (Repo::No, Vec::new(), String::new())
        }
        // No badges and no panel rows until Source control is opened.
        Err(GitError::Untrusted | GitError::TooBig) => {
            (app.git.repo, app.git.changes, app.git.branch) = (Repo::Unknown, Vec::new(), String::new())
        }
    }
    show(app, ui);
}

/// Fills the Changes panel and the badges of the tree.
pub(super) fn show(app: &mut App, ui: &Main) {
    let tr = ui.global::<Tr>();
    let item = |c: &Change, staged: bool| {
        let name = c.rel.rsplit('/').next().unwrap_or(&c.rel);
        ChangeItem {
            name: name.into(),
            dir: c.rel.strip_suffix(name).unwrap_or("").trim_end_matches('/').into(),
            rel: c.rel.as_str().into(),
            badge: c.badge_of(staged).into(),
            staged,
            header: false,
            kind: project::file_kind(name),
            count: 0,
            conflict: c.conflict(),
            untracked: c.untracked(),
        }
    };
    let header = |name: SharedString, count: usize, staged: bool| ChangeItem {
        name,
        header: true,
        staged,
        count: count as i32,
        ..ChangeItem::default()
    };
    let (staged, unstaged): (Vec<&Change>, Vec<&Change>) = (
        app.git.changes.iter().filter(|c| c.is_staged()).collect(),
        app.git.changes.iter().filter(|c| c.is_unstaged()).collect(),
    );
    let mut rows = Vec::new();
    if !staged.is_empty() {
        rows.push(header(tr.invoke_staged_changes(), staged.len(), true));
        rows.extend(staged.iter().map(|c| item(c, true)));
    }
    if !unstaged.is_empty() {
        rows.push(header(tr.invoke_unstaged_changes(), unstaged.len(), false));
        rows.extend(unstaged.iter().map(|c| item(c, false)));
    }
    ui.set_changes(model(rows));
    ui.set_changes_state(match app.git.repo {
        Repo::Unknown => 0,
        Repo::Yes if app.git.changes.is_empty() => 1,
        Repo::Yes => 0,
        Repo::No => 2,
        Repo::Missing => 3,
    });
    ui.set_changes_branch(app.git.branch.as_str().into());
    ui.set_changes_staged(staged.len() as i32);
    ui.set_changes_total(app.git.changes.len() as i32);
    super::refresh_tree(app, ui);
}

/// The letter of a file for the tree: what is not committed yet.
pub(super) fn badge(app: &App, rel: &str) -> &'static str {
    app.git
        .changes
        .binary_search_by(|c| c.rel.as_str().cmp(rel))
        .map_or("", |i| app.git.changes[i].badge())
}

/// Runs one action on a thread; `Event::GitDone` brings the answer. A file git does not know is moved to the
/// Trash instead: it cannot be brought back from git, so the Trash is the way to undo it.
pub(super) fn run(app: &mut App, weak: &slint::Weak<Main>, action: Action) {
    let Some(p) = &app.project else { return };
    let root = p.root.clone();
    let trash = match &action {
        Action::Discard(rel) => app
            .git
            .changes
            .iter()
            .any(|c| c.rel == *rel && c.untracked())
            .then(|| root.join(rel)),
        _ => None,
    };
    let (committed, weak) = (matches!(action, Action::Commit(_)), weak.clone());
    std::thread::spawn(move || {
        let result = match trash {
            Some(path) => system::trash(&path).map_err(GitError::Failed),
            None => git(&root, &action.args()).map(|_| ()),
        };
        post(&weak, Event::GitDone { committed, result });
    });
}

pub(super) fn done(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, committed: bool, result: Result<(), GitError>) {
    match result {
        Ok(()) if committed => {
            ui.set_commit_message("".into());
            toned(ui, 2, ui.global::<Tr>().invoke_committed());
        }
        Ok(()) => {}
        Err(GitError::Missing) => notice(ui, ui.global::<Tr>().invoke_git_missing()),
        Err(GitError::NotRepo | GitError::Untrusted | GitError::TooBig) => {}
        Err(GitError::Failed(why)) => notice(ui, ui.global::<Tr>().invoke_git_failed(why.into())),
    }
    refresh(app, weak);
}

/// Ctrl+Shift+G: the Changes panel, with the keyboard.
pub(super) fn open_panel(app: &mut App, ui: &Main, weak: &slint::Weak<Main>) {
    if !ui.get_has_project() {
        return;
    }
    app.git.trusted = true;
    ui.set_sidebar_visible(true);
    ui.set_sidebar_mode(1);
    ui.set_changes_focus(true);
    refresh(app, weak);
}

/// The question before a file's changes are thrown away. A file git does not know goes to the Trash instead.
pub(super) fn ask_discard(app: &mut App, ui: &Main, rel: &str) {
    let Some(c) = app.git.changes.iter().find(|c| c.rel == rel && !c.conflict()) else {
        return;
    };
    let tr = ui.global::<Tr>();
    let name = rel.rsplit('/').next().unwrap_or(rel);
    ui.set_confirm_title(tr.invoke_discard_question(name.into()));
    ui.set_confirm_body(if c.untracked() {
        tr.invoke_discard_new_body()
    } else {
        tr.invoke_discard_body()
    });
    ui.set_confirm_discard("".into());
    ui.set_confirm_save(tr.invoke_discard());
    app.pending = Pending::Discard(rel.to_string());
    ui.set_confirm_kind(6);
}

pub(super) fn wire(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_change_clicked({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel, staged| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            let Some(c) = a.git.changes.iter().find(|c| c.rel == rel.as_str()).cloned() else {
                return;
            };
            // A new file has nothing to compare with, and a conflict is edited, not read as a diff.
            if c.untracked() || c.conflict() {
                if let Some(path) = a.project.as_ref().map(|p| p.root.join(rel.as_str())) {
                    open_path(&mut a, &ui, &path);
                }
            } else {
                diff(&mut a, &weak, &rel, staged);
            }
        }
    });
    ui.on_change_toggle({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel, staged| {
            let action = if staged {
                Action::Unstage(rel.to_string())
            } else {
                Action::Stage(rel.to_string())
            };
            run(&mut app.borrow_mut(), &weak, action);
        }
    });
    ui.on_change_all({
        let (weak, app) = (weak.clone(), app.clone());
        move |staged| {
            run(
                &mut app.borrow_mut(),
                &weak,
                if staged { Action::UnstageAll } else { Action::StageAll },
            )
        }
    });
    ui.on_change_discard({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| ask_discard(&mut app.borrow_mut(), &weak.unwrap(), &rel)
    });
    ui.on_commit({
        let (weak, app) = (weak.clone(), app.clone());
        move |message| {
            let message = message.trim();
            if !message.is_empty() {
                run(&mut app.borrow_mut(), &weak, Action::Commit(message.to_string()));
            }
        }
    });
}

/// Whether `git config --show-scope` lists a filter that the folder itself brought: its own config (includes
/// count as it), its worktree config or the command line. The user's global and system filters (git-lfs) are theirs.
fn filters_from_the_folder(out: &[u8]) -> bool {
    String::from_utf8_lossy(out)
        .lines()
        .any(|l| ["local\t", "worktree\t", "command\t"].iter().any(|s| l.starts_with(s)))
}

/// A file as git has it, `spec` being `HEAD:./rel` or `:./rel` (the index). `./` makes the path relative to the
/// project folder, which may be below the repository's top. `cat-file blob` runs no textconv and no filter.
fn blob(root: &Path, spec: &str) -> Result<String, GitError> {
    // The size first: reading a huge blob to find out it is too big is the very cost to avoid.
    let size = git(root, &["cat-file", "-s", spec])?;
    if String::from_utf8_lossy(&size).trim().parse::<u64>().ok() > Some(fastedit_core::doc::SEARCH_BYTES) {
        return Err(GitError::TooBig);
    }
    let bytes = git(root, &["cat-file", "blob", spec])?;
    fastedit_core::doc::decode_text(bytes).ok_or_else(|| GitError::Failed("binary file".into()))
}

/// The two texts of one file's change: what is staged against HEAD, or the working file against the index.
fn texts(root: &Path, rel: &str, staged: bool, change: &Change) -> Result<(String, String), GitError> {
    let (old, new) = if staged {
        let old = if change.staged == 'A' {
            Ok(String::new())
        } else {
            blob(root, &format!("HEAD:./{rel}"))
        };
        let new = if change.staged == 'D' {
            Ok(String::new())
        } else {
            blob(root, &format!(":./{rel}"))
        };
        (old, new)
    } else {
        let old = blob(root, &format!(":./{rel}"));
        let new = if change.unstaged == 'D' {
            Ok(String::new())
        } else {
            std::fs::metadata(root.join(rel))
                .map_err(|e| GitError::Failed(e.to_string()))
                .and_then(|m| match m.len() > fastedit_core::doc::SEARCH_BYTES {
                    true => Err(GitError::TooBig),
                    false => std::fs::read(root.join(rel)).map_err(|e| GitError::Failed(e.to_string())),
                })
                .and_then(|b| fastedit_core::doc::decode_text(b).ok_or_else(|| GitError::Failed("binary file".into())))
        };
        (old, new)
    };
    Ok((old?, new?))
}

/// Asks for the two texts of one file; `Event::GitDiff` brings them.
pub(super) fn diff(app: &mut App, weak: &slint::Weak<Main>, rel: &str, staged: bool) {
    let Some(p) = &app.project else { return };
    let Some(change) = app.git.changes.iter().find(|c| c.rel == rel).cloned() else {
        return;
    };
    let (root, rel, weak) = (p.root.clone(), rel.to_string(), weak.clone());
    std::thread::spawn(move || {
        let result = texts(&root, &rel, staged, &change);
        post(&weak, Event::GitDiff { rel, staged, result });
    });
}

pub(super) fn diff_arrived(
    app: &mut App,
    ui: &Main,
    rel: &str,
    staged: bool,
    result: Result<(String, String), GitError>,
) {
    let tr = ui.global::<Tr>();
    let (old, new) = match result {
        Ok(texts) => texts,
        Err(GitError::Failed(why)) => return notice(ui, tr.invoke_git_failed(why.into())),
        Err(GitError::TooBig) => return notice(ui, tr.invoke_cannot_compare()),
        Err(_) => return notice(ui, tr.invoke_git_missing()),
    };
    let key = format!("git:{rel}:{staged}");
    let deleted = !staged && app.git.changes.iter().any(|c| c.rel == rel && c.unstaged == 'D');
    let root = app.project.as_ref().map(|p| p.root.clone());
    match root {
        // The working file is an ordinary tab, edited and saved as any other; the index is what it is compared with.
        Some(root) if !staged && !deleted => super::compare::open_file_right(
            app,
            ui,
            &super::compare::Mark::Path(root.join(rel)),
            &key,
            tr.invoke_staged_side().as_str(),
            rel,
            &old,
        ),
        // What is staged, or a file that is gone, has no file to edit: a read-only text.
        _ => {
            let title = if staged {
                tr.invoke_staged_title(rel.into())
            } else {
                tr.invoke_deleted_title(rel.into())
            };
            let left_title = if staged {
                tr.invoke_last_commit()
            } else {
                tr.invoke_staged_side()
            };
            let text = super::compare::Text {
                title: title.as_str(),
                name: rel,
                key: &key,
                left_title: left_title.as_str(),
                left_name: rel,
                old: &old,
                new: &new,
            };
            super::compare::open_text_right(app, ui, text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?}");
    }

    fn rels(changes: &[Change], staged: bool) -> Vec<&str> {
        let keep = |c: &&Change| if staged { c.is_staged() } else { c.is_unstaged() };
        changes.iter().filter(keep).map(|c| c.rel.as_str()).collect()
    }

    #[test]
    fn stage_unstage_discard_and_the_subfolder_prefix() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let top = std::env::temp_dir().join(format!("fastedit-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let root = top.join("sub");
        std::fs::create_dir_all(&root).unwrap();
        sh(&top, &["init", "-q"]);
        sh(&top, &["config", "--local", "user.name", "FastEdit Test"]);
        sh(&top, &["config", "--local", "user.email", "fastedit@example.com"]);
        std::fs::write(root.join("a.md"), "one\n").unwrap();
        std::fs::write(top.join("outside.md"), "x\n").unwrap();
        sh(&top, &["add", "-A"]);
        sh(&top, &["commit", "-q", "-m", "first"]);

        std::fs::write(root.join("a.md"), "two\n").unwrap();
        std::fs::write(root.join("new file.md"), "n\n").unwrap();
        std::fs::write(top.join("outside.md"), "y\n").unwrap();
        // Only the project folder's files, with paths below it.
        let (all, branch) = status(&root, true).unwrap();
        assert_eq!(rels(&all, false), ["a.md", "new file.md"]);
        // Whatever `init.defaultBranch` says, but a name.
        assert!(!branch.is_empty());

        git(&root, &Action::Stage("a.md".into()).args()).unwrap();
        let all = status(&root, true).unwrap().0;
        assert_eq!(
            (rels(&all, true), rels(&all, false)),
            (vec!["a.md"], vec!["new file.md"])
        );

        // The two sides of a staged change, from the subfolder, as the compare shows them.
        let change = all.iter().find(|c| c.rel == "a.md").unwrap();
        assert_eq!(
            texts(&root, "a.md", true, change).unwrap(),
            ("one\n".into(), "two\n".into())
        );
        std::fs::write(root.join("a.md"), "three\n").unwrap();
        assert_eq!(
            texts(&root, "a.md", false, change).unwrap(),
            ("two\n".into(), "three\n".into())
        );
        std::fs::write(root.join("a.md"), "two\n").unwrap();

        git(&root, &Action::Unstage("a.md".into()).args()).unwrap();
        git(&root, &Action::Discard("a.md".into()).args()).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.md")).unwrap(), "one\n");
        assert_eq!(rels(&status(&root, true).unwrap().0, false), ["new file.md"]);

        git(&root, &Action::StageAll.args()).unwrap();
        git(&root, &Action::Commit("second".into()).args()).unwrap();
        assert!(status(&root, true).unwrap().0.is_empty());
        // Not a repository: the temp folder itself (a scratch folder with no `.git` above it is assumed).
        assert!(status(&std::env::temp_dir().join("no-such-dir-fastedit"), true).is_err());
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn only_filters_the_folder_brought_wait_for_trust() {
        assert!(filters_from_the_folder(b"local\tfilter.x.clean cat\n"));
        assert!(filters_from_the_folder(
            b"global\tfilter.lfs.clean git-lfs clean\nworktree\tfilter.y.clean cat\n"
        ));
        assert!(!filters_from_the_folder(
            b"global\tfilter.lfs.clean git-lfs clean\nsystem\tfilter.z.clean x\n"
        ));
        assert!(!filters_from_the_folder(b""));
    }

    #[test]
    fn a_name_with_a_wildcard_is_only_itself_and_filters_wait_for_trust() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("fastedit-git-literal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        sh(&root, &["init", "-q"]);
        for name in ["a.md", "*.md"] {
            std::fs::write(root.join(name), "one\n").unwrap();
        }
        sh(&root, &["add", "-A"]);
        sh(&root, &["commit", "-q", "-m", "first"]);
        for name in ["a.md", "*.md"] {
            std::fs::write(root.join(name), "two\n").unwrap();
        }
        // Discarding the file called `*.md` must leave `a.md` as it was edited.
        git(&root, &Action::Discard("*.md".into()).args()).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("*.md")).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(root.join("a.md")).unwrap(), "two\n");

        // A filter named in the repository's own config is not run by the status that starts by itself.
        sh(&root, &["config", "filter.x.clean", "cat"]);
        assert!(matches!(status(&root, false), Err(GitError::Untrusted)));
        assert!(status(&root, true).is_ok());
        // Nor one that an `include` of that config brings in.
        sh(&root, &["config", "--unset", "filter.x.clean"]);
        assert!(status(&root, false).is_ok());
        let extra = root.join(".git/extra.cfg");
        std::fs::write(&extra, "[filter \"y\"]\n\tclean = cat\n").unwrap();
        sh(&root, &["config", "include.path", extra.to_str().unwrap()]);
        assert!(matches!(status(&root, false), Err(GitError::Untrusted)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
