mod support;

use app::auth::SessionUser;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use protocol::{
    CommandError, ErrorCode, PROTOCOL_HEADER, PROTOCOL_VERSION, Pair, PairResponse, PairingToken,
};

fn with_probe() -> Application {
    app::testing::configure()
        .with_routing(|routing, _| {
            routing.api(|route| {
                app::routes::api::guarded(route, |route| {
                    route.get("/probe", probe);
                });
            });
        })
        .create()
}

async fn probe(Authenticated(user): Authenticated<SessionUser>) -> String {
    user.label
}

fn pairing_token(output: &str) -> PairingToken {
    serde_json::from_str(output.trim()).expect("pair:create --json prints a PairingToken")
}

fn assert_unauthorized(response: &TestResponse) {
    response.assert_unauthorized();
    support::assert_same_shape(
        &response.json(),
        &support::sample("command-error-unauthorized.json"),
        "unauthorized",
    );
    let error: CommandError = serde_json::from_value(response.json()).expect("CommandError body");
    assert_eq!(error.code, ErrorCode::Unauthorized);
}

#[laravel::test]
async fn a_pairing_token_pairs_once(app: Application) {
    let result = app.command("pair:create --json --label lab").await;
    result.assert_successful();
    let issued = pairing_token(result.output());
    support::assert_same_shape(
        &serde_json::from_str(result.output().trim()).unwrap(),
        &support::sample("pairing-token.json"),
        "pairing-token",
    );

    let response = app
        .post("/api/pair")
        .json(Pair {
            token: issued.token.clone(),
            label: "MacBook".into(),
        })
        .await;
    response.assert_ok();
    support::assert_same_shape(
        &response.json(),
        &support::sample("pair-response.json"),
        "pair-response",
    );
    let paired: PairResponse = serde_json::from_value(response.json()).unwrap();
    assert_eq!(paired.session_token.len(), 64);
    let pairing = app::models::PairingToken::query()
        .first()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pairing.label, "lab");
    assert_eq!(pairing.token_hash, app::auth::hash_token(&issued.token));
    let session = app::models::RunnerSession::query()
        .first()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.label, "MacBook");
    // tokens are stored only as their SHA-256 hex
    assert_eq!(
        app::auth::hash_token("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        session.token_hash,
        app::auth::hash_token(&paired.session_token)
    );
    assert_ne!(session.token_hash, paired.session_token);

    let again = app
        .post("/api/pair")
        .json(Pair {
            token: issued.token,
            label: "MacBook".into(),
        })
        .await;
    assert_unauthorized(&again);
}

#[laravel::test]
async fn an_expired_pairing_token_is_refused(app: Application) {
    let result = app.command("pair:create --json").await;
    let issued = pairing_token(result.output());
    assert_eq!(
        app::models::PairingToken::query()
            .first()
            .await
            .unwrap()
            .unwrap()
            .label,
        "",
        "no --label stores an empty label"
    );
    app.travel(6.minutes());
    let response = app
        .post("/api/pair")
        .json(Pair {
            token: issued.token,
            label: "MacBook".into(),
        })
        .await;
    assert_unauthorized(&response);
}

#[laravel::test]
async fn an_unknown_pairing_token_is_refused(app: Application) {
    let response = app
        .post("/api/pair")
        .json(Pair {
            token: "nope".into(),
            label: "MacBook".into(),
        })
        .await;
    assert_unauthorized(&response);
}

#[laravel::test]
async fn a_malformed_pair_body_is_invalid(app: Application) {
    let response = app
        .post("/api/pair")
        .json(serde_json::json!({ "label": "MacBook" }))
        .await;
    response.assert_unprocessable();
    let error: CommandError = serde_json::from_value(response.json()).unwrap();
    assert_eq!(error.code, ErrorCode::Invalid);
}

#[laravel::test(app = with_probe)]
async fn guarded_routes_need_a_session(app: Application) {
    assert_unauthorized(&app.get("/api/probe").await);
    assert_unauthorized(&app.get("/api/probe").token("not-a-session").await);
}

#[laravel::test(app = with_probe)]
async fn a_paired_session_reaches_guarded_routes(app: Application) {
    let issued = pairing_token(app.command("pair:create --json").await.output());
    let paired: PairResponse = serde_json::from_value(
        app.post("/api/pair")
            .json(Pair {
                token: issued.token,
                label: "MacBook".into(),
            })
            .await
            .json(),
    )
    .unwrap();
    app.get("/api/probe")
        .token(&paired.session_token)
        .await
        .assert_ok()
        .assert_see("MacBook");
}

#[laravel::test(app = with_probe)]
async fn the_test_helper_issues_a_working_session(app: Application) -> laravel::Result<()> {
    let token = app::testing::session_token().await?;
    app.get("/api/probe").token(&token).await.assert_ok();
    Ok(())
}

#[laravel::test(app = with_probe)]
async fn a_client_on_another_protocol_version_is_refused(app: Application) -> laravel::Result<()> {
    let token = app::testing::session_token().await?;
    let other = (PROTOCOL_VERSION + 1).to_string();

    let response = app
        .get("/api/probe")
        .token(&token)
        .header(PROTOCOL_HEADER, &other)
        .await;
    response
        .assert_status(409)
        .assert_header(PROTOCOL_HEADER, &PROTOCOL_VERSION.to_string());
    let error: CommandError = serde_json::from_value(response.json())?;
    assert_eq!(
        error,
        CommandError {
            code: ErrorCode::VersionMismatch,
            message: app::http::middleware::VERSION_MISMATCH.to_owned()
        }
    );

    // the version check runs before authentication, so a client without a session still learns
    // it needs an update rather than a new pairing
    app.get("/api/probe")
        .header(PROTOCOL_HEADER, &other)
        .await
        .assert_status(409);

    let unpaired = app
        .post("/api/pair")
        .header(PROTOCOL_HEADER, &other)
        .json(Pair {
            token: "x".into(),
            label: "MacBook".into(),
        })
        .await;
    unpaired.assert_status(409);

    app.get("/api/probe")
        .token(&token)
        .header(PROTOCOL_HEADER, &PROTOCOL_VERSION.to_string())
        .await
        .assert_ok();
    app.get("/api/probe").token(&token).await.assert_ok();
    Ok(())
}

#[laravel::test(app = with_probe)]
async fn clients_expire_and_can_be_revoked_individually_or_together(
    app: Application,
) -> laravel::Result<()> {
    let first = app::auth::issue_session("first").await?;
    let id = app::models::RunnerSession::query()
        .first()
        .await?
        .unwrap()
        .id;
    let second = app::auth::issue_session("second").await?;
    let list = app.command("session:list").await;
    assert!(list.output().contains(&id.to_string()));
    assert!(!list.output().contains(&first));
    app.command(&format!("session:revoke --id {id}")).await;
    app.get("/api/probe")
        .token(&first)
        .await
        .assert_unauthorized();
    app.get("/api/probe").token(&second).await.assert_ok();
    app.travel(721.hours());
    app.get("/api/probe")
        .token(&second)
        .await
        .assert_unauthorized();
    let third = app::auth::issue_session("third").await?;
    app.command("session:revoke --all").await;
    app.get("/api/probe")
        .token(&third)
        .await
        .assert_unauthorized();
    Ok(())
}
