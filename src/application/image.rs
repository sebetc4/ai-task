use anyhow::{Result, bail};

use crate::application::{Reached, Turns};
use crate::domain::gateway::{Running, would_load};
use crate::domain::image::{Made, Request, Task, check_made, command_line_of, server_build};
use crate::domain::model::{Model, choose, still_served};

pub trait ImageGateway {
    type Answer;

    fn models(&self) -> Result<Vec<Model>>;

    fn running(&self) -> Result<Vec<Running>>;

    fn generate(&self, model: &str, request: &Request) -> Result<(Made, Self::Answer)>;
}

#[derive(Debug)]
pub struct Generated<A> {
    pub model: String,
    pub swap: bool,
    pub build: Option<String>,
    pub answer: A,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    Setting(Option<&'a str>),
    Recipe(&'a str),
}

pub fn picked(gateway: &impl ImageGateway, pick: Pick<'_>, task: &Task) -> Result<Model> {
    let models = gateway.models()?;
    let model = match pick {
        Pick::Setting(setting) => choose(task.name, &[task.capability], setting, &models)?,
        Pick::Recipe(model) => still_served(model, &models)?,
    };
    Ok(model.clone())
}

pub fn generate<G: ImageGateway>(
    gateway: &G,
    turns: &impl Turns,
    model: &Model,
    request: &Request,
    reached: &mut Reached,
) -> Result<Generated<G::Answer>> {
    reached.model = Some(model.id.clone());
    let (_turn, waited) = turns.wait(model)?;
    reached.waited += waited;
    let model = model.id.clone();
    // The gateway may have restarted during the wait, with another configuration.
    if request.photograph.is_some()
        && !gateway
            .models()?
            .iter()
            .any(|served| served.id == model && served.runs_here())
    {
        bail!(
            "model `{model}` does not run on this machine: a peer of the gateway's serves it from \
             another machine, or nothing does, and a photograph never leaves this one; name a model \
             that `ai-task models` lists as loaded or unloaded"
        );
    }
    let before = gateway.running()?;
    let swap = would_load(&before, &model);
    reached.swap = Some(swap);
    let (made, answer) = gateway.generate(&model, request)?;
    // The image is made: a `/running` that fails now, the run's budget spent among other causes,
    // leaves it checked on the one before.
    let after = gateway.running();
    let Some(cmd) = command_line_of(&model, after.as_deref().unwrap_or_default(), &before) else {
        if let Err(err) = after {
            return Err(err.context(format!(
                "the image of model `{model}` was made, but `/running`, which gives the files its \
                 answer is checked against, failed after it: ai-task keeps no image unchecked"
            )));
        }
        bail!(
            "model `{model}` ran neither before nor after its image in `/running`, which gives the \
             files its answer is checked against: another client swapped it out meanwhile; run \
             the command again"
        );
    };
    check_made(&made, request, cmd)?;
    Ok(Generated {
        build: server_build(cmd),
        model,
        swap,
        answer,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::time::Duration;

    use anyhow::anyhow;

    use super::*;
    use crate::application::tests::{AT_ONCE, After, Never, WAITED};
    use crate::domain::image::Size;

    const PROMPT: &str = "A red apple on a white plate, studio photograph";
    const CMD: &str = "<builds>/stable-diffusion.cpp/master-1098-b521db4/sd-server\n\
        --diffusion-model <models>/image/flux/model.safetensors\n\
        --vae <models>/image/flux/ae.safetensors\n";

    struct Fake {
        models: RefCell<Vec<Model>>,
        running: RefCell<VecDeque<Result<Vec<Running>>>>,
        made: Result<Made>,
        asked: RefCell<Vec<String>>,
    }

    impl ImageGateway for Fake {
        type Answer = &'static str;

        fn models(&self) -> Result<Vec<Model>> {
            self.asked.borrow_mut().push("models".to_owned());
            Ok(self.models.borrow().clone())
        }

        fn running(&self) -> Result<Vec<Running>> {
            self.asked.borrow_mut().push("running".to_owned());
            self.running.borrow_mut().pop_front().unwrap()
        }

        fn generate(&self, model: &str, request: &Request) -> Result<(Made, &'static str)> {
            self.asked
                .borrow_mut()
                .push(format!("generate {model} seed {}", request.seed));
            match &self.made {
                Ok(made) => Ok((made.clone(), "the answer")),
                Err(err) => Err(anyhow!("{err:#}")),
            }
        }
    }

    fn model(id: &str, capabilities: &[&str]) -> Model {
        Model {
            id: id.to_owned(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            ..Model::default()
        }
    }

    fn run(model: &str, state: &str, cmd: &str) -> Running {
        Running {
            model: model.to_owned(),
            state: state.to_owned(),
            command_line: cmd.to_owned(),
            proxy: String::new(),
        }
    }

    fn made() -> Made {
        Made {
            prompt: PROMPT.to_owned(),
            seed: 7,
            files: vec![
                "<models>/image/flux/model.safetensors".to_owned(),
                "<models>/image/flux/ae.safetensors".to_owned(),
            ],
            size: request().size,
            references: 0,
        }
    }

    fn fake(before: Vec<Running>, after: Vec<Running>, made: Result<Made>) -> Fake {
        Fake {
            models: RefCell::new(vec![
                model("chat", &["function_calling"]),
                model("flux", &["image_generation", "vision"]),
            ]),
            running: RefCell::new(VecDeque::from([Ok(before), Ok(after)])),
            made,
            asked: RefCell::new(Vec::new()),
        }
    }

    fn request() -> Request {
        Request {
            prompt: PROMPT.to_owned(),
            size: Size {
                width: 256,
                height: 256,
            },
            seed: 7,
            steps: None,
            photograph: None,
        }
    }

    fn generate(
        fake: &Fake,
        turns: &impl Turns,
        pick: Pick<'_>,
        request: &Request,
        reached: &mut Reached,
    ) -> Result<Generated<&'static str>> {
        let model = super::picked(fake, pick, request.task())?;
        super::generate(fake, turns, &model, request, reached)
    }

    fn generated(fake: &Fake, setting: Option<&str>) -> (Result<Generated<&'static str>>, Reached) {
        picked(fake, Pick::Setting(setting))
    }

    fn picked(fake: &Fake, pick: Pick<'_>) -> (Result<Generated<&'static str>>, Reached) {
        let mut reached = Reached::default();
        let result = generate(fake, &AT_ONCE, pick, &request(), &mut reached);
        (result, reached)
    }

    #[test]
    fn an_image_made_again_is_asked_of_the_model_its_recipe_names() {
        let fake = fake(vec![], vec![run("flux", "ready", CMD)], Ok(made()));

        let (result, reached) = picked(&fake, Pick::Recipe("flux"));

        assert_eq!(result.unwrap().model, "flux");
        assert_eq!(reached.model.as_deref(), Some("flux"));
        assert_eq!(fake.asked.borrow()[2], "generate flux seed 7");
    }

    #[test]
    fn a_recipes_model_the_gateway_no_longer_serves_is_refused_and_nothing_more_asked() {
        let fake = fake(vec![], vec![], Ok(made()));

        let (result, reached) = picked(&fake, Pick::Recipe("sdxl"));

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("no longer serves model `sdxl`"), "{err}");
        assert_eq!(reached, Reached::default());
        assert_eq!(*fake.asked.borrow(), ["models"]);
    }

    #[test]
    fn an_image_is_asked_of_the_model_declaring_the_capability_and_kept_once_checked() {
        let fake = fake(vec![], vec![run("flux", "ready", CMD)], Ok(made()));

        let (result, reached) = generated(&fake, None);

        let generated = result.unwrap();
        assert_eq!(generated.model, "flux");
        assert!(generated.swap);
        assert_eq!(generated.build.as_deref(), Some("master-1098-b521db4"));
        assert_eq!(generated.answer, "the answer");
        assert_eq!(
            reached,
            Reached {
                model: Some("flux".to_owned()),
                swap: Some(true),
                tokens: None,
                waited: Duration::ZERO,
            }
        );
        assert_eq!(
            *fake.asked.borrow(),
            ["models", "running", "generate flux seed 7", "running"]
        );
    }

    fn edit() -> Request {
        Request {
            photograph: Some(b"\x89PNG".to_vec()),
            ..request()
        }
    }

    #[test]
    fn an_edit_is_asked_of_the_model_declaring_that_it_takes_an_image() {
        let edited = Made {
            references: 1,
            ..made()
        };
        let editor = Model {
            status: Some("unloaded".to_owned()),
            ..model("editor", &["image_generation", "image_to_image"])
        };
        let fake = fake(vec![], vec![run("editor", "ready", CMD)], Ok(edited));
        fake.models.borrow_mut().push(editor);

        let pick = Pick::Setting(None);
        let result = generate(&fake, &AT_ONCE, pick, &edit(), &mut Reached::default());

        assert_eq!(result.unwrap().model, "editor");
    }

    #[test]
    fn a_photograph_is_never_sent_to_a_model_a_peer_serves() {
        for pick in [Pick::Setting(Some("flux")), Pick::Recipe("flux")] {
            let fake = fake(vec![], vec![], Ok(made()));

            let result = generate(&fake, &AT_ONCE, pick, &edit(), &mut Reached::default());

            let err = format!("{:#}", result.unwrap_err());
            assert!(err.contains("`flux`"), "{err}");
            assert!(err.contains("another machine"), "{err}");
            assert_eq!(*fake.asked.borrow(), ["models", "models"]);
        }
    }

    /// The gateway restarts during the wait, and a peer then serves its models.
    struct TakenByAPeer<'a>(&'a Fake);

    impl Turns for TakenByAPeer<'_> {
        type Turn = ();

        fn wait(&self, _model: &Model) -> Result<((), Duration)> {
            for model in self.0.models.borrow_mut().iter_mut() {
                model.status = None;
            }
            Ok(((), WAITED))
        }
    }

    #[test]
    fn a_photograph_is_not_sent_to_a_model_a_peer_took_during_the_wait() {
        let fake = fake(vec![], vec![], Ok(made()));
        fake.models.borrow_mut()[1].status = Some("loaded".to_owned());
        let pick = Pick::Setting(Some("flux"));

        let result = generate(
            &fake,
            &TakenByAPeer(&fake),
            pick,
            &edit(),
            &mut Reached::default(),
        );

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("another machine"), "{err}");
        assert_eq!(*fake.asked.borrow(), ["models", "models"]);
    }

