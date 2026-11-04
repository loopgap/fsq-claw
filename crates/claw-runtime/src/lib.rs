//! Claw Runtime - Agent loop and execution engine

pub mod agent;
pub mod backup;
pub mod capabilities;
pub mod checkpoint;
pub mod context;
pub mod controller;
pub mod facade;
pub mod intelligence;
pub mod logging;
#[cfg(all(feature = "robot", unix))]
mod microduck_health;
pub mod orchestrator;
pub mod projection;
pub mod scheduler;

pub mod heartbeat;
pub mod services;
pub mod session;
pub mod sop;
pub mod watchdog;

pub mod delay;
pub mod execution;
pub mod governance;
pub mod graph;
#[cfg(feature = "robot")]
pub mod robot;
pub mod task_pool;

pub use agent::*;
pub use backup::*;
pub use capabilities::*;
pub use checkpoint::*;
pub use context::*;
pub use controller::*;
pub use facade::*;
pub use intelligence::*;
pub use logging::{RuntimeLogEntry, RuntimeLogManager, RuntimeLogStatus};
pub use orchestrator::*;
pub use projection::*;
pub use scheduler::*;

pub use delay::*;
pub use execution::*;
pub use governance::*;
pub use graph::*;
pub use heartbeat::*;
#[cfg(feature = "robot")]
pub use robot::*;
pub use services::*;
pub use session::*;
pub use sop::*;
pub use task_pool::*;
pub use watchdog::*;
