//! The project's file tree: opening, walking, and making, renaming and trashing what it lists.

use super::*;

pub(super) fn tree_clicked(app: &mut App, ui: &Main, rel: &str, is_dir: bool) {
    let Some(p) = &mut app.project else { return };
    if is_dir {
        p.toggle(rel);
        return refresh_tree(app, ui);
    }
    let path = p.root.join(rel);
    open_path(app, ui, &path);
}

/// The tree's walking keys; anything else is not the tree's.
pub(super) fn tree_step(key: &str) -> Option<TreeStep> {
    let c = key.chars().next()?;
    [
        (SlintKey::UpArrow, TreeStep::Up),
        (SlintKey::DownArrow, TreeStep::Down),
        (SlintKey::Home, TreeStep::First),
        (SlintKey::End, TreeStep::Last),
        (SlintKey::LeftArrow, TreeStep::Left),
        (SlintKey::RightArrow, TreeStep::Right),
    ]
    .into_iter()
    .find_map(|(k, step)| (char::from(k) == c).then_some(step))
}

pub(super) fn ask_rename(app: &mut App, ui: &Main, rel: &str) {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    // A name that is all extension (`.gitignore`) starts selected whole.
    let stem = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    app.renaming = rel.to_string();
    app.creating = 0;
    ui.set_naming_new(0);
    ui.set_rename_name(name.into());
    ui.set_rename_stem(i32::try_from(stem).unwrap_or(0));
    ui.set_rename_open(true);
}

/// Asks the name of a new file (or folder) for the tree row `rel`; `""` is the project folder itself.
pub(super) fn ask_new(app: &mut App, ui: &Main, rel: &str, folder: bool) {
    app.renaming = rel.to_string();
    app.creating = if folder { 2 } else { 1 };
    ui.set_naming_new(app.creating);
    if let Some(p) = &app.project {
        let mut dir = new_path(&p.root, rel, "");
        // At the top, the project folder's own name.
        if dir.is_empty() {
            dir = format!("{}/", p.root.file_name().unwrap_or_default().to_string_lossy());
        }
        ui.set_naming_in(dir.into());
    }
    ui.set_rename_name("".into());
    ui.set_rename_stem(0);
    ui.set_rename_open(true);
}

/// A name for one entry of a folder: nothing that would reach out of it.
fn check_name(name: &str) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

/// Where something new asked on the row `rel` goes: in that folder, or beside that file. Returns it below the root.
fn new_path(root: &Path, rel: &str, name: &str) -> String {
    let dir = if root.join(rel).is_dir() {
        rel
    } else {
        rel.rsplit_once('/').map_or("", |(dir, _)| dir)
    };
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Makes an empty file or folder, never over something else.
fn create_on_disk(root: &Path, new: &str, folder: bool) -> std::io::Result<()> {
    if folder {
        std::fs::create_dir(root.join(new))
    } else {
        std::fs::File::create_new(root.join(new)).map(drop)
    }
}

pub(super) fn create_row(app: &mut App, ui: &Main, name: &str) {
    let row = std::mem::take(&mut app.renaming);
    let folder = std::mem::take(&mut app.creating) == 2;
    let Some(p) = &app.project else { return };
    let root = p.root.clone();
    let new = new_path(&root, &row, name);
    let path = root.join(&new);
    // A tab for a file not written yet holds that name too.
    let result = check_name(name).and_then(|()| {
        if tabs_under(&app.tabs, &path).is_empty() {
            create_on_disk(&root, &new, folder)
        } else {
            Err(std::io::ErrorKind::AlreadyExists.into())
        }
    });
    if let Err(e) = result {
        let tr = ui.global::<Tr>();
        return notice(
            ui,
            match e.kind() {
                std::io::ErrorKind::AlreadyExists => tr.invoke_create_taken(name.into()),
                std::io::ErrorKind::InvalidInput => tr.invoke_create_bad_name(name.into()),
                _ => tr.invoke_create_failed(name.into(), e.to_string().into()),
            },
        );
    }
    if let Some(p) = &mut app.project {
        p.reveal(&new);
        if folder {
            p.add_folder(&new);
        } else {
            p.add_file(&new);
        }
    }
    if !folder {
        open_path(app, ui, &path);
    }
    refresh_tree(app, ui);
}

/// Renames `old` to `name` in the same folder, never over something else. Returns the new path below the root.
fn rename_on_disk(root: &Path, old: &str, name: &str) -> std::io::Result<String> {
    check_name(name)?;
    let new = match old.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{name}"),
        None => name.to_string(),
    };
    rename_new(&root.join(old), &root.join(&new))?;
    Ok(new)
}

/// A rename that fails when `to` exists, where `rename` would replace it without a word. One system call, so a file
/// another program (a sync) creates meanwhile is safe too.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // shortcut: a file system without the flag (some FUSE and network ones) is checked first, then renamed.
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        other => other.map_err(Into::into),
    }
}

/// The tabs whose file is `path` or below it.
/// shortcut: compared as written, so a tab opened through a symlinked folder does not follow; canonicalize before the
/// rename if that happens.
fn tabs_under(tabs: &Tabs, path: &Path) -> Vec<(u64, PathBuf)> {
    tabs.docs()
        .iter()
        .filter_map(|d| Some((d.id, d.path.clone().filter(|p| p.starts_with(path))?)))
        .collect()
}

