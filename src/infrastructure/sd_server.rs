use std::hash::{BuildHasher, RandomState};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::image::{Made, Request, Size};
use crate::infrastructure::base64;

pub const GENERATIONS: &str = "/v1/images/generations";

pub const EDITS: &str = "/v1/images/edits";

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

#[derive(Debug)]
pub struct Body {
    pub route: &'static str,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Serialize)]
struct Generation<'a> {
    model: &'a str,
    prompt: String,
    size: String,
    response_format: &'a str,
}

pub fn body(model: &str, request: &Request) -> Result<Body> {
    let extra = serde_json::to_string(&Extra {
        seed: request.seed,
        embed_image_metadata: false,
        sample_params: request.steps.map(|sample_steps| Steps { sample_steps }),
    })?;
    // A space before the tag would stay in the prompt the model reads.
    let prompt = format!("{}<{TAG}>{extra}</{TAG}>", request.prompt);
    let size = request.size.to_string();
    Ok(match &request.photograph {
        Some(png) => form(
            &[("model", model), ("prompt", &prompt), ("size", &size)],
            png,
        ),
        None => Body {
            route: GENERATIONS,
            content_type: "application/json".to_owned(),
            bytes: serde_json::to_vec(&Generation {
                model,
                prompt,
                size,
                response_format: "b64_json",
            })?,
        },
    })
}

fn form(fields: &[(&str, &str)], png: &[u8]) -> Body {
    let boundary = boundary_absent_from(fields, png);
    let part = format!("--{boundary}\r\nContent-Disposition: form-data; name=");
    let mut bytes = Vec::new();
    for (name, value) in fields {
        bytes.extend(format!("{part}\"{name}\"\r\n\r\n{value}\r\n").bytes());
    }
    let photograph = "\"image[]\"; filename=\"photograph.png\"\r\nContent-Type: image/png\r\n\r\n";
    bytes.extend(format!("{part}{photograph}").bytes());
    bytes.extend(png);
    bytes.extend(format!("\r\n--{boundary}--\r\n").bytes());
    Body {
        route: EDITS,
        content_type: format!("multipart/form-data; boundary={boundary}"),
        bytes,
    }
}

/// One held by a part would end it there, and let an instruction add a field of its own.
fn boundary_absent_from(fields: &[(&str, &str)], png: &[u8]) -> String {
    let mut number = 0;
    loop {
        let boundary = format!("ai-task-{number}");
        let in_png = png
            .windows(boundary.len())
            .any(|window| window == boundary.as_bytes());
        if !in_png && !fields.iter().any(|(_, value)| value.contains(&boundary)) {
            return boundary;
        }
        number += 1;
    }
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
        let made = made(&info, references(&item.generation_info))?;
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

/// Its main function takes one argument for each image it read. A line break in the prompt is written
/// `\n`: no line of the program begins within it.
fn references(program: &str) -> usize {
    program
        .lines()
        .find_map(|line| line.strip_prefix("fn main(")?.split_once(')'))
        .map_or(0, |(arguments, _)| arguments.split_terminator(',').count())
}

pub fn model_files(info: &Value) -> impl Iterator<Item = (&str, &Value)> {
    info.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, path)| Some((name.strip_suffix("_path")?, path)))
}

