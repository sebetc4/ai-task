use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::embedding::{Forms, Profile};
use crate::domain::gateway::Running;
use crate::domain::model::Model;
use crate::domain::text::OneRequestFailed;
use crate::infrastructure::deadline::seconds;
use crate::infrastructure::http::Answer;

#[derive(Deserialize)]
struct List {
    data: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    /// llama-swap gives some a value of their own, such as a list of voices: `true` alone declares
    /// one.
    capabilities: Option<BTreeMap<String, Value>>,
    // These three are left out of a model a peer serves.
    #[serde(default)]
    status: Value,
    #[serde(default)]
    context_length: Value,
    #[serde(default)]
    meta: Value,
}

#[derive(Deserialize)]
struct EmbeddingMeta {
    dimension: usize,
    normalized: bool,
    document: String,
    query: String,
    identity: String,
}

impl Entry {
    fn embedding(&self) -> Option<Profile> {
        let meta = EmbeddingMeta::deserialize(&self.meta["llamaswap"]["embedding"]).ok()?;
        Some(Profile {
            window: self.context_length.as_u64()?,
            dimension: meta.dimension,
            normalized: meta.normalized,
            forms: Forms {
                document: meta.document,
                query: meta.query,
            },
            identity: meta.identity,
        })
    }
}

pub fn models(body: &[u8]) -> Result<Vec<Model>> {
    let list: List = serde_json::from_slice(body)
        .context("the gateway's `/v1/models` is no list of models ai-task can read")?;
    Ok(list
        .data
        .into_iter()
        .map(|entry| Model {
            status: entry.status["value"].as_str().map(str::to_owned),
            window: entry.context_length.as_u64(),
            embedding: entry.embedding(),
            id: entry.id,
            capabilities: entry
                .capabilities
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, value)| *value == Value::Bool(true))
                .map(|(name, _)| name)
                .collect(),
        })
        .collect())
}

#[derive(Deserialize)]
struct RunningList {
    running: Vec<RunningEntry>,
}

#[derive(Deserialize)]
struct RunningEntry {
    model: String,
    state: String,
    cmd: String,
    proxy: String,
}

pub fn running(body: &[u8]) -> Result<Vec<Running>> {
    let list: RunningList = serde_json::from_slice(body)
        .context("the gateway's `/running` is no list of models ai-task can read")?;
    Ok(list
        .running
        .into_iter()
        .map(|entry| Running {
            model: entry.model,
            state: entry.state,
            command_line: entry.cmd,
            proxy: entry.proxy,
        })
        .collect())
}

/// A server's message may repeat its input.
const MESSAGE_LIMIT: usize = 200;

pub fn refusal(answer: &Answer, route: &str, model: Option<&str>, manager: &Path) -> anyhow::Error {
    let status = answer.status;
    let (from_gateway, message) = read_error(&answer.body);
    let said = message.map_or_else(String::new, |message| format!(": {message}"));
    let what = model.map_or_else(
        || format!("the gateway on {route}"),
        |m| format!("model `{m}`"),
    );
    let not_again = "the request is not sent again";
    let log = format!(
        "the gateway's log, printed by `{} logs`,",
        manager.display()
    );
    match (status, from_gateway, model) {
        (300..=399, ..) => anyhow!(
            "the gateway answered {status}, a redirect, on {route}: ai-task follows none, since \
             it would carry the key elsewhere"
        ),
        (401, ..) => anyhow!(
            "the gateway refused ai-task's key (401){said}: `gateway.key_file` must name the file \
             of the key the gateway runs with"
        ),
        (404, true, Some(model)) => anyhow!(
            "the gateway serves no model `{model}` (404{said}): its models changed since ai-task \
             read them; run the command again, which reads them anew"
        ),
        (_, true, _) => anyhow!(
            "the gateway could not run {what} ({status}{said}): {log} says why, and {not_again}"
        ),
        (502, false, _) => anyhow!(
            "the backend of {what} ended without an answer (502){said}: {log} says why, and \
             {not_again}, which would load the model again"
        ),
        (400..=499, false, _) => {
            let advice = match said.contains(" context ") {
                true => ": shorten what it reads or split it, since ai-task cuts nothing",
                false => "",
            };
            let told = format!("{what} refused the request ({status}){said}{advice}");
            OneRequestFailed(told).into()
        }
        _ => anyhow!("{what} failed ({status}){said}: {log} says why, and {not_again}"),
    }
}

