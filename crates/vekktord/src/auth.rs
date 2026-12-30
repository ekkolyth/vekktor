use laravel::auth::{Authenticatable, RequestGuard};
use laravel::container::singleton;
use laravel::db;
use laravel::hash::PasswordHash;
use laravel::http::Request;
use laravel::model::{create, update};
use laravel::str::Ulid;
use laravel::time::ToSpan;
use sha2::{Digest, Sha256};

use crate::errors::ApiError;
use crate::models::{PairingToken, RunnerSession};

const PAIRING_TOKEN_LENGTH: usize = 40;
const SESSION_TOKEN_LENGTH: usize = 64;
const PAIRING_TOKEN_MINUTES: i64 = 5;
pub const PAIRING_REFUSED: &str = "That pairing token is invalid or has expired. Pair again.";
pub const SESSION_REFUSED: &str = "This runner no longer accepts this session. Pair again.";

#[derive(Clone, Debug)]
pub struct SessionUser {
    pub session_id: Ulid,
    pub label: String,
}

impl Authenticatable for SessionUser {
    type Id = Ulid;

    fn auth_id(&self) -> Ulid {
        self.session_id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub async fn issue_pairing_token(label: &str) -> laravel::Result<protocol::PairingToken> {
    let token = laravel::str::random(PAIRING_TOKEN_LENGTH);
    let now = laravel::now().timestamp();
    let expires_at = now + PAIRING_TOKEN_MINUTES.minutes();
    create!(PairingToken {
        token_hash: hash_token(&token),
        label,
        created_at: now,
        expires_at: Some(expires_at),
    })
    .await?;
    Ok(protocol::PairingToken { token, expires_at })
}

pub async fn issue_session(label: &str) -> laravel::Result<String> {
    let token = laravel::str::random(SESSION_TOKEN_LENGTH);
    create!(RunnerSession {
        token_hash: hash_token(&token),
        label,
        expires_at: Some(laravel::now().timestamp() + 720.hours()),
        created_at: laravel::now()
    })
    .await?;
    Ok(token)
}

/// Spends a pairing token, once, for a new session token. The spend is the transaction's first
/// statement (a conditional bulk update), so it takes SQLite's write lock before anything is
/// read: no stale read snapshot can fail it while the other daemon process writes.
pub async fn redeem(pair: protocol::Pair) -> laravel::Result<protocol::PairResponse> {
    db::transaction(async move |_tx| {
        let now = laravel::now().timestamp();
        let spent = update!(PairingToken::query().filter(
            PairingToken::token_hash.eq(hash_token(&pair.token))
                & PairingToken::revoked_at.is_null()
                & PairingToken::expires_at.gt(now)
        ) {
            revoked_at: Some(now),
        })
        .await?;
        if spent == 0 {
            return Err(ApiError::Unauthorized(PAIRING_REFUSED.to_owned()).into());
        }
        let session_token = issue_session(&pair.label).await?;
        Ok(protocol::PairResponse { session_token })
    })
    .await
}

#[singleton]
pub struct SessionGuard;

impl RequestGuard for SessionGuard {
    type User = SessionUser;

    // An error rather than `Ok(None)`: `None` renders Laravel's default 401 body, and clients
    // expect a `CommandError` with code `unauthorized`.
    async fn user(&self, request: &Request) -> laravel::Result<Option<SessionUser>> {
        let refused = || ApiError::Unauthorized(SESSION_REFUSED.to_owned());
        let token = request.bearer_token().ok_or_else(refused)?;
        let now = laravel::now().timestamp();
        let session = RunnerSession::query()
            .filter(
                RunnerSession::token_hash.eq(hash_token(token))
                    & RunnerSession::revoked_at.is_null()
                    & (RunnerSession::expires_at.is_null() | RunnerSession::expires_at.gt(now)),
            )
            .first()
            .await?
            .ok_or_else(refused)?;
        Ok(Some(SessionUser {
            session_id: session.id,
            label: session.label,
        }))
    }
}
