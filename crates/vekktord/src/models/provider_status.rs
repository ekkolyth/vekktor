use laravel::db::Json;
use laravel::model::model;
use laravel::time::Timestamp;

#[model(table = "providers")]
pub struct ProviderStatus {
    #[key]
    pub provider: String,
    #[default]
    pub signed_in: bool,
    pub account: Option<String>,
    pub version: Option<String>,
    pub latest_version: Option<String>,
    pub pinned_version: Option<String>,
    #[default]
    pub commands: Json<Vec<String>>,
    #[default]
    pub models: Json<Vec<protocol::AvailableModel>>,
    pub skills: Json<Vec<protocol::Skill>>,
    pub usage: Option<Json<protocol::ProviderUsage>>,
    pub checked_at: Timestamp,
}

impl TryFrom<&ProviderStatus> for protocol::ProviderStatus {
    type Error = laravel::Error;

    fn try_from(status: &ProviderStatus) -> laravel::Result<Self> {
        Ok(Self {
            commands: status.commands.0.clone(),
            provider: status.provider.parse()?,
            signed_in: status.signed_in,
            account: status.account.clone(),
            version: status.version.clone(),
            latest_version: status.latest_version.clone(),
            pinned_version: status.pinned_version.clone(),
            models: status.models.0.clone(),
            skills: status.skills.0.clone(),
            usage: status.usage.as_ref().map(|usage| usage.0.clone()),
            checked_at: status.checked_at,
        })
    }
}
