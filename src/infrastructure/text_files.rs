use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::application::text::Written;
use crate::infrastructure::json_lines;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub text: PathBuf,
    pub image: Option<PathBuf>,
    pub out: PathBuf,
}

pub fn read_requests(lines: &[u8]) -> Result<Vec<Request>> {
    let mut line_of_out = HashMap::new();
    let mut requests = Vec::new();
    for (number, request) in (1..).zip(json_lines::read::<Request>(lines)) {
        let Some(request) = request else {
            bail!(
                "line {number} is no JSON object holding `text`, `out` and, for a request that has \
                 one, `image` alone, each a path"
            );
        };
        let out = std::path::absolute(&request.out).unwrap_or_else(|_| request.out.clone());
        if let Some(earlier) = line_of_out.insert(out, number) {
            bail!("line {number} gives the `out` of line {earlier} again: each answer has its own");
        }
        requests.push(request);
    }
    if requests.is_empty() {
        bail!(
            "it holds no request: write one JSON object a line, `{{\"text\": \"…\", \"out\": \"…\"}}`"
        );
    }
    Ok(requests)
}

pub fn check_schema(text: &str) -> Result<()> {
    if !text.trim_start().starts_with('{') {
        bail!("it is no JSON object");
    }
    serde_json::from_str::<IgnoredAny>(text).context("it is no JSON")?;
    Ok(())
}

#[derive(Serialize)]
struct Document<'a> {
    model: &'a str,
    identity: Option<&'a str>,
    answer: &'a str,
}

pub fn document(written: &Written) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Document {
        model: &written.model,
        identity: written.identity.as_deref(),
        answer: &written.text,
    })?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::domain::model::Tokens;

    fn refused(lines: &str) -> String {
        format!("{:#}", read_requests(lines.as_bytes()).unwrap_err())
    }

    #[test]
    fn each_line_gives_its_paths_in_the_files_order_the_image_left_out_when_it_has_none() {
        let lines = "{\"text\": \"b.glsl\", \"out\": \"b.json\"}\n\
                     {\"out\": \"a.json\", \"image\": \"a.jpg\", \"text\": \"a.glsl\"}\n";

        assert_eq!(
            read_requests(lines.as_bytes()).unwrap(),
            [
                Request {
                    text: "b.glsl".into(),
                    image: None,
                    out: "b.json".into(),
                },
                Request {
                    text: "a.glsl".into(),
                    image: Some("a.jpg".into()),
                    out: "a.json".into(),
                },
            ]
        );
    }

    #[test]
    fn a_file_without_a_request_is_refused() {
        for lines in ["", "\n"] {
            let err = refused(lines);

            assert!(err.contains("no request"), "{err}");
        }
    }

    #[test]
    fn a_line_that_is_no_request_is_refused_by_its_number_and_nothing_it_holds() {
        for line in [
            "secret",
            "",
            "{\"text\": \"secret\"}",
            "{\"out\": \"secret\"}",
            "{\"text\": \"secret\", \"out\": 7}",
            "{\"text\": \"secret\", \"out\": \"b\", \"instruction\": \"c\"}",
            "[\"secret\", null, \"b\"]",
        ] {
            let err = refused(&format!(
                "{{\"text\": \"a\", \"out\": \"a.json\"}}\n{line}\n"
            ));

            assert!(err.contains("line 2"), "{line}: {err}");
            assert!(!err.contains("secret"), "{line}: {err}");
        }
    }

    #[test]
    fn an_output_given_twice_is_refused_by_its_two_lines_however_it_is_written() {
        let err = refused(
            "{\"text\": \"a\", \"out\": \"a.json\"}\n{\"text\": \"b\", \"out\": \"b.json\"}\n\
             {\"text\": \"c\", \"out\": \"./a.json\"}",
        );

        assert!(err.contains("line 3") && err.contains("line 1"), "{err}");
    }

    #[test]
    fn a_schema_is_a_json_object_and_nothing_else() {
        check_schema(" {\"type\": \"object\"}\n").unwrap();

        for (text, told) in [
            ("[]", "no JSON object"),
            ("\"secret\"", "no JSON object"),
            ("", "no JSON object"),
            ("{\"type\": secret}", "line 1 column"),
            ("{} {}", "line 1 column"),
        ] {
            let err = format!("{:#}", check_schema(text).unwrap_err());

            assert!(err.contains(told), "{text}: {err}");
            assert!(!err.contains("secret"), "{text}: {err}");
        }
    }

    #[test]
    fn an_answer_is_written_with_the_model_and_the_identity_that_gave_it() {
        let mut written = Written {
            model: "qwen4".to_owned(),
            identity: Some("basalt/v0.11.0 Qwen4.basalt".to_owned()),
            text: "{\"title\": \"Été\"}".to_owned(),
            tokens: Tokens::default(),
            swap: false,
        };
        let read = |written: &Written| -> serde_json::Value {
            serde_json::from_slice(&document(written).unwrap()).unwrap()
        };

        assert_eq!(
            read(&written),
            json!({
                "model": "qwen4",
                "identity": "basalt/v0.11.0 Qwen4.basalt",
                "answer": "{\"title\": \"Été\"}",
            })
        );

        written.identity = None;
        assert_eq!(read(&written)["identity"], serde_json::Value::Null);
    }
}
