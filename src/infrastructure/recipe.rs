use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::domain::image::{Request, Size};
use crate::infrastructure::sd_server::{EDITS, GENERATIONS, model_files};

/// A photograph an edit is made of, told without its folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Original {
    pub name: String,
    pub crc32: String,
}

impl Original {
    pub fn of(path: &Path, bytes: &[u8]) -> Original {
        Original {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            crc32: format!("{:08x}", crc32fast::hash(bytes)),
        }
    }
}

/// The prompt a caller gave, before a language model put it in the form the image model takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewrite {
    pub prompt: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    pub model: String,
    pub request: Request,
    pub original: Option<Original>,
    pub rewrite: Option<Rewrite>,
}

/// `route` is the one the command asks: a recipe made on another is another command's.
pub fn read(text: &[u8], route: &str) -> Result<Replay> {
    // serde's own error quotes what the recipe holds, its prompt included.
    let recipe: RecipeIn = serde_json::from_slice(text).map_err(|err| {
        anyhow!(
            "it is no recipe ai-task can read: see line {}, column {}",
            err.line(),
            err.column()
        )
    })?;
    if recipe.route != route {
        bail!(
            "the recipe was made on {}, where this command makes again what {route} made: \
             `ai-task image generate` does it for {GENERATIONS}, `ai-task image edit` for {EDITS}",
            recipe.route
        );
    }
    let info = recipe.generation_info;
    let size = Size::new(info.width, info.height)
        .map_err(|err| anyhow!("the recipe's size is refused: {err}"))?;
    Ok(Replay {
        original: recipe.photograph,
        rewrite: recipe.rewrite,
        model: recipe.model,
        request: Request {
            prompt: info.prompt,
            size,
            seed: info.seed,
            steps: Some(info.sample_params.sample_steps),
            photograph: None,
        },
    })
}

/// The rest of a recipe is for the people who read it.
#[derive(Deserialize)]
struct RecipeIn {
    model: String,
    route: String,
    photograph: Option<Original>,
    rewrite: Option<Rewrite>,
    generation_info: InfoIn,
}

#[derive(Deserialize)]
struct InfoIn {
    prompt: String,
    seed: u32,
    width: u32,
    height: u32,
    sample_params: SampleParams,
}

#[derive(Deserialize)]
struct SampleParams {
    sample_steps: u32,
}

#[derive(Serialize)]
struct Recipe<'a> {
    model: &'a str,
    build: Option<&'a str>,
    route: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    photograph: Option<&'a Original>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rewrite: Option<&'a Rewrite>,
    generation_info: Value,
}

