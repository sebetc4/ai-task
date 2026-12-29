use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;

use crate::domain::embedding::Embeddings;
use crate::domain::model::check_answering_model;

pub const EMBEDDINGS_ROUTE: &str = "/v1/embeddings";

/// 1,024 vectors of 4,096 components take some 100 MiB.
pub const EMBEDDINGS_LIMIT: usize = 128 << 20;

/// 256 KiB of text give some 2 MiB of tokens at most.
pub const COUNT_LIMIT: usize = 4 << 20;

pub fn count_route(model: &str) -> String {
    let id: String = model
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    format!("/upstream/{id}/tokenize")
}

pub fn embeddings_body(model: &str, inputs: &[String]) -> Vec<u8> {
    json!({"model": model, "input": inputs})
        .to_string()
        .into_bytes()
}

pub fn count_body(input: &str) -> Vec<u8> {
    json!({"content": input, "add_special": true})
        .to_string()
        .into_bytes()
}

#[derive(Deserialize)]
struct EmbeddingsAnswer {
    model: String,
    usage: Usage,
    data: Vec<IndexedVector>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
}

#[derive(Deserialize)]
struct IndexedVector {
    index: usize,
    embedding: Vec<f32>,
}

pub fn read_embeddings(
    body: &[u8],
    model: &str,
    texts: usize,
    dimension: usize,
) -> Result<Embeddings> {
    let EmbeddingsAnswer {
        model: named,
        usage,
        mut data,
    } = serde_json::from_slice(body).with_context(|| {
        format!("the gateway's answer on {EMBEDDINGS_ROUTE} is no list of vectors ai-task can read")
    })?;
    check_answering_model(model, &named)?;
    data.sort_by_key(|vector| vector.index);
    if !data.iter().map(|vector| vector.index).eq(0..texts) {
        bail!(
            "model `{model}` answered with {} vectors, not one vector for each of the {texts} texts",
            data.len()
        );
    }
    if let Some(vector) = data
        .iter()
        .find(|vector| vector.embedding.len() != dimension)
    {
        bail!(
            "the vector of the text on line {} holds {} components, where model `{model}` \
             publishes {dimension}",
            vector.index + 1,
            vector.embedding.len()
        );
    }
    Ok(Embeddings {
        vectors: data.into_iter().map(|vector| vector.embedding).collect(),
        tokens: usage.prompt_tokens,
    })
}

#[derive(Deserialize)]
struct CountAnswer {
    tokens: Vec<IgnoredAny>,
}

