use anyhow::{Context, Result, bail};

use crate::application::Reached;
use crate::domain::embedding::{CAPABILITY, Embeddings, Profile, Role, TASK, Text, may_fill};
use crate::domain::model::{Model, Tokens, choose};

pub trait EmbeddingGateway {
    fn models(&self) -> Result<Vec<Model>>;

    /// Those the server adds included.
    fn count_tokens(&self, model: &str, input: &str) -> Result<u64>;

    /// One vector an input, in their order.
    fn embed(&self, model: &str, inputs: &[String], dimension: usize) -> Result<Embeddings>;
}

#[derive(Debug)]
pub struct Embedded {
    pub model: String,
    pub profile: Profile,
    pub embeddings: Embeddings,
    pub swap: bool,
}

pub fn embed(
    gateway: &impl EmbeddingGateway,
    setting: Option<&str>,
    role: Role,
    texts: &[Text],
    reached: &mut Reached,
) -> Result<Embedded> {
    let models = gateway.models()?;
    let model = choose(TASK, &[CAPABILITY], setting, &models)?;
    reached.model = Some(model.id.clone());
    let profile = model.embedding.clone().with_context(|| {
        format!(
            "model `{}` does not publish what an embedding needs, its `context_length` and, under \
             `meta.llamaswap.embedding`, its dimension, its two forms, its normalization and its \
             identity: no text was sent to it; name a model that declares `{CAPABILITY}`",
            model.id
        )
    })?;
    let form = profile.forms.of(role);
    let inputs: Vec<String> = texts
        .iter()
        .map(|text| format!("{form}{}", text.text))
        .collect();
    reached.swap = Some(model.unloaded());
    refuse_texts_filling_window(gateway, &model.id, profile.window, &inputs)?;
    let embeddings = gateway.embed(&model.id, &inputs, profile.dimension)?;
    reached.tokens = Some(Tokens {
        prompt: embeddings.tokens,
        completion: 0,
    });
    Ok(Embedded {
        model: model.id.clone(),
        profile,
        embeddings,
        swap: model.unloaded(),
    })
}

