use std::collections::BTreeSet;

use anyhow::{Result, bail};

use crate::domain::embedding::Profile;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub capabilities: BTreeSet<String>,
    /// As the gateway tells it, such as `loaded`; a model a peer serves has none.
    pub status: Option<String>,
    /// In tokens.
    pub window: Option<u64>,
    pub embedding: Option<Profile>,
}

impl Model {
    /// A peer's model takes no place on this machine.
    pub fn runs_here(&self) -> bool {
        self.status.is_some()
    }

    /// Loading it unloads another: the gateway keeps an embedding's beside the others.
    pub fn takes_the_place(&self) -> bool {
        self.runs_here() && self.embedding.is_none()
    }

    pub fn unloaded(&self) -> bool {
        self.status.as_deref() == Some("unloaded")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub prompt: u64,
    pub completion: u64,
}

pub fn choose<'a>(
    task: &str,
    capabilities: &[&str],
    setting: Option<&str>,
    serves: &'a [Model],
) -> Result<&'a Model> {
    if serves.is_empty() {
        bail!("the gateway serves no model at all, so the {task} task has none to run on");
    }
    if let Some(setting) = setting {
        return match serves.iter().find(|model| model.id == setting) {
            Some(model) => Ok(model),
            None => bail!(
                "the gateway serves no model `{setting}`, which the {task} task's setting names; \
                 it serves {}",
                names(serves.iter())
            ),
        };
    }
    let candidates: Vec<&Model> = serves
        .iter()
        .filter(|model| {
            capabilities
                .iter()
                .all(|capability| model.capabilities.contains(*capability))
        })
        .collect();
    let needed = format!("`{}`", capabilities.join("` and `"));
    match candidates.as_slice() {
        [model] => Ok(model),
        [] => bail!(
            "no model the gateway serves declares {needed}, which the {task} task needs: \
             set `models.{task}` in the configuration to the one it runs on, among {}",
            names(serves.iter())
        ),
        several => bail!(
            "{} models declare {needed}, which the {task} task needs: {}; set \
             `models.{task}` in the configuration to the one it runs on",
            several.len(),
            names(several.iter().copied())
        ),
    }
}

pub fn still_served<'a>(model: &str, serves: &'a [Model]) -> Result<&'a Model> {
    match serves.iter().find(|served| served.id == model) {
        Some(served) => Ok(served),
        None => bail!(
            "the gateway no longer serves model `{model}`, which the recipe names, and an image is \
             made again on the model that made it alone; it serves {}",
            names(serves.iter())
        ),
    }
}

pub fn check_answering_model(asked: &str, named: &str) -> Result<()> {
    if named != asked {
        bail!(
            "the gateway answered from model `{named}` where `{asked}` was asked: ai-task keeps no \
             answer from another model, and the gateway's configuration may route `{asked}` to a \
             backend that names itself otherwise"
        );
    }
    Ok(())
}

