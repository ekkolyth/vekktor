use futures::{AsyncBufRead, AsyncBufReadExt as _, StreamExt as _, stream::BoxStream};
use protocol::StreamFrame;

pub(crate) enum SseItem {
    Frame(StreamFrame),
    /// A `:` comment line; the daemon sends one every 15 s.
    Ping,
    /// An event name this client does not know, from a newer daemon.
    Other,
}

pub(crate) fn frames<R>(reader: R) -> BoxStream<'static, anyhow::Result<SseItem>>
where
    R: AsyncBufRead + Unpin + Send + 'static,
{
    futures::stream::unfold(
        (reader.lines(), String::new(), String::new()),
        |(mut lines, mut event, mut data)| async move {
            loop {
                let line = match lines.next().await? {
                    Ok(line) => line,
                    Err(error) => return Some((Err(error.into()), (lines, event, data))),
                };
                if line.is_empty() {
                    if event.is_empty() && data.is_empty() {
                        continue;
                    }
                    let item = decode(&event, &data);
                    event.clear();
                    data.clear();
                    return Some((item, (lines, event, data)));
                }
                if line.starts_with(':') {
                    return Some((Ok(SseItem::Ping), (lines, event, data)));
                }
                if let Some(value) = field(&line, "event") {
                    event = value.to_string();
                } else if let Some(value) = field(&line, "data") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(value);
                }
            }
        },
    )
    .boxed()
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(name)?.strip_prefix(':')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

/// The data line is the whole `StreamFrame`; the event name must match its type.
fn decode(event: &str, data: &str) -> anyhow::Result<SseItem> {
    if !matches!(event, "change" | "tool_progress" | "snapshot_required") {
        return Ok(SseItem::Other);
    }
    let frame: StreamFrame = serde_json::from_str(data)?;
    anyhow::ensure!(
        frame.event_name() == event,
        "`{event}` event carried a `{}` frame",
        frame.event_name()
    );
    Ok(SseItem::Frame(frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: Vec<u8>) -> Vec<SseItem> {
        smol::block_on(
            frames(futures::io::BufReader::new(futures::io::Cursor::new(body)))
                .map(|item| item.unwrap())
                .collect(),
        )
    }

    fn recorded(name: &str) -> Vec<u8> {
        std::fs::read(crate::test_support::contracts_dir().join(name)).unwrap()
    }

    /// Consumer side of the frame contract: the recorded stream bodies, byte for byte as
    /// the producer emits them — `event:`, `data:`, `id:` line order, the `:` ping.
    #[test]
    fn parses_the_recorded_change_stream() {
        let items = parse(recorded("change-stream.sse"));
        let sequences: Vec<i64> = items
            .iter()
            .filter_map(|item| match item {
                SseItem::Frame(protocol::StreamFrame::Change(change)) => Some(change.sequence),
                _ => None,
            })
            .collect();
        assert_eq!(
            sequences,
            [43, 44, 45],
            "every recorded change frame decodes, in order"
        );
        assert!(
            matches!(items[1], SseItem::Ping),
            "the `:` comment line is a ping"
        );
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn parses_the_recorded_snapshot_required_stream() {
        let items = parse(recorded("snapshot-required.sse"));
        assert!(matches!(
            items.as_slice(),
            [SseItem::Frame(protocol::StreamFrame::SnapshotRequired)]
        ));
    }

    #[test]
    fn an_unknown_event_name_is_skipped_not_an_error() {
        let items = parse(b"event: something_new\ndata: {}\n\n".to_vec());
        assert!(matches!(items.as_slice(), [SseItem::Other]));
    }

    /// `sse_change`, the helper runner and view tests push into `FakeDaemon`, writes the
    /// producer's framing: for the recorded stream's first change it gives the same line
    /// order, `event:`/`id:` lines and data value as the recording.
    #[test]
    fn the_test_frame_helper_matches_the_recorded_framing() {
        let recorded = String::from_utf8(recorded("change-stream.sse")).unwrap();
        let theirs: Vec<&str> = recorded.split("\n\n").next().unwrap().lines().collect();
        let first = parse(recorded.clone().into_bytes()).remove(0);
        let SseItem::Frame(protocol::StreamFrame::Change(change)) = first else {
            panic!("first recorded event is a change")
        };
        let helper = crate::test_support::sse_change(&change);
        assert!(helper.ends_with("\n\n"), "one event per helper call");
        let ours: Vec<&str> = helper.trim_end().lines().collect();
        assert_eq!(ours.len(), theirs.len());
        assert_eq!(
            (ours[0], ours[2]),
            (theirs[0], theirs[2]),
            "`event:` first, `id:` last"
        );
        let data = |line: &str| {
            serde_json::from_str::<serde_json::Value>(
                line.strip_prefix("data: ").expect("`data:` second"),
            )
            .unwrap()
        };
        assert_eq!(data(ours[1]), data(theirs[1]));
    }

    #[test]
    fn a_bad_payload_or_a_mismatched_event_name_is_an_error_not_a_skip() {
        let body = b"event: change\ndata: {\"type\":\"change\",\"data\":{\"sequence\":\"x\"}}\n\n"
            .to_vec();
        let first = smol::block_on(
            frames(futures::io::BufReader::new(futures::io::Cursor::new(body))).next(),
        );
        assert!(first.unwrap().is_err());
        let body = b"event: change\ndata: {\"type\":\"snapshot_required\"}\n\n".to_vec();
        let first = smol::block_on(
            frames(futures::io::BufReader::new(futures::io::Cursor::new(body))).next(),
        );
        assert!(
            first.unwrap().is_err(),
            "event name and frame type must agree"
        );
    }
}
