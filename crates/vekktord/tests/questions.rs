mod support;

use std::sync::Arc;

use app::jobs::RunTurn;
use app::models::{
    Message, Question, QuestionStatus, QueuedMessage, SecretValue, Thread, Turn, TurnStatus,
};
use app::providers_runtime::ProviderFactory;
use app::threads::TurnEnd;
use laravel::queue;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use protocol::{
    AnswerQuestion, AskedQuestion, CommandOnly, Provider, QuestionAnswer, QuestionId, ThreadAction,
    ThreadId, TurnId, UpdateThread, WorktreeChoice,
};
use providers::ProviderEvent;
use providers::fake::FakeProvider;
use providers::questions::{AskHandler as _, AskReply, AskRequest};
use support::Client;

fn asked(id: &str, question: &str, multi_select: bool, is_secret: bool) -> AskedQuestion {
    AskedQuestion {
        id: id.into(),
        question: question.into(),
        header: String::new(),
        multi_select,
        is_secret,
        options: vec![],
    }
}

fn request(questions: Vec<AskedQuestion>) -> AskRequest {
    AskRequest {
        tool_use_id: "toolu_q".into(),
        questions,
    }
}

fn framework() -> AskRequest {
    request(vec![asked("framework", "Which framework?", false, false)])
}

fn reply(id: &str, values: &[&str]) -> QuestionAnswer {
    QuestionAnswer {
        question_id: id.into(),
        values: values.iter().map(|value| (*value).into()).collect(),
    }
}

fn command() -> CommandOnly {
    CommandOnly {
        command_id: support::command_id(),
    }
}

async fn chat(app: &Application, token: &str) -> ThreadId {
    let id = ThreadId(laravel::str::Ulid::new());
    app.post("/api/threads")
        .client(token)
        .json(&protocol::CreateThread {
            model_options: Default::default(),
            interaction_mode: Default::default(),
            permission_mode: Default::default(),
            command_id: support::command_id(),
            id,
            project_id: None,
            worktree: WorktreeChoice::New,
            provider: Provider::Claude,
            model: "claude-sonnet-5-5".into(),
            content: "first".into(),
            attachment_ids: vec![],
        })
        .await
        .assert_no_content();
    id
}

async fn send(app: &Application, token: &str, thread_id: ThreadId, content: &str) {
    app.post(&format!("/api/threads/{}/messages", thread_id.0))
        .client(token)
        .json(&protocol::SendMessage {
            model_options: Default::default(),
            command_id: support::command_id(),
            content: content.into(),
            model: "claude-sonnet-5-5".into(),
            attachment_ids: vec![],
        })
        .await
        .assert_no_content();
}

async fn turns(thread_id: ThreadId) -> laravel::Result<Vec<Turn>> {
    Turn::query()
        .filter(Turn::thread_id.eq(thread_id.0))
        .order_by(Turn::created_at.asc())
        .order_by(Turn::id.asc())
        .get()
        .await
}

async fn set_status(turn: &Turn, status: TurnStatus) -> laravel::Result<()> {
    let mut turn = Turn::find(turn.id).await?.unwrap();
    laravel::model::update!(turn { status }).await?;
    Ok(())
}

/// The thread's first turn, running, with one open question.
async fn asking(
    app: &Application,
    token: &str,
    request: &AskRequest,
) -> laravel::Result<(ThreadId, Turn, Question)> {
    let id = chat(app, token).await;
    let turn = turns(id).await?.remove(0);
    set_status(&turn, TurnStatus::Running).await?;
    let question_id = app::questions::open(id.0, turn.id, request).await?;
    Ok((id, turn, Question::find(question_id).await?.unwrap()))
}

async fn finish(turn: &Turn, end: TurnEnd) -> laravel::Result<()> {
    app::threads::finish_turn(Turn::find(turn.id).await?.unwrap(), end).await
}

async fn answer_with(
    app: &Application,
    token: &str,
    question: &Question,
    answers: Vec<QuestionAnswer>,
) -> TestResponse {
    app.post(&format!("/api/questions/{}/answer", question.id))
        .client(token)
        .json(&AnswerQuestion {
            command_id: support::command_id(),
            answers,
        })
        .await
}

