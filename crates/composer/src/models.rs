use protocol::Provider;
pub use protocol::catalog::{Model, models};

pub const PROVIDER_NAMES: [(Provider, &str); 2] =
    [(Provider::Claude, "Claude"), (Provider::Codex, "Codex")];

/// The model's name, or the id itself for a model this build doesn't know.
pub fn label(id: &str) -> &str {
    find(id).map_or(id, |(_, model)| model.label)
}

pub fn provider_of(id: &str) -> Option<Provider> {
    find(id).map(|(provider, _)| provider)
}

/// A new thread starts on the first Claude model.
pub fn default_model() -> &'static str {
    models(Provider::Claude)[0].id
}

fn find(id: &str) -> Option<(Provider, &'static Model)> {
    PROVIDER_NAMES.iter().find_map(|(provider, _)| {
        models(*provider)
            .iter()
            .find(|model| model.id == id)
            .map(|model| (*provider, model))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_match_ekkoos_and_unknown_ids_fall_back() {
        assert_eq!(
            models(Provider::Claude)
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            [
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "claude-fable-5-2",
                "claude-haiku-5-5"
            ]
        );
        assert_eq!(models(Provider::Codex).len(), 10);
        assert_eq!(label("gpt-6.2-sol"), "GPT-6.2 Sol");
        assert_eq!(
            label("some-new-model"),
            "some-new-model",
            "an unknown id shows as itself"
        );
        assert_eq!(provider_of("claude-haiku-5-5"), Some(Provider::Claude));
        assert_eq!(provider_of("nope"), None);
        assert_eq!(
            default_model(),
            "claude-opus-5-5",
            "a new thread defaults to the first Claude model"
        );
    }
}
