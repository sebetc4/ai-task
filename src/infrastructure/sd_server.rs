use std::hash::{BuildHasher, RandomState};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::image::{Made, Request};
use crate::infrastructure::base64;

pub const ROUTE: &str = "/v1/images/generations";

/// A 4096×4096 PNG in base64.
pub const ANSWER_LIMIT: usize = 128 << 20;

const TAG: &str = "sd_cpp_extra_args";

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The base64 letters that hold the signature.
const SIGNATURE_LETTERS: usize = 12;

#[derive(Serialize)]
struct Extra {
    seed: u32,
    /// The metadata names the model's files by their paths on this machine.
    embed_image_metadata: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_params: Option<Steps>,
}

#[derive(Serialize)]
struct Steps {
    sample_steps: u32,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    prompt: String,
    size: String,
    response_format: &'a str,
}

pub fn body(model: &str, request: &Request) -> Result<Vec<u8>> {
    let extra = serde_json::to_string(&Extra {
        seed: request.seed,
        embed_image_metadata: false,
        sample_params: request.steps.map(|sample_steps| Steps { sample_steps }),
    })?;
    let body = Body {
        model,
        // A space before the tag would stay in the prompt the model reads.
        prompt: format!("{}<{TAG}>{extra}</{TAG}>", request.prompt),
        size: request.size.to_string(),
        response_format: "b64_json",
    };
    Ok(serde_json::to_vec(&body)?)
}

#[derive(Debug)]
pub struct Answer {
    pub png_base64: String,
    pub info: Value,
}

#[derive(Deserialize)]
struct Doc {
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    b64_json: String,
    generation_info: String,
}

impl Answer {
    pub fn read(body: &[u8]) -> Result<(Made, Answer)> {
        let doc: Doc = serde_json::from_slice(body)
            .context("the image's answer is no document of sd-server's that ai-task can read")?;
        let count = doc.data.len();
        let Ok([item]) = <[Item; 1]>::try_from(doc.data) else {
            bail!("the image's answer holds {count} images where one was asked");
        };
        let mut head = Vec::new();
        let start = item
            .b64_json
            .as_bytes()
            .get(..SIGNATURE_LETTERS)
            .unwrap_or_default();
        if base64::decode(start, &mut head).is_err() || !head.starts_with(SIGNATURE) {
            bail!("the image's answer holds no PNG");
        }
        let info = variables(&item.generation_info);
        let made = made(&info)?;
        Ok((
            made,
            Answer {
                png_base64: item.b64_json,
                info,
            },
        ))
    }
}

/// The program is in sd-server's own language: its `var` block sets one variable a line, each
/// value as JSON.
fn variables(program: &str) -> Value {
    program
        .split_once("var {\n")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map_or("", |(block, _)| block)
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim_start().split_once(" = ")?;
            Some((
                name,
                serde_json::from_str::<Value>(value).unwrap_or_default(),
            ))
        })
        .collect()
}

pub fn model_files(info: &Value) -> impl Iterator<Item = (&str, &Value)> {
    info.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, path)| Some((name.strip_suffix("_path")?, path)))
}

fn made(info: &Value) -> Result<Made> {
    let lacks = |field: &str| {
        anyhow!("the image's answer gives no `{field}` in its `generation_info` that ai-task reads")
    };
    let prompt = info
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| lacks("prompt"))?;
    let seed = info
        .get("seed")
        .and_then(Value::as_i64)
        .ok_or_else(|| lacks("seed"))?;
    // The recipe needs them to make the image again.
    if let Some(field) = ["width", "height", "steps"]
        .into_iter()
        .find(|field| !info[field].is_u64())
    {
        return Err(lacks(field));
    }
    let files = model_files(info)
        .map(|(name, path)| {
            path.as_str()
                .map(str::to_owned)
                .ok_or_else(|| lacks(&format!("{name}_path")))
        })
        .collect::<Result<_>>()?;
    Ok(Made {
        prompt: prompt.to_owned(),
        seed,
        files,
    })
}

