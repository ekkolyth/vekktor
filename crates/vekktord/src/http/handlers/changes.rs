use std::collections::VecDeque;
use std::time::Duration;

use futures::{Stream, StreamExt, future, stream};
use laravel::http::Query;
use laravel::http::sse::{Event, EventStream};
use protocol::{Change, StreamFrame};

use crate::changes;
use crate::jobs::RefreshPrLinks;

const POLL: Duration = Duration::from_millis(50);
const BATCH: u64 = 500;

#[laravel::query]
pub struct StreamQuery {
    #[default]
    pub after: i64,
}

pub async fn stream(
    laravel::auth::Authenticated(user): laravel::auth::Authenticated<crate::auth::SessionUser>,
    Query(query): Query<StreamQuery>,
) -> laravel::Result<EventStream> {
    // an outage of the jobs table must not refuse the stream
    if let Err(error) = (RefreshPrLinks { thread_id: None }).dispatch().await {
        tracing::error!(%error, "failed to queue pr link refresh");
    }
    if changes::needs_snapshot(query.after).await? {
        let event = frame_event(&StreamFrame::SnapshotRequired)?;
        return Ok(EventStream::new(stream::iter([event])).without_end_event());
    }

    // a frame that fails to encode ends the stream, so the client resumes from the last change
    // it received instead of skipping this one
    let events = session_frames(query.after, user.session_id).scan((), |(), frame| {
        future::ready(match frame_event(&frame) {
            Ok(event) => Some(event),
            Err(error) => {
                tracing::error!(%error, "failed to encode stream frame");
                None
            }
        })
    });
    Ok(EventStream::new(events).without_end_event())
}

pub enum Step {
    Changes(Vec<Change>),
    SnapshotRequired,
}

/// Reads the changes after `cursor`, then checks that the log still reaches back to `cursor`.
/// The check comes second and uses the cursor the read started from, so a prune that lands
/// between the two calls is caught instead of leaving a gap in what the client receives.
pub async fn step(cursor: i64) -> laravel::Result<Step> {
    let batch = changes::after(cursor, BATCH).await?;
    if changes::needs_snapshot(cursor).await? {
        return Ok(Step::SnapshotRequired);
    }
    Ok(Step::Changes(batch))
}

async fn previews(state: &mut FrameState) -> laravel::Result<()> {
    use crate::models::{ToolEvent, ToolStatus};
    let tools = ToolEvent::query()
        .filter(ToolEvent::status.eq(ToolStatus::Running) & ToolEvent::progress.is_not_null())
        .get()
        .await?;
    let mut current = std::collections::HashMap::new();
    for tool in tools {
        if let Some(progress) = tool.progress {
            let id = protocol::ToolEventId(tool.id);
            if state.last.get(&id) != Some(&progress) {
                state.previews.push_back(StreamFrame::ToolProgress {
                    id,
                    progress: progress.clone(),
                });
            }
            current.insert(id, progress);
        }
    }
    state.last = current;
    Ok(())
}

struct FrameState {
    last: std::collections::HashMap<protocol::ToolEventId, String>,
    previews: VecDeque<StreamFrame>,
    cursor: i64,
    queued: VecDeque<Change>,
    finished: bool,
}

/// The frames a client resuming after `cursor` receives. Polling happens only while the response
/// body polls this stream, so it stops when the client disconnects. A database error is logged
/// and ends the stream.
pub fn frames(cursor: i64) -> impl Stream<Item = StreamFrame> {
    let state = FrameState {
        cursor,
        last: Default::default(),
        previews: Default::default(),
        queued: VecDeque::new(),
        finished: false,
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if let Some(change) = state.queued.pop_front() {
                state.cursor = change.sequence;
                return Some((StreamFrame::Change(change), state));
            }
            if let Some(frame) = state.previews.pop_front() {
                return Some((frame, state));
            }
            if state.finished {
                return None;
            }
            match step(state.cursor).await {
                Ok(Step::Changes(batch)) => {
                    if batch.is_empty() {
                        tokio::time::sleep(POLL).await;
                    }
                    let caught_up = batch.len() < BATCH as usize;
                    state.queued = batch.into();
                    if !caught_up {
                        continue;
                    }
                    if let Err(error) = previews(&mut state).await {
                        tracing::warn!(%error,"failed to load live tool output");
                    }
                }
                Ok(Step::SnapshotRequired) => {
                    state.finished = true;
                    return Some((StreamFrame::SnapshotRequired, state));
                }
                Err(error) => {
                    tracing::error!(%error, "failed to read change stream");
                    return None;
                }
            }
        }
    })
}

pub fn frame_event(frame: &StreamFrame) -> laravel::Result<Event> {
    let event = Event::new(frame.event_name(), serde_json::to_string(frame)?);
    Ok(match frame {
        StreamFrame::Change(change) => event.id(change.sequence.to_string()),
        StreamFrame::ToolProgress { .. } | StreamFrame::SnapshotRequired => event,
    })
}

pub fn session_frames(cursor: i64, id: laravel::str::Ulid) -> impl Stream<Item = StreamFrame> {
    frames(cursor).take_until(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            match crate::models::RunnerSession::find(id).await {
                Ok(Some(session))
                    if session.revoked_at.is_none()
                        && session
                            .expires_at
                            .is_none_or(|at| at > laravel::now().timestamp()) => {}
                _ => break,
            }
        }
    })
}
