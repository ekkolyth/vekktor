//! The pure reducer every checklist write goes through, in the provider's local projection and
//! in the daemon's store alike.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use protocol::ExecutionState;
use protocol::checklist::{
    AgentKind, ChecklistAgentRunRecord, ChecklistChange, ChecklistHeader, ChecklistProvider,
    ChecklistState, ChecklistTaskRecord, NativeAgentBinding, NativeAttemptBinding,
    NativeAttemptKey, NativeTaskBinding, NativeToolReceipt,
};

pub struct ReduceContext {
    pub claimed_root_run_id: Option<String>,
    pub now: i64,
    pub thread_id: String,
    pub thread_title: String,
}

type Run = ChecklistAgentRunRecord;

pub fn reduce(
    state: &ChecklistState,
    source_run_id: &str,
    change: &ChecklistChange,
    cx: &ReduceContext,
) -> Option<ChecklistState> {
    if let ChecklistChange::AttachRoot {
        run,
        agent,
        attempt,
    } = change
    {
        return attach_root(state, source_run_id, run, agent, attempt, cx);
    }
    let source = state
        .runs
        .iter()
        .find(|run| run.id == source_run_id)
        .filter(|run| is_writable_run(state, run))?;

    match change {
        ChecklistChange::AttachRoot { .. } => None,
        ChecklistChange::RegisterWorker {
            run,
            agent,
            attempt,
        } => register_worker(state, source, run, agent, attempt, cx.now),
        ChecklistChange::BindWorkerAttempt { run_id, key } => {
            bind_worker_attempt(state, source, run_id, key)
        }
        ChecklistChange::AssignWorker {
            run_id,
            task_id,
            initial_tasks,
            bindings,
        } => assign_worker(state, source, run_id, task_id, initial_tasks, bindings, cx),
        ChecklistChange::Tasks {
            tasks,
            bindings,
            native_operation,
        } => apply_native_tasks(state, source, tasks, bindings, native_operation, cx),
        ChecklistChange::Execution {
            run_id,
            execution_state,
        } => {
            let target = state.runs.iter().find(|run| &run.id == run_id)?;
            let registration = get_attempt(state, run_id)?;
            let launching = registration.launching_run_id.as_deref()?;
            if !writer_matches(state, &registration.writer_id)
                || (source.id != target.id && source.id != launching)
            {
                return None;
            }
            let outcome = *execution_state;
            transition_runs(state, &[target], &|_| outcome, cx.now)
        }
    }
}

pub fn is_open_run(run: &Run) -> bool {
    matches!(
        run.execution_state,
        ExecutionState::Pending | ExecutionState::Running | ExecutionState::Waiting
    )
}

/// Moves each listed run that is still open to the state `outcome` picks for it.
pub fn close_runs(
    state: &ChecklistState,
    runs: &[String],
    outcome: impl Fn(&Run) -> ExecutionState,
    now: i64,
) -> ChecklistState {
    let targets: Vec<&Run> = state
        .runs
        .iter()
        .filter(|run| runs.contains(&run.id) && is_open_run(run))
        .collect();
    transition_runs(state, &targets, &outcome, now).unwrap_or_else(|| state.clone())
}

fn writer_matches(state: &ChecklistState, writer_id: &str) -> bool {
    state
        .cursor
        .as_ref()
        .is_some_and(|cursor| cursor.writer_id == writer_id)
}

fn attach_root(
    state: &ChecklistState,
    source_run_id: &str,
    run: &Run,
    agent: &NativeAgentBinding,
    attempt: &NativeAttemptBinding,
    cx: &ReduceContext,
) -> Option<ChecklistState> {
    let root = state
        .identity
        .agents
        .iter()
        .find(|binding| binding.kind == AgentKind::Root);
    let key = attempt.key.as_ref()?;
    let claude_run_mismatch = matches!(
        key,
        NativeAttemptKey::Claude { native_run_id, .. } if native_run_id != source_run_id
    );
    if cx.claimed_root_run_id.as_deref() != Some(source_run_id)
        || source_run_id != run.id
        || source_run_id != attempt.origin_turn_id
        || attempt.launching_run_id.is_some()
        || attempt.launch_id.is_some()
        || run.parent_agent_id.is_some()
        || agent.kind != AgentKind::Root
        || agent.key.native_agent_id != agent.key.root_session_id
        || !agent.forwarded_parent_tool_use_ids.is_empty()
        || !matches_agent(key, agent)
        || claude_run_mismatch
        || root.is_some_and(|root| root.agent_id != agent.agent_id)
    {
        return None;
    }
    register_attempt(state, run, agent, attempt, cx.now)
}

