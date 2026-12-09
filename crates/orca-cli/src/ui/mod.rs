//! Terminal output: Spectre-style markup, the console writer, tables/panels and prompts.

pub mod console;
pub mod markup;
pub mod picker;
pub mod prompt;
pub mod theme;
pub mod widgets;

pub use console::Console;
