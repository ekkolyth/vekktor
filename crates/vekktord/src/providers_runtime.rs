use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use laravel::container::singleton;
use providers::{Provider, SessionRegistry};

pub struct ProviderFactory {
    claude: Arc<dyn Provider>,
    // replaced after a managed Codex install or update moves the binary
    codex: RwLock<Arc<dyn Provider>>,
    registry: SessionRegistry,
}

impl ProviderFactory {
    pub fn new(claude: Arc<dyn Provider>, codex: Arc<dyn Provider>) -> Self {
        Self {
            claude,
            codex: RwLock::new(codex),
            registry: SessionRegistry::new(SessionRegistry::IDLE),
        }
    }

    pub fn provider(&self, kind: protocol::Provider) -> Arc<dyn Provider> {
        match kind {
            protocol::Provider::Claude => Arc::clone(&self.claude),
            protocol::Provider::Codex => {
                Arc::clone(&self.codex.read().expect("codex provider lock"))
            }
        }
    }

    pub fn set_codex(&self, codex: Arc<dyn Provider>) {
        *self.codex.write().expect("codex provider lock") = codex;
    }

    pub fn registry(&self) -> &SessionRegistry {
        &self.registry
    }
}

/// The managed Codex under `home`, else `codex` from `PATH`. Read on every send, so an install
/// that lands mid-session is picked up.
pub fn codex_binary(home: &std::path::Path) -> PathBuf {
    crate::codex_install::executable(home).unwrap_or_else(|| "codex".into())
}

pub fn codex_provider(home: PathBuf) -> Arc<dyn Provider> {
    let mut provider = providers::codex::CodexProvider::new(Arc::new({
        let home = home.clone();
        move || Some(codex_binary(&home))
    }));
    provider.home = Some(home.join("providers"));
    Arc::new(provider)
}

#[singleton]
pub async fn provider_factory() -> laravel::Result<ProviderFactory> {
    let mut claude = providers::claude::ClaudeProvider::new("claude".into());
    claude.home = Some(crate::git::runner_home().join("providers"));
    Ok(ProviderFactory::new(
        Arc::new(claude),
        codex_provider(crate::git::runner_home()),
    ))
}