fn register_worker(
    state: &ChecklistState,
    source: &Run,
    run: &Run,
    agent: &NativeAgentBinding,
    attempt: &NativeAttemptBinding,
    now: i64,
) -> Option<ChecklistState> {
    let launcher = get_attempt(state, &source.id)?;
    let launcher_key = launcher.key.as_ref()?;
    if attempt.launching_run_id.as_deref() != Some(source.id.as_str())
        || attempt.origin_turn_id != launcher.origin_turn_id
        || attempt.launch_id.is_none()
        || agent.kind != AgentKind::Worker
        || agent.key.native_agent_id == agent.key.root_session_id
        || agent.key.provider != attempt_provider(launcher_key)
        || agent.key.root_session_id != attempt_root_session(launcher_key)
        || agent.parent_agent_id.as_deref() != Some(source.agent_id.as_str())
        || run.checklist_id != source.checklist_id
        || attempt
            .key
            .as_ref()
            .is_some_and(|key| !matches_agent(key, agent))
    {
        return None;
    }
    register_attempt(state, run, agent, attempt, now)
}

fn attempt_provider(key: &NativeAttemptKey) -> ChecklistProvider {
    match key {
        NativeAttemptKey::Codex { .. } => ChecklistProvider::Codex,
        NativeAttemptKey::Claude { .. } => ChecklistProvider::Claude,
    }
}

fn attempt_root_session(key: &NativeAttemptKey) -> &str {
    match key {
        NativeAttemptKey::Codex {
            root_session_id, ..
        }
        | NativeAttemptKey::Claude {
            root_session_id, ..
        } => root_session_id,
    }
}

fn register_attempt(
    state: &ChecklistState,
    run: &Run,
    agent: &NativeAgentBinding,
    attempt: &NativeAttemptBinding,
    now: i64,
) -> Option<ChecklistState> {
    let registered_by_id = get_attempt(state, &run.id);
    let registered_by_key = attempt.key.as_ref().and_then(|key| {
        state
            .identity
            .attempts
            .iter()
            .find(|item| item.key.as_ref() == Some(key))
    });
    let previous_attempt = registered_by_id.or(registered_by_key);
    let previous_run_id = previous_attempt.map_or(run.id.as_str(), |item| item.run_id.as_str());
    let previous_run = state.runs.iter().find(|item| item.id == previous_run_id);
    let previous_agent = state
        .identity
        .agents
        .iter()
        .position(|binding| binding.key == agent.key);

    if run.id != attempt.run_id
        || run.agent_id != agent.agent_id
        || run.parent_agent_id != agent.parent_agent_id
        || run.provider != agent.key.provider
        || !writer_matches(state, &attempt.writer_id)
        || state
            .checklist
            .as_ref()
            .is_some_and(|checklist| run.checklist_id != checklist.id)
        || state
            .runs
            .iter()
            .any(|item| item.checklist_id != run.checklist_id)
        || run.assigned_task_id.is_some()
        || !matches!(
            run.execution_state,
            ExecutionState::Pending | ExecutionState::Running
        )
        || previous_agent.is_some_and(|index| {
            let previous = &state.identity.agents[index];
            previous.agent_id != agent.agent_id
                || previous.parent_agent_id != agent.parent_agent_id
                || previous.kind != agent.kind
        })
        || state.identity.agents.iter().any(|binding| {
            binding.agent_id == agent.agent_id
                && binding.key != agent.key
                && (binding.kind != AgentKind::Root || agent.kind != AgentKind::Root)
        })
        || registered_by_key.is_some_and(|by_key| {
            by_key.run_id != run.id
                && (agent.kind != AgentKind::Worker
                    || registered_by_id.is_some()
                    || state.runs.iter().any(|item| item.id == run.id))
        })
    {
        return None;
    }

    if previous_attempt.is_some() || previous_run.is_some() {
        let (previous_attempt, previous_run) = (previous_attempt?, previous_run?);
        if previous_run.agent_id != run.agent_id
            || previous_attempt.writer_id != attempt.writer_id
            || previous_attempt.origin_turn_id != attempt.origin_turn_id
            || previous_attempt.launching_run_id != attempt.launching_run_id
            || (previous_attempt.run_id == run.id
                && previous_attempt.launch_id != attempt.launch_id)
            || attempt
                .key
                .as_ref()
                .is_some_and(|key| previous_attempt.key.as_ref() != Some(key))
        {
            return None;
        }
        return Some(state.clone());
    }

    let open_ids: Vec<&str> = state
        .runs
        .iter()
        .filter(|item| item.agent_id == run.agent_id && is_open_run(item))
        .map(|item| item.id.as_str())
        .collect();
    let mut runs: Vec<Run> = state
        .runs
        .iter()
        .map(|item| {
            if open_ids.contains(&item.id.as_str()) {
                Run {
                    execution_state: ExecutionState::Interrupted,
                    ..item.clone()
                }
            } else {
                item.clone()
            }
        })
        .collect();
    runs.push(run.clone());

    let mut agents = state.identity.agents.clone();
    match previous_agent {
        Some(index) => {
            let mut forwarded = agents[index].forwarded_parent_tool_use_ids.clone();
            for id in &agent.forwarded_parent_tool_use_ids {
                if !forwarded.contains(id) {
                    forwarded.push(id.clone());
                }
            }
            agents[index].agent_path = agent.agent_path.clone();
            agents[index].forwarded_parent_tool_use_ids = forwarded;
        }
        None => agents.push(agent.clone()),
    }
    let mut attempts = state.identity.attempts.clone();
    attempts.push(attempt.clone());

    Some(update_visible_state(
        ChecklistState {
            runs,
            identity: protocol::checklist::NativeIdentityState {
                agents,
                attempts,
                accepted_tools: drop_receipts(state, &open_ids),
            },
            ..state.clone()
        },
        now,
    ))
}

