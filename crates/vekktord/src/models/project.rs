use laravel::db::Json;
use laravel::model::model;
use laravel::str::Ulid;
use laravel::time::Timestamp;

#[model]
pub struct Project {
    pub id: Ulid,
    pub key: String,
    pub name: String,
    pub path: String,
    pub default_branch: Option<String>,
    pub setup_commands: Json<Vec<String>>,
    pub env_globs: Json<Vec<String>>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

impl From<&Project> for protocol::Project {
    fn from(project: &Project) -> Self {
        Self {
            id: protocol::ProjectId(project.id),
            key: project.key.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            default_branch: project.default_branch.clone(),
            setup_commands: project.setup_commands.0.clone(),
            env_globs: project.env_globs.0.clone(),
            created_at: project.created_at,
            updated_at: project.updated_at,
            removed_at: project.removed_at,
        }
    }
}
