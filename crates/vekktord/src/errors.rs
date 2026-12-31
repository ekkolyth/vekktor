use laravel::errors::{Errors, Status};
use laravel::http::{IntoResponse, Json};
use laravel::model::{Model, ModelNotFound};
use protocol::{CommandError, ErrorCode};

use crate::models::{
    Attachment, Project, ProviderTask, Question, QueuedMessage, Secret, Thread, Worktree,
};

#[derive(Debug, thiserror::Error, Status)]
pub enum ApiError {
    #[error("{0}")]
    #[status(404)]
    NotFound(String),
    #[error("{0}")]
    #[status(422)]
    Invalid(String),
    #[error("{0}")]
    #[status(409)]
    Conflict(String),
    #[error("{0}")]
    #[status(409)]
    TurnRunning(String),
    #[error("{0}")]
    #[status(401)]
    Unauthorized(String),
    #[error("{0}")]
    #[status(409)]
    SetupNotReady(String),
    #[error("{0}")]
    #[status(409)]
    VersionMismatch(String),
    #[error("{0}")]
    #[status(403)]
    OutsideWorktree(String),
    #[error("{0}")]
    #[status(415)]
    Binary(String),
}

impl ApiError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Invalid(_) => ErrorCode::Invalid,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::TurnRunning(_) => ErrorCode::TurnRunning,
            Self::Unauthorized(_) => ErrorCode::Unauthorized,
            Self::SetupNotReady(_) => ErrorCode::SetupNotReady,
            Self::VersionMismatch(_) => ErrorCode::VersionMismatch,
            Self::OutsideWorktree(_) => ErrorCode::OutsideWorktree,
            Self::Binary(_) => ErrorCode::Binary,
        }
    }

    pub fn to_command_error(&self) -> CommandError {
        CommandError {
            code: self.code(),
            message: self.to_string(),
        }
    }
}

/// The not-found copy of a model a route binds (`{project}`, `{worktree}`, …). The copy lives
/// on the model, so a rename can't leave a stale string behind.
pub trait NotFound: Model {
    const NOT_FOUND: &'static str;
}

impl ApiError {
    pub fn not_found<M: NotFound>() -> Self {
        Self::NotFound(M::NOT_FOUND.to_owned())
    }
}

// The first five match the EkkoOS copy for the same refusal.
impl NotFound for Project {
    const NOT_FOUND: &'static str = "Project not found";
}
impl NotFound for Worktree {
    const NOT_FOUND: &'static str = "Worktree not found.";
}
impl NotFound for Thread {
    const NOT_FOUND: &'static str = "Thread not found.";
}
impl NotFound for QueuedMessage {
    const NOT_FOUND: &'static str = "That message was already sent or removed.";
}
impl NotFound for Secret {
    const NOT_FOUND: &'static str = "Secret request not found.";
}
// The harness answers a missing question with its thread copy
// (apps/web/convex/db/codeQuestions.ts:103).
impl NotFound for crate::models::Approval {
    const NOT_FOUND: &'static str = "Approval not found.";
}
impl NotFound for Question {
    const NOT_FOUND: &'static str = "Thread not found.";
}
impl NotFound for Attachment {
    const NOT_FOUND: &'static str = "That file isn't available.";
}
impl NotFound for ProviderTask {
    const NOT_FOUND: &'static str = "That sign-in or update is no longer available.";
}

pub const NOT_FOUND_FALLBACK: &str = "Not found.";

/// Laravel's `ModelNotFound` names the model by `Model::META.name`, so the message is looked up
/// by that name. The list holds types, not strings: a renamed model still matches, and a type
/// without `NotFound` doesn't compile.
macro_rules! routed_models {
    ($($model:ty),+ $(,)?) => {
        pub fn not_found_message(model: &str) -> &'static str {
            $(
                if model == <$model as Model>::META.name {
                    return <$model as NotFound>::NOT_FOUND;
                }
            )+
            NOT_FOUND_FALLBACK
        }
    };
}

// Every model a route binds. Binding a new model means implementing `NotFound` for it and
// adding it here.
routed_models!(
    Project,
    Worktree,
    Thread,
    QueuedMessage,
    Secret,
    Question,
    crate::models::Approval,
    Attachment,
    ProviderTask,
);

pub fn register(errors: &mut Errors) {
    errors.render(|error: &ApiError, _request, status| {
        let response = (status, Json(error.to_command_error())).into_response();
        Some(match error {
            ApiError::VersionMismatch(_) => response.with_header(
                protocol::PROTOCOL_HEADER,
                protocol::PROTOCOL_VERSION.to_string(),
            ),
            _ => response,
        })
    });
    errors.render(|error: &ModelNotFound, _request, status| {
        let body = CommandError {
            code: ErrorCode::NotFound,
            message: not_found_message(error.model).to_owned(),
        };
        Some((status, Json(body)).into_response())
    });
}
