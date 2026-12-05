use std::time::Duration;

use futures::stream;
use laravel::http::Query;
use laravel::http::sse::{Event, EventStream};
use protocol::StreamFrame;

use crate::changes;

const POLL: Duration = Duration::from_millis(50);
const BATCH: u64 = 500;

#[laravel::query]
pub struct StreamQuery {
    #[default]
    pub after: i64,
}

pub async fn stream(Query(query): Query<StreamQuery>) -> laravel::Result<EventStream> {
    if changes::needs_snapshot(query.after).await? {
        let event = frame_event(&StreamFrame::SnapshotRequired)?;
        return Ok(EventStream::new(stream::iter([event])).without_end_event());
    }

    let after = query.after;
    Ok(EventStream::channel(move |sender| async move {
        let mut cursor = after;
        loop {
            for change in changes::after(cursor, BATCH).await? {
                cursor = change.sequence;
                sender
                    .send(frame_event(&StreamFrame::Change(change))?)
                    .await?;
            }
            if changes::needs_snapshot(cursor).await? {
                sender
                    .send(frame_event(&StreamFrame::SnapshotRequired)?)
                    .await?;
                return Ok(());
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .without_end_event())
}

fn frame_event(frame: &StreamFrame) -> laravel::Result<Event> {
    let event = Event::new(frame.event_name(), serde_json::to_string(frame)?);
    Ok(match frame {
        StreamFrame::Change(change) => event.id(change.sequence.to_string()),
        StreamFrame::SnapshotRequired => event,
    })
}