fn read_error(body: &[u8]) -> (bool, Option<String>) {
    let doc: Option<Value> = serde_json::from_slice(body).ok();
    // llama-swap signs the errors it writes itself.
    let from_gateway = doc
        .as_ref()
        .is_some_and(|doc| doc.get("src").and_then(Value::as_str) == Some("llama-swap"));
    let message = match doc.as_ref().and_then(|doc| doc.get("error")) {
        Some(Value::String(message)) => message.clone(),
        Some(error) => match error.get("message").and_then(Value::as_str) {
            Some(message) => message.to_owned(),
            None => error.to_string(),
        },
        None => String::from_utf8_lossy(body).trim().to_owned(),
    };
    if message.is_empty() {
        return (from_gateway, None);
    }
    let cut = match message.char_indices().nth(MESSAGE_LIMIT) {
        Some((at, _)) => format!("{}…", &message[..at]),
        None => message,
    };
    (from_gateway, Some(cut))
}

/// llama-swap's own refusal of a second request to a model that takes one at a time.
pub fn delay_if_busy(answer: &Answer) -> Option<Duration> {
    let refusal: Value = serde_json::from_slice(&answer.body).ok()?;
    let one_at_a_time = answer.status == 429
        && refusal["src"] == "llama-swap"
        && refusal["error"]["code"] == "concurrency_limit";
    answer.retry_after.filter(|_| one_at_a_time)
}