    #[test]
    fn an_image_waits_for_its_turn_before_the_loaded_models_are_asked_and_tells_how_long() {
        let fake = fake(vec![], vec![run("flux", "ready", CMD)], Ok(made()));
        let pick = Pick::Setting(None);
        let mut reached = Reached::default();

        let refused = generate(&fake, &Never, pick, &request(), &mut reached);

        assert_eq!(refused.unwrap_err().to_string(), "no turn on flux");
        assert_eq!(reached.model.as_deref(), Some("flux"));
        assert_eq!(*fake.asked.borrow(), ["models"]);
        generate(&fake, &After(WAITED), pick, &request(), &mut reached).unwrap();
        assert_eq!(reached.waited, WAITED);
    }

    #[test]
    fn the_model_ready_before_the_request_is_no_swap() {
        let ready = vec![run("flux", "ready", CMD)];
        let fake = fake(ready.clone(), ready, Ok(made()));

        let (result, reached) = generated(&fake, None);

        assert!(!result.unwrap().swap);
        assert_eq!(reached.swap, Some(false));
    }

    #[test]
    fn the_model_the_setting_names_is_asked() {
        let fake = fake(vec![], vec![run("chat", "ready", CMD)], Ok(made()));

        let (result, _) = generated(&fake, Some("chat"));

        assert_eq!(result.unwrap().model, "chat");
        assert_eq!(fake.asked.borrow()[2], "generate chat seed 7");
    }