/// A model given a longer text refuses the whole request, or cuts the text.
fn refuse_texts_filling_window(
    gateway: &impl EmbeddingGateway,
    model: &str,
    window: u64,
    inputs: &[String],
) -> Result<()> {
    let mut filling = Vec::new();
    for (line, input) in (1..).zip(inputs) {
        if may_fill(window, input) {
            let tokens = gateway.count_tokens(model, input)?;
            if tokens >= window {
                filling.push(format!("line {line} ({tokens} tokens)"));
            }
        }
    }
    if !filling.is_empty() {
        bail!(
            "too long for model `{model}`, which reads fewer than {window} tokens a text, its form \
             included: {}; split or shorten them, since ai-task cuts none",
            filling.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::domain::embedding::Forms;

    const WINDOW: u64 = 40;

    struct Fake {
        models: Vec<Model>,
        asked: RefCell<Vec<String>>,
    }

    impl EmbeddingGateway for Fake {
        fn models(&self) -> Result<Vec<Model>> {
            self.asked.borrow_mut().push("models".to_owned());
            Ok(self.models.clone())
        }

        fn count_tokens(&self, model: &str, input: &str) -> Result<u64> {
            self.asked
                .borrow_mut()
                .push(format!("count {model} {input}"));
            Ok(input.chars().count() as u64)
        }

        fn embed(&self, model: &str, inputs: &[String], dimension: usize) -> Result<Embeddings> {
            self.asked
                .borrow_mut()
                .push(format!("embed {model} {dimension} {}", inputs.join("|")));
            Ok(Embeddings {
                vectors: vec![vec![0.5; dimension]; inputs.len()],
                tokens: 7,
            })
        }
    }

    fn profile() -> Profile {
        Profile {
            window: WINDOW,
            dimension: 2,
            normalized: true,
            forms: Forms {
                document: "d: ".to_owned(),
                query: "q:\n".to_owned(),
            },
            identity: "build and files".to_owned(),
        }
    }

    fn fake() -> Fake {
        let chat = Model {
            id: "chat".to_owned(),
            capabilities: ["function_calling".to_owned()].into(),
            ..Model::default()
        };
        let embedder = Model {
            id: "embedder".to_owned(),
            capabilities: ["embeddings".to_owned()].into(),
            status: Some("unloaded".to_owned()),
            embedding: Some(profile()),
            ..Model::default()
        };
        Fake {
            models: vec![chat, embedder],
            asked: RefCell::default(),
        }
    }

    fn run(
        fake: &Fake,
        setting: Option<&str>,
        role: Role,
        texts: &[&str],
    ) -> (Result<Embedded, String>, Reached) {
        let texts: Vec<Text> = texts
            .iter()
            .map(|text| Text {
                id: format!("id of {text}"),
                text: (*text).to_owned(),
            })
            .collect();
        let mut reached = Reached::default();
        let result = embed(fake, setting, role, &texts, &mut reached);
        (result.map_err(|err| format!("{err:#}")), reached)
    }

    #[test]
    fn short_texts_are_embedded_uncounted_in_one_request_in_their_roles_form() {
        for (role, inputs) in [
            (Role::Document, "d: one|d: two"),
            (Role::Query, "q:\none|q:\ntwo"),
        ] {
            let fake = fake();

            let (result, reached) = run(&fake, None, role, &["one", "two"]);

            let embedded = result.unwrap();
            assert_eq!(embedded.model, "embedder");
            assert_eq!(embedded.profile, profile());
            assert_eq!(embedded.embeddings.vectors.len(), 2);
            assert!(embedded.swap);
            assert_eq!(
                reached,
                Reached {
                    model: Some("embedder".to_owned()),
                    swap: Some(true),
                    tokens: Some(Tokens {
                        prompt: 7,
                        completion: 0,
                    }),
                }
            );
            assert_eq!(
                *fake.asked.borrow(),
                ["models".to_owned(), format!("embed embedder 2 {inputs}")]
            );
        }
    }

    #[test]
    fn a_loaded_model_is_no_swap() {
        let mut fake = fake();
        fake.models[1].status = Some("loaded".to_owned());

        let (result, reached) = run(&fake, None, Role::Query, &["one"]);

        assert!(!result.unwrap().swap);
        assert_eq!(reached.swap, Some(false));
    }

    #[test]
    fn a_text_whose_bytes_may_fill_the_window_is_counted_with_its_form_then_embedded() {
        let fake = fake();
        let long = "é".repeat(WINDOW as usize - 4);

        let (result, _) = run(&fake, None, Role::Document, &["one", &long]);

        assert!(result.is_ok());
        assert_eq!(
            *fake.asked.borrow(),
            [
                "models".to_owned(),
                format!("count embedder d: {long}"),
                format!("embed embedder 2 d: one|d: {long}"),
            ]
        );
    }

    #[test]
    fn texts_that_fill_the_window_are_refused_by_their_lines_before_any_embedding() {
        let fake = fake();
        let filling = "a".repeat(WINDOW as usize - 3);
        let past = "b".repeat(WINDOW as usize);

        let (result, reached) = run(&fake, None, Role::Document, &[&filling, "one", &past]);

        let err = result.unwrap_err();
        assert!(err.contains("line 1 (40 tokens)"), "{err}");
        assert!(err.contains("line 3 (43 tokens)"), "{err}");
        assert!(!err.contains("line 2"), "{err}");
        assert!(!err.contains("aaa") && !err.contains("id of"), "{err}");
        assert!(
            !fake
                .asked
                .borrow()
                .iter()
                .any(|asked| asked.starts_with("embed"))
        );
        assert_eq!(reached.swap, Some(true));
        assert_eq!(reached.tokens, None);
    }

    #[test]
    fn a_model_that_publishes_no_profile_is_refused_before_any_text_is_sent() {
        let fake = fake();

        let (result, reached) = run(&fake, Some("chat"), Role::Query, &["one"]);

        let err = result.unwrap_err();
        assert!(err.contains("`chat`"), "{err}");
        assert!(err.contains("`meta.llamaswap.embedding`"), "{err}");
        assert_eq!(*fake.asked.borrow(), ["models"]);
        assert_eq!(reached.model.as_deref(), Some("chat"));
        assert_eq!(reached.swap, None);
    }

    #[test]
    fn a_model_the_gateway_does_not_serve_is_refused_and_none_reached() {
        let fake = fake();

        let (result, reached) = run(&fake, Some("gone"), Role::Query, &["one"]);

        assert!(result.unwrap_err().contains("`gone`"));
        assert_eq!(*fake.asked.borrow(), ["models"]);
        assert_eq!(reached, Reached::default());
    }
}
