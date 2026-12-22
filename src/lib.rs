pub mod cli;
pub mod client;
pub mod daemon;
pub mod error;
pub mod files;
pub mod mentions;
pub mod registry;
pub mod store;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