fn bind_worker_attempt(
    state: &ChecklistState,
    source: &Run,
    run_id: &str,
    key: &NativeAttemptKey,
) -> Option<ChecklistState> {
    let attempt = get_attempt(state, run_id)?;
    let worker = state.runs.iter().find(|run| run.id == run_id)?;
    let agent = state
        .identity
        .agents
        .iter()
        .find(|binding| binding.agent_id == worker.agent_id)?;
    if attempt.launching_run_id.as_deref() != Some(source.id.as_str())
        || !writer_matches(state, &attempt.writer_id)
        || !matches_agent(key, agent)
        || !key_available(state, key, run_id)
    {
        return None;
    }
    if let Some(existing) = &attempt.key {
        return (existing == key).then(|| state.clone());
    }
    if !is_writable_run(state, worker) {
        return None;
    }
    let mut next = state.clone();
    for binding in &mut next.identity.attempts {
        if binding.run_id == run_id {
            binding.key = Some(key.clone());
        }
    }
    Some(next)
}

fn assign_worker(
    state: &ChecklistState,
    source: &Run,
    run_id: &str,
    task_id: &str,
    initial_tasks: &[ChecklistTaskRecord],
    bindings: &[NativeTaskBinding],
    cx: &ReduceContext,
) -> Option<ChecklistState> {
    let worker = state.runs.iter().find(|run| run.id == run_id)?;
    let attempt = get_attempt(state, run_id)?;
    let target = state.tasks.iter().find(|task| task.id == task_id)?;
    if attempt.launching_run_id.as_deref() != Some(source.id.as_str())
        || !writer_matches(state, &attempt.writer_id)
        || target.owner_agent_id != source.agent_id
    {
        return None;
    }
    if let Some(assigned) = &worker.assigned_task_id {
        return (assigned == task_id).then(|| state.clone());
    }
    if !is_latest_run(state, worker)
        || (!is_open_run(worker) && worker.execution_state != ExecutionState::Completed)
        || ((!initial_tasks.is_empty() || !bindings.is_empty()) && attempt.key.is_none())
    {
        return None;
    }
    let assigned = Run {
        assigned_task_id: Some(task_id.to_owned()),
        ..worker.clone()
    };
    let mut changed = state.clone();
    for run in &mut changed.runs {
        if run.id == run_id {
            *run = assigned.clone();
        }
    }
    let next = merge_tasks(&changed, &assigned, initial_tasks, bindings)?;
    Some(update_visible_state(next, cx.now))
}

