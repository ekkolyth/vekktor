use std::collections::BTreeMap;

use futures::FutureExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use laravel::db::Json;
use laravel::model::{create, update};
use laravel::str::Ulid;
use protocol::{
    AnswerQuestion, AskedQuestion, CommandId, Entity, QuestionAnswer, QuestionId, QuestionOption,
};
use providers::questions::{AskHandler, AskReply, AskRequest};

use crate::changes;
use crate::commands::{self, WRITE_ATTEMPTS};
use crate::diagnostics::redact_values;
use crate::errors::ApiError;
use crate::models::{Question, QuestionStatus, Thread, Turn, TurnStatus};
use crate::secrets::{self, MAX_VALUE_BYTES, SAVE_FAILED, TOO_LARGE};
use crate::thread_lifecycle::CONTINUE_PROMPT;
use crate::threads::{self, live_thread};
use crate::worktrees::stored_precision;

pub const ANSWER_NOT_VALID: &str = "That answer is not valid.";
pub const ANSWER_EVERY_QUESTION: &str = "Answer every question.";

pub type ApprovalReply = (protocol::ApprovalDecision, Option<String>);
type ApprovalAsk = (
    providers::questions::ApprovalRequest,
    oneshot::Sender<ApprovalReply>,
);
type Ask = (AskRequest, oneshot::Sender<AskReply>);

/// Handed to the provider in `Prompt.questions`; the drive loop owns the receiving end. It never
/// touches the database, because provider callbacks run on plain tokio tasks.
#[derive(Debug)]
pub struct TurnAsker {
    sender: mpsc::UnboundedSender<Ask>,
    approvals: mpsc::UnboundedSender<ApprovalAsk>,
}

pub fn asker() -> (
    TurnAsker,
    mpsc::UnboundedReceiver<Ask>,
    mpsc::UnboundedReceiver<ApprovalAsk>,
) {
    let (sender, receiver) = mpsc::unbounded();
    let (approvals, requests) = mpsc::unbounded();
    (TurnAsker { sender, approvals }, receiver, requests)
}

impl AskHandler for TurnAsker {
    fn approve(
        &self,
        request: providers::questions::ApprovalRequest,
    ) -> BoxFuture<'static, ApprovalReply> {
        let (reply, answer) = oneshot::channel();
        let _ = self.approvals.unbounded_send((request, reply));
        async move {
            answer
                .await
                .unwrap_or((protocol::ApprovalDecision::Cancel, None))
        }
        .boxed()
    }
    fn ask(&self, request: AskRequest) -> BoxFuture<'static, AskReply> {
        let sender = self.sender.clone();
        async move {
            let (reply, answer) = oneshot::channel();
            if sender.unbounded_send((request, reply)).is_err() {
                return AskReply::Expired;
            }
            // the drive loop dropped the reply sender: the turn ended before an answer
            answer.await.unwrap_or(AskReply::Expired)
        }
        .boxed()
    }
}

fn now() -> laravel::time::Timestamp {
    stored_precision(laravel::now().timestamp())
}

fn redact_asked(asked: &AskedQuestion, values: &[String]) -> AskedQuestion {
    let cut = |text: &str| redact_values(text, values);
    AskedQuestion {
        question: cut(&asked.question),
        header: cut(&asked.header),
        options: asked
            .options
            .iter()
            .map(|option| QuestionOption {
                label: cut(&option.label),
                description: cut(&option.description),
                preview: option.preview.as_deref().map(cut),
            })
            .collect(),
        ..asked.clone()
    }
}

pub async fn open(thread_id: Ulid, turn_id: Ulid, request: &AskRequest) -> laravel::Result<Ulid> {
    // the model may quote a value an earlier answer gave it
    let values = secrets::redactions(thread_id).await?;
    let asked: Vec<AskedQuestion> = request
        .questions
        .iter()
        .map(|asked| redact_asked(asked, &values))
        .collect();
    laravel::db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let question = create!(Question {
            thread_id,
            turn_id,
            tool_use_id: request.tool_use_id.as_str(),
            questions: Json(asked.clone()),
            status: QuestionStatus::Open,
            answers: Json(Vec::new()),
            created_at: now(),
        })
        .await?;
        changes::record(Entity::Question((&question).into())).await?;
        Ok(question.id)
    })
    .await
}

