//! Checklist tracking: the reducer, the instruction text, and the per-provider projections
//! from native task-tool frames into checklist changes.

pub mod claude;
pub mod codex;
pub mod instructions;
pub mod projection;
pub mod state;

pub use protocol::checklist::ChecklistUpdate;

/// What a provider needs to project one turn's checklist changes.
#[derive(Clone, Debug)]
pub struct ChecklistTurn {
    pub turn_id: String,
    pub writer_id: String,
    pub thread_id: String,
    pub thread_title: String,
    pub thread_instructions: String,
    pub state: protocol::checklist::ChecklistState,
}
