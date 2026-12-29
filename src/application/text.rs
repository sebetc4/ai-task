use anyhow::Result;

use crate::application::{Place, Reached};
use crate::domain::gateway::{Running, would_load};
use crate::domain::model::{Model, Tokens, choose};
use crate::domain::text::{Answer, CAPABILITY, IMAGE_CAPABILITY, Prompt, TASK, identity};

pub trait TextGateway {
    fn models(&self) -> Result<Vec<Model>>;

    fn running(&self) -> Result<Vec<Running>>;

    fn answer(&self, model: &str, prompt: &Prompt) -> Result<Answer>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub model: String,
    pub identity: Option<String>,
    pub text: String,
    pub tokens: Tokens,
    pub swap: bool,
}

/// The one model that every request of a run goes to.
#[derive(Debug)]
pub struct Writer {
    model: String,
    runs_here: bool,
    unloaded: bool,
    identity: Option<String>,
}

impl Writer {
    pub fn choose(
        gateway: &impl TextGateway,
        setting: Option<&str>,
        reads_images: bool,
    ) -> Result<Writer> {
        let needs: &[&str] = match reads_images {
            true => &[CAPABILITY, IMAGE_CAPABILITY],
            false => &[CAPABILITY],
        };
        let models = gateway.models()?;
        let model = choose(TASK, needs, setting, &models)?;
        Ok(Writer {
            model: model.id.clone(),
            runs_here: model.runs_here(),
            unloaded: model.unloaded(),
            identity: None,
        })
    }

