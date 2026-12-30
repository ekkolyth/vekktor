use crate::generated::clientrequest::{
    AskForApproval, ClientInfo, InitializeParams, SandboxMode, TextUserInputType,
    ThreadResumeParams, ThreadStartParams, TurnInterruptParams, TurnStartParams, TurnSteerParams,
    UserInput,
};
use serde_json::{Map, Value};

pub fn text(text: impl Into<String>) -> UserInput {
    UserInput::TextUserInput {
        text: text.into(),
        text_elements: Vec::new(),
        type_: TextUserInputType::Text,
    }
}

pub fn initialize() -> InitializeParams {
    InitializeParams {
        client_info: ClientInfo {
            name: "vekktor".into(),
            title: None,
            version: env!("CARGO_PKG_VERSION").into(),
        },
        capabilities: Some(crate::generated::clientrequest::InitializeCapabilities {
            experimental_api: true,
            ..Default::default()
        }),
    }
}

pub fn thread_start(
    cwd: String,
    model: String,
    developer_instructions: Option<String>,
    config: Option<Map<String, Value>>,
) -> ThreadStartParams {
    ThreadStartParams {
        cwd: Some(cwd),
        model: Some(model),
        approval_policy: Some(AskForApproval::Never),
        sandbox: Some(SandboxMode::DangerFullAccess),
        developer_instructions,
        config,
        ..Default::default()
    }
}

pub fn thread_resume(
    thread_id: String,
    cwd: String,
    model: String,
    developer_instructions: Option<String>,
    config: Option<Map<String, Value>>,
) -> ThreadResumeParams {
    ThreadResumeParams {
        thread_id,
        cwd: Some(cwd),
        model: Some(model),
        approval_policy: Some(AskForApproval::Never),
        sandbox: Some(SandboxMode::DangerFullAccess),
        developer_instructions,
        config,
        exclude_turns: Some(true),
        approvals_reviewer: None,
        base_instructions: None,
        model_provider: None,
        personality: None,
        service_tier: None,
    }
}

pub fn turn_start(thread_id: String, input: Vec<UserInput>) -> TurnStartParams {
    TurnStartParams {
        thread_id,
        input,
        approval_policy: None,
        approvals_reviewer: None,
        client_user_message_id: None,
        cwd: None,
        disabled_plugin_ids: None,
        effort: None,
        model: None,
        output_schema: None,
        parent_turn_id: None,
        personality: None,
        root_turn_id: None,
        sandbox_policy: None,
        service_tier: None,
        service_tier_for_turn: None,
        summary: None,
        tool_output: None,
        turn_trigger: None,
    }
}

pub fn turn_steer(
    thread_id: String,
    expected_turn_id: String,
    text_input: impl Into<String>,
) -> TurnSteerParams {
    TurnSteerParams {
        thread_id,
        expected_turn_id,
        input: vec![text(text_input)],
        client_user_message_id: None,
    }
}

pub fn turn_interrupt(thread_id: String, turn_id: String) -> TurnInterruptParams {
    TurnInterruptParams { thread_id, turn_id }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn turn_start_serializes_only_the_thread_and_input() {
        let params = turn_start("t".into(), vec![text("hi")]);
        assert_eq!(
            serde_json::to_value(params).unwrap(),
            json!({"input":[{"text":"hi","type":"text"}],"threadId":"t"})
        );
    }
}
