use laravel::config::Section;

#[derive(Debug, Clone, Section)]
pub struct Sentry {
    #[env("SENTRY_DSN")]
    pub dsn: Option<String>,
}

/// The `vktr` binary that installs and updates providers; `vktr launch` sets it.
#[derive(Debug, Clone, Section)]
pub struct Vktr {
    #[env("VKTR_BIN", default = "vktr")]
    pub bin: String,
}
