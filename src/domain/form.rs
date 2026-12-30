use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use crate::domain::image::{Size, checked_prompt};

pub const PROMPT: &str = "{prompt}";
pub const JSON_PROMPT: &str = "{json_prompt}";

/// What ai-task writes itself in the request of a rewrite.
pub const OWN_FIELDS: [&str; 5] = [
    "model",
    "messages",
    "max_tokens",
    "response_format",
    "stream",
];

/// How an image model takes its prompt, which a language model writes from a plain one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    /// None for the text task's.
    pub model: Option<String>,
    /// Of the image model's publisher.
    pub instructions: PathBuf,
    /// The user's turn, the values of the request in place of their names between braces.
    pub message: String,
    pub schema: Option<PathBuf>,
    /// The one of the answer's fields that is the prompt; without it, the answer whole.
    pub field: Option<String>,
    pub max_tokens: u32,
    pub request: Map<String, Value>,
    pub escape_brackets: bool,
}

impl Form {
    pub fn message(&self, prompt: &str, size: Size) -> String {
        let Size { width, height } = size;
        let shared = greatest_common_divisor(width, height);
        let values = [
            (PROMPT, prompt.to_owned()),
            (JSON_PROMPT, Value::from(prompt).to_string()),
            ("{width}", width.to_string()),
            ("{height}", height.to_string()),
            ("{ratio}", format!("{}:{}", width / shared, height / shared)),
        ];
        let mut message = String::new();
        let mut rest = self.message.as_str();
        // In one pass: a prompt that holds such a name keeps it.
        while let Some(at) = rest.find('{') {
            message.push_str(&rest[..at]);
            rest = &rest[at..];
            let (name, value) = values
                .iter()
                .find(|(name, _)| rest.starts_with(name))
                .map_or(("{", "{"), |(name, value)| (name, value));
            message.push_str(value);
            rest = &rest[name.len()..];
        }
        message + rest
    }

    pub fn prompt_in(&self, answer: &str) -> Result<String> {
        const NO_JSON: &str = "it is no JSON, which its schema asks";
        let prompt = match (&self.schema, &self.field) {
            (None, _) => answer.to_owned(),
            (Some(_), None) => {
                serde_json::from_str::<IgnoredAny>(answer).context(NO_JSON)?;
                answer.to_owned()
            }
            (Some(_), Some(field)) => serde_json::from_str::<Value>(answer).context(NO_JSON)?
                [field]
                .as_str()
                .with_context(|| format!("it holds no text in its field `{field}`"))?
                .to_owned(),
        };
        Ok(checked_prompt(&prompt, "rewritten prompt")?.to_owned())
    }
}

fn greatest_common_divisor(a: u32, b: u32) -> u32 {
    match b {
        0 => a,
        _ => greatest_common_divisor(b, a % b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(message: &str, schema: Option<&str>, field: Option<&str>) -> Form {
        Form {
            model: None,
            instructions: PathBuf::from("/instructions.txt"),
            message: message.to_owned(),
            schema: schema.map(PathBuf::from),
            field: field.map(str::to_owned),
            max_tokens: 2048,
            request: Map::new(),
            escape_brackets: true,
        }
    }

    #[test]
    fn a_message_holds_the_values_of_the_request_in_place_of_their_names() {
        let size = Size {
            width: 1024,
            height: 1408,
        };
        for (message, prompt, expected) in [
            ("{prompt}", "a sign", "a sign"),
            (
                "{prompt}\n\nRatio: {ratio}.",
                "a sign",
                "a sign\n\nRatio: 8:11.",
            ),
            (
                r#"{"prompt": {json_prompt}, "width": {width}, "height": {height}}"#,
                "a \"sign\"\né",
                r#"{"prompt": "a \"sign\"\né", "width": 1024, "height": 1408}"#,
            ),
            ("{prompt} {size} {", "{ratio}", "{ratio} {size} {"),
        ] {
            assert_eq!(form(message, None, None).message(prompt, size), expected);
        }
    }

    #[test]
    fn the_prompt_is_the_answer_its_whole_json_or_one_of_its_fields() {
        let json = r#"{"caption": "a sign", "elements": [1, 2]}"#;
        for (schema, field, answer, expected) in [
            (None, None, " a sign\n", "a sign"),
            (Some("/schema.json"), None, json, json),
            (Some("/schema.json"), Some("caption"), json, "a sign"),
        ] {
            let prompt = form(PROMPT, schema, field).prompt_in(answer).unwrap();

            assert_eq!(prompt, expected);
        }
    }

    #[test]
    fn an_answer_that_is_not_the_json_asked_gives_no_prompt() {
        for (field, answer, told) in [
            (None, "a sign", "no JSON"),
            (Some("caption"), "a sign", "no JSON"),
            (Some("caption"), "{}", "`caption`"),
            (Some("caption"), "[]", "`caption`"),
        ] {
            let form = form(PROMPT, Some("/schema.json"), field);

            let err = format!("{:#}", form.prompt_in(answer).unwrap_err());

            assert!(err.contains(told), "{answer}: {err}");
        }
    }
}
