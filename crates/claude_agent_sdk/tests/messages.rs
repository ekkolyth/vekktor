use claude_agent_sdk::message::{AssistantBlock, Message, SystemMessage, UserContent, parse_line};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/contracts");

#[test]
fn every_stream_frame_decodes() {
    for name in [
        "turn",
        "interrupt",
        "error",
        "usage-limit",
        "subagents",
        "checklist",
    ] {
        let text = std::fs::read_to_string(format!("{DIR}/{name}.jsonl")).unwrap();
        for (i, line) in text.lines().enumerate() {
            let frame = parse_line(line).unwrap_or_else(|e| panic!("{name}:{} {e}", i + 1));
            assert!(frame.is_some(), "{name}:{} produced no frame", i + 1);
        }
    }
}

#[test]
fn typed_fields_the_providers_read() {
    let turn = std::fs::read_to_string(format!("{DIR}/turn.jsonl")).unwrap();
    let frames: Vec<_> = turn
        .lines()
        .map(|l| parse_line(l).unwrap().unwrap())
        .collect();
    let Some(Message::System(SystemMessage::Init(init))) = frames[0].as_message() else {
        panic!()
    };
    assert_eq!(init.session_id, "e20e9458-17b4-412c-856d-19f5225b2a67");
    let Some(Message::Assistant(a)) = frames[2].as_message() else {
        panic!()
    };
    assert!(
        matches!(&a.message.content[0], AssistantBlock::ToolUse { id, name, .. } if id == "toolu_01WaryAiJnPfiJhMsu7SCgJM" && name == "Bash")
    );
    let Some(Message::User(u)) = frames[3].as_message() else {
        panic!()
    };
    assert!(matches!(&u.message.content, UserContent::Blocks(_)));
    let Some(Message::Result(r)) = frames[9].as_message() else {
        panic!()
    };
    assert_eq!((r.subtype.as_str(), r.is_error), ("success", false));
    let limit = std::fs::read_to_string(format!("{DIR}/usage-limit.jsonl")).unwrap();
    let limit_frame = parse_line(limit.lines().nth(1).unwrap()).unwrap().unwrap();
    let Some(Message::RateLimitEvent(e)) = limit_frame.as_message() else {
        panic!()
    };
    assert_eq!(
        (
            e.rate_limit_info.status.as_str(),
            e.rate_limit_info.resets_at
        ),
        ("rejected", Some(1796170800))
    );
    let interrupt = std::fs::read_to_string(format!("{DIR}/interrupt.jsonl")).unwrap();
    assert!(
        parse_line(interrupt.lines().nth(4).unwrap())
            .unwrap()
            .unwrap()
            .is_control_response()
    );
    let checklist = std::fs::read_to_string(format!("{DIR}/checklist.jsonl")).unwrap();
    let bare_frame = parse_line(checklist.lines().next().unwrap())
        .unwrap()
        .unwrap();
    let Some(Message::System(SystemMessage::Init(bare))) = bare_frame.as_message() else {
        panic!()
    };
    // an init frame with only session_id
    assert_eq!(
        (
            bare.session_id.as_str(),
            bare.model.as_deref(),
            bare.tools.len()
        ),
        ("a8eaf0db-c95d-4f41-b356-14d108c6d258", None, 0)
    );
}