fn apply_native_tasks(
    state: &ChecklistState,
    source: &Run,
    tasks: &[ChecklistTaskRecord],
    bindings: &[NativeTaskBinding],
    operation: &protocol::checklist::NativeTaskOperation,
    cx: &ReduceContext,
) -> Option<ChecklistState> {
    use protocol::checklist::NativeTaskOperation as Operation;

    let key = get_attempt(state, &source.id)?.key.as_ref()?;
    let receipt = match (key, operation) {
        (
            NativeAttemptKey::Codex {
                thread_id,
                native_turn_id,
                ..
            },
            Operation::Codex {
                thread_id: operation_thread,
                native_turn_id: operation_turn,
            },
        ) => {
            if thread_id != operation_thread || native_turn_id != operation_turn {
                return None;
            }
            None
        }
        (NativeAttemptKey::Claude { .. }, Operation::Claude { tool_use_id }) => {
            let receipt = NativeToolReceipt {
                run_id: source.id.clone(),
                tool_use_id: tool_use_id.clone(),
            };
            if state.identity.accepted_tools.contains(&receipt) {
                return Some(state.clone());
            }
            Some(receipt)
        }
        _ => return None,
    };

    let next = merge_tasks(state, source, tasks, bindings)?;
    let mut result = next.clone();
    if let Some(receipt) = receipt {
        result.identity.accepted_tools.push(receipt);
    }
    if result.checklist.is_some() {
        return Some(if next.tasks == state.tasks {
            result
        } else {
            update_visible_state(result, cx.now)
        });
    }
    result.revision = 1;
    result.checklist = Some(ChecklistHeader {
        id: source.checklist_id.clone(),
        thread_id: cx.thread_id.clone(),
        title: cx.thread_title.clone(),
        revision: 1,
        created_at: cx.now,
        updated_at: cx.now,
    });
    Some(result)
}

fn merge_tasks(
    state: &ChecklistState,
    source: &Run,
    updates: &[ChecklistTaskRecord],
    bindings: &[NativeTaskBinding],
) -> Option<ChecklistState> {
    if source.parent_agent_id.is_some() && source.assigned_task_id.is_none() {
        return None;
    }
    let mut tasks_by_id: HashMap<String, ChecklistTaskRecord> = state
        .tasks
        .iter()
        .map(|task| (task.id.clone(), task.clone()))
        .collect();
    let mut changed_ids: HashSet<String> = HashSet::new();
    let claude_task_ids: Option<HashSet<&str>> = (source.provider == ChecklistProvider::Claude)
        .then(|| {
            bindings
                .iter()
                .map(|binding| binding.task_id.as_str())
                .collect()
        });
    let mut tasks_changed = false;
    for task in updates {
        let existing = tasks_by_id.get(&task.id);
        if changed_ids.contains(&task.id)
            || task.checklist_id != source.checklist_id
            || task.owner_agent_id != source.agent_id
            || existing.is_some_and(|existing| existing.owner_agent_id != task.owner_agent_id)
            || (existing.is_none()
                && claude_task_ids
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(task.id.as_str())))
        {
            return None;
        }
        changed_ids.insert(task.id.clone());
        if existing != Some(task) {
            tasks_changed = true;
            tasks_by_id.insert(task.id.clone(), task.clone());
        }
    }
    let mut touched_ids = changed_ids.clone();
    touched_ids.extend(bindings.iter().map(|binding| binding.task_id.clone()));
    if !touched_ids.is_empty() && !valid_tree(state, &tasks_by_id, source, &touched_ids) {
        return None;
    }

    let (native_bindings, bindings_changed) =
        merge_bindings(state, source, bindings, &tasks_by_id, &changed_ids)?;
    if !tasks_changed && !bindings_changed {
        return Some(state.clone());
    }
    let tasks = if tasks_changed {
        let mut tasks: Vec<ChecklistTaskRecord> = tasks_by_id.into_values().collect();
        tasks.sort_by(compare_tasks);
        tasks
    } else {
        state.tasks.clone()
    };
    Some(ChecklistState {
        tasks,
        bindings: native_bindings,
        ..state.clone()
    })
}

