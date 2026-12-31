use std::path::{Path, PathBuf};

use protocol::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn contracts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/contracts")
}

fn load(file: &str) -> Value {
    let text =
        std::fs::read(contracts().join(file)).unwrap_or_else(|error| panic!("{file}: {error}"));
    serde_json::from_slice(&text).unwrap_or_else(|error| panic!("{file} is not JSON: {error}"))
}

fn round_trip<T: Serialize + DeserializeOwned>(file: &str) -> T {
    let sample = load(file);
    let decoded: T = serde_json::from_value(sample.clone())
        .unwrap_or_else(|error| panic!("{file} does not decode: {error}"));
    let encoded = serde_json::to_value(&decoded).expect("re-encodes");
    assert_eq!(encoded, sample, "{file} changed on re-encode");
    decoded
}

macro_rules! samples {
    ($($file:literal => $type:ty),+ $(,)?) => {
        const FILES: &[&str] = &[$($file),+];

        fn round_trip_all() {
            $(round_trip::<$type>($file);)+
        }
    };
}

samples! {
    "desktopupdate.json" => DesktopUpdate,
    "canvasreply.json" => CanvasReply,
    "canvaspage.json" => CanvasPage,
    "terminaloutput.json" => TerminalOutput,
    "terminalaction.json" => TerminalAction,
    "alerts.json" => Alerts,
    "notify.json" => Notify,
    "saveddraft.json" => SavedDraft,
    "search.json" => Search,
    "forkorigin.json" => ForkOrigin,
    "fork.json" => Fork,
    "suggestedtext.json" => SuggestedText,
    "gitdraft.json" => GitDraft,
    "gitrequest.json" => GitRequest,
    "gitaction.json" => GitAction,
    "gitstatus.json" => GitStatus,
    "rewind.json" => Rewind,
    "checkout-diff.json" => CheckoutDiff,
    "mcp-change.json" => ChangeMcp,
    "mcp-status.json" => Vec<McpStatus>,
    "mcp-login.json" => McpLogin,
    "add-pr-link.json" => AddPrLink,
    "answer-approval.json" => AnswerApproval,
    "answer-question.json" => AnswerQuestion,
    "answer-secret.json" => AnswerSecret,
    "change-approval.json" => Change,
    "change-attachment.json" => Change,
    "change-checklist-agent-run.json" => Change,
    "change-checklist-task.json" => Change,
    "change-checklist.json" => Change,
    "change-delete.json" => Change,
    "change-message.json" => Change,
    "change-pr-link.json" => Change,
    "change-project.json" => Change,
    "change-provider-status.json" => Change,
    "change-provider-task.json" => Change,
    "change-question.json" => Change,
    "change-queued-message.json" => Change,
    "change-secret.json" => Change,
    "change-task.json" => Change,
    "change-thread.json" => Change,
    "change-tool-event.json" => Change,
    "change-turn.json" => Change,
    "change-worktree.json" => Change,
    "cli-codex-active.json" => protocol::cli::CodexActive,
    "cli-codex-install-complete.json" => protocol::cli::CodexInstallComplete,
    "cli-launch.json" => protocol::cli::LaunchOutput,
    "cli-provider-installed.json" => protocol::cli::ProviderInstalled,
    "command-error-unauthorized.json" => CommandError,
    "command-error.json" => CommandError,
    "command-only.json" => CommandOnly,
    "create-project.json" => CreateProject,
    "create-thread-existing-worktree.json" => CreateThread,
    "create-thread.json" => CreateThread,
    "file-content.json" => FileContent,
    "message-page.json" => MessagePage,
    "pair-response.json" => PairResponse,
    "pair.json" => Pair,
    "pairing-token.json" => PairingToken,
    "provider-api-key.json" => ProviderApiKey,
    "respond-provider-task.json" => RespondProviderTask,
    "implement-plan.json"=>ImplementPlan,
"save-plan.json"=>SavePlan,
"send-message.json" => SendMessage,
    "snapshot.json" => Snapshot,
    "stream-frame-tool-progress.json"=>StreamFrame,
"stream-frame-change.json" => StreamFrame,
    "stream-frame-snapshot-required.json" => StreamFrame,
    "update-project.json" => UpdateProject,
    "update-queued.json" => UpdateQueued,
    "update-thread-archive.json" => UpdateThread,
    "update-thread-rename.json" => UpdateThread,
    "update-thread-snooze.json" => UpdateThread,
    "upload-attachment.json" => UploadAttachment,
}

const SSE_FILES: &[&str] = &["change-stream.sse", "snapshot-required.sse"];

struct SseEvent {
    name: String,
    data: String,
    id: Option<String>,
}

/// Splits SSE text into events; `:` comment blocks (keep-alives) are skipped.
fn sse_events(file: &str) -> Vec<SseEvent> {
    let text = std::fs::read_to_string(contracts().join(file))
        .unwrap_or_else(|error| panic!("{file}: {error}"));
    assert!(
        text.ends_with("\n\n"),
        "{file}: every event ends with a blank line"
    );
    text.split("\n\n")
        .filter(|block| !block.is_empty() && !block.starts_with(':'))
        .map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name).map(str::to_owned))
            };
            SseEvent {
                name: field("event: ").unwrap_or_else(|| panic!("{file}: event without a name")),
                data: field("data: ").unwrap_or_else(|| panic!("{file}: event without data")),
                id: field("id: "),
            }
        })
        .collect()
}

