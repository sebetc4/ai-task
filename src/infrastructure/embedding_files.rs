use std::collections::HashMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::application::embedding::Embedded;
use crate::domain::embedding::{Role, TEXTS_LIMIT, Text};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    id: String,
    text: String,
}

pub fn read_texts(lines: &[u8]) -> Result<Vec<Text>> {
    let lines = lines.strip_suffix(b"\n").unwrap_or(lines);
    if lines.is_empty() {
        bail!(
            "it holds no text: write one JSON object a line, `{{\"id\": \"…\", \"text\": \"…\"}}`"
        );
    }
    let count = lines.split(|byte| *byte == b'\n').count();
    if count > TEXTS_LIMIT {
        bail!("it holds {count} texts, more than the {TEXTS_LIMIT} a run embeds: split it");
    }
    let mut line_of_id = HashMap::new();
    let mut texts = Vec::with_capacity(count);
    for (number, line) in (1..).zip(lines.split(|byte| *byte == b'\n')) {
        let Some(Line { id, text }) = read_line(line) else {
            bail!(
                "line {number} is no JSON object holding `id` and `text` alone, two strings that \
                 are not empty"
            );
        };
        if let Some(earlier) = line_of_id.insert(id.clone(), number) {
            bail!("line {number} gives the id of line {earlier} again: each text has its own");
        }
        texts.push(Text { id, text });
    }
    Ok(texts)
}

/// `None` in place of serde's error, which quotes what the line holds.
fn read_line(line: &[u8]) -> Option<Line> {
    // serde reads an array into a struct too.
    if !line.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    let line: Line = serde_json::from_slice(line).ok()?;
    (!line.id.is_empty() && !line.text.is_empty()).then_some(line)
}

#[derive(Serialize)]
struct Document<'a> {
    model: &'a str,
    identity: &'a str,
    dimension: usize,
    normalized: bool,
    forms: DocumentForms<'a>,
    role: String,
    vectors: Vec<IdentifiedVector<'a>>,
}

#[derive(Serialize)]
struct DocumentForms<'a> {
    document: &'a str,
    query: &'a str,
}

#[derive(Serialize)]
struct IdentifiedVector<'a> {
    id: &'a str,
    vector: &'a [f32],
}

pub fn document(embedded: &Embedded, role: Role, texts: &[Text]) -> Result<Vec<u8>> {
    let profile = &embedded.profile;
    let document = Document {
        model: &embedded.model,
        identity: &profile.identity,
        dimension: profile.dimension,
        normalized: profile.normalized,
        forms: DocumentForms {
            document: &profile.forms.document,
            query: &profile.forms.query,
        },
        role: role.to_string(),
        vectors: texts
            .iter()
            .zip(&embedded.embeddings.vectors)
            .map(|(text, vector)| IdentifiedVector {
                id: &text.id,
                vector,
            })
            .collect(),
    };
    Ok(serde_json::to_vec(&document)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: &str, text: &str) -> Text {
        Text {
            id: id.to_owned(),
            text: text.to_owned(),
        }
    }

    fn refused(lines: &[u8]) -> String {
        format!("{:#}", read_texts(lines).unwrap_err())
    }

    #[test]
    fn each_line_gives_its_id_and_its_text_as_written_in_the_files_order() {
        let lines =
            "{\"id\": \"b\", \"text\": \" Où est la clé ?\\n\"}\n{\"text\":\"two\",\"id\":\"a\"}";
        let texts = [text("b", " Où est la clé ?\n"), text("a", "two")];

        assert_eq!(read_texts(lines.as_bytes()).unwrap(), texts);
        assert_eq!(read_texts(format!("{lines}\n").as_bytes()).unwrap(), texts);
    }

    #[test]
    fn a_file_without_a_text_is_refused() {
        for lines in [&b""[..], b"\n"] {
            let err = refused(lines);

            assert!(err.contains("no text"), "{err}");
        }
    }

    #[test]
    fn a_line_that_is_no_id_and_text_alone_is_refused_by_its_number_and_nothing_it_holds() {
        for line in [
            &b"secret"[..],
            b"",
            b"{\"id\": \"secret\"}",
            b"{\"text\": \"secret\"}",
            b"{\"id\": \"secret\", \"text\": 7}",
            b"{\"id\": 7, \"text\": \"secret\"}",
            b"{\"id\": \"a\", \"text\": \"b\", \"secret\": \"c\"}",
            b"{\"id\": \"a\", \"text\": \"b\", \"text\": \"secret\"}",
            b"{\"id\": \"a\", \"text\": \"secret\"} {}",
            b"[\"secret\", \"text\"]",
            b"{\"id\": \"a\", \"text\": \"secret\xff\"}",
            b"{\"id\": \"\", \"text\": \"secret\"}",
            b"{\"id\": \"secret\", \"text\": \"\"}",
        ] {
            let lines = [b"{\"id\": \"first\", \"text\": \"one\"}\n", line, b"\n"].concat();

            let err = refused(&lines);

            assert!(err.contains("line 2"), "{}: {err}", line.escape_ascii());
            assert!(!err.contains("secret"), "{}: {err}", line.escape_ascii());
        }
    }

    #[test]
    fn an_id_given_twice_is_refused_by_its_two_lines_without_it() {
        let err = refused(
            b"{\"id\": \"a\", \"text\": \"1\"}\n{\"id\": \"secret\", \"text\": \"2\"}\n\
              {\"id\": \"secret\", \"text\": \"3\"}",
        );

        assert!(err.contains("line 3") && err.contains("line 2"), "{err}");
        assert!(!err.contains("secret"), "{err}");
    }

    #[test]
    fn a_file_holds_as_many_texts_as_the_bound_and_no_more() {
        let lines = |count: usize| -> String {
            (0..count)
                .map(|i| format!("{{\"id\": \"{i}\", \"text\": \"t\"}}\n"))
                .collect()
        };

        assert_eq!(
            read_texts(lines(TEXTS_LIMIT).as_bytes()).unwrap().len(),
            TEXTS_LIMIT
        );
        let err = refused(lines(TEXTS_LIMIT + 1).as_bytes());
        assert!(err.contains("1024") && err.contains("1025"), "{err}");
    }
}