fn valid_tree(
    state: &ChecklistState,
    tasks_by_id: &HashMap<String, ChecklistTaskRecord>,
    source: &Run,
    touched_ids: &HashSet<String>,
) -> bool {
    let mut grants: HashMap<&str, HashSet<&str>> = HashMap::new();
    for run in &state.runs {
        if let Some(assigned) = &run.assigned_task_id {
            grants
                .entry(run.agent_id.as_str())
                .or_default()
                .insert(assigned.as_str());
        }
    }
    let previous_tasks: HashMap<String, ChecklistTaskRecord> = state
        .tasks
        .iter()
        .map(|task| (task.id.clone(), task.clone()))
        .collect();
    for task in tasks_by_id.values() {
        let Some(ancestors) = task_ancestors(task, tasks_by_id) else {
            return false;
        };
        let source_grant: HashSet<&str>;
        let assigned: &HashSet<&str> = match &source.assigned_task_id {
            Some(assigned_id)
                if task.owner_agent_id == source.agent_id && touched_ids.contains(&task.id) =>
            {
                source_grant = HashSet::from([assigned_id.as_str()]);
                &source_grant
            }
            _ => match grants.get(task.owner_agent_id.as_str()) {
                Some(assigned) => assigned,
                None => continue,
            },
        };
        let previous = previous_tasks.get(&task.id);
        let previous_ancestors = previous.and_then(|task| task_ancestors(task, &previous_tasks));
        let allowed = assigned.iter().any(|id| {
            ancestors.contains(*id)
                && (previous.is_none()
                    || previous_ancestors
                        .as_ref()
                        .is_some_and(|set| set.contains(*id)))
        });
        if !allowed {
            return false;
        }
    }
    true
}

fn task_ancestors(
    task: &ChecklistTaskRecord,
    tasks: &HashMap<String, ChecklistTaskRecord>,
) -> Option<HashSet<String>> {
    let mut ancestors = HashSet::new();
    let mut parent_id = task.parent_task_id.as_ref();
    while let Some(id) = parent_id {
        let parent = tasks.get(id)?;
        if id == &task.id || ancestors.contains(id) {
            return None;
        }
        ancestors.insert(id.clone());
        parent_id = parent.parent_task_id.as_ref();
    }
    Some(ancestors)
}

/// The merged bindings and whether they differ from the state's.
fn merge_bindings(
    state: &ChecklistState,
    source: &Run,
    updates: &[NativeTaskBinding],
    tasks_by_id: &HashMap<String, ChecklistTaskRecord>,
    changed_ids: &HashSet<String>,
) -> Option<(Vec<NativeTaskBinding>, bool)> {
    if updates.is_empty() {
        return Some((state.bindings.clone(), false));
    }
    let key = get_attempt(state, &source.id)?.key.as_ref()?;
    let NativeAttemptKey::Claude {
        root_session_id, ..
    } = key
    else {
        return None;
    };
    let mut merged = state.bindings.clone();
    let mut updated: HashSet<(&str, &str)> = HashSet::new();
    let mut changed = false;
    for binding in updates {
        let identity = (binding.session_id.as_str(), binding.native_task_id.as_str());
        let position = merged
            .iter()
            .position(|item| (item.session_id.as_str(), item.native_task_id.as_str()) == identity);
        let task = tasks_by_id.get(&binding.task_id);
        let invalid = updated.contains(&identity)
            || binding.provider != ChecklistProvider::Claude
            || &binding.session_id != root_session_id
            || task.is_none_or(|task| task.owner_agent_id != source.agent_id)
            || match position {
                Some(index) => {
                    merged[index].task_id != binding.task_id
                        || merged[index].provider != binding.provider
                }
                None => {
                    !changed_ids.contains(&binding.task_id)
                        || state.tasks.iter().any(|item| item.id == binding.task_id)
                        || merged.iter().any(|item| item.task_id == binding.task_id)
                }
            };
        if invalid {
            return None;
        }
        updated.insert(identity);
        match position {
            Some(index) if merged[index] == *binding => {}
            Some(index) => {
                merged[index] = binding.clone();
                changed = true;
            }
            None => {
                merged.push(binding.clone());
                changed = true;
            }
        }
    }
    Some((merged, changed))
}

