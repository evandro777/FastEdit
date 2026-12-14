//! Open files: reading one without surprises and writing it back without damaging anything, and the list of tabs.
//! A file is never changed except by a save the person asked for. A save writes a temporary file next to the target and
//! renames it over, so a crash cannot leave half a file; it keeps the permissions, follows a symlink to the real file,
//! and writes back the byte order mark and the line endings the file had (unless an `.editorconfig` sets
//! `end_of_line`). A file with a second name (hard link), another owner or group, an ACL or `user.*` attributes, or in
//! a folder that takes no new files is written in place instead, which a crash can cut short. If the file changed on disk after it was read, the save stops and says so instead of overwriting.
use std::{
    fs,
    hash::{DefaultHasher, Hasher},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::{
    buffer::normalize,
    editor::{Editor, MarkdownEditing, is_markdown_name, new_editor},
    editorconfig::{Style, style_for},
    files::backup_path,
    lint::Problem,
    settings::DEFAULT_FILE_MB,
    syntax::{self, Syntax},
};
use code_edit::format::{Lang, ProblemKind};

/// The search in all files and the link completion skip bigger files: they read on every key, so the preference
/// for opening does not apply to them.
pub const SEARCH_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    TooBig,
    /// Not a regular file.
    NotText,
    Io(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskVersion {
    device: u64,
    inode: u64,
    bytes: u64,
    regular: bool,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&fs::Metadata> for DiskVersion {
    fn from(meta: &fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            regular: meta.is_file(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

impl DiskVersion {
    pub fn check_reload(self, limit: u64, tail: Option<u64>) -> Result<(), OpenError> {
        if !self.regular {
            Err(OpenError::NotText)
        } else if tail.is_none() && self.bytes > limit {
            Err(OpenError::TooBig)
        } else {
            Ok(())
        }
    }

    fn differs_only_in_ctime(self, old: Self) -> bool {
        self.changed != old.changed
            && Self {
                changed: old.changed,
                ..self
            } == old
    }
}

fn disk_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

pub fn disk_version(path: &Path) -> std::io::Result<Option<DiskVersion>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(DiskVersion::from(&meta))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveError {
    /// An untitled text: ask for a name first.
    NoPath,
    /// The file on disk is not the one that was opened.
    Changed,
    /// The file may not be written; renaming a new one over it would ignore that.
    ReadOnly,
    Io(String),
    /// A write into the file itself failed and may have left it incomplete: why, and where the whole new text is.
    Kept(String, PathBuf),
    /// The file's encoding has no byte for this character.
    Unencodable(char),
}

/// How the file's bytes spell its text, so a save writes it back the same way.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, serde::Serialize, serde::Deserialize)]
enum Encoding {
    #[default]
    Utf8,
    Cp1252,
    /// Always with a byte order mark: without one it cannot be told from binary.
    Utf16Le,
    Utf16Be,
}

/// Windows-1252 bytes 0x80 to 0x9F; every other byte is the character of the same number. The five bytes it does not
/// define stand for the control character of that number, so any file is written back byte for byte.
#[rustfmt::skip]
const CP1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// Never fails: what is not UTF-16 or UTF-8 is read as Windows-1252. The flag is false for a broken UTF-16 file,
/// whose text could not be written back.
fn decode(bytes: Vec<u8>) -> (String, Encoding, bool) {
    let latin = |b: u8| match b {
        0x80..=0x9f => CP1252[usize::from(b - 0x80)],
        _ => char::from(b),
    };
    let utf16 = match bytes.get(..2) {
        Some([0xff, 0xfe]) => Some((Encoding::Utf16Le, u16::from_le_bytes as fn([u8; 2]) -> u16)),
        Some([0xfe, 0xff]) => Some((Encoding::Utf16Be, u16::from_be_bytes as fn([u8; 2]) -> u16)),
        _ => None,
    };
    if let Some((encoding, unit)) = utf16 {
        let (pairs, rest) = bytes[2..].as_chunks::<2>();
        let text: Result<String, _> = char::decode_utf16(pairs.iter().map(|&p| unit(p))).collect();
        return match text {
            Ok(text) if rest.is_empty() => (text, encoding, true),
            _ => (bytes.into_iter().map(latin).collect(), Encoding::Cp1252, false),
        };
    }
    match String::from_utf8(bytes) {
        Ok(text) => (text, Encoding::Utf8, true),
        Err(e) => (e.into_bytes().into_iter().map(latin).collect(), Encoding::Cp1252, true),
    }
}

/// What a file's bytes say: the text without its byte order mark, and how to write it back.
struct Contents {
    text: String,
    encoding: Encoding,
    /// A UTF-8 byte order mark.
    bom: bool,
    crlf: bool,
    lone_cr: bool,
    mixed_eol: bool,
    /// A binary, or text that could not be written back: only shown.
    read_only: bool,
    /// Read as Windows-1252, yet parts of it are UTF-8: converting would encode those twice.
    part_utf8: bool,
}

fn contents(bytes: Vec<u8>) -> Contents {
    // shortcut: a real Windows-1252 file with such a pair (`É` then a no-break space) is not offered the conversion
    // either; count valid against invalid sequences if that comes up.
    let part_utf8 = !bytes.starts_with(&[0xff, 0xfe])
        && !bytes.starts_with(&[0xfe, 0xff])
        && std::str::from_utf8(&bytes).is_err()
        && bytes.utf8_chunks().any(|chunk| !chunk.valid().is_ascii());
    let (mut text, encoding, whole) = decode(bytes);
    let bom = encoding == Encoding::Utf8 && text.starts_with('\u{feff}');
    if bom {
        text.remove(0);
    }
    let (crlfs, lines) = (text.matches("\r\n").count(), text.matches('\n').count());
    Contents {
        // What most lines have: one stray CRLF must not turn the whole file into CRLF.
        crlf: crlfs * 2 > lines,
        mixed_eol: crlfs > 0 && crlfs < lines,
        lone_cr: text.match_indices('\r').any(|(i, _)| !text[i + 1..].starts_with('\n')),
        read_only: !whole || text.contains('\0'),
        text,
        encoding,
        bom,
        part_utf8,
    }
}

/// The text of a file as opening it would show it, for the search in all files. None for what is not text to search:
/// not a regular file (a pipe would never end), too big, binary or broken.
pub fn read_text(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > SEARCH_BYTES {
        return None;
    }
    let file = contents(fs::read(path).ok()?);
    (!file.read_only).then_some(file.text)
}

/// Bytes read as `read_text` reads a file (UTF-16, UTF-8, else Windows-1252); None for binary or broken text.
pub fn decode_text(bytes: Vec<u8>) -> Option<String> {
    let file = contents(bytes);
    (!file.read_only).then_some(file.text)
}

/// The metadata of a file that may be read: a pipe or a device reports size 0 and may never end, and reading it would
/// freeze the window.
fn regular(path: &Path) -> Result<fs::Metadata, OpenError> {
    let meta = fs::metadata(path).map_err(|e| OpenError::Io(e.to_string()))?;
    if meta.is_file() {
        Ok(meta)
    } else {
        Err(OpenError::NotText)
    }
}

/// At most the last `max` bytes of a file of `len`, starting at a line (or at least a whole character) so `decode`
/// still sees the file's encoding.
fn read_tail(mut file: &fs::File, len: u64, max: u64) -> std::io::Result<Vec<u8>> {
    let mut bom = [0; 2];
    let utf16 = file.read_exact(&mut bom).is_ok() && matches!(bom, [0xff, 0xfe] | [0xfe, 0xff]);
    let mut start = len.saturating_sub(max);
    if utf16 {
        // On a unit, after the mark (which is put back below).
        start = (start + start % 2).max(2);
    } else if len <= max {
        start = 0;
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    // `take`: a log may be growing while it is read.
    file.take(max).read_to_end(&mut bytes)?;
    let cut_into = start > if utf16 { 2 } else { 0 };
    if utf16 {
        let big = bom[0] == 0xfe;
        let newline: [u8; 2] = if big { [0, b'\n'] } else { [b'\n', 0] };
        bytes.truncate(bytes.len() & !1);
        if cut_into {
            let skip = match bytes.as_chunks::<2>().0.iter().position(|unit| *unit == newline) {
                Some(i) if (i + 1) * 2 < bytes.len() => (i + 1) * 2,
                // One long line: only not the second half of a surrogate pair.
                _ => match bytes.get(usize::from(!big)) {
                    Some(0xdc..=0xdf) => 2,
                    _ => 0,
                },
            };
            bytes.drain(..skip);
        }
        bytes.splice(0..0, bom);
        return Ok(bytes);
    }
    if cut_into {
        let skip = match bytes.iter().position(|&b| b == b'\n') {
            Some(i) if i + 1 < bytes.len() => i + 1,
            _ => bytes.iter().take(3).take_while(|&&b| b & 0xc0 == 0x80).count(),
        };
        bytes.drain(..skip);
    }
    // A character still being written would make all of it read as Windows-1252.
    if let Err(e) = std::str::from_utf8(&bytes)
        && e.error_len().is_none()
    {
        bytes.truncate(e.valid_up_to());
    }
    Ok(bytes)
}

pub struct Reload {
    version: DiskVersion,
    bytes: Vec<u8>,
}

impl Reload {
    /// None means the path changed again while it was being read.
    pub fn read(path: &Path, expected: DiskVersion, limit: u64, tail: Option<u64>) -> Result<Option<Self>, OpenError> {
        let io = |e: std::io::Error| OpenError::Io(e.to_string());
        expected.check_reload(limit, tail)?;
        let meta = regular(path)?;
        if DiskVersion::from(&meta) != expected {
            return Ok(None);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(path)
            .map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if !meta.is_file() || DiskVersion::from(&meta) != expected {
            return Ok(None);
        }
        let bytes = if let Some(tail) = tail {
            read_tail(&file, meta.len(), tail).map_err(io)?
        } else {
            let mut bytes = Vec::new();
            (&file)
                .take(limit.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(io)?;
            if bytes.len() as u64 > limit {
                return Err(OpenError::TooBig);
            }
            bytes
        };
        Ok((DiskVersion::from(&file.metadata().map_err(io)?) == expected
            && disk_version(path).map_err(io)? == Some(expected))
        .then_some(Self {
            version: expected,
            bytes,
        }))
    }
}

fn encode(text: &str, encoding: Encoding) -> Result<Vec<u8>, SaveError> {
    let utf16 = |unit: fn(u16) -> [u8; 2]| {
        std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(unit)
            .collect()
    };
    Ok(match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf16Le => utf16(u16::to_le_bytes),
        Encoding::Utf16Be => utf16(u16::to_be_bytes),
        Encoding::Cp1252 => text
            .chars()
            .map(|c| match u8::try_from(c) {
                Ok(b) if !(0x80..=0x9f).contains(&b) => Ok(b),
                _ => (0x80..=0x9f)
                    .zip(CP1252)
                    .find_map(|(b, known)| (known == c).then_some(b))
                    .ok_or(SaveError::Unencodable(c)),
            })
            .collect::<Result<_, _>>()?,
    })
}

/// Whether the file has an ACL (named users' access) or tags of the person's own, which a new file would not. Not
/// `security.*`: SELinux labels every file.
fn has_attributes(path: &Path) -> bool {
    let mut names = [0u8; 4096];
    match rustix::fs::listxattr(path, &mut names[..]) {
        Ok(len) => names[..len]
            .split(|&b| b == 0)
            .any(|n| n == b"system.posix_acl_access" || n.starts_with(b"user.")),
        // More names than fit are taken to matter; any other error means the file system has none.
        Err(e) => e == rustix::io::Errno::RANGE,
    }
}

/// Writes into the file itself, so it stays the same file. Cut after writing, not emptied before.
/// shortcut: a crash or a full disk here can leave it half written; used only where a rename would do worse.
fn overwrite(path: &Path, bytes: &[u8]) -> std::io::Result<Option<DiskVersion>> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("expected a regular file"));
    }
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()?;
    Ok(file.metadata().ok().as_ref().map(DiskVersion::from))
}

/// What a save needs besides the text, so a recovered text is written back as its file was.
#[derive(Default, Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Format {
    name: String,
    crlf: bool,
    bom: bool,
    encoding: Encoding,
    /// Not written, but it forbids a conversion.
    part_utf8: bool,
    /// `disk_hash` of the file the text was typed over, so a recovery can tell the file changed since. Signed because
    /// TOML has no bigger integer.
    base: Option<i64>,
}

/// What `Doc::take_recovered` did with a crash's text.
#[derive(Debug, PartialEq, Eq)]
pub enum Recovered {
    Taken,
    /// The tab already has that text and format: nothing was lost.
    Same,
    /// This tab cannot hold it (read-only, or it already holds another crash's text).
    Refused,
}

/// Which kinds of file a save formats.
#[derive(Default, Clone, Copy)]
pub struct AutoFormat {
    pub markdown: bool,
    pub json: bool,
    pub xml: bool,
}

/// A compare on a tab: the old text (the left side) against the tab's own text. `key` names the pair, so asking again
/// for the same pair brings the tab forward. `rev` is the revision of the text the rows are for.
pub struct Compare {
    pub key: String,
    pub left_title: String,
    /// The name of the old text's file, which picks its grammar.
    pub left_name: String,
    /// With every line ending as `\n`, so the old editor's rows are exactly the diff's lines.
    pub old: String,
    pub diff: crate::compare::Diff,
    pub rev: u64,
    /// Counts the times a compare was put on this tab, so a window showing the old text knows it is another one.
    pub generation: u64,
}

pub struct Doc {
    pub editor: Editor,
    pub path: Option<PathBuf>,
    /// For a recovered text: the file it was, which it is deliberately not tied to.
    pub recovered_from: Option<PathBuf>,
    /// The text came back from a crash into this file's own tab: the window says so until it is saved, reloaded or
    /// dismissed.
    pub recovered: bool,
    /// The version the file had when it was read or last written.
    pub disk_version: Option<DiskVersion>,
    // Distinguishes a ctime-only metadata change (chmod, unlinking a hard link) from a write with restored mtime.
    disk_hash: Option<u64>,
    /// The version on disk that `save` last warned about (inner None: the file was gone). Saving again replaces that
    /// version only; a newer one is warned about again.
    warned: Option<Option<DiskVersion>>,
    crlf: bool,
    /// A UTF-8 byte order mark.
    bom: bool,
    encoding: Encoding,
    /// The file has a `\r` without a `\n` after it. The editor only keeps LF and CRLF, so a save will rewrite it:
    /// the window warns until then.
    pub lone_cr: bool,
    /// The file has both LF and CRLF, and a save writes only one: the window warns until then.
    pub mixed_eol: bool,
    /// See `Contents::part_utf8`: no conversion is offered, and the window says why.
    pub part_utf8: bool,
    /// Only the end of a file too big to open, cut to this many bytes: read-only, because a save would lose the rest.
    pub partial: Option<u64>,
    /// Where the view was scrolled to, so a tab comes back as it was left.
    pub scroll: f32,
    pub preview_scroll: f32,
    /// Showing the rendered Markdown instead of the text. Per tab, not saved.
    pub view: bool,
    /// Spell check is off for this tab until it is closed. Per tab, not saved.
    pub spell_off: bool,
    /// A git diff shown as a read-only text: its tab name. It has no path, so it is never saved, recovered or kept
    /// in the session.
    pub diff: Option<String>,
    /// The old text this tab is compared with, shown at the left of the editor while `compare_shown`.
    pub compare: Option<Compare>,
    pub compare_shown: bool,
    /// Cannot be closed by itself until unpinned. Set it through `Tabs::set_pinned`: pinned tabs come first.
    pub pinned: bool,
    /// The offer to convert to UTF-8 was dismissed.
    pub noted: bool,
    /// Preferences: what a save formats.
    pub auto_format: AutoFormat,
    /// What the last `relint` found, and the revision and indent it was found with. The ranges are only good for that
    /// revision.
    pub problems: Vec<Problem>,
    pub linted: Option<(u64, usize)>,
    /// The words no dictionary has, found at revision `spelled`.
    pub spelling: Vec<Problem>,
    pub spelled: Option<u64>,
    /// The check on its way: its revision, and the flag that tells its thread to give up.
    pub spell_asked: Option<(u64, Arc<AtomicBool>)>,
    /// The parser's message for the `lint::SYNTAX` problem.
    pub syntax_error: String,
    /// What `.editorconfig` said when last read.
    pub rules: Style,
    /// Picked by hand and not the default: kept over `.editorconfig` and the rest.
    pub own_indent: bool,
    pub own_eol: bool,
    /// Names this document for as long as the window lives, even when the tabs around it move or close, so an answer
    /// to a dialog that was open meanwhile still reaches the right one.
    pub id: u64,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Where a default comes from. The numbers are what the window reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Preferences = 0,
    EditorConfig = 1,
    /// Neither: the file's own way, or LF.
    Default = 2,
}

pub struct IndentDefault {
    pub tabs: bool,
    pub tabs_from: Source,
    pub width: usize,
    pub width_from: Source,
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

impl Doc {
    /// A new text. It is Markdown until it is saved under another name.
    pub fn untitled(cols: usize) -> Self {
        let mut editor = new_editor("", cols);
        editor.set_name("untitled.md");
        Self {
            editor,
            path: None,
            recovered_from: None,
            recovered: false,
            disk_version: None,
            disk_hash: None,
            warned: None,
            crlf: false,
            bom: false,
            encoding: Encoding::Utf8,
            lone_cr: false,
            mixed_eol: false,
            part_utf8: false,
            partial: None,
            scroll: 0.0,
            preview_scroll: 0.0,
            view: false,
            spell_off: false,
            diff: None,
            compare: None,
            compare_shown: false,
            pinned: false,
            noted: false,
            auto_format: AutoFormat::default(),
            problems: Vec::new(),
            linted: None,
            spelling: Vec::new(),
            spelled: None,
            spell_asked: None,
            syntax_error: String::new(),
            rules: Style::default(),
            own_indent: false,
            own_eol: false,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// An empty text for a file that does not exist yet (`fastedit new.md`); the first save creates it.
    pub fn new_file(path: &Path, cols: usize) -> Self {
        let mut doc = Self::untitled(cols);
        doc.editor.set_name(&file_name(path));
        doc.path = Some(path.to_path_buf());
        let style = style_for(path);
        doc.crlf = style.crlf.unwrap_or(false);
        doc.indent_as(&style);
        doc
    }

    /// Reads the text as the kind of file `like` names, whatever its own name says. Not saved: opening or Save As goes
    /// by the name again.
    pub fn set_type(&mut self, like: &str) {
        self.editor.set_name(like);
        self.own_indent = false;
        self.own_eol = false;
        if let Some(path) = self.origin().map(Path::to_path_buf) {
            self.indent_as(&style_for(&path));
        }
        self.view &= self.is_markdown();
        // Markdown problems are of the old type, and the text did not change to say so.
        self.problems.clear();
        self.linted = None;
        self.forget_spelling();
    }

    pub fn format(&self) -> Format {
        Format {
            name: self.editor.name().to_string(),
            crlf: self.next_crlf(),
            bom: self.bom,
            encoding: self.encoding,
            part_utf8: self.part_utf8,
            base: self.disk_hash.map(|h| h as i64),
        }
    }

    /// The file this text is, or was before a recovery: what rules go by. Saving goes by `path` only.
    fn origin(&self) -> Option<&Path> {
        self.path.as_deref().or(self.recovered_from.as_deref())
    }

    /// An unsaved text brought back: a new tab, modified, that saves in `format`.
    pub fn recovered(text: &str, format: &Format, from: Option<PathBuf>, cols: usize) -> Self {
        let mut doc = Self::untitled(cols);
        // A copy with no `format` still has the file's name.
        let name = Some(format.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| from.as_deref().map(file_name));
        if let Some(name) = name {
            doc.editor.set_name(&name);
        }
        doc.editor.load(text);
        doc.editor.buf.mark_modified();
        (doc.crlf, doc.bom, doc.encoding) = (format.crlf, format.bom, format.encoding);
        doc.part_utf8 = format.part_utf8;
        // Its own copies must say the same, should this window crash too.
        doc.disk_hash = format.base.map(|h| h as u64);
        if let Some(path) = &from {
            doc.indent_as(&style_for(path));
        }
        doc.recovered_from = from;
        doc
    }

    /// Puts a crash's text into this tab of the same file, as an edit (Ctrl+Z brings the disk text back), saving in
    /// `format`. Anything but `Taken` changes nothing. When the file is not the one the text was typed over, the first
    /// save says it changed on disk.
    pub fn take_recovered(&mut self, text: &str, format: &Format) -> Recovered {
        if self.editor.buf.read_only || self.partial.is_some() {
            return Recovered::Refused;
        }
        if text == self.editor.buf.text()
            && (format.crlf, format.bom, format.encoding) == (self.next_crlf(), self.bom, self.encoding)
        {
            return Recovered::Same;
        }
        if self.recovered {
            return Recovered::Refused;
        }
        // A copy that does not say (made by an older version) is taken as changed: a needless warning loses nothing.
        let base = format.base.map(|h| h as u64);
        if base.is_none() || base != self.disk_hash {
            self.disk_version = None;
            self.disk_hash = base;
        }
        self.editor.replace_all_text(text);
        self.editor.buf.mark_modified();
        (self.crlf, self.bom, self.encoding) = (format.crlf, format.bom, format.encoding);
        self.part_utf8 = format.part_utf8;
        self.recovered = true;
        Recovered::Taken
    }

    /// The name the Save dialog starts with.
    pub fn save_name(&self) -> String {
        match self.path {
            Some(_) => self.title(),
            None => self.editor.name().to_string(),
        }
    }

    /// What `.editorconfig` says about Tab. Call it after `set_name`, which goes back to the file kind's own way.
    fn indent_as(&mut self, style: &Style) {
        self.rules = style.clone();
        if !self.own_indent {
            self.editor.buf.tabs = style.tabs.or(self.editor.buf.tabs);
            self.editor.set_indent(style.indent_size, style.tab_width);
        }
    }

    /// Reads the rules again, after `.editorconfig` was turned on or off. A text with no file keeps what it has.
    pub fn restyle(&mut self) {
        if let Some(path) = self.origin().map(Path::to_path_buf) {
            if !self.own_indent {
                self.editor.reset_indent();
            }
            self.indent_as(&style_for(&path));
        }
    }

    /// What the indent is without a pick by hand, and where each half comes from.
    pub fn indent_default(&self) -> IndentDefault {
        let buf = &self.editor.buf;
        // Without a rule: the file kind's way, else what the text already does, else the Preference.
        let own_way = self.editor.kind_needs_tabs().then_some(true).or(buf.text_uses_tabs());
        let (tabs, tabs_from) = match self.rules.tabs {
            Some(tabs) => (tabs, Source::EditorConfig),
            None => match own_way {
                Some(tabs) if tabs != buf.default_tabs => (tabs, Source::Default),
                _ => (buf.default_tabs, Source::Preferences),
            },
        };
        let ruled = if tabs {
            self.rules.tab_width.or(self.rules.indent_size)
        } else {
            self.rules.indent_size.or(self.rules.tab_width)
        };
        IndentDefault {
            tabs,
            tabs_from,
            width: ruled.unwrap_or(buf.preferred_tab()),
            width_from: ruled.map_or(Source::Preferences, |_| Source::EditorConfig),
        }
    }

    pub fn indent_is_manual(&self) -> bool {
        let default = self.indent_default();
        self.own_indent && self.editor.buf.shown_indent() != (default.tabs, default.width)
    }

    /// The line ending without a pick by hand (CRLF or not), and where it comes from.
    pub fn eol_default(&self) -> (bool, Source) {
        // No Preference for it: LF, as Linux writes. A CRLF file still keeps its own until picked otherwise.
        match self.rules.crlf {
            Some(crlf) => (crlf, Source::EditorConfig),
            None => (false, Source::Default),
        }
    }

    /// The line ending the next save writes.
    fn next_crlf(&self) -> bool {
        match self.rules.crlf {
            Some(crlf) if !self.own_eol => crlf,
            _ => self.crlf,
        }
    }

    /// A pick from the status bar, for this text only. Picking the default again goes back to following it.
    /// shortcut: not remembered, and a file-type change or Save As goes back to the defaults.
    pub fn set_indent_by_hand(&mut self, tabs: Option<bool>, width: Option<usize>) {
        self.own_indent = true;
        // The kind of indent stays what it is when only the width is picked.
        self.editor.buf.tabs = Some(tabs.unwrap_or_else(|| self.editor.buf.uses_tabs()));
        if width.is_some() {
            self.editor.set_indent(width, width);
        }
        if !self.indent_is_manual() {
            self.own_indent = false;
            self.editor.reset_indent();
            self.restyle();
        }
    }

    /// A document that looks opened from `/demo/<name>` but never touched the disk, for the canned data of the
    /// snapshot script. Debug builds only, like the fixtures.
    #[cfg(debug_assertions)]
    pub fn demo(name: &str, text: &str, cols: usize) -> Self {
        let mut doc = Self::untitled(cols);
        doc.editor.load(text);
        doc.editor.set_name(name);
        doc.path = Some(Path::new("/demo/garden").join(name));
        doc
    }

    #[cfg(test)]
    fn open(path: &Path, cols: usize) -> Result<Self, OpenError> {
        Self::open_within(path, cols, u64::MAX)
    }

    /// `max`: bigger files are refused (the whole text is kept in memory); `open_tail` shows the end of one.
    pub fn open_within(path: &Path, cols: usize, max: u64) -> Result<Self, OpenError> {
        let meta = regular(path)?;
        if meta.len() > max {
            return Err(OpenError::TooBig);
        }
        let bytes = fs::read(path).map_err(|e| OpenError::Io(e.to_string()))?;
        Ok(Self::from_bytes(path, &meta, bytes, cols))
    }

    /// The last `max` bytes of a file, read-only.
    pub fn open_tail(path: &Path, cols: usize, max: u64) -> Result<Self, OpenError> {
        let meta = regular(path)?;
        let bytes = fs::File::open(path)
            .and_then(|file| read_tail(&file, meta.len(), max))
            .map_err(|e| OpenError::Io(e.to_string()))?;
        let mut doc = Self::from_bytes(path, &meta, bytes, cols);
        doc.partial = Some(max);
        doc.disk_hash = None;
        doc.editor.buf.read_only = true;
        Ok(doc)
    }

    fn from_bytes(path: &Path, meta: &fs::Metadata, bytes: Vec<u8>, cols: usize) -> Self {
        let hash = disk_hash(&bytes);
        let file = contents(bytes);
        let mut editor = new_editor(&file.text, cols);
        editor.set_name(&file_name(path));
        editor.buf.read_only = file.read_only;
        let mut doc = Self {
            editor,
            path: Some(path.to_path_buf()),
            disk_version: Some(DiskVersion::from(meta)),
            disk_hash: Some(hash),
            crlf: file.crlf,
            bom: file.bom,
            encoding: file.encoding,
            lone_cr: file.lone_cr,
            mixed_eol: file.mixed_eol,
            part_utf8: file.part_utf8,
            ..Self::untitled(cols)
        };
        // The line endings are not taken from it here: the file keeps its own until it is saved.
        doc.indent_as(&style_for(path));
        doc
    }

    /// The spelling marks, none once the text has changed under them.
    pub fn spelling_now(&self) -> &[Problem] {
        if self.spelled == Some(self.editor.buf.revision()) {
            &self.spelling
        } else {
            &[]
        }
    }

    /// Drops the marks and any check on its way: the file type, a dictionary or a word list changed.
    pub fn forget_spelling(&mut self) {
        if let Some((_, cancel)) = self.spell_asked.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.spelling = Vec::new();
        self.spelled = None;
    }

    /// What `problems` must have been found with to still be true.
    pub fn lint_key(&self) -> (u64, usize) {
        (self.editor.buf.revision(), self.editor.indent())
    }

    /// The data format this text is checked as, if any. By the name it is read as, so a picked type counts.
    pub fn syntax(&self) -> Option<Syntax> {
        match self.editor.format_lang() {
            Some(Lang::Json) => Some(Syntax::Json),
            Some(Lang::Xml) => Some(Syntax::Xml),
            None => Syntax::of_name(self.editor.name()),
        }
    }

    /// `missing` says whether a link target names no file; each such link is a problem of rule 0. A text of a data
    /// format gets its parser's first error instead.
    pub fn relint(&mut self, missing: impl Fn(&str) -> bool) {
        if let Some(syntax) = self.syntax() {
            self.problems = self.syntax_problem(syntax).into_iter().collect();
            self.linted = Some(self.lint_key());
            return;
        }
        let text = self.editor.buf.text();
        let mut problems = crate::lint::check(text, self.editor.indent());
        let broken = crate::lint::local_links(text).into_iter().filter(|(_, t)| missing(t));
        problems.extend(broken.map(|(range, _)| Problem {
            range,
            rule: 0,
            fix: Vec::new(),
        }));
        problems.sort_by_key(|p| p.range.start);
        self.problems = problems;
        self.linted = Some(self.lint_key());
    }

    /// An empty text is not an error yet, a read-only one cannot be mended and XML with a DTD cannot be checked.
    fn syntax_problem(&mut self, syntax: Syntax) -> Option<Problem> {
        let text = self.editor.buf.text();
        if self.editor.buf.read_only || text.len() > crate::lint::MAX_BYTES || text.trim().is_empty() {
            return None;
        }
        let error = syntax::check(text, syntax)
            .err()
            .filter(|e| e.kind != ProblemKind::Dtd)?;
        // One character is marked. The end of the text or of a line has none to show: the last one before it is.
        let at = match text[error.offset..].chars().next() {
            Some(c) if c != '\n' => error.offset,
            _ => {
                let before = text[..error.offset].trim_end();
                before.char_indices().next_back().map_or(0, |(i, _)| i)
            }
        };
        let end = at + text[at..].chars().next().map_or(0, char::len_utf8);
        self.syntax_error = error.detail;
        Some(Problem {
            range: at..end,
            rule: crate::lint::SYNTAX,
            fix: Vec::new(),
        })
    }

    /// The file name, or empty for an untitled text (the window says "Untitled" in the person's language).
    pub fn title(&self) -> String {
        self.path
            .as_deref()
            .map(file_name)
            .or_else(|| self.diff.clone())
            .unwrap_or_default()
    }

    /// A read-only text with no file behind it (what git has staged, or a file that was deleted): `title` is the
    /// tab's name and `name` the file's, which picks the grammar.
    pub fn read_only_text(title: &str, name: &str, text: &str, cols: usize) -> Self {
        let mut doc = Self::untitled(cols);
        doc.editor.load(text);
        doc.editor.set_name(name);
        doc.editor.buf.read_only = true;
        doc.spell_off = true;
        doc.diff = Some(title.to_string());
        doc
    }

    /// Shows this tab's text against `old` at its left. Preview would cover the editor, so it goes off.
    pub fn attach_compare(&mut self, key: &str, left_title: &str, left_name: &str, old: &str) {
        let old = old.replace("\r\n", "\n").replace('\r', "\n");
        let generation = self.compare.as_ref().map_or(1, |c| c.generation + 1);
        self.compare = Some(Compare {
            key: key.to_string(),
            left_title: left_title.to_string(),
            left_name: left_name.to_string(),
            diff: crate::compare::Diff::new(&old, self.editor.buf.text()),
            old,
            rev: self.editor.buf.revision(),
            generation,
        });
        self.compare_shown = true;
        self.view = false;
    }

    /// The rows are for the text as it is now: after an edit they are not, until `refresh_compare`.
    pub fn compare_current(&self) -> bool {
        self.compare
            .as_ref()
            .is_some_and(|c| c.rev == self.editor.buf.revision())
    }

    /// Makes the rows of the compare again for the text as it is. True when they changed.
    pub fn refresh_compare(&mut self) -> bool {
        let rev = self.editor.buf.revision();
        match &mut self.compare {
            Some(c) if c.rev != rev => {
                c.diff = crate::compare::Diff::new(&c.old, self.editor.buf.text());
                c.rev = rev;
                true
            }
            _ => false,
        }
    }

    /// Can be shown rendered: an untitled text (it is Markdown until saved under another name) or a .md file.
    pub fn is_markdown(&self) -> bool {
        self.editor.is_markdown()
    }

    pub fn is_dirty(&self) -> bool {
        self.editor.buf.is_dirty()
    }

    /// Updates the disk-derived state in place, retaining the tab and the editor's preferences.
    pub fn reload(&mut self, reload: Reload) {
        self.disk_hash = self.partial.is_none().then(|| disk_hash(&reload.bytes));
        let file = contents(reload.bytes);
        self.encoding = file.encoding;
        self.bom = file.bom;
        self.crlf = file.crlf;
        self.own_eol = false;
        self.lone_cr = file.lone_cr;
        self.mixed_eol = file.mixed_eol;
        self.part_utf8 = file.part_utf8;
        self.editor.buf.read_only = self.partial.is_some() || file.read_only;
        let normalized = normalize(&file.text);
        if normalized != self.editor.buf.text() {
            // As an edit, so Ctrl+Z brings the old text back.
            self.editor.replace_all_text(&normalized);
            self.problems.clear();
            self.linted = None;
            self.forget_spelling();
        }
        // The text is the disk's, whatever it was before.
        self.editor.buf.mark_saved();
        self.recovered = false;
        self.disk_version = Some(reload.version);
        self.warned = None;
        if let Some(path) = &self.path {
            self.indent_as(&style_for(path));
        }
    }

    /// The encoding's name when it is not UTF-8.
    pub fn legacy_encoding(&self) -> Option<&'static str> {
        match self.encoding {
            Encoding::Utf8 => None,
            Encoding::Cp1252 => Some("Windows-1252"),
            Encoding::Utf16Le | Encoding::Utf16Be => Some("UTF-16"),
        }
    }

    /// What the status bar calls the way the file is written.
    pub fn encoding_label(&self) -> &'static str {
        self.legacy_encoding()
            .unwrap_or(if self.bom { "UTF-8 BOM" } else { "UTF-8" })
    }

    pub fn line_ending_label(&self) -> &'static str {
        if self.next_crlf() { "CRLF" } else { "LF" }
    }

    /// Whether to offer it on opening: `can_offer_utf8`, until dismissed.
    pub fn suggest_utf8(&self) -> bool {
        self.can_offer_utf8() && !self.noted
    }

    /// Whether converting may be offered at all. Not for files Windows tools read in the old encoding.
    pub fn can_offer_utf8(&self) -> bool {
        let windows_only = self
            .origin()
            .and_then(Path::extension)
            .is_some_and(|ext| ["reg", "bat", "cmd", "inf"].iter().any(|w| ext.eq_ignore_ascii_case(w)));
        self.legacy_encoding().is_some() && !self.editor.buf.read_only && !windows_only && !self.part_utf8
    }

    /// Only changes how the next save writes: the file is not touched until then.
    pub fn convert_to_utf8(&mut self) {
        if !self.editor.buf.read_only && !self.part_utf8 {
            self.encoding = Encoding::Utf8;
            self.bom = false;
            self.editor.buf.mark_modified();
        }
    }

    /// The line ending of the next save, as with `convert_to_utf8`. One that is not the default wins over it.
    pub fn set_crlf(&mut self, crlf: bool) {
        if self.editor.buf.read_only {
            return;
        }
        let was = self.next_crlf();
        // Picking what it already is says nothing: a CRLF file is not "set by hand".
        if was == crlf && !self.own_eol {
            return;
        }
        self.crlf = crlf;
        self.own_eol = crlf != self.eol_default().0;
        if was != crlf {
            self.editor.buf.mark_modified();
        }
    }

    /// Whether the next save starts with a byte order mark. Only a UTF-8 text has the choice.
    pub fn set_bom(&mut self, bom: bool) {
        if !self.editor.buf.read_only && self.encoding == Encoding::Utf8 && self.bom != bom {
            self.bom = bom;
            self.editor.buf.mark_modified();
        }
    }

    /// Writes to the path it was opened from. `Changed` when the file is not what was read; calling again then replaces
    /// the version that was warned about.
    pub fn save(&mut self) -> Result<(), SaveError> {
        let path = self.path.clone().ok_or(SaveError::NoPath)?;
        // Before the disk check: a growing log must not answer "save again to replace it".
        if self.editor.buf.read_only {
            return Err(SaveError::ReadOnly);
        }
        let on_disk = disk_version(&path).map_err(|e| SaveError::Io(e.to_string()))?;
        if on_disk != self.disk_version
            && self.warned != Some(on_disk)
            && !on_disk.is_some_and(|new| self.metadata_only(&path, new))
        {
            self.warned = Some(on_disk);
            return Err(SaveError::Changed);
        }
        self.write(&path, Some(on_disk))
    }

    /// Writes over whatever is there: the way to save under a new name.
    pub fn save_as(&mut self, path: &Path) -> Result<(), SaveError> {
        self.write(path, None)?;
        self.moved(path);
        Ok(())
    }

    /// The text now belongs to `path`: saved under it, or its file was renamed.
    pub fn moved(&mut self, path: &Path) {
        // A rename of the same inode updates ctime even when the contents are unchanged.
        if let Ok(Some(new)) = disk_version(path)
            && self.metadata_only(path, new)
        {
            self.disk_version = Some(new);
            self.warned = None;
        }
        self.path = Some(path.to_path_buf());
        self.editor.set_name(&file_name(path));
        self.own_indent = false;
        self.own_eol = false;
        self.indent_as(&style_for(path));
        // A text that is no longer Markdown has no view to be in.
        self.view &= self.is_markdown();
        self.problems.clear();
        self.linted = None;
        self.forget_spelling();
    }

    fn metadata_only(&self, path: &Path, new: DiskVersion) -> bool {
        let (Some(old), Some(hash)) = (self.disk_version, self.disk_hash) else {
            return false;
        };
        new.differs_only_in_ctime(old)
            && Reload::read(path, new, old.bytes, None)
                .is_ok_and(|result| result.is_some_and(|reload| disk_hash(&reload.bytes) == hash))
    }

    fn write(&mut self, path: &Path, checked: Option<Option<DiskVersion>>) -> Result<(), SaveError> {
        if self.editor.buf.read_only {
            return Err(SaveError::ReadOnly);
        }
        let io = |e: std::io::Error| SaveError::Io(e.to_string());
        // The real file behind a symlink, so the link itself survives the rename.
        let target = fs::canonicalize(path).unwrap_or_else(|_| {
            // A link to a file that is not there yet cannot be canonicalized: follow it by hand.
            let mut at = path.to_path_buf();
            for _ in 0..40 {
                let Ok(next) = fs::read_link(&at) else { break };
                at = at.parent().map_or_else(|| next.clone(), |dir| dir.join(&next));
            }
            at
        });
        let existing = fs::metadata(&target).ok();
        // Opening a pipe for writing waits for a reader for ever, and neither it nor a device is a file to replace.
        if existing.as_ref().is_some_and(|m| !m.is_file()) {
            return Err(SaveError::ReadOnly);
        }
        // Asked of the system, not read from the mode bits: it also knows about a file someone else owns.
        if let Err(e) = fs::OpenOptions::new()
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&target)
            && e.kind() == ErrorKind::PermissionDenied
        {
            return Err(SaveError::ReadOnly);
        }
        // Read at each save, so a changed `.editorconfig` counts. The fixes are edits: the screen shows what is saved.
        let style = style_for(path);
        // By the name being written, not the one on the tab: Save As may change the kind of file.
        let name = file_name(path);
        if self.auto_format.markdown && is_markdown_name(&name) {
            self.editor.format_markdown();
        }
        let lang = Editor::lang_for(&name).filter(|lang| match lang {
            Lang::Json => self.auto_format.json,
            Lang::Xml => self.auto_format.xml,
        });
        if let Some(lang) = lang {
            // A text that cannot be formatted is saved as it is: the check marks why.
            let _ = self.editor.format_as(lang);
        }
        self.editor.tidy(style.trim, style.final_newline);
        // A hand pick belongs to this file: Save As to another follows that one's rules.
        let own = self.own_eol && self.path.as_deref() == Some(path);
        let crlf = style.crlf.filter(|_| !own).unwrap_or(self.crlf);
        let mut text = self.editor.buf.text().replace('\n', if crlf { "\r\n" } else { "\n" });
        if self.bom {
            text.insert(0, '\u{feff}');
        }
        // Before anything is created: a text that does not fit its encoding leaves the disk alone.
        let bytes = encode(&text, self.encoding)?;
        // A name is at most 255 bytes: a long one is cut to leave room for what the temporary and kept names add.
        let mut short = file_name(&target);
        while short.len() > 200 {
            short.pop();
        }
        let tmp = target.with_file_name(format!(".{short}.fastedit-{}", std::process::id()));
        // Private until it has the target's permissions; a new file gets the usual ones.
        let mut options = fs::OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .mode(if existing.is_some() { 0o600 } else { 0o666 });
        // Set once the target itself is being written: from then on the temporary file is the only whole copy.
        let mut keep_tmp = false;
        let mut check = || {
            if let Some(expected) = checked {
                let actual = disk_version(path).map_err(io)?;
                if actual != expected {
                    self.warned = Some(actual);
                    return Err(SaveError::Changed);
                }
            }
            Ok(())
        };
        let result = (|| {
            // `create_new` never follows a link or reuses a file someone left at that name.
            let created = match options.open(&tmp) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    fs::remove_file(&tmp).and_then(|()| options.open(&tmp))
                }
                other => other,
            };
            let mut f = match created {
                // No new files in this folder, but this one may still be written.
                Err(e) if e.kind() == ErrorKind::PermissionDenied && existing.is_some() => {
                    check()?;
                    return overwrite(&target, &bytes).map_err(io);
                }
                other => other.map_err(io)?,
            };
            // A rename would leave a second name (hard link) with the old text, change the owner or group, or drop the
            // ACL and tags. The new file can also have an ACL of its own (its folder's default), which would add access.
            let in_place = match &existing {
                Some(old) => {
                    let new = f.metadata().map_err(io)?;
                    old.nlink() > 1
                        || (new.uid(), new.gid()) != (old.uid(), old.gid())
                        || has_attributes(&target)
                        || has_attributes(&tmp)
                }
                None => false,
            };
            // Not when it stays behind as a copy: under another owner these bits would let other people read it.
            if let Some(meta) = existing.as_ref().filter(|_| !in_place) {
                f.set_permissions(meta.permissions()).map_err(io)?;
            }
            f.write_all(&bytes).map_err(io)?;
            f.sync_all().map_err(io)?;
            check()?;
            if !in_place {
                fs::rename(&tmp, &target).map_err(io)?;
                return Ok(f.metadata().ok().as_ref().map(DiskVersion::from));
            }
            keep_tmp = true;
            let written = overwrite(&target, &bytes).map_err(io)?;
            let _ = fs::remove_file(&tmp);
            Ok(written)
        })();
        self.disk_version = match result {
            Ok(version) => version,
            Err(SaveError::Io(why)) if keep_tmp => {
                // The next save reuses the temporary name. Move the only whole copy out of its way.
                let copy = backup_path(&target.with_file_name(&short));
                let copy = if fs::rename(&tmp, &copy).is_ok() { copy } else { tmp };
                // Only update this tab's baseline when its own file was partially written.
                if self.path.as_deref() == Some(path) {
                    self.disk_version = disk_version(&target).ok().flatten();
                    self.disk_hash = None;
                }
                return Err(SaveError::Kept(why, copy));
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        self.disk_hash = Some(disk_hash(&bytes));
        self.warned = None;
        self.crlf = crlf;
        // The files may have changed since they were last read.
        self.indent_as(&style);
        self.own_eol &= crlf != self.eol_default().0;
        self.lone_cr = false;
        self.mixed_eol = false;
        self.recovered = false;
        self.editor.buf.mark_saved();
        Ok(())
    }
}

/// The open documents and which one is showing.
#[derive(Default)]
pub struct Tabs {
    docs: Vec<Doc>,
    active: usize,
    /// The files of the tabs the person closed, the latest last. Untitled texts have none to come back from.
    closed: Vec<PathBuf>,
    /// Preferences: the biggest file opened whole, in bytes; 0 until given, which is the default.
    pub max_bytes: u64,
}

impl Tabs {
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn docs(&self) -> &[Doc] {
        &self.docs
    }

    pub fn active(&mut self) -> Option<&mut Doc> {
        self.docs.get_mut(self.active)
    }

    /// Where the document `id` is now, whatever happened to the tabs since it was named.
    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.docs.iter().position(|d| d.id == id)
    }

    pub fn doc_mut(&mut self, index: usize) -> Option<&mut Doc> {
        self.docs.get_mut(index)
    }

    pub fn activate(&mut self, index: usize) {
        if index < self.docs.len() {
            self.active = index;
        }
    }

    /// Ctrl+Tab and Ctrl+Shift+Tab: the next or previous tab, wrapping around.
    pub fn step(&mut self, forward: bool) {
        let n = self.docs.len();
        if n > 0 {
            self.active = if forward {
                (self.active + 1) % n
            } else {
                (self.active + n - 1) % n
            };
        }
    }

    pub fn add(&mut self, doc: Doc) {
        self.docs.push(doc);
        self.active = self.docs.len() - 1;
    }

    /// Opens `path` in a tab, or shows the tab that already has it. Returns whether a new tab was made.
    pub fn open(&mut self, path: &Path, cols: usize) -> Result<bool, OpenError> {
        if let Some(i) = self.position_of(path, None) {
            self.active = i;
            return Ok(false);
        }
        self.add(Doc::open_within(path, cols, self.limit())?);
        Ok(true)
    }

    /// The end of a file `open` refused as too big.
    pub fn open_tail(&mut self, path: &Path, cols: usize) -> Result<bool, OpenError> {
        if let Some(i) = self.position_of(path, None) {
            self.active = i;
            return Ok(false);
        }
        self.add(Doc::open_tail(path, cols, self.limit())?);
        Ok(true)
    }

    /// The biggest file `open` takes whole, in bytes.
    pub fn limit(&self) -> u64 {
        match self.max_bytes {
            0 => u64::from(DEFAULT_FILE_MB) << 20,
            given => given,
        }
    }

    /// The tab that has the file `path`, not counting the document `except`.
    pub fn position_of(&self, path: &Path, except: Option<u64>) -> Option<usize> {
        let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let wanted = real(path);
        self.docs
            .iter()
            .position(|d| Some(d.id) != except && d.path.as_deref().is_some_and(|p| real(p) == wanted))
    }

    /// Saves every document with unsaved changes, stopping at the first that cannot be. Returns the files written and,
    /// when it stopped, which tab and why.
    pub fn save_all(&mut self) -> (Vec<PathBuf>, Option<(usize, SaveError)>) {
        let mut written = Vec::new();
        for index in self.dirty() {
            if let Err(e) = self.docs[index].save() {
                return (written, Some((index, e)));
            }
            written.extend(self.docs[index].path.clone());
        }
        (written, None)
    }

    /// `open`, but a file that does not exist yet (in a folder that does) gets an empty tab instead of an error.
    pub fn open_or_new(&mut self, path: &Path, cols: usize) -> Result<bool, OpenError> {
        match self.open(path, cols) {
            Err(OpenError::Io(_)) if !path.exists() && path.parent().is_some_and(Path::is_dir) => {
                self.add(Doc::new_file(path, cols));
                Ok(true)
            }
            other => other,
        }
    }

    /// Pins or unpins a tab and moves it to where the pinned ones end. The tab on screen stays on screen.
    pub fn set_pinned(&mut self, index: usize, pinned: bool) {
        if index >= self.docs.len() {
            return;
        }
        let shown = self.docs[self.active].id;
        let mut doc = self.docs.remove(index);
        doc.pinned = pinned;
        let at = self.docs.iter().filter(|d| d.pinned).count();
        self.docs.insert(at, doc);
        self.active = self.index_of(shown).unwrap_or(0);
    }

    /// Drags the tab at `from` to the place of the one at `to`, kept on its own side of the pinned boundary. The tab on
    /// screen stays on screen.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.docs.len() {
            return;
        }
        let shown = self.docs[self.active].id;
        let pinned = self.docs.iter().filter(|d| d.pinned).count();
        let to = if self.docs[from].pinned {
            to.min(pinned - 1)
        } else {
            to.clamp(pinned, self.docs.len() - 1)
        };
        let doc = self.docs.remove(from);
        self.docs.insert(to, doc);
        self.active = self.index_of(shown).unwrap_or(0);
    }

    /// After Save As wrote document `id` to `path`, another tab on that file holds an older text: it closes, handing on
    /// its pin, unless it has unsaved work. None when there is no such tab, else whether it closed.
    pub fn close_older(&mut self, path: &Path, id: u64) -> Option<bool> {
        let other = self.position_of(path, Some(id))?;
        if self.docs[other].is_dirty() {
            return Some(false);
        }
        if self.close(other).is_some_and(|d| d.pinned)
            && let Some(index) = self.index_of(id)
        {
            self.set_pinned(index, true);
        }
        Some(true)
    }

    /// "Close others" and, with `right_only`, "Close tabs to the right" of the tab `index`. Pinned and unsaved tabs stay.
    /// When the tab on screen closes, the tab `index` takes its place.
    pub fn close_beside(&mut self, index: usize, right_only: bool) {
        let Some(kept) = self.docs.get(index).map(|d| d.id) else {
            return;
        };
        let shown = self.docs[self.active].id;
        for i in (0..self.docs.len()).rev() {
            let doc = &self.docs[i];
            if (i > index || (i < index && !right_only)) && !doc.pinned && !doc.is_dirty() {
                self.dismiss(i);
            }
        }
        self.active = self.index_of(shown).or_else(|| self.index_of(kept)).unwrap_or(0);
    }

    /// Closes the tabs of `path` and of the files below it, after it went to the Trash. A tab with unsaved changes stays:
    /// its text is the only copy of those.
    pub fn close_clean_under(&mut self, path: &Path) {
        for index in (0..self.docs.len()).rev() {
            let doc = &self.docs[index];
            if !doc.is_dirty() && doc.path.as_ref().is_some_and(|p| p.starts_with(path)) {
                self.close(index);
            }
        }
    }

    /// A close the person asked for: `reopen_next` can bring the file back.
    pub fn dismiss(&mut self, index: usize) {
        if let Some(path) = self.close(index).and_then(|d| d.path) {
            self.closed.retain(|p| *p != path);
            self.closed.push(path);
        }
    }

    pub fn can_reopen(&self) -> bool {
        // shortcut: paths compared as written, no disk access on every key; a file reopened through a symlink leaves
        // the menu item enabled, and picking it does nothing.
        self.closed
            .iter()
            .any(|p| !self.docs.iter().any(|d| d.path.as_ref() == Some(p)))
    }

    /// Takes the file closed last that is not open again already and is still there.
    pub fn reopen_next(&mut self) -> Option<PathBuf> {
        while let Some(path) = self.closed.pop() {
            if self.position_of(&path, None).is_none() && path.is_file() {
                return Some(path);
            }
        }
        None
    }

    /// Removes a tab. The one on its right (or, at the end, on its left) takes its place on screen.
    pub fn close(&mut self, index: usize) -> Option<Doc> {
        if index >= self.docs.len() {
            return None;
        }
        let doc = self.docs.remove(index);
        if index < self.active || self.active >= self.docs.len() {
            self.active = self.active.saturating_sub(1);
        }
        Some(doc)
    }

    pub fn dirty(&self) -> Vec<usize> {
        (0..self.docs.len()).filter(|&i| self.docs[i].is_dirty()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fastedit-doc-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn save_as_and_trash_never_close_a_tab_with_unsaved_work() {
        let d = dir("close");
        fs::create_dir_all(d.join("sub")).unwrap();
        let [clean, dirty, outside] = ["sub/a", "sub/b", "sub-c"].map(|n| d.join(n));
        let mut tabs = Tabs::default();
        for f in [&clean, &dirty, &outside] {
            fs::write(f, "x").unwrap();
            tabs.open(f, 80).unwrap();
        }
        tabs.doc_mut(1).unwrap().editor.insert("unsaved");
        let paths = |t: &Tabs| t.docs().iter().filter_map(|d| d.path.clone()).collect::<Vec<_>>();
        tabs.close_clean_under(&d.join("sub"));
        assert_eq!(paths(&tabs), [dirty.clone(), outside.clone()]);

        let saved = tabs.docs()[1].id;
        assert_eq!(tabs.close_older(&dirty, saved), Some(false));
        assert_eq!(tabs.close_older(&clean, saved), None);
        assert_eq!(tabs.docs().len(), 2);
        tabs.open(&clean, 80).unwrap();
        tabs.set_pinned(2, true);
        assert_eq!(tabs.close_older(&clean, saved), Some(true));
        assert_eq!(tabs.docs().len(), 2);
        assert!(tabs.docs().iter().any(|doc| doc.id == saved && doc.pinned));
    }

    #[test]
    fn a_picked_line_ending_and_bom_are_saved() {
        let d = dir("format");
        let f = d.join("a.txt");
        fs::write(&f, "a\nb\n").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.set_crlf(false);
        assert!(!doc.is_dirty(), "picking what it already is changes nothing");
        doc.set_crlf(true);
        doc.set_bom(true);
        assert!(doc.is_dirty());
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), "\u{feff}a\r\nb\r\n".as_bytes());
        doc.set_bom(false);
        doc.set_crlf(false);
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"a\nb\n");
    }

    #[test]
    fn editorconfig_rules_apply_to_tab_and_save() {
        let d = dir("editorconfig");
        fs::write(
            d.join(".editorconfig"),
            "root = true\n[*]\nend_of_line = crlf\ntrim_trailing_whitespace = true\ninsert_final_newline = true\n[*.txt]\nindent_style = tab\n[*.yml]\nindent_size = 2\n[*.c]\nindent_style = tab\ntab_width = 8\n",
        )
        .unwrap();
        let f = d.join("a.txt");
        fs::write(&f, "é  \n\t\nend \t").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.editor.buf.set_cursor(4, false);
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), "é\r\n\r\nend\r\n".as_bytes());
        assert_eq!((doc.editor.buf.text(), doc.editor.line_col()), ("é\n\nend\n", (1, 2)));
        assert!(!doc.is_dirty());
        assert_eq!(doc.editor.caret(), (0, 1), "the rows follow the new text");
        assert!(doc.editor.buf.undo());
        assert_eq!(doc.editor.buf.text(), "é  \n\t\nend \t");

        let indented = |doc: &mut Doc| {
            doc.editor.buf.set_text("");
            doc.editor.buf.indent(false, false);
            doc.editor.buf.text().to_string()
        };
        assert_eq!(indented(&mut doc), "\t");
        doc.save_as(&d.join("b.yml")).unwrap();
        assert_eq!(indented(&mut doc), "  ", "the new name has its own rules");
        doc.save_as(&d.join("c.txt")).unwrap();
        assert_eq!(indented(&mut doc), "\t");
        assert_eq!(indented(&mut Doc::new_file(&d.join("new.yml"), 80)), "  ");

        // `.editorconfig` wins over the Preferences width, which is for files it says nothing about.
        for (name, columns) in [("x.c", 8), ("x.yml", 2), ("x.rs", 3)] {
            let mut doc = Doc::new_file(&d.join(name), 80);
            doc.editor.set_default_tab(3);
            doc.editor.insert("\t");
            assert_eq!(doc.editor.caret(), (0, columns), "{name}");
        }
    }

    #[test]
    fn a_pick_by_hand_wins_over_editorconfig_for_that_file() {
        let d = dir("own-rules");
        let rules = d.join(".editorconfig");
        fs::write(&rules, "root = true\n[*.yml]\nindent_size = 2\nend_of_line = crlf\n").unwrap();
        let f = d.join("a.yml");
        fs::write(&f, "a\nb\n").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        let indent = |doc: &Doc| (doc.editor.buf.uses_tabs(), doc.editor.buf.indent_width());
        let default = doc.indent_default();
        assert_eq!(
            (default.tabs, default.tabs_from, default.width, default.width_from),
            (false, Source::Preferences, 2, Source::EditorConfig)
        );
        assert_eq!(doc.eol_default(), (true, Source::EditorConfig));
        assert_eq!(
            doc.line_ending_label(),
            "CRLF",
            "what the save will write, before any save"
        );

        doc.set_indent_by_hand(Some(true), Some(8));
        doc.set_crlf(false);
        assert!(doc.is_dirty() && doc.own_indent && doc.own_eol);
        doc.save().unwrap();
        doc.restyle();
        assert_eq!(indent(&doc), (true, 8));
        assert_eq!(fs::read(&f).unwrap(), b"a\nb\n");

        doc.set_indent_by_hand(Some(false), None);
        doc.set_indent_by_hand(None, Some(2));
        doc.set_crlf(true);
        assert!(!doc.own_indent && !doc.own_eol, "picking the default follows it again");
        assert_eq!(indent(&doc), (false, 2));
        assert!(doc.is_dirty(), "the next save writes CRLF");

        doc.set_crlf(false);
        doc.set_indent_by_hand(None, Some(8));
        let other = d.join("b.yml");
        doc.save_as(&other).unwrap();
        assert_eq!(indent(&doc), (false, 2), "another file has its own rules");
        assert_eq!(fs::read(&other).unwrap(), b"a\r\nb\r\n");

        let mut free = Doc::new_file(&d.join("a.txt"), 80);
        assert_eq!(free.eol_default(), (false, Source::Default));
        assert!(!free.indent_is_manual());
        free.set_indent_by_hand(Some(true), None);
        free.set_indent_by_hand(None, Some(8));
        assert_eq!((indent(&free), free.editor.buf.tab()), ((true, 8), 8));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn open_edit_save_round_trip_keeps_crlf_bom_and_permissions() {
        let d = dir("roundtrip");
        let f = d.join("a.md");
        fs::write(&f, "\u{feff}one\r\ntwo\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&f, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let mut doc = Doc::open(&f, 80).unwrap();
        assert_eq!(doc.editor.buf.text(), "one\ntwo\n");
        assert!(!doc.is_dirty());
        doc.editor.buf.set_cursor(3, false);
        doc.editor.insert("!");
        assert!(doc.is_dirty());
        let before = fs::metadata(&f).unwrap().ino();
        doc.save().unwrap();
        assert!(!doc.is_dirty());
        assert_ne!(
            fs::metadata(&f).unwrap().ino(),
            before,
            "renamed over, not written in place"
        );
        assert_eq!(fs::read(&f).unwrap(), "\u{feff}one!\r\ntwo\r\n".as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o640);
        }
        let leftovers: Vec<_> = fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(leftovers.len(), 1, "no temporary file stays: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn saving_through_a_symlink_keeps_the_link() {
        let d = dir("symlink");
        fs::write(d.join("real.md"), "x").unwrap();
        std::os::unix::fs::symlink(d.join("real.md"), d.join("link.md")).unwrap();
        let mut doc = Doc::open(&d.join("link.md"), 80).unwrap();
        doc.editor.insert("y");
        doc.save().unwrap();
        assert!(
            fs::symlink_metadata(d.join("link.md"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(d.join("real.md")).unwrap(), "yx");
    }

    #[test]
    fn a_file_changed_on_disk_is_not_overwritten_unless_asked() {
        let d = dir("changed");
        let f = d.join("a.md");
        fs::write(&f, "old").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        fs::write(&f, "someone else").unwrap();
        // Make the change visible even on a file system with coarse time stamps.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(later)
            .unwrap();
        doc.editor.insert("mine");
        assert_eq!(doc.save(), Err(SaveError::Changed));
        assert_eq!(fs::read_to_string(&f).unwrap(), "someone else");
        // Changed again after the warning: warned again, not overwritten.
        fs::write(&f, "newer").unwrap();
        touch(&f, 10);
        assert_eq!(doc.save(), Err(SaveError::Changed));
        assert_eq!(fs::read_to_string(&f).unwrap(), "newer");
        // The person chose to overwrite: what is in the editor ("mine" typed before the "old" that was read) wins.
        doc.save().unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "mineold");
    }

    fn touch(f: &Path, secs: u64) {
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        fs::File::options()
            .write(true)
            .open(f)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    #[test]
    fn atomic_replacement_with_the_same_size_and_timestamp_conflicts() {
        let d = dir("replaced");
        let path = d.join("a.txt");
        let replacement = d.join("replacement");
        fs::write(&path, "old").unwrap();
        let mut doc = Doc::open(&path, 80).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&replacement, "new").unwrap();
        fs::File::open(&replacement).unwrap().set_modified(mtime).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(doc.save(), Err(SaveError::Changed));
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn reload_preserves_tab_identity_and_updates_encoding_and_history() {
        let path = dir("reload").join("a.txt");
        fs::write(&path, "old\n").unwrap();
        let mut doc = Doc::open(&path, 80).unwrap();
        let id = doc.id;
        doc.pinned = true;
        doc.editor.insert("local");
        doc.save().unwrap();
        let saved = doc.disk_version.unwrap();
        fs::write(&path, b"\xff\xfen\0e\0w\0\r\0\n\0").unwrap();
        let version = disk_version(&path).unwrap().unwrap();
        assert!(Reload::read(&path, saved, 100, None).unwrap().is_none());
        assert!(matches!(Reload::read(&path, version, 4, None), Err(OpenError::TooBig)));
        doc.reload(Reload::read(&path, version, 100, None).unwrap().unwrap());
        assert_eq!(doc.id, id);
        assert!(doc.pinned);
        assert_eq!(doc.editor.buf.text(), "new\n");
        assert_eq!(doc.legacy_encoding(), Some("UTF-16"));
        assert!(doc.crlf);
        assert_eq!((doc.encoding_label(), doc.line_ending_label()), ("UTF-16", "CRLF"));
        assert!(!doc.is_dirty());
        // The reload is one undo step.
        doc.editor.buf.undo();
        assert_eq!(doc.editor.buf.text(), "localold\n");
        assert!(doc.is_dirty());
        doc.editor.buf.redo();
        assert_eq!(doc.editor.buf.text(), "new\n");
        assert!(!doc.is_dirty());
    }

    #[test]
    fn a_crashs_text_goes_into_the_files_own_tab_and_undo_gives_the_disk_back() {
        let d = dir("take-recovered");
        let path = d.join("a.txt");
        fs::write(&path, "disk\n").unwrap();
        let mut doc = Doc::open(&path, 80).unwrap();
        let format = doc.format();
        assert_eq!(doc.take_recovered("disk\n", &format), Recovered::Same);
        assert_eq!(doc.take_recovered("typed\n", &format), Recovered::Taken);
        assert_eq!(doc.take_recovered("other\n", &format), Recovered::Refused);
        assert!(doc.recovered && doc.is_dirty());
        assert_eq!(doc.path.as_deref(), Some(path.as_path()));
        doc.editor.buf.undo();
        assert_eq!(doc.editor.buf.text(), "disk\n");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_very_big_change_on_disk_is_loaded_without_undo() {
        let d = dir("reload-big");
        let path = d.join("a.txt");
        fs::write(&path, "a".repeat(600_000)).unwrap();
        let mut doc = Doc::open(&path, 80).unwrap();
        let saved = doc.disk_version.unwrap();
        fs::write(&path, "b".repeat(600_000)).unwrap();
        let version = disk_version(&path).unwrap().unwrap();
        assert_ne!(version, saved);
        doc.reload(Reload::read(&path, version, 1 << 20, None).unwrap().unwrap());
        doc.editor.buf.undo();
        assert!(doc.editor.buf.text().starts_with('b'));
        assert!(!doc.is_dirty());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_that_is_partly_utf8_is_not_offered_a_conversion() {
        let d = dir("part-utf8");
        for (name, bytes, offered) in [
            ("mixed", &b"a\xc3\xa7 \xff\n"[..], false),
            ("latin", &b"a\xe7\xe3o\n"[..], true),
        ] {
            let path = d.join(name);
            fs::write(&path, bytes).unwrap();
            let mut doc = Doc::open(&path, 80).unwrap();
            assert_eq!(doc.can_offer_utf8(), offered, "{name}");
            doc.convert_to_utf8();
            assert_eq!(doc.is_dirty(), offered, "{name}");
        }
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_tail_reload_keeps_its_size_and_read_only_mode() {
        let path = dir("reload-tail").join("log");
        fs::write(&path, "first\nold\n").unwrap();
        let mut doc = Doc::open_tail(&path, 80, 4).unwrap();
        fs::write(&path, "first\nold\nnew\n").unwrap();
        let version = disk_version(&path).unwrap().unwrap();
        doc.reload(Reload::read(&path, version, 1, doc.partial).unwrap().unwrap());
        assert_eq!(doc.editor.buf.text(), "new\n");
        assert_eq!(doc.save(), Err(SaveError::ReadOnly));
    }

    #[test]
    fn a_read_only_file_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("readonly");
        let f = d.join("a.md");
        fs::write(&f, "locked").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.editor.insert("x");
        assert_eq!(doc.save(), Err(SaveError::ReadOnly));
        assert_eq!(fs::read_to_string(&f).unwrap(), "locked");
    }

    #[test]
    fn hard_links_and_closed_folders_are_written_in_place_and_pipes_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("inplace");
        let f = d.join("a.md");
        fs::write(&f, "long old text").unwrap();
        fs::hard_link(&f, d.join("other.md")).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.editor.buf.set_text("new");
        let before = fs::metadata(&f).unwrap().ino();
        doc.save().unwrap();
        assert_eq!(fs::metadata(&f).unwrap().ino(), before, "the same file");
        assert_eq!(fs::read_to_string(d.join("other.md")).unwrap(), "new");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2, "no temporary file stays");

        fs::remove_file(d.join("other.md")).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
        doc.editor.insert("x");
        let saved = doc.save();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(saved, Ok(()));
        assert_eq!(fs::read_to_string(&f).unwrap(), "xnew");

        let pipe = d.join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(doc.save_as(&pipe), Err(SaveError::ReadOnly));
    }

    #[test]
    fn a_failed_write_in_place_keeps_a_copy_that_a_retry_leaves_alone() {
        let d = dir("kept");
        // As long as a name can be: the kept copy's name must still fit.
        let f = d.join("a".repeat(251) + ".txt");
        fs::write(&f, "old").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        // A running program cannot be written to, and only the write itself finds that out.
        fs::remove_file(&f).unwrap();
        fs::copy("/bin/sleep", &f).unwrap();
        fs::hard_link(&f, d.join("other")).unwrap();
        // Retried: another test forking while the copy was open makes the first start fail.
        let mut tries = 0;
        let mut running = loop {
            match std::process::Command::new(&f).arg("30").spawn() {
                Ok(child) => break child,
                // A temp folder mounted `noexec` fails every time.
                Err(e) if tries == 100 => panic!("cannot run the copy: {e}"),
                Err(_) => tries += 1,
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        doc.editor.insert("new ");
        let first = doc.save_as(&f);
        let second = doc.save_as(&f);
        // A Save As that fails the same way leaves the tab's own file, and what is known about it, alone.
        let own = d.join("own.txt");
        fs::write(&own, "own").unwrap();
        touch(&own, 100);
        let mut elsewhere = Doc::open(&own, 80).unwrap();
        assert!(matches!(elsewhere.save_as(&f), Err(SaveError::Kept(..))));
        assert_eq!(elsewhere.save(), Ok(()));
        running.kill().unwrap();
        running.wait().unwrap();
        let copy = |result| match result {
            Err(SaveError::Kept(_, copy)) => copy,
            other => panic!("{other:?}"),
        };
        let (first, second) = (copy(first), copy(second));
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(first).unwrap(), "new old");
        assert!(doc.is_dirty());
    }

    #[test]
    fn a_save_keeps_the_acl_and_tags_and_adds_no_access() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};
        // The kernel's form of an ACL: version 2, then (tag, permissions, id) for the owner, user 65534, the group
        // (read only), the mask and the others.
        let acl: Vec<u8> = std::iter::once(2u32.to_le_bytes().to_vec())
            .chain(
                [
                    (1u16, 6u16, u32::MAX),
                    (2, 6, 65534),
                    (4, 4, u32::MAX),
                    (16, 6, u32::MAX),
                    (32, 0, u32::MAX),
                ]
                .map(|(tag, perm, id)| [&tag.to_le_bytes()[..], &perm.to_le_bytes(), &id.to_le_bytes()].concat()),
            )
            .flatten()
            .collect();
        let read = |path: &Path, name: &str| {
            let mut value = [0u8; 256];
            getxattr(path, name, &mut value[..])
                .ok()
                .map(|len| value[..len].to_vec())
        };
        let edit = |f: &Path| {
            let mut doc = Doc::open(f, 80).unwrap();
            doc.editor.insert("x");
            let before = fs::metadata(f).unwrap().ino();
            doc.save().unwrap();
            assert_eq!(fs::metadata(f).unwrap().ino(), before, "the same file");
        };
        let d = dir("attributes");
        for (name, value) in [("system.posix_acl_access", &acl[..]), ("user.tag", b"keep")] {
            let f = d.join(name);
            fs::write(&f, "a").unwrap();
            setxattr(&f, name, value, XattrFlags::empty()).unwrap();
            edit(&f);
            assert_eq!(read(&f, name).as_deref(), Some(value), "{name}");
        }
        // A file without an ACL in a folder that gives new files one must not get it.
        let shared = d.join("shared");
        fs::create_dir(&shared).unwrap();
        let f = shared.join("a.txt");
        fs::write(&f, "a").unwrap();
        setxattr(&shared, "system.posix_acl_default", &acl, XattrFlags::empty()).unwrap();
        edit(&f);
        assert_eq!(read(&f, "system.posix_acl_access"), None);
    }

    #[test]
    fn a_very_long_name_can_be_saved() {
        let d = dir("longname");
        // 255 bytes, cut inside a three-byte character for the temporary name.
        let f = d.join("é".to_string() + &"漢".repeat(83) + ".txt");
        fs::write(&f, "a").unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.editor.insert("x");
        assert_eq!(doc.save(), Ok(()));
        assert_eq!(fs::read_to_string(&f).unwrap(), "xa");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
    }

    #[test]
    fn a_leftover_temp_file_does_not_stop_a_save() {
        let d = dir("leftover");
        let f = d.join("a.md");
        fs::write(&f, "a").unwrap();
        let tmp = d.join(format!(".a.md.fastedit-{}", std::process::id()));
        std::os::unix::fs::symlink(d.join("victim"), &tmp).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        doc.editor.insert("b");
        doc.save().unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "ba");
        assert!(!d.join("victim").exists(), "the link was not followed");
    }

    #[test]
    fn the_line_ending_of_most_lines_wins() {
        let d = dir("mixed");
        let f = d.join("a.md");
        for (read, written) in [("a\nb\r\nc\n", "a\nb\nc\n"), ("a\r\nb\nc\r\n", "a\r\nb\r\nc\r\n")] {
            fs::write(&f, read).unwrap();
            let mut doc = Doc::open(&f, 80).unwrap();
            doc.save().unwrap();
            assert_eq!(fs::read_to_string(&f).unwrap(), written);
        }
    }

    #[test]
    fn a_lone_carriage_return_is_flagged_until_a_save_rewrites_it() {
        let d = dir("lonecr");
        let f = d.join("a.log");
        for (text, flagged) in [("a\rb\n", true), ("a\r\r\nb", true), ("a\r", true), ("a\r\nb\n", false)] {
            fs::write(&f, text).unwrap();
            let mut doc = Doc::open(&f, 80).unwrap();
            assert_eq!(doc.lone_cr, flagged, "{text:?}");
            assert_eq!(fs::read_to_string(&f).unwrap(), text, "opening changes nothing");
            doc.save().unwrap();
            assert!(!doc.lone_cr);
        }
    }

    #[test]
    fn mixed_line_endings_are_flagged_until_a_save_makes_them_one() {
        let d = dir("mixedeol");
        let f = d.join("a.txt");
        for (text, flagged) in [("a\r\nb\n", true), ("a\r\nb\r\n", false), ("a\nb\n", false)] {
            fs::write(&f, text).unwrap();
            let mut doc = Doc::open(&f, 80).unwrap();
            assert_eq!(doc.mixed_eol, flagged, "{text:?}");
            doc.save().unwrap();
            assert!(!doc.mixed_eol);
        }
    }

    #[test]
    fn a_missing_file_opens_empty_and_the_first_save_creates_it() {
        let d = dir("newfile");
        let f = d.join("new.md");
        let mut tabs = Tabs::default();
        assert_eq!(tabs.open_or_new(&f, 80), Ok(true));
        assert!(!f.exists());
        assert_eq!(tabs.open_or_new(&f, 80), Ok(false), "the same tab");
        let doc = tabs.active().unwrap();
        doc.editor.insert("hi");
        doc.save().unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "hi");
        assert!(tabs.open_or_new(&d.join("no/such.md"), 80).is_err());
        // Someone else created it first: warned, not overwritten.
        let other = d.join("raced.md");
        let mut doc = Doc::new_file(&other, 80);
        fs::write(&other, "theirs").unwrap();
        assert_eq!(doc.save(), Err(SaveError::Changed));
    }

    #[test]
    fn windows_1252_is_written_back_byte_for_byte_or_not_at_all() {
        let d = dir("cp1252");
        let f = d.join("a.txt");
        // Every byte but NUL, and but a lone CR, which a save rewrites in any encoding.
        let all: Vec<u8> = (1..=255).filter(|&b| b != b'\r').collect();
        fs::write(&f, &all).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        assert!(doc.legacy_encoding() == Some("Windows-1252") && !doc.editor.buf.read_only);
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), all);

        fs::write(&f, [0x93, 0xe9, 0x94]).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        assert_eq!(doc.editor.buf.text(), "“é”");
        doc.editor.insert("€");
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), [0x80, 0x93, 0xe9, 0x94]);
        doc.editor.insert("😀");
        assert_eq!(doc.save(), Err(SaveError::Unencodable('😀')));
        assert_eq!(doc.save_as(&d.join("copy.txt")), Err(SaveError::Unencodable('😀')));
        assert!(doc.is_dirty());
        assert_eq!(fs::read(&f).unwrap(), [0x80, 0x93, 0xe9, 0x94]);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no copy and no temporary file");
    }

    #[test]
    fn converting_to_utf8_waits_for_a_save_and_is_not_offered_where_it_breaks_things() {
        let d = dir("convert");
        let f = d.join("a.txt");
        fs::write(&f, [0xe9, b'\r', b'\n']).unwrap();
        let mut doc = Doc::open(&f, 80).unwrap();
        assert!(doc.suggest_utf8() && !doc.is_dirty());
        doc.convert_to_utf8();
        assert!(doc.is_dirty() && !doc.suggest_utf8());
        assert_eq!(fs::read(&f).unwrap(), [0xe9, b'\r', b'\n'], "nothing written yet");
        doc.editor.insert("😀");
        doc.save().unwrap();
        assert_eq!(fs::read(&f).unwrap(), "😀é\r\n".as_bytes());

        for (name, bytes) in [("run.BAT", &[0xe9][..]), ("bin.txt", &[0xe9, 0]), ("utf8.txt", b"a")] {
            fs::write(d.join(name), bytes).unwrap();
            assert!(!Doc::open(&d.join(name), 80).unwrap().can_offer_utf8(), "{name}");
        }
    }

    #[test]
    fn utf16_with_a_bom_keeps_its_byte_order_and_line_breaks() {
        let d = dir("utf16");
        let f = d.join("a.txt");
        for unit in [u16::to_le_bytes, u16::to_be_bytes] {
            // The second U+FEFF is text, not another mark.
            let bytes = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(unit).collect() };
            fs::write(&f, bytes("\u{feff}\u{feff}é😀\r\ntwo\r\n")).unwrap();
            let mut doc = Doc::open(&f, 80).unwrap();
            assert_eq!(doc.editor.buf.text(), "\u{feff}é😀\ntwo\n");
            assert!(doc.legacy_encoding() == Some("UTF-16") && !doc.editor.buf.read_only);
            doc.editor.insert("x");
            doc.save().unwrap();
            assert_eq!(fs::read(&f).unwrap(), bytes("\u{feff}x\u{feff}é😀\r\ntwo\r\n"));
        }
        // NUL inside, a lone surrogate, half a unit.
        for broken in [&[0xff, 0xfe, 0, 0][..], &[0xff, 0xfe, 0, 0xd8], &[0xff, 0xfe, b'a']] {
            fs::write(&f, broken).unwrap();
            let mut doc = Doc::open(&f, 80).unwrap();
            assert!(doc.editor.buf.read_only, "{broken:?}");
            assert_eq!(doc.save(), Err(SaveError::ReadOnly));
        }
    }

    #[test]
    fn binary_opens_read_only_devices_and_missing_files_do_not_open() {
        let d = dir("refuse");
        // Not UTF-8 either: the NUL still wins.
        fs::write(d.join("nul.bin"), [0x63, 0x61, 0x66, 0xe9, 0]).unwrap();
        let mut doc = Doc::open(&d.join("nul.bin"), 80).unwrap();
        assert!(doc.editor.buf.read_only);
        doc.editor.insert("x");
        doc.editor.buf.select_all();
        doc.editor.buf.indent(false, false);
        doc.editor.buf.backspace(false);
        doc.editor.buf.delete(false);
        doc.editor.buf.newline(true);
        doc.editor.sort_lines();
        assert_eq!(doc.editor.buf.cut().as_deref(), Some("caf\u{e9}\0"));
        assert_eq!((doc.editor.buf.text(), doc.is_dirty()), ("caf\u{e9}\0", false));
        assert_eq!(doc.save(), Err(SaveError::ReadOnly));
        assert_eq!(doc.save_as(&d.join("copy.txt")), Err(SaveError::ReadOnly));
        assert!(!d.join("copy.txt").exists());
        assert_eq!(fs::read(d.join("nul.bin")).unwrap(), [0x63, 0x61, 0x66, 0xe9, 0]);
        // A device, like a pipe, is not a file to read.
        assert_eq!(Doc::open(Path::new("/dev/null"), 80).err(), Some(OpenError::NotText));
        assert!(matches!(
            Doc::open(&d.join("nope.md"), 80).err(),
            Some(OpenError::Io(_))
        ));
    }

    #[test]
    fn a_file_over_the_limit_opens_only_its_end_and_is_never_written() {
        let d = dir("tail");
        let f = d.join("big.log");
        fs::write(&f, "first\nsecond\nação\nlast\n").unwrap();
        let mut tabs = Tabs {
            max_bytes: 11,
            ..Tabs::default()
        };
        assert_eq!(tabs.open(&f, 80), Err(OpenError::TooBig));
        tabs.open_tail(&f, 80).unwrap();
        let doc = tabs.active().unwrap();
        // The cut fell inside "ação": it starts at the next line and is still UTF-8.
        assert_eq!(doc.editor.buf.text(), "last\n");
        assert!(doc.partial == Some(11) && doc.editor.buf.read_only && doc.legacy_encoding().is_none());
        assert_eq!(doc.save(), Err(SaveError::ReadOnly));
        assert_eq!(doc.save_as(&f), Err(SaveError::ReadOnly));
        assert_eq!(fs::read_to_string(&f).unwrap(), "first\nsecond\nação\nlast\n");

        // One long line cut inside a character, and a character still half written at the end.
        fs::write(&f, b"aaaa\xc3\xa7bc\xc3").unwrap();
        let doc = Doc::open_tail(&f, 80, 4).unwrap();
        assert_eq!((doc.editor.buf.text(), doc.legacy_encoding()), ("bc", None));

        let utf16: Vec<u8> = std::iter::once(0xfeff)
            .chain("one\ntwo\nsix\n".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(&f, utf16).unwrap();
        let doc = Doc::open_tail(&f, 80, 13).unwrap();
        assert_eq!(
            (doc.editor.buf.text(), doc.legacy_encoding()),
            ("six\n", Some("UTF-16"))
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_type_can_be_chosen_until_save_as_goes_by_the_name() {
        let d = dir("set-type");
        let mut doc = Doc::untitled(80);
        assert_eq!(doc.save_name(), "untitled.md");
        doc.set_type("untitled.rs");
        assert!(!doc.is_markdown());
        assert_eq!(doc.save_name(), "untitled.rs");
        doc.save_as(&d.join("note.md")).unwrap();
        assert!(doc.is_markdown());
        assert_eq!(doc.save_name(), "note.md");
    }

    #[test]
    fn an_untitled_text_needs_a_name_and_save_as_gives_it_one() {
        let d = dir("untitled");
        let mut doc = Doc::untitled(80);
        assert_eq!((doc.title().as_str(), doc.save()), ("", Err(SaveError::NoPath)));
        doc.editor.insert("hello");
        doc.save_as(&d.join("note.md")).unwrap();
        assert_eq!((doc.title().as_str(), doc.is_dirty()), ("note.md", false));
        assert_eq!(fs::read_to_string(d.join("note.md")).unwrap(), "hello");
        doc.editor.insert("!");
        doc.save().unwrap();
        assert_eq!(fs::read_to_string(d.join("note.md")).unwrap(), "hello!");
    }

    #[test]
    fn json_and_xml_are_checked_for_the_first_error_only() {
        let (done, loaded) = std::sync::mpsc::channel();
        crate::highlight::load_in_background(move || done.send(()).unwrap());
        loaded.recv().unwrap();
        let marked = |name: &str, text: &str| {
            let mut doc = Doc::untitled(80);
            doc.editor.load(text);
            doc.set_type(name);
            doc.relint(|_| false);
            // Current even with nothing found, or the window would check again for ever.
            assert_eq!(doc.linted, Some(doc.lint_key()), "{text}");
            assert!(doc.problems.len() <= 1);
            doc.problems.first().map(|p| {
                assert_eq!(p.rule, crate::lint::SYNTAX);
                assert!(!doc.syntax_error.is_empty());
                text[p.range.clone()].to_string()
            })
        };
        assert_eq!(marked("a.json", "{\"é\" 1}").as_deref(), Some("1"));
        assert_eq!(marked("a.json", "{\"a\":1,\n}").as_deref(), Some("}"));
        // Nothing to underline where the parser stopped: the last character before it is.
        assert_eq!(marked("a.json", "{\"a\":\n").as_deref(), Some(":"));
        assert_eq!(marked("a.json", "[\"x\n\"]").as_deref(), Some("x"));
        assert_eq!(marked("a.xml", "<a>\n</b>").as_deref(), Some("<"));
        for (name, text) in [
            ("a.json", "// c\n[1]\n"),
            ("a.json", " \n"),
            ("a.xml", ""),
            ("a.xml", "<!DOCTYPE a><a>"),
            ("a.xml", "<a/>"),
        ] {
            assert_eq!(marked(name, text), None, "{text}");
        }
    }

    #[test]
    fn a_save_formats_only_the_kinds_asked_for() {
        let (done, loaded) = std::sync::mpsc::channel();
        crate::highlight::load_in_background(move || done.send(()).unwrap());
        loaded.recv().unwrap();
        let d = dir("auto-format");
        let on = AutoFormat {
            markdown: false,
            json: true,
            xml: true,
        };
        let saved = |name: &str, text: &str, auto_format: AutoFormat| {
            // Typed as plain text, then saved under another name: the name written decides.
            let mut doc = Doc::untitled(80);
            doc.set_type("a.txt");
            doc.editor.load(text);
            doc.auto_format = auto_format;
            doc.save_as(&d.join(name)).unwrap();
            fs::read_to_string(d.join(name)).unwrap()
        };
        assert_eq!(saved("a.json", "[1]\n", on), "[\n    1\n]\n");
        assert_eq!(saved("a.xml", "<a><b/></a>", on), "<a>\n    <b/>\n</a>");
        assert_eq!(saved("off.json", "[1]", AutoFormat::default()), "[1]");
        assert_eq!(saved("off.xml", "<a><b/></a>", AutoFormat::default()), "<a><b/></a>");
        // Left byte for byte: broken, and not safe to re-indent.
        for (name, text) in [("bad.json", "[1,]"), ("mixed.xml", "<a>hi <b/></a>")] {
            assert_eq!(saved(name, text, on), text);
        }
        assert_eq!(saved("a.txt", "[1]", on), "[1]");
        let markdown = AutoFormat { markdown: true, ..on };
        assert_eq!(saved("a.md", "# T\ntext", markdown), "# T\n\ntext\n");
        assert_eq!(saved("off.md", "# T\ntext", on), "# T\ntext");
    }

    #[test]
    fn opening_the_same_file_twice_shows_the_same_tab() {
        let d = dir("same");
        fs::write(d.join("a.md"), "a").unwrap();
        fs::write(d.join("b.md"), "b").unwrap();
        let mut tabs = Tabs::default();
        assert_eq!(tabs.open(&d.join("a.md"), 80), Ok(true));
        assert_eq!(tabs.open(&d.join("b.md"), 80), Ok(true));
        assert_eq!(tabs.open(&d.join("./a.md"), 80), Ok(false));
        assert_eq!((tabs.len(), tabs.active_index()), (2, 0));
    }

    #[test]
    fn closing_keeps_the_right_tab_showing_and_stepping_wraps() {
        let mut tabs = Tabs::default();
        for _ in 0..4 {
            tabs.add(Doc::untitled(80));
        }
        tabs.activate(2);
        tabs.close(0);
        assert_eq!(tabs.active_index(), 1, "the same document, one place to the left");
        tabs.close(1);
        assert_eq!(tabs.active_index(), 1, "the one that was on the right");
        tabs.step(true);
        assert_eq!(tabs.active_index(), 0);
        tabs.step(false);
        assert_eq!(tabs.active_index(), 1);
        tabs.close(1);
        tabs.close(0);
        assert!(tabs.is_empty() && tabs.active().is_none());
        assert!(tabs.close(0).is_none());
    }

    #[test]
    fn save_all_stops_at_the_first_file_that_cannot_be_saved() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("saveall");
        let mut tabs = Tabs::default();
        for name in ["a.md", "locked.md", "c.md"] {
            fs::write(d.join(name), "old").unwrap();
            tabs.open(&d.join(name), 80).unwrap();
            tabs.active().unwrap().editor.insert("new ");
        }
        fs::set_permissions(d.join("locked.md"), fs::Permissions::from_mode(0o444)).unwrap();
        let (written, failed) = tabs.save_all();
        assert_eq!(written, [d.join("a.md")]);
        assert_eq!(failed, Some((1, SaveError::ReadOnly)));
        assert_eq!(tabs.dirty(), [1, 2]);
        assert_eq!(fs::read_to_string(d.join("c.md")).unwrap(), "old");
    }

    #[test]
    fn saving_a_dangling_link_creates_its_target() {
        let d = dir("dangling");
        std::os::unix::fs::symlink("target.md", d.join("link.md")).unwrap();
        let mut doc = Doc::new_file(&d.join("link.md"), 80);
        doc.editor.insert("x");
        doc.save().unwrap();
        assert!(d.join("link.md").is_symlink());
        assert_eq!(fs::read_to_string(d.join("target.md")).unwrap(), "x");
    }

    #[test]
    fn save_as_leaves_the_view_only_for_markdown_and_finds_the_other_tab() {
        let d = dir("saveas-view");
        fs::write(d.join("b.md"), "b").unwrap();
        let mut tabs = Tabs::default();
        tabs.open(&d.join("b.md"), 80).unwrap();
        tabs.add(Doc::untitled(80));
        let doc = tabs.active().unwrap();
        doc.view = true;
        doc.save_as(&d.join("n.txt")).unwrap();
        assert!(!doc.view);
        let id = doc.id;
        doc.save_as(&d.join("b.md")).unwrap();
        assert_eq!(tabs.position_of(&d.join("b.md"), Some(id)), Some(0));
    }

    #[test]
    fn pinned_tabs_come_first_and_the_open_tab_stays_open() {
        let mut tabs = Tabs::default();
        for _ in 0..4 {
            tabs.add(Doc::untitled(80));
        }
        let ids = |t: &Tabs| t.docs().iter().map(|d| d.id).collect::<Vec<_>>();
        let [a, b, c, d] = ids(&tabs)[..] else { panic!() };
        tabs.activate(1);
        tabs.set_pinned(2, true);
        tabs.set_pinned(3, true);
        assert_eq!(ids(&tabs), [c, d, a, b]);
        assert_eq!(tabs.docs()[tabs.active_index()].id, b);
        tabs.set_pinned(0, false);
        assert_eq!(ids(&tabs), [d, c, a, b]);
        assert!(!tabs.docs()[1].pinned);
    }

    #[test]
    fn a_moved_tab_stays_on_its_side_of_the_pins() {
        let mut tabs = Tabs::default();
        for _ in 0..4 {
            tabs.add(Doc::untitled(80));
        }
        let ids = |t: &Tabs| t.docs().iter().map(|d| d.id).collect::<Vec<_>>();
        let [a, b, c, d] = ids(&tabs)[..] else { panic!() };
        tabs.set_pinned(0, true);
        tabs.activate(1);
        tabs.move_tab(1, 3);
        assert_eq!(ids(&tabs), [a, c, d, b]);
        assert_eq!(tabs.docs()[tabs.active_index()].id, b);
        tabs.move_tab(3, 0);
        assert_eq!(ids(&tabs), [a, b, c, d], "not in front of the pinned one");
        tabs.move_tab(0, 3);
        assert_eq!(ids(&tabs), [a, b, c, d], "a pinned tab stays among the pinned");
        tabs.move_tab(9, 0);
        assert_eq!(ids(&tabs), [a, b, c, d]);
    }

    #[test]
    fn closing_beside_a_tab_keeps_pinned_and_unsaved_ones() {
        let mut tabs = Tabs::default();
        for _ in 0..5 {
            tabs.add(Doc::untitled(80));
        }
        let ids = |t: &Tabs| t.docs().iter().map(|d| d.id).collect::<Vec<_>>();
        let [a, b, c, d, e] = ids(&tabs)[..] else { panic!() };
        tabs.set_pinned(0, true);
        tabs.activate(3);
        tabs.active().unwrap().editor.insert("x");
        tabs.activate(4);
        tabs.close_beside(2, true);
        assert_eq!(ids(&tabs), [a, b, c, d]);
        assert_eq!(tabs.docs()[tabs.active_index()].id, c);
        tabs.close_beside(2, false);
        assert_eq!(ids(&tabs), [a, c, d]);
        assert!(![b, e].iter().any(|id| tabs.index_of(*id).is_some()));
    }

    #[test]
    fn closed_tabs_come_back_latest_first_and_only_if_the_file_is_there() {
        let dir = std::env::temp_dir().join(format!("fastedit-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [a, b, gone] = ["a", "b", "gone"].map(|n| dir.join(n));
        let mut tabs = Tabs::default();
        for path in [&a, &b, &gone] {
            std::fs::write(path, "x").unwrap();
            tabs.open(path, 80).unwrap();
        }
        tabs.add(Doc::untitled(80));
        assert!(!tabs.can_reopen());
        while !tabs.is_empty() {
            tabs.dismiss(0);
        }
        std::fs::remove_file(&gone).unwrap();
        assert_eq!(tabs.reopen_next(), Some(b.clone()));
        tabs.open(&a, 80).unwrap();
        assert_eq!(tabs.reopen_next(), None, "a is open again, the other is gone");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dirty_lists_the_tabs_with_unsaved_changes() {
        let mut tabs = Tabs::default();
        tabs.add(Doc::untitled(80));
        tabs.add(Doc::untitled(80));
        tabs.active().unwrap().editor.insert("x");
        assert_eq!(tabs.dirty(), [1]);
    }

    #[test]
    fn compare_rows_are_stale_after_an_edit_until_made_again() {
        let mut doc = Doc::untitled(80);
        doc.editor.load("a\nb\n");
        doc.attach_compare("k", "old", "a.md", "a\r\nc\n");
        assert!(doc.compare_current() && doc.compare_shown && !doc.view);
        // A hunk taken now would point at the lines of the old text: the app drops the click while this is false.
        doc.editor.replace_range(0..0, "x\n");
        assert!(!doc.compare_current());
        assert!(doc.refresh_compare() && doc.compare_current());
        assert!(!doc.refresh_compare());
    }
}
