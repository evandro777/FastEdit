//! A code editor without a window: the app forwards keys and clicks to `editor::Editor` and draws the rows it reports.
pub mod buffer;
pub mod editor;
pub mod format;
pub mod highlight;
pub mod wrap;