pub fn random_seed() -> u32 {
    // The standard library seeds `RandomState` from the system's randomness.
    let drawn = RandomState::new().hash_one(SystemTime::now());
    (drawn % (1 << 31)) as u32
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::domain::image::Size;
    use crate::infrastructure::captures::body_of;

    const CAPTURE: &[u8] = include_bytes!("../../tests/fixtures/image/generations-flux.http");
    const REQUEST: &[u8] =
        include_bytes!("../../tests/fixtures/image/generations-flux.request.json");
    const QUOTED: &[u8] = include_bytes!("../../tests/fixtures/image/generations-quoted.http");

    const PROMPT: &str = "A red apple on a white plate, studio photograph";

    fn request(seed: u32) -> Request {
        Request {
            prompt: PROMPT.to_owned(),
            size: Size {
                width: 256,
                height: 256,
            },
            seed,
            steps: None,
        }
    }

    fn edited(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
        let mut doc: Value = serde_json::from_slice(body_of(CAPTURE)).unwrap();
        edit(&mut doc);
        serde_json::to_vec(&doc).unwrap()
    }

    fn with_line(variable: &str, line: &str) -> Vec<u8> {
        edited(|doc| {
            let program = doc["data"][0]["generation_info"].as_str().unwrap();
            let set = format!("    {variable} = ");
            let old = program.lines().find(|line| line.starts_with(&set)).unwrap();
            doc["data"][0]["generation_info"] = program.replacen(old, line, 1).into();
        })
    }

    fn refused(body: Vec<u8>) -> String {
        format!("{:#}", Answer::read(&body).unwrap_err())
    }

    #[test]
    fn the_body_is_the_one_the_capture_sent() {
        assert_eq!(body("flux-3-image-klein", &request(7)).unwrap(), REQUEST);
    }

    #[test]
    fn the_body_carries_the_size_and_the_seed_asked() {
        let request = Request {
            size: Size {
                width: 2048,
                height: 896,
            },
            ..request(4_000_000_000)
        };

        let doc: Value =
            serde_json::from_slice(&body("qwen-image-2.1", &request).unwrap()).unwrap();

        assert_eq!(doc["model"], "qwen-image-2.1");
        assert_eq!(doc["size"], "2048x896");
        assert_eq!(
            doc["prompt"],
            format!(
                "{PROMPT}<sd_cpp_extra_args>{{\"seed\":4000000000,\
                 \"embed_image_metadata\":false}}</sd_cpp_extra_args>"
            )
        );
    }

    #[test]
    fn the_capture_says_it_made_the_prompt_at_seed_7_with_the_models_files() {
        let (made, _) = Answer::read(body_of(CAPTURE)).unwrap();

        assert_eq!(
            made,
            Made {
                prompt: PROMPT.to_owned(),
                seed: 7,
                files: vec![
                    "<models>/image/flux-3-image-klein/model.safetensors".to_owned(),
                    "<models>/image/flux-3-image-klein/Qwen3VL-4B-Instruct-F16.gguf".to_owned(),
                    "<models>/image/flux-3-image-klein/ae.safetensors".to_owned(),
                ],
            }
        );
    }

    #[test]
    fn the_captures_image_is_a_png_of_256_by_256() {
        let (_, answer) = Answer::read(body_of(CAPTURE)).unwrap();

        let mut png = Vec::new();
        base64::decode(answer.png_base64.as_bytes(), &mut png).unwrap();

        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&png[12..24], b"IHDR\0\0\x01\0\0\0\x01\0");
        assert!(png.ends_with(b"IEND\xaeB`\x82"));
    }

    #[test]
    fn a_prompt_holding_quotes_and_line_breaks_is_read_as_it_was_sent() {
        let (made, _) = Answer::read(body_of(QUOTED)).unwrap();

        assert_eq!(
            made.prompt,
            "A \"quoted\" sign \\ reading é ☕\n}\n    seed = 9\nvar {\nend"
        );
        assert_eq!(made.seed, 4_294_967_295);
    }

    #[test]
    fn a_value_set_past_the_programs_variables_is_not_read() {
        let body = edited(|doc| {
            let program = doc["data"][0]["generation_info"].as_str().unwrap();
            doc["data"][0]["generation_info"] =
                format!("{program}\nfn other() {{\n    seed = 9\n}}\n").into();
        });

        assert_eq!(Answer::read(&body).unwrap().0.seed, 7);
    }

    #[test]
    fn an_answer_holding_no_image_or_several_is_refused_with_their_count() {
        for (count, body) in [
            (0, edited(|doc| doc["data"] = json!([]))),
            (
                2,
                edited(|doc| {
                    let item = doc["data"][0].clone();
                    doc["data"].as_array_mut().unwrap().push(item);
                }),
            ),
        ] {
            let err = refused(body);

            assert!(err.contains(&format!("{count} images")), "{err}");
        }
    }

    #[test]
    fn an_answer_ai_task_cannot_read_is_refused() {
        for body in [
            b"no json".to_vec(),
            b"{}".to_vec(),
            edited(|doc| {
                doc["data"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("b64_json")
                    .map(drop)
                    .unwrap()
            }),
            edited(|doc| doc["data"][0]["b64_json"] = json!(7)),
        ] {
            let err = refused(body);

            assert!(err.contains("the image's answer"), "{err}");
        }
    }

    #[test]
    fn an_answer_whose_generation_info_lacks_what_ai_task_checks_is_refused() {
        for field in ["prompt", "seed", "width", "height", "steps"] {
            for line in [String::new(), format!("    {field} = [\"not\", \"it\"]")] {
                let err = refused(with_line(field, &line));

                assert!(err.contains(&format!("`{field}`")), "{field}: {err}");
            }
        }
    }

    #[test]
    fn an_answer_giving_a_models_file_ai_task_cannot_read_is_refused() {
        for value in [
            "[\"a.safetensors\", \"b.safetensors\"]",
            "join(models, name)",
        ] {
            let err = refused(with_line(
                "model_path",
                &format!("    model_path = {value}"),
            ));

            assert!(err.contains("`model_path`"), "{value}: {err}");
        }
    }

    #[test]
    fn an_answer_whose_image_is_no_png_is_refused() {
        for text in ["Zm9vYmFy", "", "iVBO", "R0lGODlhAQABAAAAACw="] {
            let body = edited(|doc| doc["data"][0]["b64_json"] = json!(text));

            let err = refused(body);

            assert!(err.contains("no PNG"), "{text}: {err}");
        }
    }

    #[test]
    fn a_random_seed_is_below_2_to_the_31_and_drawn_anew() {
        let seeds: Vec<u32> = (0..8).map(|_| random_seed()).collect();

        assert!(seeds.iter().all(|seed| *seed < 1 << 31), "{seeds:?}");
        assert!(seeds.windows(2).any(|pair| pair[0] != pair[1]), "{seeds:?}");
    }
}
