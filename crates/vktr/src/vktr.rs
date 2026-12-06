//! The `vktr` host CLI. It never opens the database: it runs `vekktord`'s console commands and
//! reads the pid and port files `vekktord run` writes.

pub mod cli;
pub mod daemon;
pub mod lock;
pub mod probe;
pub mod process;
pub mod provider;
pub mod release;
