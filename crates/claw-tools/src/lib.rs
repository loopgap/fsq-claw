//! Claw Tools - Agent tool implementations

pub mod audit;
#[cfg(feature = "shell")]
pub mod bash;
#[cfg(feature = "network")]
pub mod fetch;
pub mod file;
pub mod glob;
pub mod grep;
pub mod hosted_plugin;
#[cfg(feature = "network")]
pub mod mcp;
#[cfg(unix)]
pub mod microduck_interact;
#[cfg(unix)]
pub mod microduck_skills;
pub mod registry;
#[cfg(feature = "robot")]
pub mod robot;
#[cfg(feature = "shell")]
pub mod shell;
pub mod skill_loader;

pub use audit::*;
#[cfg(feature = "shell")]
pub use bash::*;
#[cfg(feature = "network")]
pub use fetch::*;
pub use file::*;
pub use glob::*;
pub use grep::*;
pub use hosted_plugin::*;
#[cfg(feature = "network")]
pub use mcp::*;
#[cfg(unix)]
pub use microduck_interact::*;
#[cfg(unix)]
pub use microduck_skills::*;
pub use registry::*;
#[cfg(feature = "robot")]
pub use robot::*;
#[cfg(feature = "shell")]
pub use shell::*;
pub use skill_loader::*;
