use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use claude_agent_sdk::{Options, Query};
use codex_app_server::CodexClient;
use codex_app_server::generated::clientrequest::{ClientInfo, InitializeParams};
use codex_app_server::generated::getaccountratelimitsresponse::GetAccountRateLimitsResponse;
use codex_app_server::generated::initializeresponse::InitializeResponse;
use laravel::db::{self, Json};
use laravel::model::update;
use laravel::time::{Timestamp, ToSpan};
use protocol::{
    Entity, ProviderUsage, UsageUnavailable, UsageUnavailableReason, UsageWindow, UsageWindowKind,
};
use serde_json::Value;

use crate::changes;
use crate::codex_install;
use crate::commands::WRITE_ATTEMPTS;
use crate::git;
use crate::models::ProviderStatus;
use crate::provider_sandbox;
use crate::worktrees::stored_precision;

const SESSION_MINS: i64 = 5 * 60;
const WEEK_MINS: i64 = 7 * 24 * 60;
const MONTH_MINS: i64 = 30 * 24 * 60;
const READ_TIMEOUT_SECONDS: i64 = 20;
const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum UsageRead {
    Windows(Vec<UsageWindow>),
    Unsupported,
    ProbeFailed,
}

/// `get_usage` from the Claude CLI; its percentages are already 0–100.
pub fn claude_windows(response: &Value) -> UsageRead {
    let limits = &response["rate_limits"];
    match response["rate_limits_available"].as_bool() {
        Some(true) if limits.is_object() => {}
        Some(true) => return UsageRead::ProbeFailed,
        _ => return UsageRead::Unsupported,
    }
    let mut windows = Vec::new();
    for (id, kind, label, mins) in [
        (
            "five_hour",
            UsageWindowKind::Session,
            "Session",
            SESSION_MINS,
        ),
        ("seven_day", UsageWindowKind::Weekly, "Weekly", WEEK_MINS),
    ] {
        let Some(utilization) = limits[id]["utilization"].as_f64() else {
            continue;
        };
        windows.push(UsageWindow {
            id: id.to_owned(),
            kind,
            label: label.to_owned(),
            used_percent: clamp_percent(utilization),
            resets_at: iso_time(&limits[id]["resets_at"]),
            window_duration_mins: Some(mins),
        });
    }
    for entry in limits["model_scoped"].as_array().into_iter().flatten() {
        let (Some(utilization), Some(name)) = (
            entry["utilization"].as_f64(),
            entry["display_name"].as_str(),
        ) else {
            continue;
        };
        windows.push(UsageWindow {
            id: format!("seven_day_{}", scope_token(name)),
            kind: UsageWindowKind::Weekly,
            label: format!("Weekly · {name}"),
            used_percent: clamp_percent(utilization),
            resets_at: iso_time(&entry["resets_at"]),
            window_duration_mins: Some(WEEK_MINS),
        });
    }
    if let Some(spend) = spend_percent(limits) {
        windows.push(UsageWindow {
            id: "monthly_spend".to_owned(),
            kind: UsageWindowKind::Monthly,
            label: "Monthly spend".to_owned(),
            used_percent: spend,
            resets_at: None,
            window_duration_mins: None,
        });
    }
    UsageRead::Windows(sorted(windows))
}

/// Lowercase, each run of other characters folded to `_`.
fn scope_token(name: &str) -> String {
    let mut token = String::with_capacity(name.len());
    let mut in_run = false;
    for character in name.to_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            token.push(character);
            in_run = false;
        } else if !in_run {
            token.push('_');
            in_run = true;
        }
    }
    token
}

fn percent_of(used: Option<f64>, limit: Option<f64>) -> Option<f64> {
    let (used, limit) = (used?, limit?);
    if used < 0.0 || limit <= 0.0 {
        return None;
    }
    let percent = used / limit * 100.0;
    percent.is_finite().then(|| clamp_percent(percent))
}

