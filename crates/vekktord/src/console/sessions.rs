use crate::models::RunnerSession;
use laravel::{
    console::{Console, command},
    model::update,
};

/// List active paired clients without exposing their tokens.
#[command("session:list")]
pub async fn list_sessions(console: &mut Console) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    for row in RunnerSession::query()
        .filter(
            RunnerSession::revoked_at.is_null()
                & (RunnerSession::expires_at.is_null() | RunnerSession::expires_at.gt(now)),
        )
        .get()
        .await?
    {
        console.line(format!("{} {:?}", row.id, row.label));
    }
    Ok(())
}

/// Revoke one client by ID or every client with --all.
#[command("session:revoke")]
pub async fn revoke_session(
    #[arg(long)] id: Option<String>,
    #[arg(long)] all: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    let affected=match (id,all){
        (Some(id),false)=>{
            let key=id.parse::<laravel::str::Ulid>().map_err(|_|laravel::Error::msg("Invalid session ID."))?;
            update!(RunnerSession::query().filter(RunnerSession::id.eq(key)&RunnerSession::revoked_at.is_null()){revoked_at:Some(now)}).await?
        }
        (None,true)=>update!(RunnerSession::query().filter(RunnerSession::revoked_at.is_null()){revoked_at:Some(now)}).await?,
        _=>return Err(laravel::Error::msg("Specify --id or --all."))
    };
    console.line(format!("Revoked {affected} sessions."));
    Ok(())
}
