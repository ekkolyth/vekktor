use serde_json::{Map, Value};

fn is_null(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_str) == Some("null")
}

/// Rewrites the two schema shapes typify cannot read: an `anyOf` with no null branch becomes
/// `oneOf`, and a bare `true` property or definition becomes `{}`.
pub fn patch(node: &mut Value) {
    match node {
        Value::Object(map) => {
            if let Some(Value::Array(branches)) = map.get("anyOf")
                && !branches.iter().any(is_null)
            {
                let any_of = map.remove("anyOf").expect("checked above");
                map.insert("oneOf".into(), any_of);
            }
            for key in ["properties", "definitions"] {
                if let Some(Value::Object(children)) = map.get_mut(key) {
                    for child in children.values_mut() {
                        if *child == Value::Bool(true) {
                            *child = Value::Object(Map::new());
                        }
                    }
                }
            }
            for child in map.values_mut() {
                patch(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(patch),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::patch;
    use serde_json::json;

    #[test]
    fn rewrites_non_null_any_of_and_bare_true_schemas() {
        let mut schema = json!({
            "definitions": { "Anything": true, "Pick": { "anyOf": [{ "type": "string" }, { "type": "integer" }] } },
            "properties": {
                "maybe": { "anyOf": [{ "$ref": "#/definitions/Pick" }, { "type": "null" }] },
                "free": true,
                "nested": { "type": "object", "properties": { "inner": true } }
            }
        });
        patch(&mut schema);
        assert_eq!(schema["definitions"]["Anything"], json!({}));
        assert_eq!(
            schema["definitions"]["Pick"],
            json!({ "oneOf": [{ "type": "string" }, { "type": "integer" }] })
        );
        assert_eq!(
            schema["properties"]["maybe"],
            json!({ "anyOf": [{ "$ref": "#/definitions/Pick" }, { "type": "null" }] })
        );
        assert_eq!(schema["properties"]["free"], json!({}));
        assert_eq!(
            schema["properties"]["nested"]["properties"]["inner"],
            json!({})
        );
    }
}
