//! A reader for server-sent events, as far as a model provider needs it: the `data` of each
//! event. The caller limits how much it pushes.

use std::mem;

/// Turns the bytes of an event stream, in whatever chunks they arrive, into event data.
#[derive(Default)]
pub(crate) struct SseParser {
    /// The line that has not ended yet.
    line: Vec<u8>,
    /// The `data` lines of the event that has not ended yet.
    data: Option<String>,
}

impl SseParser {
    /// The data of each event that `bytes` completes. An event is ended by an empty line;
    /// comments and other fields are ignored.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for piece in bytes.split_inclusive(|&byte| byte == b'\n') {
            let Some(end) = piece.strip_suffix(b"\n") else {
                self.line.extend_from_slice(piece);
                break;
            };
            self.line.extend_from_slice(end);
            let line = mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if line.is_empty() {
                events.extend(self.data.take());
            } else if let Some(value) = line.strip_prefix(b"data:") {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                // A whole line, so a character is never cut in two.
                let value = String::from_utf8_lossy(value);
                match &mut self.data {
                    Some(data) => {
                        data.push('\n');
                        data.push_str(&value);
                    }
                    None => self.data = Some(value.into_owned()),
                }
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::SseParser;

    #[test]
    fn events_split_at_every_byte_give_the_same_result() {
        let unix = ": hello\ndata: one\n\nevent: x\ndata:two\ndata: drei äöü €\n\n\ndata: cut";
        for stream in [unix.to_owned(), unix.replace('\n', "\r\n")] {
            let bytes = stream.as_bytes();
            let expected = ["one", "two\ndrei äöü €"];
            for split in 0..=bytes.len() {
                let mut parser = SseParser::default();
                let mut events = parser.push(&bytes[..split]);
                events.extend(parser.push(&bytes[split..]));
                assert_eq!(events, expected, "split at {split}");
            }
            let mut parser = SseParser::default();
            let events: Vec<_> = bytes.chunks(1).flat_map(|b| parser.push(b)).collect();
            assert_eq!(events, expected);
        }
    }
}
