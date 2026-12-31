use crate::{CommandId, Provider};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub transport: McpTransport,
    pub providers: Vec<Provider>,
    pub source: Option<Provider>,
    pub secret_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransport {
    Http { url: String, oauth: bool },
    Stdio { command: String, args: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpStatus {
    pub server: McpServer,
    pub claude: McpState,
    pub codex: McpState,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpState {
    Disabled,
    Unchecked,
    Connected,
    SignInRequired,
    Failed,
}

#[derive(Serialize, Deserialize)]
pub struct ChangeMcp {
    pub command_id: CommandId,
    pub action: McpAction,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpAction {
    Save {
        server: McpServer,
        secrets: Option<BTreeMap<String, String>>,
    },
    Remove {
        name: String,
    },
    SignOut {
        name: String,
    },
    FinishLogin {
        name: String,
        callback_url: String,
    },
}

#[derive(Serialize, Deserialize)]
pub struct McpLogin {
    pub authorization_url: String,
}
