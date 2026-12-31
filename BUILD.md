# Build

## How it is built

- **Rust + Slint** with the winit backend and the **software renderer** (no GPU/GL context, which is where most of the memory of a toolkit app goes).
- **`crates/core`** has the editor with no UI code (text, caret and undo, soft wrap, syntax highlighting with [syntect](https://github.com/trishume/syntect), files and tabs, the project tree and quick-open ranking, settings), so it is tested without a window and a CLI could reuse it; **`crates/app`** is the Slint UI and `main.rs`.
- **The text is drawn, not a text widget.** Slint lays out the whole text of a `TextInput` on every edit, which is far too slow for a long file, so the editor draws only the rows in view and handles keys and mouse itself (see [`AGENTS.md`](AGENTS.md)).
- **No async runtime.** Work (scanning a folder, the file dialogs) runs in threads and is handed to the UI thread with `slint::invoke_from_event_loop`.

More detail for contributors is in [`AGENTS.md`](AGENTS.md).

## First build

Install a Rust toolchain and the libraries it links.

Debian/Ubuntu/Mint:

```bash
sudo apt install libfontconfig-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libxcb1-dev rustup
rustup default stable
```

## How to run

```bash
cargo run --profile fast         # quick iteration build (no LTO)
cargo build --release            # thin LTO
cargo test
```

## From a release (Flatpak bundle)

Download `FastEdit-<version>-x86_64.flatpak` from the [Releases](https://github.com/evandro777/FastEdit/releases) page, then:

```bash
flatpak install --user ./FastEdit-<version>-x86_64.flatpak
flatpak run io.github.evandro777.FastEdit
```

For automatic updates use the Flatpak remote described in the [README](README.md#install) instead.

## Build the Flatpak yourself

App id: `io.github.evandro777.FastEdit`.

```bash
sudo apt install flatpak-builder
flatpak install --user flathub org.freedesktop.Sdk//26.08 org.freedesktop.Sdk.Extension.rust-stable//26.08
flatpak/build.sh --devel      # installs io.github.evandro777.FastEdit.Devel next to a release
flatpak run io.github.evandro777.FastEdit.Devel
```

`flatpak/build.sh` without `--devel` builds the real id; `--bundle` also writes `flatpak/fastedit.flatpak`. Crates are vendored
into `flatpak/vendor` (git-ignored) because the sandboxed build has no network, and the build tree goes to
`~/.cache/fastedit-flatpak` (set `FASTEDIT_FLATPAK_CACHE` to move it), so it stays out of the repository. The sandbox only gets the
sockets and the home folder listed in `finish-args` of the manifest (an editor has to read and write the person's projects). Settings live in `~/.var/app/io.github.evandro777.FastEdit/data/FastEdit/`.

How the signed remote is built on GitHub, and how to make its key: [`docs/FLATPAK-SIGNING.md`](docs/FLATPAK-SIGNING.md).

## Build the AppImage yourself

```bash
appimage/build.sh             # needs appimagetool on PATH; writes FastEdit-<version>-x86_64.AppImage (+ .zsync)
```

## Settings and data

`$XDG_DATA_HOME/FastEdit/settings.toml` (defaults to `~/.local/share/FastEdit`; in the Flatpak under `~/.var/app/<app-id>/data/`):

The options, their defaults and their limits are documented on `Settings` in [`crates/core/src/settings.rs`](crates/core/src/settings.rs). Choices made in the app are saved as they change; the window size, position and maximized state are saved when the app exits (the position is ignored on Wayland).

The text is shown in the desktop's monospace font (`fc-match monospace`).

## Running with a folder or files

```bash
fastedit                  # an empty file
fastedit notes.md a.rs    # open these files in tabs
fastedit ~/notes          # that folder as a project
fastedit ~/notes/todo.md  # open a file
```

On standalone X11, an open project window takes requests for its folder and files. A folderless window can take the remaining requests from its current workspace, or from any workspace when the window manager provides no workspace information.

On native Wayland, a file launch can reuse a folderless window on the same display, even across workspaces. FastEdit first looks for a window that already has the file open. When the launcher provides an activation token, the compositor decides whether to bring the selected window forward. On Cinnamon with XWayland, reuse for new files and blank tabs prefers the current workspace. One window per project holds the lock to restore and save the shared tab session.

The windows find each other through sockets in `$XDG_RUNTIME_DIR` (in the Flatpak, in `$XDG_RUNTIME_DIR/app/<app-id>/`): `fastedit-<hash of the folder>.sock` for a project, `fastedit-x<window id>.sock` (X11) or `fastedit-w<unique number>.sock` (Wayland) for a window without a folder.
