use codex_app_server::generated::{
    getaccountratelimitsresponse, initializeresponse, servernotification as n,
    threadresumeresponse, threadstartresponse, turninterruptresponse, turnstartresponse,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/contracts");

fn check<T: DeserializeOwned>(value: &Value) -> Result<(), String> {
    serde_json::from_value::<T>(value.clone())
        .map(drop)
        .map_err(|e| e.to_string())
}

fn decode(method: &str, params: &Value) -> Result<(), String> {
    match method {
        "account/rateLimits/updated" => check::<n::AccountRateLimitsUpdatedNotification>(params),
        "account/updated" => check::<n::AccountUpdatedNotification>(params),
        "deprecationNotice" => check::<n::DeprecationNoticeNotification>(params),
        "error" => check::<n::ErrorNotification>(params),
        "item/agentMessage/delta" => check::<n::AgentMessageDeltaNotification>(params),
        "item/completed" => check::<n::ItemCompletedNotification>(params),
        "item/started" => check::<n::ItemStartedNotification>(params),
        "mcpServer/startupStatus/updated" => check::<n::McpServerStatusUpdatedNotification>(params),
        "remoteControl/status/changed" => {
            check::<n::RemoteControlStatusChangedNotification>(params)
        }
        "thread/goal/cleared" => check::<n::ThreadGoalClearedNotification>(params),
        "thread/started" => check::<n::ThreadStartedNotification>(params),
        "thread/status/changed" => check::<n::ThreadStatusChangedNotification>(params),
        "thread/tokenUsage/updated" => check::<n::ThreadTokenUsageUpdatedNotification>(params),
        "turn/completed" => check::<n::TurnCompletedNotification>(params),
        "turn/plan/updated" => check::<n::TurnPlanUpdatedNotification>(params),
        "turn/started" => check::<n::TurnStartedNotification>(params),
        other => Err(format!("no decode arm for {other}; add one")),
    }
}

fn lines(name: &str) -> Vec<(usize, Value)> {
    std::fs::read_to_string(format!("{DIR}/{name}"))
        .unwrap()
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, serde_json::from_str(l).unwrap()))
        .collect()
}

#[test]
fn every_notification_decodes_into_its_params_type() {
    let mut failures = Vec::new();
    for name in [
        "turn.jsonl",
        "resume.jsonl",
        "interrupt.jsonl",
        "subagents.jsonl",
        "checklist.jsonl",
    ] {
        for (line, frame) in lines(name) {
            let Some(method) = frame.get("method").and_then(Value::as_str) else {
                continue;
            };
            let result = decode(method, frame.get("params").unwrap_or(&Value::Null));
            let untagged = serde_json::from_value::<n::ServerNotification>(frame.clone()).is_ok();
            match (name, line) {
                ("checklist.jsonl", 24) => assert!(
                    result.is_err() && !untagged,
                    "the malformed recorded line must stay rejected"
                ),
                _ => {
                    if let Err(e) = result {
                        failures.push(format!("{name}:{line} {method}: {e}"));
                    }
                    if !untagged {
                        failures.push(format!(
                            "{name}:{line} {method}: untagged ServerNotification failed"
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn every_recorded_response_decodes() {
    let r: Value =
        serde_json::from_str(&std::fs::read_to_string(format!("{DIR}/responses.json")).unwrap())
            .unwrap();
    check::<initializeresponse::InitializeResponse>(&r["initialize"]).unwrap();
    check::<threadstartresponse::ThreadStartResponse>(&r["thread/start"]).unwrap();
    check::<threadresumeresponse::ThreadResumeResponse>(&r["thread/resume"]).unwrap();
    check::<turnstartresponse::TurnStartResponse>(&r["turn/start"]).unwrap();
    check::<turninterruptresponse::TurnInterruptResponse>(&r["turn/interrupt"]).unwrap();
    // the eleventh root, decoded where it is generated
    let limits: getaccountratelimitsresponse::GetAccountRateLimitsResponse =
        serde_json::from_value(r["account/rateLimits/read"].clone()).unwrap();
    assert_eq!(limits.rate_limits.limit_id.as_deref(), Some("codex"));
    assert_eq!(
        limits
            .rate_limits
            .primary
            .as_ref()
            .and_then(|w| w.resets_at),
        Some(1796405099)
    );
}
