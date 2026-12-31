pub mod attachments;
pub mod catalog;
pub mod checklist;
pub mod cli;
mod entities;
pub mod home;
mod ids;
mod mcp;
pub use mcp::*;
mod requests;
pub mod skill_mention;
mod stream;
pub mod text;

pub use entities::*;
pub use ids::*;
pub use requests::*;
pub use stream::*;

pub const PROTOCOL_VERSION: u32 = 4;
/// Every client request carries this header with `PROTOCOL_VERSION`; the daemon answers a
/// different version with `409 version_mismatch` and its own version in the same header.
pub const PROTOCOL_HEADER: &str = "x-vekktor-protocol";

pub type Timestamp = jiff::Timestamp;

pub const BACKGROUND_NOTICE: &str = "[background] ";
