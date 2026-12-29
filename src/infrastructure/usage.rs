use serde_json::Value;

use crate::domain::model::Tokens;
use crate::domain::session::Usage;

/// An event may hold the whole answer again.
const LINE_LIMIT: usize = 16 << 20;

/// Reads the count of an answer on its way, whether it is a stream of events or one document.
#[derive(Default)]
pub struct UsageReader {
    line: Vec<u8>,
    past_the_limit: bool,
    input: Option<u64>,
    output: u64,
    cached_within: u64,
    /// `/v1/messages` counts these two apart from its input.
    cached_beside: u64,
    put_in_cache: u64,
}

impl UsageReader {
    pub fn read(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.line.len() + part.len() > LINE_LIMIT {
                self.past_the_limit = true;
            }
            if !self.past_the_limit {
                self.line.extend_from_slice(part);
            }
            if part.ends_with(b"\n") {
                self.end_line();
            }
        }
    }

    pub fn finish(mut self) -> Option<Usage> {
        self.end_line();
        Some(Usage {
            tokens: Tokens {
                prompt: self.input? + self.cached_beside + self.put_in_cache,
                completion: self.output,
            },
            cached: self.cached_within + self.cached_beside,
        })
    }

    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.past_the_limit) {
            return;
        }
        let document = line.strip_prefix(b"data:").unwrap_or(&line);
        let document: Value = serde_json::from_slice(document).unwrap_or_default();
        for usage in [
            &document["usage"],
            &document["message"]["usage"],
            &document["response"]["usage"],
        ] {
            self.take(usage);
        }
    }

    /// A stream may give a count in several parts, the last one of each standing.
    fn take(&mut self, usage: &Value) {
        let count = |field: &str| usage[field].as_u64();
        self.input = count("prompt_tokens")
            .or(count("input_tokens"))
            .or(self.input);
        self.output = count("completion_tokens")
            .or(count("output_tokens"))
            .unwrap_or(self.output);
        self.cached_within = usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or(usage["input_tokens_details"]["cached_tokens"].as_u64())
            .unwrap_or(self.cached_within);
        self.cached_beside = count("cache_read_input_tokens").unwrap_or(self.cached_beside);
        self.put_in_cache = count("cache_creation_input_tokens").unwrap_or(self.put_in_cache);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::captures::body_of;

    const MESSAGES: &[u8] = include_bytes!("../../tests/fixtures/session/messages.http");
    const CHAT: &[u8] = include_bytes!("../../tests/fixtures/session/chat-completions.http");
    const RESPONSES: &[u8] = include_bytes!("../../tests/fixtures/session/responses.http");
    const WHOLE: &[u8] = include_bytes!("../../tests/fixtures/chat/reasoning.http");

    fn usage(prompt: u64, completion: u64, cached: u64) -> Usage {
        Usage {
            tokens: Tokens { prompt, completion },
            cached,
        }
    }

    fn read(body: &[u8], at_a_time: usize) -> Option<Usage> {
        let mut reader = UsageReader::default();
        body.chunks(at_a_time).for_each(|bytes| reader.read(bytes));
        reader.finish()
    }

    #[test]
    fn each_routes_stream_gives_the_whole_prompt_what_was_cached_of_it_and_what_was_written() {
        for (capture, count) in [
            // 56 read beside 11,782 of the cache, which this route counts apart.
            (MESSAGES, usage(11_838, 64, 11_782)),
            (CHAT, usage(6_717, 70, 6_699)),
            (RESPONSES, usage(9_368, 25, 9_313)),
        ] {
            for at_a_time in [1, 7, 4096, usize::MAX] {
                assert_eq!(
                    read(body_of(capture), at_a_time),
                    Some(count),
                    "{at_a_time}"
                );
            }
        }
    }

    #[test]
    fn an_answer_in_one_document_gives_its_count_too() {
        assert_eq!(read(body_of(WHOLE), 100), Some(usage(70, 211, 0)));
    }

    #[test]
    fn a_count_given_in_two_parts_is_put_together() {
        let stream = "data: {\"message\": {\"usage\": {\"input_tokens\": 9, \
                      \"cache_read_input_tokens\": 30, \"cache_creation_input_tokens\": 2, \
                      \"output_tokens\": 1}}}\n\ndata: {\"usage\": {\"output_tokens\": 12}}\n";

        assert_eq!(read(stream.as_bytes(), 9), Some(usage(41, 12, 30)));
    }

    #[test]
    fn an_answer_that_counts_nothing_gives_none() {
        for body in [
            &b""[..],
            b"data: {\"type\": \"ping\"}\n\ndata: [DONE]\n\n",
            b"data: {\"usage\": null}\n\n",
            b"data: {\"usage\": {}}\n\n",
            b"{\"error\": {\"message\": \"usage\"}}",
            b"data: \"usage\"\n",
        ] {
            assert_eq!(read(body, 5), None, "{}", body.escape_ascii());
        }
    }

    #[test]
    fn a_line_as_long_as_the_bound_is_read() {
        let start = "data: {\"usage\": {\"prompt_tokens\": 1, \"completion_tokens\": 2}, \"x\": \"";
        let end = "\"}\n";
        let filling = "a".repeat(LINE_LIMIT - start.len() - end.len());
        let line = format!("{start}{filling}{end}");
        assert_eq!(line.len(), LINE_LIMIT);

        assert_eq!(read(line.as_bytes(), usize::MAX), Some(usage(1, 2, 0)));
    }

    #[test]
    fn a_line_past_the_bound_is_passed_over_and_the_next_one_read() {
        let mut reader = UsageReader::default();
        reader
            .read(b"data: {\"usage\": {\"prompt_tokens\": 1, \"completion_tokens\": 1}, \"x\": \"");
        let filling = vec![b'a'; 1 << 20];
        (0..17).for_each(|_| reader.read(&filling));
        assert!(reader.line.len() <= LINE_LIMIT, "{}", reader.line.len());
        reader.read(b"\"}\ndata: {\"usage\": {\"prompt_tokens\": 5, \"completion_tokens\": 6}}\n");

        assert_eq!(reader.finish(), Some(usage(5, 6, 0)));
    }
}