fn spend_percent(limits: &Value) -> Option<f64> {
    let spend = &limits["spend"];
    let (used, limit) = (&spend["used"], &spend["limit"]);
    fn currency(money: &Value) -> &str {
        money["currency"].as_str().map_or("", str::trim)
    }
    // minor-unit ratios need the same currency and scale; spend.percent is rounded
    if spend["enabled"].as_bool() == Some(true)
        && limit.is_object()
        && !currency(used).is_empty()
        && currency(used) == currency(limit)
        && used["exponent"] == limit["exponent"]
        && let Some(percent) = percent_of(
            used["amount_minor"].as_f64(),
            limit["amount_minor"].as_f64(),
        )
    {
        return Some(percent);
    }
    let extra = &limits["extra_usage"];
    if extra["is_enabled"].as_bool() != Some(true) {
        return None;
    }
    let percent = percent_of(
        extra["used_credits"].as_f64(),
        extra["monthly_limit"].as_f64(),
    )
    .or_else(|| extra["utilization"].as_f64())?;
    (percent.is_finite() && percent >= 0.0).then(|| clamp_percent(percent))
}

/// `account/rateLimits/read`. `primary` and `secondary` are positions, not durations: without
/// `windowDurationMins`, paid plans use 5-hour and weekly windows, Free and Go a monthly one.
pub fn codex_windows(result: &Value) -> UsageRead {
    let by_id = &result["rateLimitsByLimitId"]["codex"];
    let snapshot = if by_id.is_object() {
        by_id
    } else {
        &result["rateLimits"]
    };
    if !snapshot.is_object() {
        return UsageRead::ProbeFailed;
    }
    // model-specific limits would overwrite the main allowance
    if snapshot["limitId"]
        .as_str()
        .is_some_and(|limit| limit != "codex")
    {
        return UsageRead::Windows(Vec::new());
    }
    let monthly_plan = matches!(snapshot["planType"].as_str(), Some("free" | "go"));
    let primary_mins = if monthly_plan {
        MONTH_MINS
    } else {
        SESSION_MINS
    };
    let mut windows = Vec::new();
    for (id, fallback_mins) in [("primary", primary_mins), ("secondary", WEEK_MINS)] {
        let window = &snapshot[id];
        let Some(used) = window["usedPercent"]
            .as_f64()
            .filter(|used| used.is_finite())
        else {
            continue;
        };
        let mins = window["windowDurationMins"]
            .as_i64()
            .unwrap_or(fallback_mins);
        let kind = kind_for(mins);
        windows.push(UsageWindow {
            id: id.to_owned(),
            kind,
            label: label(kind).to_owned(),
            used_percent: clamp_percent(used),
            resets_at: seconds(&window["resetsAt"]),
            window_duration_mins: Some(mins),
        });
    }
    let individual = &snapshot["individualLimit"];
    if let Some(remaining) = individual["remainingPercent"]
        .as_f64()
        .filter(|remaining| remaining.is_finite())
    {
        windows.push(UsageWindow {
            id: "individual".to_owned(),
            kind: UsageWindowKind::Monthly,
            label: "Monthly credit limit".to_owned(),
            used_percent: clamp_percent(100.0 - remaining),
            resets_at: seconds(&individual["resetsAt"]),
            window_duration_mins: None,
        });
    }
    UsageRead::Windows(sorted(windows))
}

fn kind_for(mins: i64) -> UsageWindowKind {
    if mins >= MONTH_MINS {
        UsageWindowKind::Monthly
    } else if mins >= WEEK_MINS {
        UsageWindowKind::Weekly
    } else {
        UsageWindowKind::Session
    }
}

fn label(kind: UsageWindowKind) -> &'static str {
    match kind {
        UsageWindowKind::Session => "Session",
        UsageWindowKind::Weekly => "Weekly",
        UsageWindowKind::Monthly => "Monthly",
        UsageWindowKind::Other => "Other",
    }
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn iso_time(value: &Value) -> Option<Timestamp> {
    value
        .as_str()?
        .parse::<Timestamp>()
        .ok()
        .map(stored_precision)
}

/// Unix seconds; zero or less means no reset time.
fn seconds(value: &Value) -> Option<Timestamp> {
    let seconds = value.as_i64().filter(|seconds| *seconds > 0)?;
    Timestamp::from_second(seconds).ok()
}

fn kind_order(kind: UsageWindowKind) -> u8 {
    match kind {
        UsageWindowKind::Session => 0,
        UsageWindowKind::Weekly => 1,
        UsageWindowKind::Monthly => 2,
        UsageWindowKind::Other => 3,
    }
}

fn sorted(mut windows: Vec<UsageWindow>) -> Vec<UsageWindow> {
    windows.sort_by(|a, b| {
        kind_order(a.kind)
            .cmp(&kind_order(b.kind))
            .then_with(|| a.id.cmp(&b.id))
    });
    windows
}