fn get_attempt<'a>(state: &'a ChecklistState, run_id: &str) -> Option<&'a NativeAttemptBinding> {
    state
        .identity
        .attempts
        .iter()
        .find(|attempt| attempt.run_id == run_id)
}

fn matches_agent(key: &NativeAttemptKey, agent: &NativeAgentBinding) -> bool {
    let native_agent = match key {
        NativeAttemptKey::Codex { thread_id, .. } => thread_id,
        NativeAttemptKey::Claude { agent_id, .. } => agent_id,
    };
    attempt_provider(key) == agent.key.provider
        && attempt_root_session(key) == agent.key.root_session_id
        && *native_agent == agent.key.native_agent_id
}

fn key_available(state: &ChecklistState, key: &NativeAttemptKey, run_id: &str) -> bool {
    !state
        .identity
        .attempts
        .iter()
        .any(|attempt| attempt.run_id != run_id && attempt.key.as_ref() == Some(key))
}

fn is_latest_run(state: &ChecklistState, run: &Run) -> bool {
    state
        .runs
        .iter()
        .rfind(|item| item.agent_id == run.agent_id)
        .is_some_and(|latest| latest.id == run.id)
}

fn is_writable_run(state: &ChecklistState, run: &Run) -> bool {
    is_open_run(run)
        && is_latest_run(state, run)
        && get_attempt(state, &run.id)
            .is_some_and(|attempt| writer_matches(state, &attempt.writer_id))
}

fn transition_runs(
    state: &ChecklistState,
    targets: &[&Run],
    next: &dyn Fn(&Run) -> ExecutionState,
    now: i64,
) -> Option<ChecklistState> {
    let mut changes: HashMap<&str, ExecutionState> = HashMap::new();
    for run in targets {
        let outcome = next(run);
        if !allows_transition(run, outcome) {
            return None;
        }
        if run.execution_state != outcome {
            changes.insert(run.id.as_str(), outcome);
        }
    }
    if changes.is_empty() {
        return Some(state.clone());
    }
    let runs: Vec<Run> = state
        .runs
        .iter()
        .map(|run| match changes.get(run.id.as_str()) {
            Some(execution_state) => Run {
                execution_state: *execution_state,
                ..run.clone()
            },
            None => run.clone(),
        })
        .collect();
    let closed: Vec<&str> = runs
        .iter()
        .filter(|run| changes.contains_key(run.id.as_str()) && !is_open_run(run))
        .map(|run| run.id.as_str())
        .collect();
    let accepted_tools = drop_receipts(state, &closed);
    let mut identity = state.identity.clone();
    identity.accepted_tools = accepted_tools;
    Some(update_visible_state(
        ChecklistState {
            runs,
            identity,
            ..state.clone()
        },
        now,
    ))
}

fn allows_transition(run: &Run, next: ExecutionState) -> bool {
    let previous = run.execution_state;
    if previous == next {
        return true;
    }
    if !is_open_run(run) {
        return false;
    }
    match next {
        ExecutionState::Completed | ExecutionState::Interrupted | ExecutionState::Failed => true,
        ExecutionState::Running => {
            matches!(previous, ExecutionState::Pending | ExecutionState::Waiting)
        }
        ExecutionState::Waiting => previous == ExecutionState::Running,
        ExecutionState::Pending => false,
    }
}

fn drop_receipts(state: &ChecklistState, run_ids: &[&str]) -> Vec<NativeToolReceipt> {
    state
        .identity
        .accepted_tools
        .iter()
        .filter(|receipt| !run_ids.contains(&receipt.run_id.as_str()))
        .cloned()
        .collect()
}

fn update_visible_state(mut state: ChecklistState, now: i64) -> ChecklistState {
    let Some(checklist) = state.checklist.as_mut() else {
        return state;
    };
    let revision = state.revision + 1;
    checklist.revision = revision;
    checklist.updated_at = now;
    state.revision = revision;
    state
}

/// Position, then id by UTF-16 code unit.
pub fn compare_tasks(left: &ChecklistTaskRecord, right: &ChecklistTaskRecord) -> Ordering {
    left.position
        .cmp(&right.position)
        .then_with(|| left.id.encode_utf16().cmp(right.id.encode_utf16()))
}
