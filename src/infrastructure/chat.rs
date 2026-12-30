use anyhow::{Context, Result};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::domain::model::{Tokens, check_answering_model};
use crate::domain::text::{Answer, OneRequestFailed, Prompt};
use crate::infrastructure::base64;

pub const ROUTE: &str = "/v1/chat/completions";

/// The longest window served, 524,288 tokens, written whole beside its reasoning.
pub const ANSWER_LIMIT: usize = 16 << 20;

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: Vec<Message<'a>>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(flatten)]
    request: &'a Map<String, Value>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: Content<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Content<'a> {
    Text(&'a str),
    Parts([Part<'a>; 2]),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part<'a> {
    ImageUrl { image_url: ImageUrl },
    Text { text: &'a str },
}

#[derive(Serialize)]
struct ImageUrl {
    url: String,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResponseFormat<'a> {
    JsonSchema { json_schema: NamedSchema<'a> },
}

#[derive(Serialize)]
struct NamedSchema<'a> {
    name: &'static str,
    strict: bool,
    schema: &'a RawValue,
}

pub fn body(model: &str, prompt: &Prompt) -> Result<Vec<u8>> {
    let text = prompt.message.as_str();
    let content = match &prompt.image {
        None => Content::Text(text),
        Some(image) => {
            let url = format!(
                "data:{};base64,{}",
                image.mime_type,
                base64::encode(&image.bytes)
            );
            Content::Parts([
                Part::ImageUrl {
                    image_url: ImageUrl { url },
                },
                Part::Text { text },
            ])
        }
    };
    let schema: Option<&RawValue> = prompt
        .schema
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let system = prompt.system.as_deref().map(|system| Message {
        role: "system",
        content: Content::Text(system),
    });
    let user = Message {
        role: "user",
        content,
    };
    Ok(serde_json::to_vec(&Body {
        model,
        messages: system.into_iter().chain([user]).collect(),
        max_tokens: prompt.max_tokens,
        response_format: schema.map(|schema| ResponseFormat::JsonSchema {
            json_schema: NamedSchema {
                name: "answer",
                strict: true,
                schema,
            },
        }),
        reasoning_effort: (!prompt.reasoning).then_some("none"),
        request: &prompt.request,
    })?)
}

#[derive(Deserialize)]
struct Completion {
    model: String,
    usage: Usage,
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct Choice {
    message: AnswerMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct AnswerMessage {
    content: Option<String>,
}

pub fn read_answer(body: &[u8], model: &str, prompt: &Prompt) -> Result<Answer> {
    let Completion {
        model: named,
        usage,
        choices,
    } = serde_json::from_slice(body).with_context(|| {
        format!("the gateway's answer on {ROUTE} is no completion ai-task can read")
    })?;
    check_answering_model(model, &named)?;
    let failed = |told: String| Err(OneRequestFailed(told).into());
    let count = choices.len();
    let Ok([choice]) = <[Choice; 1]>::try_from(choices) else {
        return failed(format!(
            "model `{model}` gave {count} answers where one was asked"
        ));
    };
    match choice.finish_reason.as_deref() {
        Some("stop") => {}
        Some("length") => {
            return failed(format!(
                "the answer of model `{model}` was cut after {} tokens, its reasoning included, on \
                 the bound of `--max-tokens`, {}, or at the end of the model's window: raise that \
                 bound, turn the reasoning off or shorten what is asked",
                usage.completion_tokens, prompt.max_tokens
            ));
        }
        Some(reason) => {
            return failed(format!(
                "the answer of model `{model}` ended on `{reason}`, not on its own"
            ));
        }
        None => {
            return failed(format!(
                "the answer of model `{model}` gives no reason for its end"
            ));
        }
    }
    let content = choice.message.content.unwrap_or_default();
    let text = match prompt.reasoning {
        true => without_reasoning_left(&content),
        false => &content,
    }
    .trim();
    if text.is_empty() {
        return failed(format!("model `{model}` gave an empty answer"));
    }
    Ok(Answer {
        text: text.to_owned(),
        tokens: Tokens {
            prompt: usage.prompt_tokens,
            completion: usage.completion_tokens,
        },
    })
}

/// A server may leave the end of the reasoning, or the whole of it, before the answer. A tag that
/// the answer opens itself, or that its JSON holds, is the answer's own.
fn without_reasoning_left(content: &str) -> &str {
    let Some((reasoning, answer)) = content.rsplit_once("</think>") else {
        return content;
    };
    let reasoning = reasoning.trim_start();
    let reasoning = reasoning.strip_prefix("<think>").unwrap_or(reasoning);
    let own = reasoning.contains("<think>") || serde_json::from_str::<IgnoredAny>(content).is_ok();
    match own {
        true => content,
        false => answer,
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::domain::text::Image;
    use crate::infrastructure::captures::body_of;

    const MODEL: &str = "qwen4-35b-a3b-basalt";
    const REASONING: &[u8] = include_bytes!("../../tests/fixtures/chat/reasoning.http");
    const REASONING_REQUEST: &str =
        include_str!("../../tests/fixtures/chat/reasoning.request.json");
    const IMAGE: &[u8] = include_bytes!("../../tests/fixtures/chat/image-and-schema.http");
    const IMAGE_REQUEST: &str =
        include_str!("../../tests/fixtures/chat/image-and-schema.request.json");
    const BOUND: &[u8] = include_bytes!("../../tests/fixtures/chat/bound.http");
    const REASONING_LEFT: &[u8] = include_bytes!("../../tests/fixtures/chat/reasoning-left.json");

    fn json_of(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    fn asked(reasoning: bool, max_tokens: u32) -> Prompt {
        Prompt {
            system: None,
            message: "a text\n\nan instruction".to_owned(),
            image: None,
            schema: None,
            reasoning,
            max_tokens,
            request: Map::new(),
        }
    }

    fn read(answer: &Value) -> Result<Answer> {
        read_answer(answer.to_string().as_bytes(), MODEL, &asked(true, 32_000))
    }

    fn content_read(content: &str, reasoning: bool) -> String {
        let mut answer = json_of(body_of(REASONING));
        answer["choices"][0]["message"]["content"] = content.into();
        let body = answer.to_string();
        read_answer(body.as_bytes(), MODEL, &asked(reasoning, 32_000))
            .unwrap()
            .text
    }

    fn refused(edit: impl FnOnce(&mut Value)) -> String {
        let mut answer = json_of(body_of(REASONING));
        edit(&mut answer);
        format!("{:#}", read(&answer).unwrap_err())
    }

    #[test]
    fn a_texts_body_is_that_of_the_captured_request() {
        let sent = json_of(REASONING_REQUEST.as_bytes());
        let prompt = Prompt {
            system: None,
            message: sent["messages"][0]["content"].as_str().unwrap().to_owned(),
            image: None,
            schema: None,
            reasoning: true,
            max_tokens: 32_000,
            request: Map::new(),
        };

        assert_eq!(json_of(&body(MODEL, &prompt).unwrap()), sent);
    }

    #[test]
    fn a_body_with_an_image_a_schema_and_no_reasoning_is_that_of_the_captured_request() {
        let sent = json_of(IMAGE_REQUEST.as_bytes());
        let parts = &sent["messages"][0]["content"];
        let (_, image) = parts[0]["image_url"]["url"]
            .as_str()
            .unwrap()
            .split_once(";base64,")
            .unwrap();
        let mut bytes = Vec::new();
        base64::decode(image.as_bytes(), &mut bytes).unwrap();
        // The schema's own text, which a parsed one would give with its fields sorted.
        let (_, schema) = IMAGE_REQUEST.split_once(r#""schema": "#).unwrap();
        let (schema, _) = schema.split_once(r#"}}, "reasoning_effort""#).unwrap();
        let prompt = Prompt {
            system: None,
            message: parts[1]["text"].as_str().unwrap().to_owned(),
            image: Some(Image::new(bytes).unwrap()),
            schema: Some(schema.to_owned()),
            reasoning: false,
            max_tokens: 32_000,
            request: Map::new(),
        };

        let body = body(MODEL, &prompt).unwrap();

        assert_eq!(json_of(&body), sent);
        assert!(String::from_utf8(body).unwrap().contains(schema));
    }

    #[test]
    fn the_captured_answers_give_their_text_and_their_tokens_without_the_reasoning() {
        let read = read_answer(body_of(REASONING), MODEL, &asked(true, 32_000)).unwrap();
        let answer = json_of(body_of(REASONING));
        assert_eq!(read.text, "Coffee and Wet Earth");
        assert_eq!(answer["usage"]["prompt_tokens"], read.tokens.prompt);
        assert_eq!(answer["usage"]["completion_tokens"], read.tokens.completion);

        let read = read_answer(body_of(IMAGE), MODEL, &asked(true, 32_000)).unwrap();
        assert_eq!(json_of(read.text.as_bytes())["parts"][0]["shape"], "circle");
    }

    #[test]
    fn the_end_of_a_reasoning_left_in_the_content_is_cut_off() {
        let content = json_of(REASONING_LEFT)["choices"][0]["message"]["content"].clone();
        let (before, after) = content.as_str().unwrap().split_once("</think>").unwrap();
        assert!(before.starts_with('{') && after.starts_with('{'));

        assert_eq!(
            read_answer(REASONING_LEFT, MODEL, &asked(true, 32_000))
                .unwrap()
                .text,
            after
        );

        for left in ["a</think>b</think>\n\n c \n", " <think>a</think>c"] {
            assert_eq!(content_read(left, true), "c", "{left}");
        }
    }

    #[test]
    fn an_answer_that_holds_the_tag_as_its_own_is_kept_whole() {
        for (content, reasoning) in [
            ("Put <think>…</think> around the reasoning.", true),
            ("{\"tag\": \"</think>\"}", true),
            ("The tag </think> ends it.", false),
        ] {
            assert_eq!(content_read(content, reasoning), content);
        }
    }

    #[test]
    fn an_answer_cut_on_its_bound_is_refused_with_the_bound_and_none_of_its_text() {
        let err = format!(
            "{:#}",
            read_answer(body_of(BOUND), MODEL, &asked(true, 16)).unwrap_err()
        );

        assert!(err.contains("cut after 16 tokens"), "{err}");
        assert!(err.contains("`--max-tokens`, 16"), "{err}");
        assert!(!err.contains("kettle"), "{err}");
    }

    #[test]
    fn an_answer_that_ended_otherwise_is_refused_with_its_reason() {
        let err = refused(|answer| answer["choices"][0]["finish_reason"] = "tool_calls".into());
        assert!(err.contains("`tool_calls`"), "{err}");
        assert!(!err.contains("Coffee"), "{err}");

        let err = refused(|answer| answer["choices"][0]["finish_reason"] = Value::Null);
        assert!(err.contains("no reason"), "{err}");
    }

    #[test]
    fn an_answer_from_another_model_is_refused() {
        let err = refused(|answer| answer["model"] = "gemma-4-31b".into());

        assert!(err.contains("`gemma-4-31b`"), "{err}");
    }

    #[test]
    fn an_answer_without_a_text_is_refused() {
        for content in [
            Value::Null,
            "".into(),
            " \n".into(),
            "all reasoning</think>\n".into(),
        ] {
            let err = refused(|answer| answer["choices"][0]["message"]["content"] = content);

            assert!(err.contains("empty answer"), "{err}");
        }
    }

    #[test]
    fn an_answer_that_is_no_single_choice_is_refused() {
        let err = refused(|answer| answer["choices"] = Value::Array(Vec::new()));
        assert!(err.contains("0 answers"), "{err}");

        let err = refused(|answer| {
            answer.as_object_mut().unwrap().remove("usage");
        });
        assert!(err.contains("`usage`"), "{err}");
    }
}