pub(super) fn rename_row(app: &mut App, ui: &Main, name: &str) {
    let old = std::mem::take(&mut app.renaming);
    let Some(p) = &app.project else { return };
    let (root, shown) = (p.root.clone(), old.rsplit('/').next().unwrap_or(&old).to_string());
    if name == shown {
        return;
    }
    let tr = ui.global::<Tr>();
    let from = root.join(&old);
    let to = from.with_file_name(name);
    // A tab for a file not written yet holds that name too.
    let result = if tabs_under(&app.tabs, &to).is_empty() {
        rename_on_disk(&root, &old, name)
    } else {
        Err(std::io::ErrorKind::AlreadyExists.into())
    };
    let new = match result {
        Ok(new) => new,
        Err(e) => {
            return notice(
                ui,
                match e.kind() {
                    std::io::ErrorKind::AlreadyExists => tr.invoke_name_taken(name.into()),
                    std::io::ErrorKind::InvalidInput => tr.invoke_bad_name(name.into()),
                    _ => tr.invoke_rename_failed(shown.into(), e.to_string().into()),
                },
            );
        }
    };
    // Open tabs follow, or the next save would bring the old name back.
    for (id, path) in tabs_under(&app.tabs, &from) {
        let moved = match path.strip_prefix(&from) {
            Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
            _ => to.clone(),
        };
        if let Some(doc) = app.tabs.index_of(id).and_then(|i| app.tabs.doc_mut(i)) {
            doc.moved(&moved);
            app.disk_issues.remove(&id);
        }
    }
    if let Some(p) = &mut app.project {
        p.rename(&old, &new);
    }
    refresh(app, ui);
    update_disk_notice(app, ui);
}

pub(super) fn ask_delete(app: &mut App, ui: &Main, rel: &str) {
    let Some(p) = &app.project else { return };
    let folder = p.root.join(rel).is_dir();
    let tr = ui.global::<Tr>();
    app.pending = Pending::Trash(rel.to_string());
    ui.set_confirm_title(tr.invoke_trash_question(rel.rsplit('/').next().unwrap_or(rel).into()));
    ui.set_confirm_body(if folder {
        tr.invoke_trash_folder_body()
    } else {
        tr.invoke_trash_file_body()
    });
    ui.set_confirm_discard("".into());
    ui.set_confirm_save(tr.invoke_trash());
    ui.set_confirm_kind(4);
}

/// Moves the row to the Trash on a thread (a slow mount or a silent portal must not freeze the window); the tabs and
/// the tree change when `Event::Trashed` comes back.
pub(super) fn trash_row(app: &mut App, weak: &slint::Weak<Main>, rel: &str) {
    let Some(p) = &app.project else { return };
    let (path, rel, weak) = (p.root.join(rel), rel.to_string(), weak.clone());
    std::thread::spawn(move || {
        let result = system::trash(&path);
        post(&weak, Event::Trashed { path, rel, result });
    });
}

/// A failed `gio trash` for a path that is no longer there is not a failure: the same row was asked twice, or another
/// program removed it first.
fn gone_is_done(path: &Path, result: Result<(), String>) -> Result<(), String> {
    result.or_else(|why| {
        if path.symlink_metadata().is_err() {
            Ok(())
        } else {
            Err(why)
        }
    })
}

/// The Trash answered for `rel`: on success its tabs close (those without unsaved changes) and the row goes.
pub(super) fn trashed(app: &mut App, ui: &Main, path: &Path, rel: &str, result: Result<(), String>) {
    if let Err(why) = gone_is_done(path, result) {
        let name = file_name(path).into();
        return notice(ui, ui.global::<Tr>().invoke_trash_failed(name, why.into()));
    }
    remember_scroll(app, ui);
    app.tabs.close_clean_under(path);
    if let Some(p) = &mut app.project {
        p.remove(rel);
    }
    refresh_tree(app, ui);
    arrive(app, ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_trash_of_a_path_that_is_gone_counts_as_done() {
        let here = std::env::current_exe().unwrap();
        let missing = here.with_file_name("fastedit-no-such-file");
        assert_eq!(gone_is_done(&missing, Err("gone".into())), Ok(()));
        assert_eq!(gone_is_done(&here, Err("busy".into())), Err("busy".into()));
        assert_eq!(gone_is_done(&here, Ok(())), Ok(()));
    }

    #[test]
    fn a_rename_never_overwrites_or_leaves_the_folder() {
        let d = std::env::temp_dir().join(format!("fastedit-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/a.md"), "a").unwrap();
        std::fs::write(d.join("docs/b.md"), "b").unwrap();
        for bad in ["", ".", "..", "../c.md"] {
            assert!(rename_on_disk(&d, "docs/a.md", bad).is_err(), "{bad}");
        }
        assert!(rename_on_disk(&d, "docs/a.md", "b.md").is_err());
        assert_eq!(std::fs::read_to_string(d.join("docs/b.md")).unwrap(), "b");
        assert_eq!(rename_on_disk(&d, "docs/a.md", "c.md").unwrap(), "docs/c.md");
        assert!(d.join("docs/c.md").is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn something_new_never_overwrites_or_leaves_the_folder() {
        let d = std::env::temp_dir().join(format!("fastedit-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/a.md"), "a").unwrap();
        assert_eq!(new_path(&d, "docs", "b.md"), "docs/b.md");
        assert_eq!(new_path(&d, "docs/a.md", "b.md"), "docs/b.md");
        assert_eq!(new_path(&d, "", "b.md"), "b.md");
        for bad in ["", ".", "..", "../c.md"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(create_on_disk(&d, "docs/a.md", false).is_err());
        assert!(create_on_disk(&d, "docs", true).is_err());
        assert_eq!(std::fs::read_to_string(d.join("docs/a.md")).unwrap(), "a");
        create_on_disk(&d, "docs/b.md", false).unwrap();
        create_on_disk(&d, "docs/sub", true).unwrap();
        assert!(d.join("docs/b.md").is_file() && d.join("docs/sub").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