fn made(info: &Value, references: usize) -> Result<Made> {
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
    let number = |field: &str| {
        let number = info[field].as_u64().and_then(|value| value.try_into().ok());
        number.ok_or_else(|| lacks(field))
    };
    let size = Size {
        width: number("width")?,
        height: number("height")?,
    };
    // The recipe needs them to make the image again.
    number("steps")?;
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
        size,
        references,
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
    use crate::infrastructure::captures::body_of;

    const CAPTURE: &[u8] = include_bytes!("../../tests/fixtures/image/generations-flux.http");
    const REQUEST: &[u8] =
        include_bytes!("../../tests/fixtures/image/generations-flux.request.json");
    const QUOTED: &[u8] = include_bytes!("../../tests/fixtures/image/generations-quoted.http");

    const EDIT_FLUX: &[u8] = include_bytes!("../../tests/fixtures/image/edits-flux.http");
    const EDIT_QWEN: &[u8] = include_bytes!("../../tests/fixtures/image/edits-qwen.http");
    const EDIT_UNREAD: &[u8] = include_bytes!("../../tests/fixtures/image/edits-unread.http");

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
            photograph: None,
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
        let body = body("flux-3-image-klein", &request(7)).unwrap();

        assert_eq!(body.route, "/v1/images/generations");
        assert_eq!(body.content_type, "application/json");
        assert_eq!(body.bytes, REQUEST);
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
            serde_json::from_slice(&body("qwen-image-2.1", &request).unwrap().bytes).unwrap();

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
                size: request(7).size,
                references: 0,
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

    fn edit_with(instruction: &str, png: &[u8]) -> Request {
        Request {
            prompt: instruction.to_owned(),
            photograph: Some(png.to_vec()),
            ..request(7)
        }
    }

    #[test]
    fn an_edits_body_is_a_form_of_the_model_the_instruction_the_size_and_the_photograph() {
        let body = body("qwen", &edit_with("Make it night.", b"\x89PNG\r\n\0\xff")).unwrap();

        assert_eq!(body.route, "/v1/images/edits");
        assert_eq!(body.content_type, "multipart/form-data; boundary=ai-task-0");
        let expected = b"--ai-task-0\r\n\
            Content-Disposition: form-data; name=\"model\"\r\n\r\n\
            qwen\r\n\
            --ai-task-0\r\n\
            Content-Disposition: form-data; name=\"prompt\"\r\n\r\n\
            Make it night.<sd_cpp_extra_args>{\"seed\":7,\"embed_image_metadata\":false}</sd_cpp_extra_args>\r\n\
            --ai-task-0\r\n\
            Content-Disposition: form-data; name=\"size\"\r\n\r\n\
            256x256\r\n\
            --ai-task-0\r\n\
            Content-Disposition: form-data; name=\"image[]\"; filename=\"photograph.png\"\r\n\
            Content-Type: image/png\r\n\r\n\
            \x89PNG\r\n\0\xff\r\n\
            --ai-task-0--\r\n";
        assert_eq!(
            body.bytes,
            expected,
            "{}",
            String::from_utf8_lossy(&body.bytes)
        );
    }

    #[test]
    fn a_form_is_never_cut_by_what_its_instruction_or_its_photograph_holds() {
        for (instruction, png, boundary) in [
            ("--ai-task-0\r\nname=\"mask\"", &b"\x89PNG"[..], "ai-task-1"),
            ("Make it night.", b"\x89PNG--ai-task-0--", "ai-task-1"),
            ("ai-task-0", b"\x89PNG ai-task-1", "ai-task-2"),
        ] {
            let body = body("qwen", &edit_with(instruction, png)).unwrap();

            assert!(
                body.content_type.ends_with(&format!("boundary={boundary}")),
                "{instruction}: {}",
                body.content_type
            );
        }
    }

    #[test]
    fn the_captures_of_an_edit_say_they_read_one_image_and_the_size_they_made() {
        for capture in [EDIT_FLUX, EDIT_QWEN] {
            let (made, _) = Answer::read(body_of(capture)).unwrap();

            assert_eq!(made.references, 1);
            assert_eq!(made.size.to_string(), "128x96");
            assert_eq!(made.files.len(), 3, "{:?}", made.files);
        }
    }

    #[test]
    fn the_capture_of_an_image_the_server_could_not_read_says_it_read_none() {
        assert_eq!(Answer::read(body_of(EDIT_UNREAD)).unwrap().0.references, 0);
    }

    #[test]
    fn a_program_that_read_several_images_gives_their_count_whatever_its_prompt_says() {
        let body = edited(|doc| {
            let program = doc["data"][0]["generation_info"].as_str().unwrap();
            doc["data"][0]["generation_info"] = program
                .replacen("fn main()", "fn main(reference_0, reference_1)", 1)
                .into();
        });
        assert_eq!(Answer::read(&body).unwrap().0.references, 2);

        let body = with_line("prompt", "    prompt = \"\\nfn main(reference_0) {\"");
        assert_eq!(Answer::read(&body).unwrap().0.references, 0);
    }

    #[test]
    fn a_random_seed_is_below_2_to_the_31_and_drawn_anew() {
        let seeds: Vec<u32> = (0..8).map(|_| random_seed()).collect();

        assert!(seeds.iter().all(|seed| *seed < 1 << 31), "{seeds:?}");
        assert!(seeds.windows(2).any(|pair| pair[0] != pair[1]), "{seeds:?}");
    }
}