/// `None` while the question is still Open.
pub async fn settle(question_id: Ulid) -> laravel::Result<Option<AskReply>> {
    let Some(question) = Question::find(question_id).await? else {
        return Ok(Some(AskReply::Expired));
    };
    match question.status {
        QuestionStatus::Open => Ok(None),
        QuestionStatus::Dismissed => Ok(Some(AskReply::Dismissed)),
        QuestionStatus::Answered => {
            let mut answers = question.answers.0.clone();
            for (index, asked) in question.questions.0.iter().enumerate() {
                let Some(answer) = answers
                    .iter_mut()
                    .find(|answer| answer.question_id == asked.id)
                else {
                    continue;
                };
                if !asked.is_secret || !answer.values.is_empty() {
                    continue;
                }
                let row = secrets::read_value(question.thread_id, question.id, &index.to_string())
                    .await?;
                let Some(row) = row else {
                    tracing::error!(question_id = %question.id, "failed to read question answer");
                    return Ok(Some(AskReply::Expired));
                };
                answer.values = vec![row.value];
            }
            Ok(Some(AskReply::Answered(answers)))
        }
    }
}

/// The answer, or a Resume, reached a provider. Its secret values now belong to the asking turn;
/// if that turn already ended, nothing is left to delete them, so they go now.
pub async fn mark_delivered(question_id: Ulid) -> laravel::Result<()> {
    laravel::db::transaction_with_attempts(WRITE_ATTEMPTS, async |_tx| {
        let Some(mut question) = Question::find(question_id).await? else {
            return Ok(());
        };
        if turn_is_active(&question).await? {
            secrets::bind_owner(question.id, question.turn_id).await?;
        } else {
            secrets::delete_owner(question.thread_id, question.id).await?;
        }
        update!(question {
            delivered_at: Some(now())
        })
        .await?;
        Ok(())
    })
    .await
}

async fn find(id: QuestionId) -> laravel::Result<(Question, Thread)> {
    let question = Question::find(id.0)
        .await?
        .ok_or_else(ApiError::not_found::<Question>)?;
    let thread = live_thread(question.thread_id).await?;
    Ok((question, thread))
}

fn validate(asked: &[AskedQuestion], answers: &[QuestionAnswer]) -> Result<(), ApiError> {
    let known_once = |answer: &QuestionAnswer| {
        asked
            .iter()
            .any(|question| question.id == answer.question_id)
            && answers
                .iter()
                .filter(|other| other.question_id == answer.question_id)
                .count()
                == 1
    };
    if !answers.iter().all(known_once) {
        return Err(ApiError::Invalid(ANSWER_NOT_VALID.to_owned()));
    }
    for question in asked {
        let answered = answers
            .iter()
            .find(|answer| answer.question_id == question.id)
            .is_some_and(|answer| {
                if question.is_secret {
                    matches!(answer.values.as_slice(), [value] if !value.is_empty())
                } else {
                    !answer.values.is_empty()
                }
            });
        if !answered {
            return Err(ApiError::Invalid(ANSWER_EVERY_QUESTION.to_owned()));
        }
    }
    for question in asked {
        let values = answers
            .iter()
            .find(|answer| answer.question_id == question.id)
            .map_or(0, |answer| answer.values.len());
        if !question.multi_select && values > 1 {
            return Err(ApiError::Invalid(ANSWER_NOT_VALID.to_owned()));
        }
    }
    let too_large = asked.iter().any(|question| {
        question.is_secret
            && answers
                .iter()
                .find(|answer| answer.question_id == question.id)
                .is_some_and(|answer| answer.values.iter().any(|v| v.len() > MAX_VALUE_BYTES))
    });
    if too_large {
        return Err(ApiError::Invalid(TOO_LARGE.to_owned()));
    }
    Ok(())
}

/// `true` while the question's turn can still receive the answer itself.
async fn turn_is_active(question: &Question) -> laravel::Result<bool> {
    Ok(Turn::find(question.turn_id)
        .await?
        .is_some_and(|turn| matches!(turn.status, TurnStatus::Pending | TurnStatus::Running)))
}

