//! Control requests: the ones this crate sends to the CLI and the ones the CLI sends back.
use crate::hooks::{
    CanUseTool, HookCallback, HookMatcher, PermissionResult, ToolPermissionContext,
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};

pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(60);

/// How the CLI answered a control request this crate sent.
pub(crate) enum Reply {
    Success(Value),
    Failure(String),
    Exited(Option<i32>),
}

pub(crate) fn request_frame(request_id: &str, request: Value) -> Value {
    json!({ "type": "control_request", "request_id": request_id, "request": request })
}

pub(crate) fn request_id(counter: u64) -> String {
    format!("req_{counter}_{}", hex::encode(rand::random::<[u8; 4]>()))
}

/// The callbacks the CLI can invoke, by the ids announced in `initialize`.
pub(crate) struct Callbacks {
    hooks: HashMap<String, HookCallback>,
    can_use_tool: Option<CanUseTool>,
}

impl Callbacks {
    pub(crate) fn new(hooks: Vec<HookMatcher>, can_use_tool: Option<CanUseTool>) -> (Self, Value) {
        let mut registered = HashMap::new();
        let mut by_event: Map<String, Value> = Map::new();
        for matcher in hooks {
            let mut ids = Vec::new();
            for callback in matcher.hooks {
                let id = format!("hook_{}", registered.len());
                registered.insert(id.clone(), callback);
                ids.push(id);
            }
            let mut entry = json!({ "matcher": matcher.matcher, "hookCallbackIds": ids });
            if let Some(timeout) = matcher.timeout_secs {
                entry["timeout"] = json!(timeout);
            }
            let event = serde_json::to_value(matcher.event)
                .ok()
                .and_then(|name| name.as_str().map(str::to_owned))
                .unwrap_or_default();
            by_event
                .entry(event)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .expect("hook entries are an array")
                .push(entry);
        }
        let hooks_config = if by_event.is_empty() {
            Value::Null
        } else {
            Value::Object(by_event)
        };
        (
            Self {
                hooks: registered,
                can_use_tool,
            },
            hooks_config,
        )
    }

    /// The `response` of a success reply, or the message of an error reply.
    pub(crate) async fn answer(&self, request: &Value) -> Result<Value, String> {
        let subtype = request["subtype"].as_str().unwrap_or_default();
        match subtype {
            "can_use_tool" => self.can_use_tool(request).await,
            "hook_callback" => self.hook_callback(request).await,
            other => Err(format!("Unsupported control request subtype: {other}")),
        }
    }

    async fn can_use_tool(&self, request: &Value) -> Result<Value, String> {
        let callback = self
            .can_use_tool
            .as_ref()
            .ok_or("canUseTool callback is not provided")?;
        let tool_name = request["tool_name"].as_str().unwrap_or_default().to_owned();
        let input = request["input"].clone();
        let context = ToolPermissionContext {
            agent_id: request["agent_id"].as_str().map(str::to_owned),
            tool_use_id: request["tool_use_id"].as_str().map(str::to_owned),
            permission_suggestions: Some(request["permission_suggestions"].clone())
                .filter(|suggestions| !suggestions.is_null()),
        };
        let result = callback(tool_name, input.clone(), context)
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(match result {
            PermissionResult::Allow {
                updated_input,
                updated_permissions,
            } => {
                let mut result =
                    json!({ "behavior": "allow", "updatedInput": updated_input.unwrap_or(input) });
                if let Some(rules) = updated_permissions {
                    result["updatedPermissions"] = Value::Array(rules);
                }
                result
            }
            PermissionResult::Deny { message, interrupt } => {
                let mut denial = json!({ "behavior": "deny", "message": message });
                if interrupt {
                    denial["interrupt"] = Value::Bool(true);
                }
                denial
            }
        })
    }

    async fn hook_callback(&self, request: &Value) -> Result<Value, String> {
        let id = request["callback_id"].as_str().unwrap_or_default();
        let callback = self
            .hooks
            .get(id)
            .ok_or_else(|| format!("No hook callback found for ID: {id}"))?;
        let tool_use_id = request["tool_use_id"].as_str().map(str::to_owned);
        callback(request["input"].clone(), tool_use_id)
            .await
            .map_err(|error| format!("{error:#}"))
    }
}

pub(crate) fn response_frame(request_id: &str, answer: Result<Value, String>) -> Value {
    let response = match answer {
        Ok(response) => {
            json!({ "subtype": "success", "request_id": request_id, "response": response })
        }
        Err(error) => json!({ "subtype": "error", "request_id": request_id, "error": error }),
    };
    json!({ "type": "control_response", "response": response })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unknown_subtype_or_hook_id_gets_an_error_reply() {
        let (callbacks, _) = Callbacks::new(Vec::new(), None);
        assert_eq!(
            callbacks.answer(&json!({"subtype": "mcp_message"})).await,
            Err("Unsupported control request subtype: mcp_message".to_owned())
        );
        assert_eq!(
            callbacks
                .answer(&json!({"subtype": "hook_callback", "callback_id": "hook_9"}))
                .await,
            Err("No hook callback found for ID: hook_9".to_owned())
        );
    }
}