    pub fn write(
        &mut self,
        gateway: &impl TextGateway,
        place: &impl Place,
        prompt: &Prompt,
        reached: &mut Reached,
    ) -> Result<Written> {
        let _held = place.share(&self.model, || {
            Ok(self.runs_here && would_load(&gateway.running()?, &self.model))
        })?;
        let swap = std::mem::take(&mut self.unloaded);
        reached.model = Some(self.model.clone());
        reached.swap = Some(swap);
        let answer = gateway.answer(&self.model, prompt)?;
        reached.tokens = Some(answer.tokens);
        if self.identity.is_none() {
            // The answer is worth keeping without it.
            let running = gateway.running().unwrap_or_default();
            self.identity = running
                .iter()
                .find(|run| run.model == self.model)
                .and_then(|run| identity(&run.command_line));
        }
        Ok(Written {
            model: self.model.clone(),
            identity: self.identity.clone(),
            text: answer.text,
            tokens: answer.tokens,
            swap,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use anyhow::bail;

    use super::*;
    use crate::application::tests::{Free, Taken};

    const CMD: &str = "guard -- /builds/basalt/v0.11.0/bin/basalt --model /models/reader.basalt";
    const IDENTITY: &str = "basalt/v0.11.0 reader.basalt";
    const TOKENS: Tokens = Tokens {
        prompt: 40,
        completion: 9,
    };

    struct Fake {
        models: Vec<Model>,
        running: RefCell<VecDeque<Result<Vec<Running>>>>,
        fails: bool,
        asked: RefCell<Vec<String>>,
    }

    impl TextGateway for Fake {
        fn models(&self) -> Result<Vec<Model>> {
            Ok(self.models.clone())
        }

        fn running(&self) -> Result<Vec<Running>> {
            self.asked.borrow_mut().push("running".to_owned());
            self.running.borrow_mut().pop_front().unwrap()
        }

        fn answer(&self, model: &str, prompt: &Prompt) -> Result<Answer> {
            let asked = format!("{model}: {}", prompt.message);
            self.asked.borrow_mut().push(asked);
            if self.fails {
                bail!("cut");
            }
            Ok(Answer {
                text: "an answer".to_owned(),
                tokens: TOKENS,
            })
        }
    }

    fn model(id: &str, capabilities: &[&str]) -> Model {
        Model {
            id: id.to_owned(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            status: Some("unloaded".to_owned()),
            ..Model::default()
        }
    }

    fn runs_as(model: &str) -> Result<Vec<Running>> {
        Ok(vec![Running {
            model: model.to_owned(),
            state: "ready".to_owned(),
            command_line: CMD.to_owned(),
            proxy: String::new(),
        }])
    }

    fn fake(running: Vec<Result<Vec<Running>>>) -> Fake {
        Fake {
            models: vec![
                model("embedder", &["embeddings"]),
                model("writer", &["function_calling"]),
                model("reader", &["function_calling", "vision"]),
                model("painter", &["image_generation", "vision"]),
            ],
            running: RefCell::new(running.into()),
            fails: false,
            asked: RefCell::default(),
        }
    }

    fn prompt(message: &str) -> Prompt {
        Prompt {
            message: message.to_owned(),
            image: None,
            schema: None,
            reasoning: true,
            max_tokens: 32_000,
        }
    }

    #[test]
    fn an_image_asks_for_a_model_that_reads_images_and_a_text_alone_does_not() {
        let mut fake = fake(Vec::new());

        assert_eq!(Writer::choose(&fake, None, true).unwrap().model, "reader");
        let err = format!("{:#}", Writer::choose(&fake, None, false).unwrap_err());
        assert!(err.contains("`models.text`"), "{err}");
        assert!(err.contains("`writer`, `reader`"), "{err}");

        fake.models.remove(2);
        assert_eq!(Writer::choose(&fake, None, false).unwrap().model, "writer");
        assert!(Writer::choose(&fake, None, true).is_err());
    }

    #[test]
    fn the_model_named_is_taken_whatever_it_declares() {
        let chosen = Writer::choose(&fake(Vec::new()), Some("writer"), true).unwrap();

        assert_eq!(chosen.model, "writer");
    }

    #[test]
    fn a_runs_first_request_alone_loads_the_model_and_reads_its_identity() {
        let fake = fake(vec![runs_as("reader")]);
        let mut writer = Writer::choose(&fake, Some("reader"), false).unwrap();

        for swap in [true, false] {
            let mut reached = Reached::default();

            let written = writer
                .write(&fake, &Free, &prompt("one"), &mut reached)
                .unwrap();

            assert_eq!(
                written,
                Written {
                    model: "reader".to_owned(),
                    identity: Some(IDENTITY.to_owned()),
                    text: "an answer".to_owned(),
                    tokens: TOKENS,
                    swap,
                }
            );
            assert_eq!(
                reached,
                Reached {
                    model: Some("reader".to_owned()),
                    swap: Some(swap),
                    tokens: Some(TOKENS),
                }
            );
        }
        assert_eq!(
            *fake.asked.borrow(),
            ["reader: one", "running", "reader: one"]
        );
    }

    #[test]
    fn an_answer_is_kept_without_an_identity_that_the_next_one_looks_for_again() {
        let fake = fake(vec![
            Err(anyhow::anyhow!("no time was left")),
            runs_as("another"),
            runs_as("reader"),
        ]);
        let mut writer = Writer::choose(&fake, Some("reader"), false).unwrap();

        let identities: Vec<Option<String>> = (0..3)
            .map(|_| {
                writer
                    .write(&fake, &Free, &prompt("one"), &mut Reached::default())
                    .unwrap()
                    .identity
            })
            .collect();

        assert_eq!(identities, [None, None, Some(IDENTITY.to_owned())]);
    }

    #[test]
    fn a_model_takes_a_sessions_place_only_when_it_would_be_loaded_on_this_machine() {
        for (status, runs, takes) in [
            (Some("unloaded"), "another", true),
            (Some("loaded"), "reader", false),
            (None, "another", false),
        ] {
            let mut fake = fake(vec![runs_as(runs), runs_as(runs)]);
            fake.models[2].status = status.map(str::to_owned);
            let mut writer = Writer::choose(&fake, Some("reader"), false).unwrap();
            let place = Taken::default();

            writer
                .write(&fake, &place, &prompt("one"), &mut Reached::default())
                .unwrap();

            assert_eq!(place.0.get(), Some(takes), "{status:?}");
        }
    }

    #[test]
    fn a_request_that_fails_tells_the_model_and_the_load_it_reached() {
        let fake = Fake {
            fails: true,
            ..fake(Vec::new())
        };
        let mut writer = Writer::choose(&fake, Some("reader"), false).unwrap();
        let mut reached = Reached::default();

        let err = writer.write(&fake, &Free, &prompt("one"), &mut reached);

        assert_eq!(err.unwrap_err().to_string(), "cut");
        assert_eq!(
            reached,
            Reached {
                model: Some("reader".to_owned()),
                swap: Some(true),
                tokens: None,
            }
        );
    }
}
