use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

#[model(table = "changes")]
pub struct ChangeRow {
    #[key]
    pub sequence: i64,
    pub entity: String,
    pub entity_id: String,
    pub op: String,
    pub payload: Option<Value>,
    pub occurred_at: Timestamp,
}

impl ChangeRow {
    pub fn to_protocol(&self) -> laravel::Result<protocol::Change> {
        Ok(protocol::Change {
            sequence: self.sequence,
            op: serde_json::from_value(Value::String(self.op.clone()))?,
            entity: serde_json::from_value(Value::String(self.entity.clone()))?,
            entity_id: self.entity_id.clone(),
            row: self
                .payload
                .clone()
                .map(serde_json::from_value)
                .transpose()?,
            occurred_at: self.occurred_at,
        })
    }
}