pub fn read_count(body: &[u8]) -> Result<u64> {
    let answer: CountAnswer = serde_json::from_slice(body)
        .context("the gateway's count of a text is no list of tokens ai-task can read")?;
    Ok(answer.tokens.len() as u64)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::infrastructure::captures::body_of;

    const MODEL: &str = "embeddinggemma-2";
    const PAIR: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-two-documents.http");
    const PAIR_REQUEST: &[u8] = include_bytes!(
        "../../tests/fixtures/embedding/embeddinggemma-2-two-documents.request.json"
    );
    const COUNT: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-tokenize.http");
    const COUNT_REQUEST: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-tokenize.request.json");
    const COUNT_PAST_WINDOW: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-tokenize-past-window.http");

    fn json_of(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    fn refused(edit: impl FnOnce(&mut Value)) -> String {
        let mut answer = json_of(body_of(PAIR));
        edit(&mut answer);
        let body = serde_json::to_vec(&answer).unwrap();
        format!("{:#}", read_embeddings(&body, MODEL, 2, 768).unwrap_err())
    }

    #[test]
    fn the_bodies_are_those_of_the_captured_requests() {
        let sent = json_of(PAIR_REQUEST);
        let inputs: Vec<String> = serde_json::from_value(sent["input"].clone()).unwrap();
        assert_eq!(json_of(&embeddings_body(MODEL, &inputs)), sent);

        let sent = json_of(COUNT_REQUEST);
        assert_eq!(
            json_of(&count_body(sent["content"].as_str().unwrap())),
            sent
        );
    }

    #[test]
    fn a_count_goes_to_its_models_route_whatever_its_id_holds() {
        for (model, route) in [
            ("embeddinggemma-2", "/upstream/embeddinggemma-2/tokenize"),
            ("org/m_1.5~q8", "/upstream/org/m_1.5~q8/tokenize"),
            ("a b?c#d%e", "/upstream/a%20b%3Fc%23d%25e/tokenize"),
            ("é\r\n", "/upstream/%C3%A9%0D%0A/tokenize"),
        ] {
            assert_eq!(count_route(model), route);
        }
    }

    #[test]
    fn the_capture_gives_one_vector_a_text_and_the_tokens_read() {
        let answer = std::str::from_utf8(body_of(PAIR)).unwrap();
        let components_as_written: Vec<Vec<f64>> = answer
            .split("\"embedding\":[")
            .skip(1)
            .map(|rest| rest.split_once(']').unwrap().0)
            .map(|vector| vector.split(',').map(|n| n.parse().unwrap()).collect())
            .collect();

        let read = read_embeddings(answer.as_bytes(), MODEL, 2, 768).unwrap();

        let components_read: Vec<Vec<f64>> = read
            .vectors
            .iter()
            .map(|vector| vector.iter().copied().map(f64::from).collect())
            .collect();
        assert_eq!(components_read, components_as_written);
        assert_eq!(
            json!(read.tokens),
            json_of(answer.as_bytes())["usage"]["prompt_tokens"]
        );
    }

    #[test]
    fn the_vectors_follow_their_index_whatever_their_order() {
        let mut answer = json_of(body_of(PAIR));
        answer["data"].as_array_mut().unwrap().reverse();
        let reversed = serde_json::to_vec(&answer).unwrap();

        assert_eq!(
            read_embeddings(&reversed, MODEL, 2, 768).unwrap(),
            read_embeddings(body_of(PAIR), MODEL, 2, 768).unwrap()
        );
    }

    #[test]
    fn an_answer_that_names_another_model_or_none_is_refused() {
        let err = refused(|answer| answer["model"] = "qwen3-embedding-0.6b".into());
        assert!(err.contains("`qwen3-embedding-0.6b`"), "{err}");

        let err = refused(|answer| {
            answer.as_object_mut().unwrap().remove("model");
        });
        assert!(err.contains("`model`"), "{err}");
    }

    #[test]
    fn an_answer_without_one_vector_for_each_text_is_refused() {
        type Edit = fn(&mut Vec<Value>);
        let edits: [Edit; 4] = [
            |data| {
                data.pop();
            },
            |data| data.push(data[1].clone()),
            |data| data[1]["index"] = 0.into(),
            |data| data[1]["index"] = 2.into(),
        ];
        for edit in edits {
            let err = refused(|answer| edit(answer["data"].as_array_mut().unwrap()));

            assert!(err.contains("one vector for each of the 2 texts"), "{err}");
        }
    }

    #[test]
    fn a_vector_of_another_length_is_refused_by_the_line_of_its_text() {
        let err = refused(|answer| {
            answer["data"][1]["embedding"].as_array_mut().unwrap().pop();
        });

        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("767") && err.contains("768"), "{err}");
    }

    #[test]
    fn the_captured_counts_are_their_tokens() {
        assert_eq!(read_count(body_of(COUNT)).unwrap(), 29);
        assert_eq!(read_count(body_of(COUNT_PAST_WINDOW)).unwrap(), 14_973);
    }

    #[test]
    fn an_answer_that_is_no_count_is_refused() {
        let err = format!("{:#}", read_count(b"{\"count\": 3}").unwrap_err());

        assert!(err.contains("tokens"), "{err}");
    }
}