#[test]
fn every_sample_round_trips() {
    round_trip_all();
}

/// Files only: a subfolder holds samples that aren't one wire type each (the keyed checklist
/// containers in `checklist/`), and the test that owns the subfolder loads them.
#[test]
fn every_sample_file_is_listed() {
    let mut on_disk: Vec<String> = std::fs::read_dir(contracts())
        .expect("contracts dir")
        .map(|entry| entry.expect("entry"))
        .filter(|entry| entry.file_type().expect("file type").is_file())
        .map(|entry| entry.file_name().into_string().expect("utf-8 name"))
        .collect();
    on_disk.sort();
    let mut listed: Vec<String> = FILES
        .iter()
        .chain(SSE_FILES)
        .map(|file| (*file).to_owned())
        .collect();
    listed.sort();
    assert_eq!(on_disk, listed);
}

#[test]
fn change_entity_and_id_match_their_row() {
    for file in FILES.iter().filter(|file| file.starts_with("change-")) {
        let change: Change = round_trip(file);
        match &change.row {
            Some(row) => {
                assert_eq!(change.op, ChangeOp::Upsert, "{file}");
                assert_eq!(change.entity, row.kind(), "{file}");
                assert_eq!(change.entity_id, row.id(), "{file}");
            }
            None => assert_eq!(change.op, ChangeOp::Delete, "{file}"),
        }
    }
}

#[test]
fn names_match_their_wire_form() {
    for provider in [Provider::Claude, Provider::Codex] {
        assert_eq!(
            serde_json::to_value(provider).unwrap(),
            Value::from(provider.as_str())
        );
        assert_eq!(provider.as_str().parse::<Provider>().unwrap(), provider);
    }
    for op in [ChangeOp::Upsert, ChangeOp::Delete] {
        assert_eq!(serde_json::to_value(op).unwrap(), Value::from(op.as_str()));
    }
    for kind in [
        EntityKind::Project,
        EntityKind::Worktree,
        EntityKind::Thread,
        EntityKind::Turn,
        EntityKind::Message,
        EntityKind::ToolEvent,
        EntityKind::Task,
        EntityKind::QueuedMessage,
        EntityKind::Attachment,
        EntityKind::Secret,
        EntityKind::ProviderStatus,
        EntityKind::ProviderTask,
        EntityKind::Checklist,
        EntityKind::ChecklistTask,
        EntityKind::ChecklistAgentRun,
        EntityKind::Question,
        EntityKind::PrLink,
    ] {
        assert_eq!(
            serde_json::to_value(kind).unwrap(),
            Value::from(kind.as_str())
        );
    }
    let frame: StreamFrame = round_trip("stream-frame-change.json");
    assert_eq!(frame.event_name(), "change");
    assert_eq!(
        StreamFrame::SnapshotRequired.event_name(),
        "snapshot_required"
    );
    assert_eq!(PROTOCOL_HEADER, "x-vekktor-protocol");
}

#[test]
fn recorded_streams_hold_whole_frames() {
    for file in SSE_FILES {
        for event in sse_events(file) {
            let value: Value =
                serde_json::from_str(&event.data).unwrap_or_else(|error| panic!("{file}: {error}"));
            let frame: StreamFrame = serde_json::from_value(value.clone())
                .unwrap_or_else(|error| panic!("{file}: {error}"));
            assert_eq!(
                serde_json::to_value(&frame).unwrap(),
                value,
                "{file} changed on re-encode"
            );
            assert_eq!(event.name, frame.event_name(), "{file}");
            match &frame {
                StreamFrame::Change(change) => {
                    assert_eq!(event.id, Some(change.sequence.to_string()), "{file}")
                }
                StreamFrame::ToolProgress { .. } | StreamFrame::SnapshotRequired => {
                    assert_eq!(event.id, None, "{file}")
                }
            }
        }
    }
    let snapshot: Snapshot = round_trip("snapshot.json");
    let first: StreamFrame =
        serde_json::from_str(&sse_events("change-stream.sse")[0].data).unwrap();
    let StreamFrame::Change(first) = first else {
        panic!("change-stream.sse starts with a change")
    };
    assert_eq!(
        first.sequence,
        snapshot.sequence + 1,
        "the recorded stream resumes right after snapshot.json"
    );
}

#[test]
fn checklist_rows_are_keyed_inside_their_checklist() {
    let task: Change = round_trip("change-checklist-task.json");
    assert_eq!(task.entity_id, "01JF0000000000000000000003/choice");
    let run: Change = round_trip("change-checklist-agent-run.json");
    assert_eq!(
        run.entity_id,
        "01JF0000000000000000000003/01JF0000000000000000000004"
    );
}

#[test]
fn workspace_choices_have_distinct_wire_forms() {
    for (choice, value) in [
        (WorktreeChoice::Main, serde_json::json!("main")),
        (
            WorktreeChoice::FromBranch("origin/next".into()),
            serde_json::json!({"from_branch":"origin/next"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&choice).unwrap(), value);
        assert_eq!(
            serde_json::from_value::<WorktreeChoice>(value).unwrap(),
            choice
        );
    }
}
