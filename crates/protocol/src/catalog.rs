//! The models each provider offers, copied from EkkoOS `CODE_MODELS`
//! (`packages/core/src/code/utils/models.ts`). The daemon refuses any other model id.

use crate::Provider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
}

const fn model(id: &'static str, label: &'static str) -> Model {
    Model { id, label }
}

pub const CLAUDE_MODELS: &[Model] = &[
    model("claude-opus-5-5", "Opus 5.5"),
    model("claude-sonnet-5-5", "Sonnet 5.5"),
    model("claude-fable-5-2", "Fable 5.2"),
    model("claude-haiku-5-5", "Haiku 5.5"),
];

pub const CODEX_MODELS: &[Model] = &[
    model("gpt-6.2-sol", "GPT-6.2 Sol"),
    model("gpt-6.2-astra", "GPT-6.2 Astra"),
    model("gpt-6.1-terra", "GPT-6.1 Terra"),
    model("gpt-6.1-sol", "GPT-6.1 Sol"),
    model("gpt-6-astra", "GPT-6 Astra"),
    model("gpt-6-sol", "GPT-6 Sol"),
    model("gpt-6-luna", "GPT-6 Luna"),
    model("gpt-5.6-sol", "GPT-5.6 Sol"),
    model("gpt-5.6-terra", "GPT-5.6 Terra"),
    model("gpt-5.6-luna", "GPT-5.6 Luna"),
];

pub fn models(provider: Provider) -> &'static [Model] {
    match provider {
        Provider::Claude => CLAUDE_MODELS,
        Provider::Codex => CODEX_MODELS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_and_codex_models_match_ekkoos() {
        let ids = |provider| {
            models(provider)
                .iter()
                .map(|model| model.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(Provider::Claude),
            [
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "claude-fable-5-2",
                "claude-haiku-5-5"
            ]
        );
        assert_eq!(models(Provider::Codex).len(), 10);
        assert_eq!(models(Provider::Codex)[0].label, "GPT-6.2 Sol");
    }
}