async fn content_of(turn: &Turn) -> laravel::Result<Message> {
    Ok(Message::find(turn.user_message_id).await?.unwrap())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_question_quoting_an_answered_secret_is_stored_redacted(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let turn = turns(id).await?.remove(0);
    set_status(&turn, TurnStatus::Running).await?;
    app::secrets::store_values(
        id.0,
        laravel::str::Ulid::new(),
        Some(turn.id),
        &std::collections::BTreeMap::from([("TOKEN".to_owned(), "ghp_live_value".to_owned())]),
    )
    .await?;
    app::secrets::delete_for_turn(turn.id).await?;

    let mut quoting = asked("keep", "Keep ghp_live_value?", false, false);
    quoting.header = "ghp_live_value".into();
    quoting.options = vec![protocol::QuestionOption {
        label: "ghp_live_value".into(),
        description: "use ghp_live_value".into(),
        preview: Some("export T=ghp_live_value".into()),
    }];
    let question_id = app::questions::open(id.0, turn.id, &request(vec![quoting])).await?;

    let stored = Question::find(question_id).await?.unwrap();
    let stored = &stored.questions.0[0];
    assert_eq!(stored.id, "keep");
    assert_eq!(stored.question, "Keep [redacted]?");
    assert_eq!(stored.header, "[redacted]");
    let option = &stored.options[0];
    assert_eq!(option.label, "[redacted]");
    assert_eq!(option.description, "use [redacted]");
    assert_eq!(option.preview.as_deref(), Some("export T=[redacted]"));
    let changes = support::changes("question").await;
    assert!(!changes.is_empty());
    for (_, row) in changes {
        assert!(
            !serde_json::to_string(&row)
                .unwrap()
                .contains("ghp_live_value")
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_claude_question_quoting_an_answered_secret_stores_it_nowhere(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    let turn = turns(id).await?.remove(0);
    set_status(&turn, TurnStatus::Running).await?;
    app::secrets::store_values(
        id.0,
        laravel::str::Ulid::new(),
        Some(turn.id),
        &std::collections::BTreeMap::from([("TOKEN".to_owned(), "ghp_live_value".to_owned())]),
    )
    .await?;
    app::secrets::delete_for_turn(turn.id).await?;

    let input = serde_json::json!({"questions": [{
        "question": "Keep ghp_live_value?",
        "header": "Token",
        "options": [{"label": "yes", "description": "use ghp_live_value"}],
    }]});
    let asked = providers::questions::claude_questions(&input).unwrap();
    let question_id = app::questions::open(id.0, turn.id, &request(asked)).await?;

    let stored = Question::find(question_id).await?.unwrap();
    assert_eq!(stored.questions.0[0].id, "0");
    assert!(
        !serde_json::to_string(&stored.questions.0)
            .unwrap()
            .contains("ghp_live_value")
    );
    for (_, row) in support::changes("question").await {
        assert!(
            !serde_json::to_string(&row)
                .unwrap()
                .contains("ghp_live_value")
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn answering_stores_the_answers(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, _turn, question) = asking(&app, &token, &framework()).await?;

    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_no_content();

    let row = Question::find(question.id).await?.unwrap();
    assert_eq!(row.status, QuestionStatus::Answered);
    assert_eq!(row.answers.0, vec![reply("framework", &["React"])]);
    assert!(row.answered_at.is_some());
    assert!(row.delivered_at.is_none());
    assert!(
        support::changes("question")
            .await
            .iter()
            .any(|(_, entity)| matches!(
                entity,
                Some(protocol::Entity::Question(changed))
                    if changed.id == QuestionId(question.id)
                        && changed.status == protocol::QuestionStatus::Answered
            ))
    );
    assert_eq!(turns(id).await?.len(), 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_unknown_or_repeated_answer_is_not_valid(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, _, question) = asking(&app, &token, &framework()).await?;
    let invalid = serde_json::json!({ "code": "invalid", "message": "That answer is not valid." });

    answer_with(&app, &token, &question, vec![reply("other", &["x"])])
        .await
        .assert_unprocessable()
        .assert_json(invalid.clone());
    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"]), reply("framework", &["Vue"])],
    )
    .await
    .assert_unprocessable()
    .assert_json(invalid);
    assert_eq!(
        Question::find(question.id).await?.unwrap().status,
        QuestionStatus::Open
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_missing_answer_asks_for_every_question(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let both = request(vec![
        asked("framework", "Which framework?", false, false),
        asked("features", "Which features?", true, false),
    ]);
    let (_, _, question) = asking(&app, &token, &both).await?;
    let every = serde_json::json!({ "code": "invalid", "message": "Answer every question." });

    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_unprocessable()
    .assert_json(every.clone());
    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"]), reply("features", &[])],
    )
    .await
    .assert_unprocessable()
    .assert_json(every);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn two_values_on_a_single_select_question_are_not_valid(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, _, question) = asking(&app, &token, &framework()).await?;

    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React", "Vue"])],
    )
    .await
    .assert_unprocessable()
    .assert_json(serde_json::json!({
        "code": "invalid",
        "message": "That answer is not valid."
    }));
    Ok(())
}

async fn secret_rows(question: &Question) -> laravel::Result<Vec<SecretValue>> {
    SecretValue::query()
        .filter(SecretValue::owner_id.eq(question.id))
        .get()
        .await
}

#[laravel::test(app = support::in_temp_home)]
async fn a_secret_answer_goes_to_secret_values_not_the_row(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, turn, question) = asking(&app, &token, &secret).await?;

    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();

    let row = Question::find(question.id).await?.unwrap();
    assert_eq!(row.answers.0, vec![reply("token", &[])]);
    let stored = secret_rows(&question).await?;
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (
            stored[0].thread_id,
            stored[0].field.as_str(),
            stored[0].value.as_str(),
            stored[0].turn_id,
        ),
        (id.0, "0", "hunter2", None)
    );
    assert!(
        !app::secrets::folder(&app::git::runner_home(), id.0).exists()
            || std::fs::read_dir(app::secrets::folder(&app::git::runner_home(), id.0))?
                .next()
                .is_none()
    );
    assert_eq!(
        app::questions::settle(question.id).await?,
        Some(AskReply::Answered(vec![reply("token", &["hunter2"])]))
    );
    app::questions::mark_delivered(question.id).await?;
    assert_eq!(secret_rows(&question).await?[0].turn_id, Some(turn.id));
    finish(&turn, TurnEnd::Completed).await?;
    assert!(secret_rows(&question).await?.is_empty());
    let too_large = "x".repeat(65_537);
    let (_, _, big) = asking(&app, &token, &secret).await?;
    answer_with(&app, &token, &big, vec![reply("token", &[&too_large])])
        .await
        .assert_unprocessable();
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn answering_a_closed_question_does_nothing(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (_, _, question) = asking(&app, &token, &framework()).await?;
    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_no_content();
    let before = Question::find(question.id).await?.unwrap();

    answer_with(&app, &token, &question, vec![reply("framework", &["Vue"])])
        .await
        .assert_no_content();

    let after = Question::find(question.id).await?.unwrap();
    assert_eq!(after.answers.0, before.answers.0);
    assert_eq!(after.answered_at, before.answered_at);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn dismissing_marks_the_row_dismissed(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, turn, question) = asking(&app, &token, &framework()).await?;

    app.post(&format!("/api/questions/{}/dismiss", question.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();

    assert_eq!(
        app::questions::settle(question.id).await?,
        Some(AskReply::Dismissed)
    );
    finish(&turn, TurnEnd::Completed).await?;
    assert_eq!(turns(id).await?.len(), 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_question_stays_open_when_its_turn_ends(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    for end in [TurnEnd::Completed, TurnEnd::Interrupted] {
        let (id, turn, question) = asking(&app, &token, &framework()).await?;
        finish(&turn, end).await?;
        assert_eq!(
            Question::find(question.id).await?.unwrap().status,
            QuestionStatus::Open
        );
        assert_eq!(turns(id).await?.len(), 1);
    }
    Ok(())
}

/// A running first turn that asked `request`, with "later" queued behind it, then stopped: the
/// stopped reply holds the queue, so only the answer or Resume can start the next turn.
async fn stopped_with_a_queue(
    app: &Application,
    token: &str,
    request: &AskRequest,
) -> laravel::Result<(ThreadId, Turn, Question)> {
    let (id, turn, question) = asking(app, token, request).await?;
    send(app, token, id, "later").await;
    finish(&turn, TurnEnd::Interrupted).await?;
    assert_eq!(turns(id).await?.len(), 1);
    Ok((id, turn, question))
}

#[laravel::test(app = support::in_temp_home)]
async fn a_late_answer_starts_a_hidden_turn_ahead_of_the_queue(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, _, question) = stopped_with_a_queue(&app, &token, &framework()).await?;

    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_no_content();

    let all = turns(id).await?;
    assert_eq!(all.len(), 2);
    let message = content_of(&all[1]).await?;
    assert!(message.hidden);
    assert_eq!(message.content, "Which framework?: React");
    assert_eq!(QueuedMessage::query().count().await?, 1);
    assert!(
        Question::find(question.id)
            .await?
            .unwrap()
            .delivered_at
            .is_some()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_late_secret_answer_carries_a_reference_not_the_value(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, _, question) = stopped_with_a_queue(&app, &token, &secret).await?;

    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();

    let late = turns(id).await?.remove(1);
    let message = content_of(&late).await?;
    assert_eq!(
        message.content,
        format!("Which token?: vekktor://{}/0", question.id)
    );
    assert!(!message.content.contains("hunter2"));
    let stored = secret_rows(&question).await?;
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (stored[0].value.as_str(), stored[0].turn_id),
        ("hunter2", Some(late.id))
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_late_secret_answer_resolves_through_secret_file(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, _, question) = stopped_with_a_queue(&app, &token, &secret).await?;
    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();
    let late = turns(id).await?.remove(1);
    set_status(&late, TurnStatus::Running).await?;
    let reference = format!("vekktor://{}/0", question.id);

    let path = app::secrets::secret_file(id.0, &reference)
        .await
        .expect("a file");
    assert_eq!(std::fs::read_to_string(&path)?, "hunter2");

    finish(&late, TurnEnd::Completed).await?;

    assert!(secret_rows(&question).await?.is_empty());
    assert!(!path.exists());
    send(&app, &token, id, "after").await;
    let next = turns(id).await?.pop().unwrap();
    set_status(&next, TurnStatus::Running).await?;
    assert_eq!(
        app::secrets::secret_file(id.0, &reference).await,
        Err("That request isn't valid.".to_owned())
    );
    Ok(())
}

/// The late-answer turn after `asking_turn` ended without the provider receiving the answer: runs
/// it, and checks the reference resolves to the value and that the row is gone once it ends.
async fn late_turn_resolves_then_clears(
    id: ThreadId,
    question: &Question,
    late: Turn,
) -> laravel::Result<()> {
    assert_eq!(secret_rows(question).await?[0].turn_id, Some(late.id));
    set_status(&late, TurnStatus::Running).await?;
    let reference = format!("vekktor://{}/0", question.id);
    let path = app::secrets::secret_file(id.0, &reference)
        .await
        .expect("a file");
    assert_eq!(std::fs::read_to_string(path)?, "hunter2");
    finish(&late, TurnEnd::Completed).await?;
    assert!(secret_rows(question).await?.is_empty());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_answer_the_provider_never_received_survives_its_asking_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, turn, question) = asking(&app, &token, &secret).await?;
    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();

    finish(&turn, TurnEnd::Completed).await?;

    let late = turns(id).await?.remove(1);
    late_turn_resolves_then_clears(id, &question, late).await
}

#[laravel::test(app = support::in_temp_home)]
async fn an_answer_given_while_a_stop_is_in_flight_survives_until_a_later_turn(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, turn, question) = asking(&app, &token, &secret).await?;
    let mut stopping = Turn::find(turn.id).await?.unwrap();
    laravel::model::update!(stopping {
        interrupt_requested: true
    })
    .await?;
    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();

    finish(&turn, TurnEnd::Interrupted).await?;

    assert_eq!(turns(id).await?.len(), 1);
    assert_eq!(secret_rows(&question).await?.len(), 1);
    send(&app, &token, id, "next").await;
    let next = turns(id).await?.remove(1);
    set_status(&next, TurnStatus::Running).await?;
    finish(&next, TurnEnd::Completed).await?;
    let late = turns(id).await?.remove(2);
    late_turn_resolves_then_clears(id, &question, late).await
}

#[laravel::test(app = support::in_temp_home)]
async fn a_file_written_as_its_turn_ends_does_not_outlive_it(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, turn, question) = asking(&app, &token, &secret).await?;
    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();
    finish(&turn, TurnEnd::Completed).await?;
    let late = turns(id).await?.remove(1);
    set_status(&late, TurnStatus::Running).await?;
    let reference = format!("vekktor://{}/0", question.id);

    let outcome = app::secrets::secret_file_between(id.0, &reference, async || {
        finish(&late, TurnEnd::Completed).await.expect("finish");
    })
    .await;

    assert_eq!(outcome, Err("That request isn't valid.".to_owned()));
    let folder = app::secrets::folder(&app::git::runner_home(), id.0);
    assert!(std::fs::read_dir(folder).map_or(true, |mut files| files.next().is_none()));
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_answer_during_a_later_turn_is_delivered_when_that_turn_ends(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, turn, question) = asking(&app, &token, &framework()).await?;
    finish(&turn, TurnEnd::Completed).await?;
    send(&app, &token, id, "second").await;
    let second = turns(id).await?.remove(1);
    set_status(&second, TurnStatus::Running).await?;
    send(&app, &token, id, "queued behind").await;

    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_no_content();
    assert_eq!(turns(id).await?.len(), 2);

    finish(&second, TurnEnd::Completed).await?;

    let all = turns(id).await?;
    assert_eq!(all.len(), 3);
    let message = content_of(&all[2]).await?;
    assert!(message.hidden);
    assert_eq!(message.content, "Which framework?: React");
    assert_eq!(QueuedMessage::query().count().await?, 1);
    Ok(())
}

/// Turn 1 asked and ended with its question Open; turn 2 runs when the answer arrives, and ends
/// later ends. Returns the thread, the question, and turn 2.
async fn answered_during_a_later_turn(
    app: &Application,
    token: &str,
) -> laravel::Result<(ThreadId, Question, Turn)> {
    let (id, turn, question) = asking(app, token, &framework()).await?;
    finish(&turn, TurnEnd::Completed).await?;
    send(app, token, id, "second").await;
    let second = turns(id).await?.remove(1);
    set_status(&second, TurnStatus::Running).await?;
    answer_with(app, token, &question, vec![reply("framework", &["React"])])
        .await
        .assert_no_content();
    Ok((id, question, second))
}

fn usage_limit() -> TurnEnd {
    TurnEnd::Failed {
        error: "usage limit".into(),
        usage_resets_at: None,
        usage_limited: true,
    }
}

#[laravel::test(app = support::in_temp_home)]
async fn a_stopped_or_usage_limited_turn_leaves_an_owed_answer_undelivered(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    for end in [TurnEnd::Interrupted, usage_limit()] {
        let (id, question, second) = answered_during_a_later_turn(&app, &token).await?;

        finish(&second, end).await?;

        assert_eq!(turns(id).await?.len(), 2);
        assert!(
            Question::find(question.id)
                .await?
                .unwrap()
                .delivered_at
                .is_none()
        );
    }
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_answer_left_owed_by_a_stop_is_delivered_when_a_later_turn_ends_unstopped(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, question, second) = answered_during_a_later_turn(&app, &token).await?;
    finish(&second, TurnEnd::Interrupted).await?;
    send(&app, &token, id, "third").await;
    let third = turns(id).await?.remove(2);
    set_status(&third, TurnStatus::Running).await?;

    finish(&third, TurnEnd::Completed).await?;

    let all = turns(id).await?;
    assert_eq!(all.len(), 4);
    let message = content_of(&all[3]).await?;
    assert!(message.hidden);
    assert_eq!(message.content, "Which framework?: React");
    assert!(
        Question::find(question.id)
            .await?
            .unwrap()
            .delivered_at
            .is_some()
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn resume_starts_a_hidden_continue_turn(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, _, question) = stopped_with_a_queue(&app, &token, &framework()).await?;

    app.post(&format!("/api/questions/{}/resume", question.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();

    assert_eq!(
        Question::find(question.id).await?.unwrap().status,
        QuestionStatus::Dismissed
    );
    let all = turns(id).await?;
    assert_eq!(all.len(), 2);
    let message = content_of(&all[1]).await?;
    assert!(message.hidden);
    assert_eq!(message.content, "Continue from where you left off.");
    assert_eq!(QueuedMessage::query().count().await?, 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn resume_while_its_turn_runs_does_nothing(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, _, question) = asking(&app, &token, &framework()).await?;

    app.post(&format!("/api/questions/{}/resume", question.id))
        .client(&token)
        .json(&command())
        .await
        .assert_no_content();

    assert_eq!(
        Question::find(question.id).await?.unwrap().status,
        QuestionStatus::Open
    );
    assert_eq!(turns(id).await?.len(), 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_unknown_question_is_not_found(app: Application) -> laravel::Result<()> {
    let token = support::token().await;
    let id = laravel::str::Ulid::new();
    for action in ["dismiss", "resume"] {
        app.post(&format!("/api/questions/{id}/{action}"))
            .client(&token)
            .json(&command())
            .await
            .assert_not_found();
    }
    app.post(&format!("/api/questions/{id}/answer"))
        .client(&token)
        .json(&AnswerQuestion {
            command_id: support::command_id(),
            answers: vec![],
        })
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn an_ask_with_no_receiver_or_no_reply_is_expired(_app: Application) {
    let (asker, asks, _) = app::questions::asker();
    drop(asks);
    assert_eq!(asker.ask(framework()).await, AskReply::Expired);

    let (asker, mut asks, _) = app::questions::asker();
    let asking = laravel::task::spawn(async move { asker.ask(framework()).await });
    let (_, parked) = futures::StreamExt::next(&mut asks).await.unwrap();
    drop(parked);
    assert_eq!(asking.await.unwrap(), AskReply::Expired);
}

fn with_fake(app: &Application, fake: &Arc<FakeProvider>) {
    app.swap(ProviderFactory::new(fake.clone(), fake.clone()));
}

async fn pending_chat(content: &str) -> laravel::Result<(Thread, Turn)> {
    let thread_id = ThreadId(laravel::str::Ulid::new());
    app::threads::create(protocol::CreateThread {
        model_options: Default::default(),
        interaction_mode: Default::default(),
        permission_mode: Default::default(),
        command_id: support::command_id(),
        id: thread_id,
        project_id: None,
        worktree: WorktreeChoice::New,
        provider: Provider::Claude,
        model: "claude-sonnet-5-5".into(),
        content: content.into(),
        attachment_ids: vec![],
    })
    .await
    .expect("create");
    let thread = Thread::find(thread_id.0).await?.unwrap();
    let turn = turns(thread_id).await?.remove(0);
    Ok((thread, turn))
}

async fn until<F>(ready: impl Fn() -> F) -> laravel::Result<()>
where
    F: std::future::Future<Output = laravel::Result<bool>>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !ready().await? {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn never reached the awaited state"
        );
        laravel::task::sleep(laravel::time::ToSpan::milliseconds(20)).await;
    }
    Ok(())
}

/// The open question of the thread's turn, once the worker has recorded it.
async fn open_question(thread_id: laravel::str::Ulid) -> laravel::Result<Question> {
    until(|| async move {
        Ok(Question::query()
            .filter(Question::thread_id.eq(thread_id))
            .first()
            .await?
            .is_some())
    })
    .await?;
    Ok(Question::query()
        .filter(Question::thread_id.eq(thread_id))
        .first()
        .await?
        .unwrap())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_question_answered_from_the_route_reaches_the_provider(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_ask(vec![], framework(), vec![ProviderEvent::Completed]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let thread_id = thread.id;
    let side = laravel::task::spawn(async move {
        let question = open_question(thread_id).await?;
        app::questions::answer(
            QuestionId(question.id),
            AnswerQuestion {
                command_id: support::command_id(),
                answers: vec![reply("framework", &["React"])],
            },
        )
        .await?;
        Ok::<_, laravel::Error>(question.id)
    });

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    let question_id = side.await??;

    assert_eq!(
        fake.asks(),
        vec![AskReply::Answered(vec![reply("framework", &["React"])])]
    );
    assert_eq!(
        Turn::find(turn.id).await?.unwrap().status,
        TurnStatus::Completed
    );
    assert!(
        Question::find(question_id)
            .await?
            .unwrap()
            .delivered_at
            .is_some()
    );
    assert_eq!(turns(ThreadId(thread.id)).await?.len(), 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_dismissed_question_reaches_the_provider_as_dismissed(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_ask(vec![], framework(), vec![ProviderEvent::Completed]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let thread_id = thread.id;
    let side = laravel::task::spawn(async move {
        let question = open_question(thread_id).await?;
        app::questions::dismiss(QuestionId(question.id), support::command_id()).await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    side.await??;

    assert_eq!(fake.asks(), vec![AskReply::Dismissed]);
    assert_eq!(
        Turn::find(turn.id).await?.unwrap().status,
        TurnStatus::Completed
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_interrupt_releases_the_ask_but_keeps_the_question_open(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_ask(vec![], framework(), vec![ProviderEvent::Interrupted]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let (thread_id, turn_id) = (thread.id, turn.id);
    let side = laravel::task::spawn(async move {
        open_question(thread_id).await?;
        let mut turn = Turn::find(turn_id).await?.unwrap();
        laravel::model::update!(turn {
            interrupt_requested: true
        })
        .await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    side.await??;

    assert_eq!(fake.asks(), vec![AskReply::Expired]);
    assert_eq!(
        Turn::find(turn.id).await?.unwrap().status,
        TurnStatus::Interrupted
    );
    let row = open_question(thread.id).await?;
    assert_eq!(row.status, QuestionStatus::Open);
    assert!(row.delivered_at.is_none());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn an_ask_after_the_interrupt_opens_a_row_and_expires_at_once(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_ask_after_interrupt(framework(), vec![ProviderEvent::Interrupted]);
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let turn_id = turn.id;
    let provider = fake.clone();
    let side = laravel::task::spawn(async move {
        // a stop before the prompt is sent ends the turn without asking the provider
        until(|| async { Ok(!provider.sends().is_empty()) }).await?;
        let mut turn = Turn::find(turn_id).await?.unwrap();
        laravel::model::update!(turn {
            interrupt_requested: true
        })
        .await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    side.await??;

    assert_eq!(fake.asks(), vec![AskReply::Expired]);
    let row = open_question(thread.id).await?;
    assert_eq!(row.status, QuestionStatus::Open);
    assert!(row.delivered_at.is_none());
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn a_secret_answer_is_cut_from_the_reply(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fake = FakeProvider::new(Provider::Claude);
    fake.script_ask(
        vec![],
        request(vec![asked("token", "Which token?", false, true)]),
        vec![
            ProviderEvent::Text("token is hunter2".into()),
            ProviderEvent::Completed,
        ],
    );
    with_fake(&app, &fake);
    let (thread, turn) = pending_chat("go").await?;
    let thread_id = thread.id;
    let side = laravel::task::spawn(async move {
        let question = open_question(thread_id).await?;
        app::questions::answer(
            QuestionId(question.id),
            AnswerQuestion {
                command_id: support::command_id(),
                answers: vec![reply("token", &["hunter2"])],
            },
        )
        .await?;
        Ok::<_, laravel::Error>(())
    });

    app.job(RunTurn {
        turn_id: TurnId(turn.id),
    })
    .await
    .assert_succeeded();
    side.await??;

    assert_eq!(
        fake.asks(),
        vec![AskReply::Answered(vec![reply("token", &["hunter2"])])]
    );
    let turn = Turn::find(turn.id).await?.unwrap();
    let reply = Message::find(turn.assistant_message_id.unwrap())
        .await?
        .unwrap();
    assert_eq!(reply.content, "token is [redacted]");
    Ok(())
}

async fn act(app: &Application, token: &str, id: ThreadId, action: ThreadAction) -> TestResponse {
    app.patch(&format!("/api/threads/{}", id.0))
        .client(token)
        .json(&UpdateThread {
            command_id: support::command_id(),
            action,
        })
        .await
}

#[laravel::test(app = support::in_temp_home)]
async fn a_secret_answer_after_archiving_is_refused_and_stores_nothing(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, _turn, question) = asking(&app, &token, &secret).await?;
    // the turn is still running while it stops
    act(&app, &token, id, ThreadAction::Archive)
        .await
        .assert_no_content();

    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_status(409);

    assert!(secret_rows(&question).await?.is_empty());
    assert_eq!(
        Question::find(question.id).await?.unwrap().status,
        QuestionStatus::Open
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn archiving_drops_an_owed_secret_answer_so_no_dead_reference_is_sent(
    app: Application,
) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let secret = request(vec![asked("token", "Which token?", false, true)]);
    let (id, turn, question) = asking(&app, &token, &secret).await?;
    // answered while the asking turn still runs, so it is owed to a later turn
    answer_with(&app, &token, &question, vec![reply("token", &["hunter2"])])
        .await
        .assert_no_content();
    act(&app, &token, id, ThreadAction::Archive)
        .await
        .assert_no_content();
    finish(&turn, TurnEnd::Interrupted).await?;
    act(&app, &token, id, ThreadAction::Unarchive)
        .await
        .assert_no_content();
    send(&app, &token, id, "next").await;
    let next = turns(id).await?.pop().unwrap();
    set_status(&next, TurnStatus::Running).await?;

    finish(&next, TurnEnd::Completed).await?;

    assert_eq!(turns(id).await?.len(), 2, "no hidden late-answer turn");
    Ok(())
}

#[laravel::test]
async fn approvals_reject_unoffered_choices_and_expire_on_stop(
    app: Application,
) -> laravel::Result<()> {
    use app::models::Approval;
    use protocol::{AnswerApproval, ApprovalDecision as D, ApprovalKind};
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, turn, _) = asking(&app, &token, &framework()).await?;
    let request = providers::questions::ApprovalRequest {
        tool_use_id: "tool".into(),
        subagent: Some("review".into()),
        kind: ApprovalKind::Command,
        prompt: "Run command?".into(),
        details: Some("ls".into()),
        choices: vec![D::Accept, D::Decline],
    };
    let first = app::approvals::open(id.0, turn.id, &request).await?;
    let second = app::approvals::open(id.0, turn.id, &request).await?;
    let path = format!("/api/approvals/{first}/answer");
    let input = |decision| AnswerApproval {
        command_id: support::command_id(),
        decision,
        feedback: None,
    };
    app.post(&path)
        .client(&token)
        .json(&input(D::AcceptAlways))
        .await
        .assert_unprocessable();
    app.post(&path)
        .client(&token)
        .json(&input(D::Accept))
        .await
        .assert_no_content();
    app.post(&path)
        .client(&token)
        .json(&input(D::Decline))
        .await
        .assert_unprocessable();
    finish(&turn, TurnEnd::Interrupted).await?;
    assert_eq!(
        Approval::find_or_fail(first).await?.decision.unwrap().0,
        D::Accept
    );
    assert_eq!(
        Approval::find_or_fail(second).await?.decision.unwrap().0,
        D::Cancel
    );
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn recovery_cancels_approvals_but_waits_for_the_answer(
    app: Application,
) -> laravel::Result<()> {
    use protocol::ApprovalDecision as D;
    let _queue = queue::fake();
    let token = support::token().await;
    let (id, turn, question) = asking(&app, &token, &framework()).await?;
    let mut thread = app::models::Thread::find_or_fail(id.0).await?;
    laravel::model::update!(thread {
        provider_session_id: Some("session".to_owned())
    })
    .await?;
    send(&app, &token, id, "later").await;
    let approval = app::approvals::open(
        id.0,
        turn.id,
        &providers::questions::ApprovalRequest {
            tool_use_id: "cmd".into(),
            subagent: None,
            kind: protocol::ApprovalKind::Command,
            prompt: "Run?".into(),
            details: None,
            choices: vec![D::Accept, D::Decline],
        },
    )
    .await?;
    app::turns::recover().await?;
    assert_eq!(
        app::models::Approval::find_or_fail(approval)
            .await?
            .decision
            .unwrap()
            .0,
        D::Cancel
    );
    assert_eq!(turns(id).await?.len(), 1);
    answer_with(
        &app,
        &token,
        &question,
        vec![reply("framework", &["React"])],
    )
    .await
    .assert_no_content();
    let all = turns(id).await?;
    assert_eq!(all.len(), 2);
    assert_eq!(
        content_of(&all[1]).await?.content,
        "Which framework?: React"
    );
    assert_eq!(QueuedMessage::query().count().await?, 1);
    Ok(())
}

#[laravel::test(app = support::in_temp_home)]
async fn changing_mode_back_still_revokes_the_old_session(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let token = support::token().await;
    let id = chat(&app, &token).await;
    use protocol::PermissionMode::{FullAccess, Supervised};
    for mode in [Supervised, Supervised, FullAccess] {
        act(&app, &token, id, ThreadAction::SetPermissionMode(mode))
            .await
            .assert_no_content();
    }
    assert_eq!(Thread::find_or_fail(id.0).await?.permission_revision, 2);
    Ok(())
}
