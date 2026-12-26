use tokio::io::{AsyncBufRead, AsyncBufReadExt as _};

pub enum Line {
    Complete,
    TooLong,
    EndOfStream,
}

/// the byte limit includes CR in CRLF, and a final CR without LF is data
pub async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<Line> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                Line::EndOfStream
            } else {
                Line::Complete
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk = newline.unwrap_or(available.len());
        if line.len() + chunk > limit {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(&available[..chunk]);
        reader.consume(chunk + usize::from(newline.is_some()));
        if newline.is_some() {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Line::Complete);
        }
    }
}

/// resume after an oversized stderr line
pub async fn skip_rest_of_line(reader: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<()> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |position| position + 1);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn crlf_can_span_buffers_and_a_final_cr_is_data() {
        let mut reader = BufReader::with_capacity(1, &b"a\r\nb\r"[..]);
        let mut line = Vec::new();
        for expected in [&b"a"[..], b"b\r"] {
            line.clear();
            assert!(matches!(
                read_line(&mut reader, &mut line, 2).await.unwrap(),
                Line::Complete
            ));
            assert_eq!(line, expected);
        }
        line.clear();
        assert!(matches!(
            read_line(&mut reader, &mut line, 2).await.unwrap(),
            Line::EndOfStream
        ));
    }

    #[tokio::test]
    async fn the_limit_counts_cr_and_skipping_keeps_the_next_line() {
        let mut reader = BufReader::with_capacity(2, &b"ab\r\nok\n"[..]);
        let mut line = Vec::new();
        assert!(matches!(
            read_line(&mut reader, &mut line, 2).await.unwrap(),
            Line::TooLong
        ));
        assert_eq!(line, b"ab");
        skip_rest_of_line(&mut reader).await.unwrap();
        line.clear();
        assert!(matches!(
            read_line(&mut reader, &mut line, 2).await.unwrap(),
            Line::Complete
        ));
        assert_eq!(line, b"ok");
    }
}
