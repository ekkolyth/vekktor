use protocol::checklist::*;
use serde_json::Value;

fn sample(name: &str) -> Value {
    let path = format!(
        "{}/testdata/contracts/checklist/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn states_round_trip() {
    let samples = sample("checklist-state.json");
    for key in ["empty", "active", "claudeActive"] {
        let state: ChecklistState = serde_json::from_value(samples[key].clone()).unwrap();
        assert_eq!(serde_json::to_value(&state).unwrap(), samples[key], "{key}");
        state.validate().unwrap();
    }
}

#[test]
fn updates_decode_and_the_invalid_ones_are_rejected() {
    let samples = sample("checklist-updates.json");
    for key in [
        "attachRoot",
        "tasks",
        "registerWorker",
        "bindWorkerAttempt",
        "assignWorker",
        "execution",
        "waitingForUser",
    ] {
        let update: ChecklistUpdate = serde_json::from_value(samples[key].clone())
            .unwrap_or_else(|error| panic!("{key}: {error}"));
        update.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&update).unwrap(),
            samples[key],
            "{key}"
        );
    }
    for key in ["unknownVersion", "malformedChange", "invalidWaitingForUser"] {
        let rejected = serde_json::from_value::<ChecklistUpdate>(samples[key].clone())
            .map_err(|error| error.to_string())
            .and_then(|update| update.validate().map_err(|error| error.to_string()));
        assert!(rejected.is_err(), "{key} must be rejected");
    }
}

#[test]
fn acks_and_recovery() {
    assert_eq!(
        serde_json::from_value::<ChecklistAck>(sample("checklist-capacity-ack.json")).unwrap(),
        ChecklistAck {
            status: AckStatus::Capacity,
            revision: 1
        }
    );
    let recovery = sample("checklist-recovery.json");
    assert_eq!(
        serde_json::from_value::<ChecklistRecovery>(recovery["turn"].clone()).unwrap(),
        ChecklistRecovery {
            done: false,
            recovered_turns: 1
        }
    );
    // No sample carries these values; the schema spells them in snake_case.
    assert_eq!(
        serde_json::to_value(NativeStatus::InProgress).unwrap(),
        "in_progress"
    );
    assert_eq!(serde_json::to_value(AgentKind::Worker).unwrap(), "worker");
}

#[test]
fn canonical_json_sorts_keys_by_code_unit() {
    assert_eq!(
        canonical_json(&serde_json::json!({"b": 1, "a": [true, null, "x"], "A": {"z": 0, "y": 1}})),
        r#"{"A":{"y":1,"z":0},"a":[true,null,"x"],"b":1}"#
    );
    assert_eq!(
        worker_run_id("w", "r", "l"),
        "worker:2082445260f2cfe9e90bf3cdcebb3905a05f9bf356600ea54c833423f31a4bdc"
    );
}

#[test]
fn the_sample_cursor_digest_matches_the_recorded_envelope() {
    let updates = sample("checklist-updates.json");
    let tasks: ChecklistUpdate = serde_json::from_value(updates["tasks"].clone()).unwrap();
    let state: ChecklistState =
        serde_json::from_value(sample("checklist-state.json")["active"].clone()).unwrap();
    assert_eq!(
        state.cursor.unwrap().last_envelope_digest.as_deref(),
        Some(digest(&tasks).as_str())
    );
}
