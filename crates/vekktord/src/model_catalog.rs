use crate::{errors::ApiError, models::ProviderStatus, threads, usage};
use codex_app_server::generated::clientrequest::ModelListParams;
use laravel::time::ToSpan;
use protocol::{AvailableModel, ModelOptions, Provider};
use serde_json::Value;

async fn codex_models() -> Option<Vec<Value>> {
    let binary = crate::codex_install::executable(&crate::git::runner_home())?;
    let client = usage::spawn_codex(&binary).ok()?;
    let result = laravel::task::timeout(8.seconds(), async {
        usage::initialize_codex(&client).await.ok()?;
        let mut cursor = None;
        let mut rows = Vec::new();
        loop {
            let page: Value = client
                .request(
                    "model/list",
                    ModelListParams {
                        cursor,
                        include_hidden: Some(false),
                        limit: Some(100),
                        model_provider: None,
                    },
                )
                .await
                .ok()?;
            rows.extend(page["data"].as_array()?.iter().cloned());
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                return Some(rows);
            }
        }
    })
    .await;
    client.shutdown().await;
    result.ok().flatten()
}

pub async fn discover(
    provider: Provider,
    version: Option<&str>,
) -> (Vec<AvailableModel>, Vec<String>) {
    let mut commands = vec![];
    let rows = match provider {
        Provider::Claude => usage::claude_probe(true).await.and_then(|v| {
            for item in v["commands"].as_array().into_iter().flatten() {
                let Some(name) = item["name"].as_str().or_else(|| item.as_str()) else {
                    continue;
                };
                let name = name.trim_start_matches('/');
                if !name.is_empty()
                    && !matches!(
                        name,
                        "login"
                            | "logout"
                            | "exit"
                            | "quit"
                            | "terminal-setup"
                            | "config"
                            | "status"
                            | "theme"
                            | "doctor"
                            | "vim"
                            | "install"
                            | "resume"
                            | "permissions"
                            | "add-dir"
                            | "upgrade"
                            | "release-notes"
                            | "ide"
                            | "mcp"
                            | "hooks"
                            | "help"
                    )
                    && item["isHidden"] != true
                    && item["type"] != "local-jsx"
                {
                    commands.push(name.to_owned());
                }
            }
            v["models"].as_array().cloned()
        }),
        Provider::Codex => codex_models().await,
    };
    let models = rows
        .unwrap_or_default()
        .iter()
        .filter_map(|row| parse(provider, row))
        .map(|mut model| {
            if let (Some(current), Some(minimum)) = (
                version.and_then(parts),
                model.requires_version.as_deref().and_then(parts),
            ) && current >= minimum
            {
                model.requires_version = None;
            }
            model
        })
        .collect();
    (models, commands)
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let mut numbers = version.trim_start_matches('v').split('.');
    Some([
        numbers.next()?.parse().ok()?,
        numbers.next()?.parse().ok()?,
        numbers.next()?.parse().ok()?,
    ])
}

fn parse(provider: Provider, row: &Value) -> Option<AvailableModel> {
    let claude = provider == Provider::Claude;
    let id = if claude {
        row["value"].as_str()
    } else {
        row["model"].as_str().or_else(|| row["id"].as_str())
    }?;
    if id.trim().is_empty() || row["hidden"] == true {
        return None;
    }
    let mut model = AvailableModel {
        id: id.into(),
        label: row["displayName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .into(),
        requires_version: row["minVersion"].as_str().map(str::to_owned),
        ..Default::default()
    };
    let levels = if claude {
        &row["supportedEffortLevels"]
    } else {
        &row["supportedReasoningEfforts"]
    };
    if !claude || row["supportsEffort"] == true {
        model.efforts = levels
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().or_else(|| v["reasoningEffort"].as_str()))
            .map(str::to_owned)
            .collect();
    }
    if claude {
        model.fast = row["supportsFastMode"] == true;
        model.adaptive_thinking = row["supportsAdaptiveThinking"] == true;
        model.thinking_toggle = row["supportsThinking"] == true && !model.adaptive_thinking;
        if row["supports1m"] == true || row["supports1MContext"] == true {
            model.context_windows = vec![200_000, 1_000_000];
        }
    } else {
        model.fast = row["additionalSpeedTiers"].as_array().is_some_and(|tiers| {
            tiers
                .iter()
                .any(|tier| tier == "fast" || tier == "priority")
        });
        if !model.efforts.is_empty() && row["supportsReasoningSummaries"] != false {
            model.summaries = ["auto", "concise", "detailed", "none"]
                .map(String::from)
                .into();
        }
    }
    Some(model)
}

pub async fn validate(provider: Provider, id: &str, options: &ModelOptions) -> laravel::Result<()> {
    let status = ProviderStatus::find(provider.as_str().to_owned()).await?;
    let live = status
        .as_ref()
        .and_then(|s| s.models.0.iter().find(|m| m.id == id));
    if let Some(model) = live {
        if model.requires_version.is_none()
            && options
                .effort
                .as_ref()
                .is_none_or(|e| model.efforts.contains(e))
            && options
                .summary
                .as_ref()
                .is_none_or(|s| model.summaries.contains(s))
            && (options.fast.is_none() || model.fast)
            && (options.thinking.is_none() || model.thinking_toggle)
            && options
                .context_tokens
                .is_none_or(|tokens| model.context_windows.contains(&tokens))
        {
            return Ok(());
        }
    } else if *options == ModelOptions::default() {
        return Ok(threads::require_model(provider, id)?);
    }
    Err(ApiError::Invalid("Those model settings are unavailable.".into()).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_adaptive_thinking_has_no_toggle() {
        let model=parse(Provider::Claude,&json!({"value":"opus","displayName":"Opus","supportsEffort":true,"supportedEffortLevels":["low","high"],"supportsAdaptiveThinking":true,"supportsThinking":true,"supportsFastMode":true,"supports1MContext":true})).unwrap();
        assert_eq!(model.efforts, ["low", "high"]);
        assert!(model.adaptive_thinking && model.fast && !model.thinking_toggle);
        assert_eq!(model.context_windows, [200_000, 1_000_000]);
    }

    #[test]
    fn codex_uses_the_returned_efforts_and_speed_tiers() {
        let model=parse(Provider::Codex,&json!({"model":"custom","supportedReasoningEfforts":[{"reasoningEffort":"medium"}],"additionalSpeedTiers":["fast"]})).unwrap();
        assert_eq!(model.efforts, ["medium"]);
        assert!(model.fast && model.context_windows.is_empty());
        assert!(parse(Provider::Codex, &json!({"id":"hidden","hidden":true})).is_none());
    }
}