pub fn no_answer(route: &str, model: Option<&str>, timeout: Duration) -> anyhow::Error {
    let what = model.map_or_else(|| format!("on {route}"), |m| format!("from model `{m}`"));
    anyhow!(
        "no answer {what} before the run's `gateway.timeout` of {} ran out: the model may still \
         be loading, or running another client's request; the gateway goes on after ai-task gives \
         up, so the command run again waits for that load rather than starting another; the \
         request is not sent again",
        seconds(timeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::embedding::{CAPABILITY, TASK};
    use crate::domain::model::choose;
    use crate::infrastructure::captures::body_of;

    const UNAUTHORIZED: &[u8] = include_bytes!("../../tests/fixtures/gateway/unauthorized.http");
    const UNKNOWN_MODEL: &[u8] = include_bytes!("../../tests/fixtures/gateway/unknown-model.http");
    const START_FAILED: &[u8] = include_bytes!("../../tests/fixtures/gateway/start-failed.http");
    const LOAD_TIMED_OUT: &[u8] =
        include_bytes!("../../tests/fixtures/gateway/load-timed-out.http");
    const BACKEND_DIED: &[u8] = include_bytes!("../../tests/fixtures/gateway/backend-died.http");
    const BACKEND_400: &[u8] = include_bytes!("../../tests/fixtures/gateway/fake-backend-400.http");
    const BACKEND_500: &[u8] = include_bytes!("../../tests/fixtures/gateway/fake-backend-500.http");
    const SD_SERVER_400: &[u8] =
        include_bytes!("../../tests/fixtures/image/generations-empty-prompt.http");

    fn answer(raw: &[u8]) -> Answer {
        let status = std::str::from_utf8(&raw[9..12]).unwrap().parse().unwrap();
        Answer {
            status,
            body: body_of(raw).to_vec(),
            ..Answer::default()
        }
    }

    fn refusal(answer: &Answer, route: &str, model: Option<&str>) -> anyhow::Error {
        super::refusal(answer, route, model, Path::new("/opt/manager"))
    }

    fn refused(raw: &[u8], model: Option<&str>) -> String {
        format!("{:#}", refusal(&answer(raw), "/v1/chat/completions", model))
    }

    #[test]
    fn a_key_the_gateway_refuses_is_told_with_the_setting_to_check() {
        let err = refused(UNAUTHORIZED, Some("qwen3.8-27b"));

        assert!(err.contains("401"), "{err}");
        assert!(err.contains("`gateway.key_file`"), "{err}");
    }

    #[test]
    fn a_model_the_gateway_does_not_serve_is_told_to_run_the_command_again() {
        let err = refused(UNKNOWN_MODEL, Some("flux"));

        assert!(err.contains("`flux`"), "{err}");
        assert!(err.contains("404"), "{err}");
        assert!(err.contains("no router for requested model"), "{err}");
        assert!(err.contains("run the command again"), "{err}");
    }

    #[test]
    fn a_model_the_gateway_cannot_start_or_load_is_told_with_its_cause_and_its_log() {
        for (raw, cause) in [
            (START_FAILED, "upstream command exited prematurely"),
            (LOAD_TIMED_OUT, "health check timed out after 15s"),
        ] {
            let err = refused(raw, Some("flux"));

            assert!(
                err.contains("the gateway could not run model `flux`"),
                "{err}"
            );
            assert!(err.contains("500"), "{err}");
            assert!(err.contains(cause), "{err}");
            assert!(err.contains("the gateway's log"), "{err}");
            assert!(err.contains("not sent again"), "{err}");
        }
    }

    #[test]
    fn a_backend_ending_without_an_answer_is_told_with_the_gateways_log() {
        let err = refused(BACKEND_DIED, Some("flux"));

        assert!(err.contains("`flux`"), "{err}");
        assert!(err.contains("502"), "{err}");
        assert!(err.contains("without an answer"), "{err}");
        assert!(err.contains("the gateway's log"), "{err}");
        assert!(err.contains("not sent again"), "{err}");
    }

    #[test]
    fn a_request_the_model_refuses_is_told_with_the_models_own_message() {
        let err = refused(BACKEND_400, Some("flux"));
        assert!(err.contains("`flux`"), "{err}");
        assert!(err.contains("400"), "{err}");
        assert!(err.contains("refused the request"), "{err}");
        assert!(err.contains("fake failure 400"), "{err}");
        assert!(!err.contains("shorten"), "{err}");

        let err = format!(
            "{:#}",
            refusal(
                &answer(SD_SERVER_400),
                "/v1/images/generations",
                Some("flux")
            )
        );
        assert!(err.contains("prompt required"), "{err}");
    }

    #[test]
    fn a_model_that_fails_is_told_with_its_message_and_the_gateways_log() {
        let err = refused(BACKEND_500, Some("flux"));

        assert!(err.contains("model `flux` failed"), "{err}");
        assert!(!err.contains("the gateway could not"), "{err}");
        assert!(err.contains("500"), "{err}");
        assert!(err.contains("failed"), "{err}");
        assert!(err.contains("fake failure 500"), "{err}");
        assert!(err.contains("the gateway's log"), "{err}");
        assert!(err.contains("not sent again"), "{err}");
    }

    #[test]
    fn a_failure_of_a_route_naming_no_model_names_the_route() {
        for raw in [START_FAILED, BACKEND_500, UNKNOWN_MODEL] {
            let err = format!("{:#}", refusal(&answer(raw), "/v1/models", None));

            assert!(err.contains("/v1/models"), "{err}");
            assert!(!err.contains("``"), "{err}");
        }
    }

    #[test]
    fn a_redirect_is_refused_as_one_ai_task_does_not_follow() {
        let answer = Answer {
            status: 302,
            body: Vec::new(),
            ..Answer::default()
        };

        let err = format!("{:#}", refusal(&answer, "/v1/models", None));

        assert!(err.contains("302"), "{err}");
        assert!(err.contains("redirect"), "{err}");
    }

    #[test]
    fn a_plain_text_message_is_quoted_and_a_long_one_cut() {
        let answer = Answer {
            status: 500,
            body: format!("unable to start: {}\n", "x".repeat(1000)).into_bytes(),
            ..Answer::default()
        };

        let err = format!("{:#}", refusal(&answer, "/v1/models", None));

        assert!(err.contains("unable to start: xxx"), "{err}");
        assert!(err.contains('…'), "{err}");
        assert!(!err.contains(&"x".repeat(300)), "{err}");
    }

    const BUSY_EMBEDDING: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-busy-embedding.http");
    const BUSY_COUNT: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-busy-tokenize.http");

    fn asked_to_wait(raw: &[u8]) -> Answer {
        Answer {
            retry_after: Some(Duration::from_secs(1)),
            ..answer(raw)
        }
    }

    #[test]
    fn a_busy_model_is_told_by_the_captures_of_an_embedding_and_of_a_count() {
        for raw in [BUSY_EMBEDDING, BUSY_COUNT] {
            assert_eq!(
                delay_if_busy(&asked_to_wait(raw)),
                Some(Duration::from_secs(1))
            );
        }
    }

    #[test]
    fn no_other_failure_is_a_busy_model() {
        let busy_with = |from: &str, to: &str| {
            let mut answer = asked_to_wait(BUSY_EMBEDDING);
            answer.body = String::from_utf8(answer.body)
                .unwrap()
                .replace(from, to)
                .into_bytes();
            answer
        };
        for answer in [
            asked_to_wait(START_FAILED),
            asked_to_wait(BACKEND_500),
            busy_with("llama-swap", "llama-server"),
            busy_with("concurrency_limit", "quota"),
            Answer {
                status: 503,
                ..asked_to_wait(BUSY_EMBEDDING)
            },
            Answer {
                retry_after: None,
                ..asked_to_wait(BUSY_EMBEDDING)
            },
        ] {
            assert_eq!(delay_if_busy(&answer), None, "{answer:?}");
        }
    }

    #[test]
    fn no_answer_in_time_is_told_as_a_load_the_gateway_carries_on() {
        let err = format!(
            "{:#}",
            no_answer(
                "/v1/images/generations",
                Some("flux"),
                Duration::from_secs(540)
            )
        );

        assert!(err.contains("540 s"), "{err}");
        assert!(
            err.contains("the run's `gateway.timeout` of 540 s ran out"),
            "{err}"
        );
        assert!(err.contains("`gateway.timeout`"), "{err}");
        assert!(err.contains("`flux`"), "{err}");
        assert!(err.contains("loading"), "{err}");
        assert!(err.contains("not sent again"), "{err}");
    }

    const RUNNING_NONE: &[u8] = include_bytes!("../../tests/fixtures/image/running-none.http");
    const RUNNING_FLUX: &[u8] = include_bytes!("../../tests/fixtures/image/running-flux.http");

    #[test]
    fn the_capture_of_nothing_running_lists_no_model() {
        assert_eq!(running(&answer(RUNNING_NONE).body).unwrap(), []);
    }

    #[test]
    fn the_capture_of_flux_running_gives_its_state_and_its_command_line() {
        let runs = running(&answer(RUNNING_FLUX).body).unwrap();

        let [_, flux] = runs.as_slice() else {
            panic!("{runs:?}");
        };
        assert_eq!(flux.model, "flux-3-image-klein");
        assert_eq!(flux.state, "ready");
        assert!(
            flux.command_line
                .starts_with("<bin>/manager guard --model flux-3-image-klein "),
            "{:?}",
            flux.command_line
        );
        assert!(
            flux.command_line.ends_with("--steps 16\n"),
            "{:?}",
            flux.command_line
        );
        assert_eq!(flux.proxy, "http://127.0.0.1:5804");
    }

    #[test]
    fn a_running_list_ai_task_cannot_read_is_refused() {
        for body in [
            &b"{}"[..],
            b"[]",
            b"no list",
            br#"{"running": [{"state": "ready", "cmd": "", "proxy": ""}]}"#,
            br#"{"running": [{"model": "flux", "cmd": "", "proxy": ""}]}"#,
            br#"{"running": [{"model": "flux", "state": "starting", "proxy": ""}]}"#,
            br#"{"running": [{"model": "flux", "state": "starting", "cmd": ""}]}"#,
        ] {
            let err = format!("{:#}", running(body).unwrap_err());

            assert!(err.contains("`/running`"), "{err}");
        }
    }

    const CAPTURE: &[u8] = include_bytes!("../../tests/fixtures/gateway/models.json");

    fn capture_with(id: &str, edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut doc: serde_json::Value = serde_json::from_slice(CAPTURE).unwrap();
        let entry = doc["data"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["id"] == id)
            .unwrap();
        edit(entry);
        serde_json::to_vec(&doc).unwrap()
    }

    fn capabilities_of<'a>(models: &'a [Model], id: &str) -> Vec<&'a str> {
        let model = models.iter().find(|model| model.id == id).unwrap();
        model.capabilities.iter().map(String::as_str).collect()
    }

    #[test]
    fn the_capture_gives_each_model_in_its_order() {
        let served = models(CAPTURE).unwrap();
        let ids: Vec<&str> = served.iter().map(|model| model.id.as_str()).collect();

        assert_eq!(
            ids,
            [
                "fibo-2.0-dev",
                "fish-s2-pro-bf16",
                "fish-s2-pro-q8",
                "flux-3-image-klein",
                "qwen-image-2.1",
                "qwen3-asr-1.7b",
                "qwen3-tts",
                "qwen3-tts-q8",
                "qwen3.6-35b-a3b",
                "qwen3.8-27b",
                "voxtral-4b-tts",
                "whisper-large-v3",
                "whisper-large-v3-turbo",
            ]
        );
    }

    #[test]
    fn the_capture_gives_each_model_the_capabilities_it_declares() {
        let served = models(CAPTURE).unwrap();

        assert_eq!(
            capabilities_of(&served, "flux-3-image-klein"),
            ["image_generation", "image_to_image", "vision"]
        );
        assert_eq!(
            capabilities_of(&served, "qwen3.8-27b"),
            ["function_calling", "vision"]
        );
        assert_eq!(
            capabilities_of(&served, "whisper-large-v3"),
            ["audio_transcriptions"]
        );
    }

    #[test]
    fn a_capability_not_set_true_is_not_declared() {
        let body = capture_with("flux-3-image-klein", |entry| {
            entry["capabilities"]["image_generation"] = false.into();
            entry["capabilities"]["voices"] = serde_json::json!(["alba"]);
        });

        let served = models(&body).unwrap();

        assert_eq!(
            capabilities_of(&served, "flux-3-image-klein"),
            ["image_to_image", "vision"]
        );
    }

    #[test]
    fn a_model_without_capabilities_declares_none() {
        let body = capture_with("qwen3-tts", |entry| {
            entry.as_object_mut().unwrap().remove("capabilities");
        });
        let served = models(&body).unwrap();
        assert!(capabilities_of(&served, "qwen3-tts").is_empty());

        let body = capture_with("qwen3-tts", |entry| {
            entry["capabilities"] = serde_json::Value::Null;
        });
        let served = models(&body).unwrap();
        assert!(capabilities_of(&served, "qwen3-tts").is_empty());
    }

    #[test]
    fn a_list_ai_task_cannot_read_is_refused() {
        let without_id = capture_with("qwen3-tts", |entry| {
            entry.as_object_mut().unwrap().remove("id");
        });
        for body in [&b"{}"[..], b"[]", b"no list", &without_id] {
            let err = format!("{:#}", models(body).unwrap_err());

            assert!(err.contains("`/v1/models`"), "{err}");
        }
    }

    #[test]
    fn on_the_capture_an_image_task_without_setting_is_refused_with_the_three_image_models() {
        let served = models(CAPTURE).unwrap();

        let err = format!(
            "{:#}",
            choose("image", &["image_generation"], None, &served).unwrap_err()
        );

        for id in ["fibo-2.0-dev", "flux-3-image-klein", "qwen-image-2.1"] {
            assert!(err.contains(&format!("`{id}`")), "{id}: {err}");
        }
        assert!(!err.contains("`qwen3.8-27b`"), "{err}");
    }

    #[test]
    fn on_the_capture_the_image_model_the_setting_names_is_chosen() {
        let served = models(CAPTURE).unwrap();

        let chosen = choose(
            "image",
            &["image_generation"],
            Some("flux-3-image-klein"),
            &served,
        )
        .unwrap();

        assert_eq!(chosen.id, "flux-3-image-klein");
    }

    const EMBEDDING: &[u8] = include_bytes!("../../tests/fixtures/embedding/models.http");

    const EMBEDDING_MODELS: [&str; 2] = ["embeddinggemma-2", "qwen3-embedding-0.6b"];

    fn profile(body: &[u8], id: &str) -> Option<Profile> {
        let served = models(body).unwrap();
        served
            .into_iter()
            .find(|model| model.id == id)
            .unwrap()
            .embedding
    }

    #[test]
    fn the_capture_gives_each_embedding_model_what_its_vectors_are_computed_and_compared_by() {
        let body = answer(EMBEDDING).body;

        assert_eq!(
            profile(&body, "embeddinggemma-2"),
            Some(Profile {
                window: 8192,
                dimension: 768,
                normalized: true,
                forms: Forms {
                    document: "title: none | text: ".to_owned(),
                    query: "task: search result | query: ".to_owned(),
                },
                identity: "llama.cpp v1.2.0 2026-12-26T18:35:18Z cpu sha256:\
                           6f1bd4ac6c5df7444f9cca7ca36cafe6cfa34cd6f49fefb1e0b4be8143aed8bc"
                    .to_owned(),
            })
        );
        let forms = profile(&body, "qwen3-embedding-0.6b").unwrap().forms;
        assert_eq!(forms.document, "");
        assert_eq!(
            forms.query,
            "Instruct: Given a web search query, retrieve relevant passages that answer the \
             query\nQuery:"
        );
    }

    #[test]
    fn a_model_that_leaves_out_part_of_what_an_embedding_needs_publishes_no_profile() {
        let whole: Value = serde_json::from_slice(&answer(EMBEDDING).body).unwrap();
        for field in [
            "/context_length",
            "/meta/llamaswap/embedding/dimension",
            "/meta/llamaswap/embedding/document",
            "/meta/llamaswap/embedding/query",
            "/meta/llamaswap/embedding/normalized",
            "/meta/llamaswap/embedding/identity",
            "/meta/llamaswap/embedding",
            "/meta/llamaswap",
            "/meta",
        ] {
            let mut list = whole.clone();
            let (parent, name) = field.rsplit_once('/').unwrap();
            list["data"][0]
                .pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(name)
                .unwrap();

            let body = serde_json::to_vec(&list).unwrap();

            assert_eq!(profile(&body, "embeddinggemma-2"), None, "{field}");
        }
    }

    #[test]
    fn the_capture_gives_the_models_a_request_would_load() {
        let served = models(&answer(EMBEDDING).body).unwrap();

        let loaded: Vec<&str> = served
            .iter()
            .filter(|model| !model.unloaded())
            .map(|model| model.id.as_str())
            .collect();

        assert_eq!(loaded, ["embeddinggemma-2"]);
    }

    #[test]
    fn the_capture_gives_each_models_window_and_status_and_none_where_it_has_none() {
        let body = answer(include_bytes!("../../tests/fixtures/chat/models.http")).body;
        let mut list: Value = serde_json::from_slice(&body).unwrap();
        let peer = list["data"][0].as_object_mut().unwrap();
        peer.remove("status").unwrap();

        let served = models(&serde_json::to_vec(&list).unwrap()).unwrap();

        let told = |id: &str| {
            let model = served.iter().find(|model| model.id == id).unwrap();
            (model.window, model.status.as_deref())
        };
        assert_eq!(
            told("qwen4-35b-a3b-basalt"),
            (Some(524_288), Some("loaded"))
        );
        assert_eq!(told("gemma-4-31b"), (Some(26_624), Some("unloaded")));
        assert_eq!(told("flux-3-image-klein"), (None, Some("unloaded")));
        assert_eq!(told("embeddinggemma-2"), (Some(8192), None));
    }

    #[test]
    fn on_the_capture_an_embedding_without_setting_is_refused_with_the_two_embedding_models() {
        let served = models(&answer(EMBEDDING).body).unwrap();

        let err = format!(
            "{:#}",
            choose(TASK, &[CAPABILITY], None, &served).unwrap_err()
        );

        assert!(err.contains("`models.embedding`"), "{err}");
        for model in &served {
            assert_eq!(
                err.contains(&format!("`{}`", model.id)),
                EMBEDDING_MODELS.contains(&model.id.as_str()),
                "{}: {err}",
                model.id
            );
        }
    }

    #[test]
    fn on_the_capture_the_embedding_model_named_or_alone_is_chosen() {
        let served = models(&answer(EMBEDDING).body).unwrap();
        for id in EMBEDDING_MODELS {
            assert_eq!(
                choose(TASK, &[CAPABILITY], Some(id), &served).unwrap().id,
                id
            );

            let one: Vec<Model> = served
                .iter()
                .filter(|model| model.id == id || !EMBEDDING_MODELS.contains(&model.id.as_str()))
                .cloned()
                .collect();
            assert_eq!(choose(TASK, &[CAPABILITY], None, &one).unwrap().id, id);
        }
    }

    #[test]
    fn on_the_capture_no_chat_or_image_model_is_chosen_without_an_embedding_one() {
        let mut served = models(&answer(EMBEDDING).body).unwrap();
        served.retain(|model| !EMBEDDING_MODELS.contains(&model.id.as_str()));

        let err = format!(
            "{:#}",
            choose(TASK, &[CAPABILITY], None, &served).unwrap_err()
        );

        assert!(
            err.contains("no model the gateway serves declares"),
            "{err}"
        );
    }
}
