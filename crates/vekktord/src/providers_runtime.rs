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

#[singleton]
pub async fn provider_factory() -> laravel::Result<ProviderFactory> {
    Ok(ProviderFactory::new(
        Arc::new(providers::claude::ClaudeProvider::new("claude".into())),
        Arc::new(providers::codex::CodexProvider::new(Arc::new(|| {
            Some("codex".into())
        }))),
    ))
}