/// Values travel over the paired connection and are only ever stored in `secret_values`: never in
/// a log, an error, or a change row.
pub async fn answer(id: QuestionId, input: AnswerQuestion) -> laravel::Result<()> {
    find(id).await?;
    let AnswerQuestion {
        command_id,
        answers,
    } = input;
    commands::once(command_id, async move {
        let (mut question, mut thread) = find(id).await?;
        if question.status != QuestionStatus::Open {
            return Ok(());
        }
        // archiving revoked the thread's values; a later answer would store one nobody clears
        if thread.archived_at.is_some() {
            return Err(ApiError::Conflict(secrets::THREAD_ARCHIVED.to_owned()).into());
        }
        validate(&question.questions.0, &answers)?;
        let mut stored = answers;
        let mut secrets = BTreeMap::new();
        for (index, asked) in question.questions.0.iter().enumerate() {
            if !asked.is_secret {
                continue;
            }
            if let Some(entry) = stored
                .iter_mut()
                .find(|answer| answer.question_id == asked.id)
            {
                secrets.insert(index.to_string(), entry.values.remove(0));
            }
        }
        // unbound until a turn receives it: `mark_delivered` binds it to the asking turn, or the
        // late-answer turn does, so an answer nobody received survives turn ends
        if !secrets.is_empty()
            && let Err(error) =
                secrets::store_values(thread.id, question.id, None, &secrets).await
        {
            tracing::error!(question_id = %question.id, error = %error, "failed to save question answer");
            return Err(ApiError::Conflict(SAVE_FAILED.to_owned()).into());
        }
        update!(question {
            status: QuestionStatus::Answered,
            answers: Json(stored),
            answered_at: Some(now()),
        })
        .await?;
        changes::record(Entity::Question((&question).into())).await?;
        if threads::active_turn(thread.id).await?.is_none() {
            deliver_owed(&mut thread).await?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub async fn dismiss(id: QuestionId, command_id: CommandId) -> laravel::Result<()> {
    find(id).await?;
    commands::once(command_id, async move {
        let (mut question, _thread) = find(id).await?;
        if question.status != QuestionStatus::Open {
            return Ok(());
        }
        secrets::delete_owner(question.thread_id, question.id).await?;
        update!(question {
            status: QuestionStatus::Dismissed,
            delivered_at: Some(now()),
        })
        .await?;
        changes::record(Entity::Question((&question).into())).await?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Dismisses the question and continues the thread; only once the question's turn has stopped.
pub async fn resume(id: QuestionId, command_id: CommandId) -> laravel::Result<()> {
    find(id).await?;
    commands::once(command_id, async move {
        let (mut question, mut thread) = find(id).await?;
        if question.status != QuestionStatus::Open || turn_is_active(&question).await? {
            return Ok(());
        }
        secrets::delete_owner(question.thread_id, question.id).await?;
        update!(question {
            status: QuestionStatus::Dismissed,
            delivered_at: None,
        })
        .await?;
        changes::record(Entity::Question((&question).into())).await?;
        if threads::active_turn(thread.id).await?.is_none() {
            deliver_owed(&mut thread).await?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Marks every answered, undelivered question that asked for a secret as delivered: its values
/// are gone, and a late-answer turn would carry a reference that can never resolve.
pub async fn forget_answered_secrets(thread_id: Ulid) -> laravel::Result<()> {
    let owed = Question::query()
        .filter(
            Question::thread_id.eq(thread_id)
                & Question::status.eq(QuestionStatus::Answered)
                & Question::delivered_at.is_null(),
        )
        .get()
        .await?;
    for mut question in owed {
        if question.questions.0.iter().any(|asked| asked.is_secret) {
            update!(question {
                delivered_at: Some(now())
            })
            .await?;
            changes::record(Entity::Question((&question).into())).await?;
        }
    }
    Ok(())
}

/// Inside `finish`'s transaction: starts the turn an answered or resumed question of the thread
/// is owed, ahead of the queue. `true` when it started one.
pub async fn deliver_owed(thread: &mut Thread) -> laravel::Result<bool> {
    let mut owed = Vec::new();
    for question in Question::query()
        .filter(
            Question::thread_id.eq(thread.id)
                & Question::status.ne(QuestionStatus::Open)
                & Question::delivered_at.is_null(),
        )
        .order_by(Question::created_at.asc())
        .order_by(Question::id.asc())
        .get()
        .await?
    {
        if !turn_is_active(&question).await? {
            owed.push(question);
        }
    }
    let next = owed
        .iter()
        .find(|question| question.status == QuestionStatus::Answered)
        .or_else(|| owed.first());
    let Some(next) = next else {
        return Ok(false);
    };
    let mut question = next.clone();
    let text = if question.status == QuestionStatus::Answered {
        let mut answers = question.answers.0.clone();
        for (index, asked) in question.questions.0.iter().enumerate() {
            if let Some(answer) = answers.iter_mut().find(|a| a.question_id == asked.id)
                && asked.is_secret
            {
                answer.values = vec![secrets::reference(question.id, &index.to_string())];
            }
        }
        late_answer_text(&question.questions.0, &answers)
    } else {
        CONTINUE_PROMPT.to_owned()
    };
    let model = thread.model.clone();
    let turn = threads::start_thread_turn(thread, &text, &model, &[], None, true).await?;
    // the late-answer turn receives the answer's secret values
    secrets::bind_owner(question.id, turn.id).await?;
    update!(question {
        delivered_at: Some(now())
    })
    .await?;
    Ok(true)
}

/// One line per answered question: `<question>: <values joined ", ">`.
pub fn late_answer_text(questions: &[AskedQuestion], answers: &[QuestionAnswer]) -> String {
    questions
        .iter()
        .filter_map(|asked| {
            let answer = answers
                .iter()
                .find(|answer| answer.question_id == asked.id)?;
            Some(format!("{}: {}", asked.question, answer.values.join(", ")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}
