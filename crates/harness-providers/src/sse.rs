#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SseEvent {
    Data(String),
}

#[derive(Debug, Default)]
pub(crate) struct SseParser {
    buffer: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(bytes);

        let mut events = Vec::new();
        let mut consumed = 0;

        while let Some(relative_end) = self.buffer[consumed..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let line_end = consumed + relative_end;
            let line = self.decode_line(consumed, line_end);
            self.process_line(&line, &mut events);
            consumed = line_end + 1;
        }

        if consumed > 0 {
            self.buffer.drain(..consumed);
        }

        events
    }

    pub(crate) fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();

        if !self.buffer.is_empty() {
            let line_end = self.buffer.len();
            let line = self.decode_line(0, line_end);
            self.buffer.clear();
            self.process_line(&line, &mut events);
        }

        self.flush_event(&mut events);
        events
    }

    fn decode_line(&self, start: usize, end: usize) -> String {
        let mut line = &self.buffer[start..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        String::from_utf8_lossy(line).into_owned()
    }

    fn process_line(&mut self, line: &str, events: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.flush_event(events);
            return;
        }

        if line.starts_with(':') {
            return;
        }

        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };

        if field == "data" {
            self.data_lines.push(value.to_string());
        }
    }

    fn flush_event(&mut self, events: &mut Vec<SseEvent>) {
        if !self.data_lines.is_empty() {
            let data = std::mem::take(&mut self.data_lines).join("\n");
            events.push(SseEvent::Data(data));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SseEvent, SseParser};

    #[test]
    fn parses_single_data_event_with_crlf_and_ignores_metadata() {
        let mut parser = SseParser::new();
        let events = parser.push(
            b": OPENROUTER PROCESSING\r\nevent: message\r\nid: 42\r\nretry: 1000\r\ndata: hello\r\n\r\n",
        );

        assert_eq!(events, vec![SseEvent::Data("hello".to_string())]);
    }

    #[test]
    fn preserves_multibyte_utf8_split_across_byte_chunks() {
        let input = "data: caf\u{00e9} \u{2014} \u{2713}\n\n";
        let mut parser = SseParser::new();
        let mut events = Vec::new();

        for byte in input.as_bytes() {
            events.extend(parser.push(std::slice::from_ref(byte)));
        }

        assert_eq!(
            events,
            vec![SseEvent::Data("caf\u{00e9} \u{2014} \u{2713}".to_string())]
        );
    }

    #[test]
    fn joins_multiline_data_and_strips_only_one_leading_space() {
        let mut parser = SseParser::new();
        let events = parser
            .push(b"data: first line\ndata:  second line\ndata:no-space\ndata:\n\ndata: next\n\n");

        assert_eq!(
            events,
            vec![
                SseEvent::Data("first line\n second line\nno-space\n".to_string()),
                SseEvent::Data("next".to_string()),
            ]
        );
    }

    #[test]
    fn flushes_buffered_event_on_eof_without_trailing_newline() {
        let mut parser = SseParser::new();

        assert!(parser.push(b"data: trailing").is_empty());
        assert_eq!(
            parser.finish(),
            vec![SseEvent::Data("trailing".to_string())]
        );
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn ignores_comments_and_events_without_data() {
        let mut parser = SseParser::new();
        let events = parser.push(b": keepalive\n\nevent: ping\n\nunknown: value\n\n");

        assert!(events.is_empty());
    }
}