pub fn to_json(
    model: &str,
    build: Option<&str>,
    info: &Value,
    original: Option<&Original>,
    rewrite: Option<&Rewrite>,
) -> Result<Vec<u8>> {
    // Without their folders, which are this machine's.
    let models: Value = model_files(info)
        .map(|(name, path)| (name, path.as_str().and_then(|path| path.rsplit('/').next())))
        .collect();
    let recipe = Recipe {
        model,
        build,
        route: match original {
            Some(_) => EDITS,
            None => GENERATIONS,
        },
        photograph: original,
        rewrite,
        generation_info: json!({
            "prompt": info["prompt"],
            "negative_prompt": info["negative_prompt"],
            "seed": info["seed"],
            "width": info["width"],
            "height": info["height"],
            "sample_params": {
                "sample_method": info["method"],
                "scheduler": info["scheduler"],
                "sample_steps": info["steps"],
                "eta": info["eta"],
                "guidance": {"txt_cfg": info["cfg_scale"]},
            },
            "models": models,
        }),
    };
    let mut text = serde_json::to_vec_pretty(&recipe)?;
    text.push(b'\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::captures::body_of;
    use crate::infrastructure::sd_server::{Answer, body};

    const CAPTURE: &[u8] = include_bytes!("../../tests/fixtures/image/generations-flux.http");
    const REPLAY_REQUEST: &[u8] =
        include_bytes!("../../tests/fixtures/image/replay-flux.request.json");

    const EDIT: &[u8] = include_bytes!("../../tests/fixtures/image/edits-flux.http");

    const PROMPT: &str = "A red apple on a white plate, studio photograph";

    fn captured_recipe() -> Vec<u8> {
        let (_, answer) = Answer::read(body_of(CAPTURE)).unwrap();
        to_json(
            "flux-3-image-klein",
            Some("master-1307-0a45f1e"),
            &answer.info,
            None,
            None,
        )
        .unwrap()
    }

    fn original() -> Original {
        Original::of(Path::new("/home/someone/bench.jpg"), b"123456789")
    }

    fn captured_edit() -> Vec<u8> {
        let (_, answer) = Answer::read(body_of(EDIT)).unwrap();
        to_json(
            "flux-3-image-klein",
            None,
            &answer.info,
            Some(&original()),
            None,
        )
        .unwrap()
    }

    fn recipe_with(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
        let mut doc: Value = serde_json::from_slice(&captured_recipe()).unwrap();
        edit(&mut doc);
        serde_json::to_vec(&doc).unwrap()
    }

    #[test]
    fn a_recipe_written_gives_the_model_and_the_request_that_make_the_image_again() {
        let replay = read(&captured_recipe(), GENERATIONS).unwrap();

        assert_eq!(
            replay,
            Replay {
                model: "flux-3-image-klein".to_owned(),
                request: Request {
                    prompt: PROMPT.to_owned(),
                    size: Size {
                        width: 256,
                        height: 256,
                    },
                    seed: 7,
                    steps: Some(16),
                    photograph: None,
                },
                original: None,
                rewrite: None,
            }
        );
    }

    #[test]
    fn a_replays_body_is_the_one_the_capture_sent_the_steps_after_the_seed() {
        let replay = read(&captured_recipe(), GENERATIONS).unwrap();

        assert_eq!(
            body(&replay.model, &replay.request).unwrap().bytes,
            REPLAY_REQUEST
        );
    }

    #[test]
    fn a_recipe_ai_task_cannot_read_is_refused() {
        let without = |field: &'static str| {
            recipe_with(move |doc| {
                drop(
                    doc["generation_info"]
                        .as_object_mut()
                        .unwrap()
                        .remove(field),
                )
            })
        };
        for (text, told) in [
            (b"no json".to_vec(), "line 1"),
            (b"{}".to_vec(), "line 1"),
            (
                recipe_with(|doc| drop(doc.as_object_mut().unwrap().remove("model"))),
                "line 1",
            ),
            (without("prompt"), "line 1"),
            (without("width"), "line 1"),
            (without("sample_params"), "line 1"),
            (without("seed"), "line 1"),
            (
                recipe_with(|doc| doc["generation_info"]["seed"] = json!("7")),
                "line 1",
            ),
            (
                recipe_with(|doc| doc["generation_info"]["seed"] = json!(4_294_967_296_u64)),
                "line 1",
            ),
            (
                recipe_with(|doc| doc["generation_info"]["seed"] = json!(-1)),
                "line 1",
            ),
            (
                recipe_with(|doc| doc["generation_info"]["width"] = json!(0)),
                "size",
            ),
            (
                recipe_with(|doc| doc["generation_info"]["width"] = json!(260)),
                "multiple of 16",
            ),
            (
                recipe_with(|doc| doc["route"] = json!("/sdapi/v1/txt2img")),
                "/sdapi/v1/txt2img",
            ),
        ] {
            let err = format!("{:#}", read(&text, GENERATIONS).unwrap_err());

            assert!(err.contains(told), "{told}: {err}");
        }
    }

    #[test]
    fn a_recipe_ai_task_cannot_read_is_told_without_its_prompt() {
        let misplaced = recipe_with(|doc| doc["generation_info"] = json!(PROMPT));

        let err = format!("{:#}", read(&misplaced, GENERATIONS).unwrap_err());

        assert!(!err.contains(PROMPT), "{err}");
    }

    #[test]
    fn the_recipe_holds_the_model_the_build_the_route_and_what_was_made_in_order() {
        let recipe = String::from_utf8(captured_recipe()).unwrap();

        assert!(
            recipe.starts_with(
                "{\n  \"model\": \"flux-3-image-klein\",\n  \"build\": \"master-1307-0a45f1e\",\n  \
                 \"route\": \"/v1/images/generations\",\n  \"generation_info\": {\n    \""
            ) && recipe.ends_with("}\n"),
            "{recipe}"
        );
    }

    #[test]
    fn the_recipe_names_the_models_files_without_their_folder() {
        let doc: Value = serde_json::from_slice(&captured_recipe()).unwrap();

        assert_eq!(
            doc["generation_info"],
            json!({
                "prompt": PROMPT,
                "negative_prompt": "",
                "seed": 7,
                "width": 256,
                "height": 256,
                "sample_params": {
                    "sample_method": "euler",
                    "scheduler": "discrete",
                    "sample_steps": 16,
                    "eta": 0.0,
                    "guidance": {"txt_cfg": 1.0},
                },
                "models": {
                    "model": "model.safetensors",
                    "text": "Qwen3VL-4B-Instruct-F16.gguf",
                    "vae": "ae.safetensors",
                },
            })
        );
    }

    #[test]
    fn an_edits_recipe_names_its_route_and_its_photograph_without_its_folder() {
        let doc: Value = serde_json::from_slice(&captured_edit()).unwrap();

        assert_eq!(doc["route"], "/v1/images/edits");
        // The check value of CRC-32, that of the digits 1 to 9.
        assert_eq!(
            doc["photograph"],
            json!({"name": "bench.jpg", "crc32": "cbf43926"})
        );
    }

    #[test]
    fn an_images_recipe_names_no_photograph() {
        let doc: Value = serde_json::from_slice(&captured_recipe()).unwrap();

        assert_eq!(doc.get("photograph"), None);
    }

    #[test]
    fn an_edits_recipe_gives_back_its_request_and_its_photograph() {
        let replay = read(&captured_edit(), EDITS).unwrap();

        assert_eq!(replay.original, Some(original()));
        assert_eq!(replay.request.size.to_string(), "128x96");
        assert_eq!(replay.request.steps, Some(16));
    }

    #[test]
    fn a_recipe_is_refused_by_the_command_of_the_other_route_with_both_named() {
        for (recipe, route) in [(captured_edit(), GENERATIONS), (captured_recipe(), EDITS)] {
            let err = format!("{:#}", read(&recipe, route).unwrap_err());

            assert!(err.contains(GENERATIONS), "{err}");
            assert!(err.contains(EDITS), "{err}");
        }
    }

    #[test]
    fn a_recipe_without_a_build_says_null() {
        let recipe = to_json("flux", None, &json!({}), None, None).unwrap();
        let doc: Value = serde_json::from_slice(&recipe).unwrap();

        assert_eq!(doc["build"], Value::Null);
    }
}
