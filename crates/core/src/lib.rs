//! UI-independent logic: settings now, scanners/models later. Keep Slint out of this crate so a CLI can reuse it.
pub use code_edit::{buffer, wrap};
pub use fast_markdown_core::{highlight, markdown};

pub mod compare;
pub mod complete;
pub mod doc;
pub mod editor;
pub mod editorconfig;
pub mod files;
pub mod git;
pub mod html;
pub mod lint;
pub mod preview;
pub mod project;
pub mod settings;
pub mod spell;
pub mod syntax;