/// A read's result against what was stored. A window missing its reset time or duration keeps
/// the earlier one; a failed read keeps showing the last windows, dated when they were read.
pub fn settle(previous: Option<&ProviderUsage>, read: UsageRead, now: Timestamp) -> ProviderUsage {
    match read {
        UsageRead::Windows(windows) => {
            let windows = windows
                .into_iter()
                .map(|mut window| {
                    let earlier = previous
                        .and_then(|usage| usage.windows.iter().find(|old| old.id == window.id));
                    if let Some(earlier) = earlier {
                        window.resets_at = window.resets_at.or(earlier.resets_at);
                        window.window_duration_mins =
                            window.window_duration_mins.or(earlier.window_duration_mins);
                    }
                    window
                })
                .collect();
            ProviderUsage {
                checked_at: now,
                windows: sorted(windows),
                unavailable: None,
            }
        }
        UsageRead::Unsupported => unavailable(now, UsageUnavailableReason::Unsupported),
        UsageRead::ProbeFailed => match previous {
            Some(previous) if !previous.windows.is_empty() => ProviderUsage {
                checked_at: previous.checked_at,
                windows: previous.windows.clone(),
                unavailable: Some(UsageUnavailable {
                    reason: UsageUnavailableReason::ProbeFailed,
                    message: None,
                }),
            },
            _ => unavailable(now, UsageUnavailableReason::ProbeFailed),
        },
    }
}

fn unavailable(now: Timestamp, reason: UsageUnavailableReason) -> ProviderUsage {
    ProviderUsage {
        checked_at: now,
        windows: Vec::new(),
        unavailable: Some(UsageUnavailable {
            reason,
            message: None,
        }),
    }
}

/// Reads the provider's usage and stores it, for a signed-in provider only.
pub async fn read(provider: protocol::Provider) -> laravel::Result<()> {
    let signed_in = ProviderStatus::find(provider.as_str().to_owned())
        .await?
        .is_some_and(|status| status.signed_in);
    if !signed_in {
        return Ok(());
    }
    let read = match provider {
        protocol::Provider::Claude => read_claude().await,
        protocol::Provider::Codex => read_codex().await,
    };
    db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut status) = ProviderStatus::find(provider.as_str().to_owned()).await? else {
            return Ok(());
        };
        if !status.signed_in {
            return Ok(());
        }
        let previous = status.usage.as_ref().map(|usage| &usage.0);
        let usage = settle(
            previous,
            read.clone(),
            stored_precision(laravel::now().timestamp()),
        );
        update!(status {
            usage: Some(Json(usage))
        })
        .await?;
        changes::record(Entity::ProviderStatus(protocol::ProviderStatus::try_from(
            &status,
        )?))
        .await?;
        Ok(())
    })
    .await
}

/// A bare session: no hooks, no MCP servers, no permission callback. It only reads usage.
pub(crate) async fn claude_probe(models: bool) -> Option<Value> {
    let cwd = crate::home::user_home();
    let cli_path = PathBuf::from("claude");
    let temp_dirs = Arc::new(Mutex::new(Vec::new()));
    let wrap_dirs = temp_dirs.clone();
    let wrap_cwd = cwd.clone();
    let options = Options {
        cli_path,
        cwd,
        model: None,
        resume: None,
        fork: None,
        append_system_prompt: None,
        mcp_config: None,
        hooks: Vec::new(),
        can_use_tool: None,
        env: provider_sandbox::claude_env().await,
        wrap: Some(Box::new(move |program, args| {
            let wrapped =
                provider_sandbox::wrap(protocol::Provider::Claude, &program, &args, &wrap_cwd)?;
            if let Some(dir) = wrapped.temp_dir {
                wrap_dirs.lock().expect("temp dirs lock").push(dir);
            }
            Ok(claude_agent_sdk::WrappedCli {
                program: wrapped.program,
                args: wrapped.args,
                env_remove: wrapped.env_remove,
            })
        })),
        permission_mode: None,
        forward_subagent_text: false,
        max_buffer_size: MAX_FRAME_BYTES,
        stderr: None,
    };
    let read = laravel::task::timeout(READ_TIMEOUT_SECONDS.seconds(), async {
        let query = Query::start(options).await?;
        let response = if models {
            Ok(serde_json::json!({"models":query.models(),"commands":query.commands()}))
        } else {
            query.control("get_usage", serde_json::Map::new()).await
        };
        query.close().await;
        response
    })
    .await;
    let dirs = std::mem::take(&mut *temp_dirs.lock().expect("temp dirs lock"));
    for dir in dirs {
        tokio::fs::remove_dir_all(dir).await.ok();
    }
    match read {
        Ok(Ok(response)) => Some(response),
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "failed to read claude probe");
            None
        }
        Err(_) => {
            tracing::warn!("claude probe read timed out");
            None
        }
    }
}