fn names<'a>(models: impl Iterator<Item = &'a Model>) -> String {
    models
        .map(|model| format!("`{}`", model.id))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, capabilities: &[&str]) -> Model {
        Model {
            id: id.to_owned(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            ..Model::default()
        }
    }

    #[test]
    fn a_model_takes_the_place_unless_a_peer_serves_it_or_it_stays_beside_the_others() {
        let here = Model {
            status: Some("unloaded".to_owned()),
            ..model("flux", &[])
        };
        let forms = crate::domain::embedding::Forms {
            document: String::new(),
            query: String::new(),
        };
        let embeds = Model {
            embedding: Some(Profile {
                window: 8_192,
                dimension: 768,
                normalized: true,
                forms,
                identity: "a build".to_owned(),
            }),
            ..here.clone()
        };

        assert!(here.takes_the_place());
        assert!(!embeds.takes_the_place());
        assert!(!model("a peer's", &[]).takes_the_place());
    }

    fn id_of(chosen: Result<&Model>) -> Option<&str> {
        chosen.ok().map(|model| model.id.as_str())
    }

    fn served() -> Vec<Model> {
        vec![
            model("chat", &["function_calling", "vision"]),
            model("flux", &["image_generation", "image_to_image", "vision"]),
            model("whisper", &["audio_transcriptions"]),
            model("tts", &["audio_speech"]),
            model("tts-q8", &["audio_speech"]),
        ]
    }

    fn err(setting: Option<&str>, capability: &str, serves: &[Model]) -> String {
        format!(
            "{:#}",
            choose("image", &[capability], setting, serves).unwrap_err()
        )
    }

    #[test]
    fn the_model_the_setting_names_is_chosen() {
        let serves = served();

        assert_eq!(
            id_of(choose(
                "image",
                &["image_generation"],
                Some("flux"),
                &serves
            )),
            Some("flux")
        );
    }

    #[test]
    fn the_setting_is_kept_whatever_capabilities_its_model_declares() {
        let serves = served();

        assert_eq!(
            id_of(choose(
                "image",
                &["image_generation"],
                Some("chat"),
                &serves
            )),
            Some("chat")
        );
    }

    #[test]
    fn a_setting_the_gateway_does_not_serve_is_refused_with_the_models_it_serves() {
        let err = err(Some("sdxl"), "image_generation", &served());

        assert!(err.contains("`sdxl`"), "{err}");
        for id in ["chat", "flux", "whisper", "tts", "tts-q8"] {
            assert!(err.contains(&format!("`{id}`")), "{id}: {err}");
        }
    }

    #[test]
    fn without_a_setting_the_one_model_declaring_the_capability_is_chosen() {
        let serves = served();

        assert_eq!(
            id_of(choose("image", &["image_generation"], None, &serves)),
            Some("flux")
        );
        assert_eq!(
            id_of(choose("image", &["audio_transcriptions"], None, &serves)),
            Some("whisper")
        );
    }

    #[test]
    fn without_a_setting_no_model_declaring_the_capability_is_refused_with_the_setting_to_add() {
        let err = err(None, "video_generation", &served());

        assert!(err.contains("`video_generation`"), "{err}");
        assert!(err.contains("`models.image`"), "{err}");
        for id in ["chat", "flux", "whisper", "tts", "tts-q8"] {
            assert!(err.contains(&format!("`{id}`")), "{id}: {err}");
        }
    }

    #[test]
    fn without_a_setting_several_models_declaring_the_capability_are_refused_with_each_named() {
        let err = err(None, "audio_speech", &served());

        assert!(err.contains("`audio_speech`"), "{err}");
        assert!(err.contains("`models.image`"), "{err}");
        assert!(err.contains("`tts`") && err.contains("`tts-q8`"), "{err}");
        for id in ["chat", "flux", "whisper"] {
            assert!(!err.contains(&format!("`{id}`")), "{id}: {err}");
        }
    }

    #[test]
    fn a_task_that_needs_two_capabilities_runs_on_the_one_model_declaring_both() {
        let mut serves = served();
        serves.push(model("text-alone", &["function_calling"]));
        let needs = ["function_calling", "vision"];

        assert_eq!(id_of(choose("text", &needs, None, &serves)), Some("chat"));

        serves.push(model("chat-2", &needs));
        let err = format!("{:#}", choose("text", &needs, None, &serves).unwrap_err());
        assert!(
            err.contains("2 models declare `function_calling` and `vision`"),
            "{err}"
        );
        assert!(
            !err.contains("`text-alone`") && !err.contains("`flux`"),
            "{err}"
        );
    }

    #[test]
    fn a_model_is_unloaded_only_when_the_gateway_says_so() {
        for (status, unloaded) in [
            (Some("unloaded"), true),
            (Some("loaded"), false),
            (None, false),
        ] {
            let model = Model {
                status: status.map(str::to_owned),
                ..Model::default()
            };

            assert_eq!(model.unloaded(), unloaded, "{status:?}");
            assert_eq!(model.runs_here(), status.is_some(), "{status:?}");
        }
    }

    #[test]
    fn an_answer_naming_the_model_asked_is_kept() {
        assert!(check_answering_model("qwen3.8-27b", "qwen3.8-27b").is_ok());
    }

    #[test]
    fn an_answer_naming_another_model_is_refused_with_both_named() {
        let err = format!(
            "{:#}",
            check_answering_model("qwen3.8-27b", "qwen3.6-35b-a3b").unwrap_err()
        );

        assert!(err.contains("`qwen3.8-27b`"), "{err}");
        assert!(err.contains("`qwen3.6-35b-a3b`"), "{err}");
    }

    #[test]
    fn the_model_a_recipe_names_is_kept_when_the_gateway_serves_it() {
        assert_eq!(id_of(still_served("flux", &served())), Some("flux"));
    }

    #[test]
    fn a_model_a_recipe_names_that_the_gateway_no_longer_serves_is_refused_with_those_it_does() {
        let err = format!("{:#}", still_served("sdxl", &served()).unwrap_err());

        assert!(err.contains("no longer serves model `sdxl`"), "{err}");
        assert!(err.contains("recipe"), "{err}");
        assert!(!err.contains("  "), "{err}");
        for id in ["chat", "flux", "whisper"] {
            assert!(err.contains(&format!("`{id}`")), "{id}: {err}");
        }
    }

    #[test]
    fn a_gateway_serving_no_model_is_refused_as_such() {
        for setting in [None, Some("flux")] {
            let err = err(setting, "image_generation", &[]);

            assert!(err.contains("serves no model at all"), "{setting:?}: {err}");
        }
    }
}
