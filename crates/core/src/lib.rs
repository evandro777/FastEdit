//! UI-independent logic: settings now, scanners/models later. Keep Slint out of this crate so a CLI can reuse it.
pub mod buffer;
pub mod complete;
pub mod doc;
pub mod editor;
pub mod editorconfig;
pub mod files;
pub mod highlight;
pub mod html;
pub mod lint;
pub mod markdown;
pub mod project;
pub mod settings;
pub mod wrap;
