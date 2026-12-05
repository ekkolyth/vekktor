use serde::{Deserialize, Serialize};

/// A provider process group and its leader's start token. Daemon-internal: it never crosses the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pgid: i32,
    /// Tells the leader apart from a later process that reuses its pid (`providers::process::identity`).
    pub started: String,
}
