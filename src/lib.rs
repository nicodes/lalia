mod agent_sessions;
mod attachments;
pub mod cli;
pub mod client;
pub mod daemon;
pub mod error;
pub mod files;
mod git_refs;
pub mod mentions;
mod plain;
mod programs;
pub mod registry;
pub mod store;
mod transcripts;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