async fn read_claude() -> UsageRead {
    claude_probe(false)
        .await
        .as_ref()
        .map_or(UsageRead::ProbeFailed, claude_windows)
}

async fn read_codex() -> UsageRead {
    let Some(binary) = codex_install::executable(&git::runner_home()) else {
        return UsageRead::ProbeFailed;
    };
    let client = match spawn_codex(&binary) {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(error = %error, "failed to start codex");
            return UsageRead::ProbeFailed;
        }
    };
    let read = laravel::task::timeout(READ_TIMEOUT_SECONDS.seconds(), async {
        initialize_codex(&client).await?;
        let limits = client
            .request::<_, GetAccountRateLimitsResponse>("account/rateLimits/read", ())
            .await?;
        anyhow::Ok(limits)
    })
    .await;
    client.shutdown().await;
    match read {
        Ok(Ok(result)) => match serde_json::to_value(&result) {
            Ok(result) => codex_windows(&result),
            Err(_) => UsageRead::ProbeFailed,
        },
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "failed to read codex usage");
            UsageRead::ProbeFailed
        }
        Err(_) => {
            tracing::warn!("codex usage read timed out");
            UsageRead::ProbeFailed
        }
    }
}

/// A sandboxed `codex app-server` in the user's home.
pub fn spawn_codex(binary: &Path) -> anyhow::Result<CodexClient> {
    let home = crate::home::user_home();
    let command = provider_sandbox::wrap(
        protocol::Provider::Codex,
        binary,
        &["app-server".into()],
        &home,
    )?;
    CodexClient::spawn(
        &command,
        &home,
        &provider_sandbox::env(protocol::Provider::Codex),
    )
}

pub async fn initialize_codex(client: &CodexClient) -> anyhow::Result<()> {
    let params = InitializeParams {
        client_info: ClientInfo {
            name: "vekktord".into(),
            title: None,
            version: env!("CARGO_PKG_VERSION").into(),
        },
        capabilities: None,
    };
    let _: InitializeResponse = client.request("initialize", params).await?;
    client.notify("initialized", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: &str, resets_at: Option<Timestamp>) -> UsageWindow {
        UsageWindow {
            id: id.to_owned(),
            kind: UsageWindowKind::Session,
            label: "Session".to_owned(),
            used_percent: 10.0,
            resets_at,
            window_duration_mins: None,
        }
    }

    #[test]
    fn a_failed_read_keeps_the_last_windows_and_their_date() {
        let then = Timestamp::from_second(1_000).unwrap();
        let now = Timestamp::from_second(2_000).unwrap();
        let previous = ProviderUsage {
            checked_at: then,
            windows: vec![window("five_hour", None)],
            unavailable: None,
        };
        let settled = settle(Some(&previous), UsageRead::ProbeFailed, now);
        assert_eq!((settled.checked_at, settled.windows.len()), (then, 1));
        assert_eq!(
            settled.unavailable.map(|unavailable| unavailable.reason),
            Some(UsageUnavailableReason::ProbeFailed)
        );
        let fresh = settle(None, UsageRead::ProbeFailed, now);
        assert_eq!((fresh.checked_at, fresh.windows.len()), (now, 0));
    }

    #[test]
    fn a_window_without_a_reset_time_keeps_the_earlier_one() {
        let reset = Timestamp::from_second(5_000).unwrap();
        let now = Timestamp::from_second(2_000).unwrap();
        let previous = ProviderUsage {
            checked_at: now,
            windows: vec![window("five_hour", Some(reset))],
            unavailable: None,
        };
        let settled = settle(
            Some(&previous),
            UsageRead::Windows(vec![window("five_hour", None)]),
            now,
        );
        assert_eq!(settled.windows[0].resets_at, Some(reset));
        assert!(settled.unavailable.is_none());
    }

    #[test]
    fn scope_tokens_fold_other_characters() {
        assert_eq!(scope_token("Claude Opus 5.5"), "claude_opus_5_5");
    }
}
