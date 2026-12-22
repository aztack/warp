use futures::{Stream, StreamExt};

use crate::error::LocalLlmError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

/// Parses an HTTP chunk stream into SSE frames, tolerating CRLF line endings, optional spaces
/// after data:/event:, and streams that close without a trailing blank line.
pub fn parse_sse_frames<S>(
    byte_stream: S,
) -> impl Stream<Item = Result<SseFrame, LocalLlmError>> + Send + 'static
where
    S: Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + 'static,
{
    async_stream::try_stream! {
        futures::pin_mut!(byte_stream);
        let mut raw_buf = Vec::<u8>::new();
        let mut current_event: Option<String> = None;
        let mut data_lines: Vec<String> = Vec::new();

        while let Some(chunk_res) = byte_stream.next().await {
            let chunk = chunk_res.map_err(|err| LocalLlmError::StreamError(err.to_string()))?;
            raw_buf.extend_from_slice(&chunk);

            while let Some(nl_pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let mut line_bytes = raw_buf.drain(..=nl_pos).collect::<Vec<u8>>();
                if line_bytes.ends_with(b"\n") {
                    line_bytes.pop();
                }
                if line_bytes.ends_with(b"\r") {
                    line_bytes.pop();
                }
                let line = String::from_utf8_lossy(&line_bytes);
                if line.is_empty() {
                    if !data_lines.is_empty() {
                        yield SseFrame {
                            event: current_event.take(),
                            data: data_lines.join("\n"),
                        };
                        data_lines.clear();
                    } else {
                        current_event = None;
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    current_event = Some(rest.trim().to_owned());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    let payload = rest.strip_prefix(' ').unwrap_or(rest);
                    data_lines.push(payload.to_owned());
                }
            }
        }

        if !raw_buf.is_empty() {
            let line = String::from_utf8_lossy(&raw_buf);
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("data:") {
                let payload = rest.strip_prefix(' ').unwrap_or(rest);
                data_lines.push(payload.to_owned());
            }
        }
        if !data_lines.is_empty() {
            yield SseFrame {
                event: current_event.take(),
                data: data_lines.join("\n"),
            };
        }
    }
}
