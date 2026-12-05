use laravel::console::{Console, command};

/// Print a one-time token that pairs a client with this runner.
#[command("pair:create")]
pub async fn pair_create(
    /// A name for the token, shown nowhere yet.
    #[arg(long)]
    label: Option<String>,
    /// Print the token and its expiry as JSON.
    #[arg(long)]
    json: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let issued = crate::auth::issue_pairing_token(&label.unwrap_or_default()).await?;
    if json {
        console.line(serde_json::to_string(&issued)?);
    } else {
        console.line(&issued.token);
    }
    Ok(())
}
