//! Claw TUI - Terminal User Interface
//!
//! 集中化 clippy 配置：所有子模块共享同一套 allow 规则，
//! 避免每个文件重复声明 16+ 行 boilerplate。

#![allow(
    clippy::unused_self,
    clippy::format_push_string,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    clippy::trivially_copy_pass_by_ref,
    clippy::similar_names,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::manual_let_else,
    clippy::match_same_arms,
    clippy::items_after_statements,
    clippy::module_name_repetitions,
    clippy::if_not_else,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    unused_imports
)]

pub mod app;
pub mod clipboard;
pub mod commands;
pub mod context_menu;
pub mod diff_viewer;
pub mod easing;
pub mod error;
pub mod error_recovery;
pub mod file_tree;
pub mod fuzzy;
pub mod help;
pub mod layout;
pub mod markdown;
pub mod memory_browser;
pub mod overlay;
pub mod panels;
pub mod progress;
pub mod resource_monitor;
pub mod selectors;
pub mod sidebar;
pub mod startup;
pub mod stress_test;
pub mod theme;
pub mod toast;
pub mod tool_viz;
pub mod ui;
pub mod utils;
pub mod welcome;

pub use app::*;
pub use clipboard::*;
pub use commands::*;
pub use context_menu::*;
pub use diff_viewer::*;
pub use easing::*;
pub use error::*;
pub use error_recovery::*;
pub use file_tree::*;
pub use fuzzy::*;
pub use help::*;
pub use layout::*;
pub use markdown::*;
pub use memory_browser::*;
pub use overlay::*;
pub use panels::*;
pub use progress::*;
pub use resource_monitor::*;
pub use selectors::*;
pub use sidebar::*;
pub use stress_test::*;
pub use theme::*;
pub use toast::*;
pub use tool_viz::*;
pub use ui::*;
pub use welcome::*;