    #[test]
    fn a_model_that_cannot_be_chosen_asks_nothing_more_and_reaches_no_model() {
        let fake = fake(vec![], vec![], Ok(made()));

        let (result, reached) = generated(&fake, Some("sdxl"));

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("`sdxl`"), "{err}");
        assert_eq!(reached, Reached::default());
        assert_eq!(*fake.asked.borrow(), ["models"]);
    }

    #[test]
    fn an_answer_that_fails_its_check_is_refused_with_the_model_and_the_swap_reached() {
        let other = Made { seed: 8, ..made() };
        let fake = fake(vec![], vec![run("flux", "ready", CMD)], Ok(other));

        let (result, reached) = generated(&fake, None);

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("seed 8"), "{err}");
        assert_eq!(reached.model.as_deref(), Some("flux"));
        assert_eq!(reached.swap, Some(true));
    }

    #[test]
    fn an_image_the_gateway_refuses_is_the_error_and_running_is_not_asked_again() {
        let fake = fake(
            vec![],
            vec![],
            Err(anyhow!("model `flux` refused the request")),
        );

        let (result, reached) = generated(&fake, None);

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("refused the request"), "{err}");
        assert_eq!(reached.swap, Some(true));
        assert_eq!(fake.asked.borrow().len(), 3);
    }

    #[test]
    fn a_model_swapped_out_after_its_answer_is_checked_on_its_command_before() {
        let ready = vec![run("flux", "ready", CMD)];
        let fake = fake(ready, vec![run("chat", "starting", "")], Ok(made()));

        let (result, _) = generated(&fake, None);

        assert_eq!(
            result.unwrap().build.as_deref(),
            Some("master-1098-b521db4")
        );
    }

    #[test]
    fn a_running_list_that_fails_after_the_image_leaves_it_checked_on_the_one_before() {
        let ready = vec![run("flux", "ready", CMD)];
        let fake = Fake {
            running: RefCell::new(VecDeque::from([
                Ok(ready),
                Err(anyhow!("the run's budget ran out")),
            ])),
            ..fake(vec![], vec![], Ok(made()))
        };

        let (result, _) = generated(&fake, None);

        assert_eq!(
            result.unwrap().build.as_deref(),
            Some("master-1098-b521db4")
        );
    }

    #[test]
    fn a_running_list_that_fails_after_an_image_it_loaded_is_told_with_its_cause() {
        let fake = Fake {
            running: RefCell::new(VecDeque::from([
                Ok(vec![]),
                Err(anyhow!("the run's budget ran out")),
            ])),
            ..fake(vec![], vec![], Ok(made()))
        };

        let (result, _) = generated(&fake, None);

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("the run's budget ran out"), "{err}");
        assert!(err.contains("was made"), "{err}");
        assert!(err.contains("`/running`"), "{err}");
    }

    #[test]
    fn a_model_running_neither_before_nor_after_its_answer_is_refused_as_unchecked() {
        let fake = fake(vec![], vec![run("chat", "starting", "")], Ok(made()));

        let (result, _) = generated(&fake, None);

        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("`flux`"), "{err}");
        assert!(err.contains("`/running`"), "{err}");
        assert!(err.contains("run the command again"), "{err}");
    }

    #[test]
    fn a_running_list_the_gateway_fails_to_give_is_the_error() {
        let fake = Fake {
            running: RefCell::new(VecDeque::from([Err(anyhow!("cannot read `/running`"))])),
            ..fake(vec![], vec![], Ok(made()))
        };

        let (result, reached) = generated(&fake, None);

        assert!(format!("{:#}", result.unwrap_err()).contains("`/running`"));
        assert_eq!(reached.swap, None);
        assert_eq!(fake.asked.borrow().len(), 2);
    }
}
