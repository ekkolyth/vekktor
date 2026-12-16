mod client;
pub mod generated;
pub mod params;
pub mod view;
pub use client::{
    CodexClient, Exit, MAX_FRAME_BYTES, REQUEST_USER_INPUT, RequestError, RpcError, ServerRequest,
};
pub const CODEX_PIN: &str = "30a9e69edd5c433dce81f5b81f16f141e27d546f";
pub const CODEX_VERSION: &str = "0.172.0";
