mod common;

use std::path::Path;

use common::{Gateway as Server, KEY, Run, STOPPED, Stub, body_of, split, text};
use serde_json::Value;

const MODELS: &[u8] = include_bytes!("fixtures/image/models.http");
const RUNNING_NONE: &[u8] = include_bytes!("fixtures/image/running-none.http");
const RUNNING_FLUX: &[u8] = include_bytes!("fixtures/image/running-flux.http");
const IMAGE: &[u8] = include_bytes!("fixtures/image/generations-flux.http");
const REQUEST: &[u8] = include_bytes!("fixtures/image/generations-flux.request.json");
const REPLAY: &[u8] = include_bytes!("fixtures/image/replay-flux.http");
const REPLAY_REQUEST: &[u8] = include_bytes!("fixtures/image/replay-flux.request.json");

const PROMPT: &str = "A red apple on a white plate, studio photograph";
const MODEL: &str = "flux-3-image-klein";

fn image_answer() -> Value {
    serde_json::from_slice(body_of(IMAGE)).unwrap()
}

fn answers() -> Vec<Option<Vec<u8>>> {
    [MODELS, RUNNING_NONE, IMAGE, RUNNING_FLUX]
        .into_iter()
        .map(|raw| Some(raw.to_vec()))
        .collect()
}

fn image_run(stub: &Stub, setting: Option<&str>) -> Run {
    let run = Run::new(stub, "image", setting);
    std::fs::create_dir(run.path("work/images")).unwrap();
    std::fs::write(run.path("work/prompt.txt"), format!("{PROMPT}\n")).unwrap();
    run
}

fn generate<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "image",
        "generate",
        "--prompt",
        "prompt.txt",
        "--out",
        "images/cover.png",
        "--size",
        "256x256",
    ];
    args.extend_from_slice(extra);
    args
}

fn seed_sent(body: &[u8]) -> u64 {
    let doc: Value = serde_json::from_slice(body).unwrap();
    let prompt = doc["prompt"].as_str().unwrap();
    let extra = prompt
        .split_once("<sd_cpp_extra_args>")
        .and_then(|(_, rest)| rest.strip_suffix("</sd_cpp_extra_args>"))
        .unwrap();
    serde_json::from_str::<Value>(extra).unwrap()["seed"]
        .as_u64()
        .unwrap()
}

#[test]
fn an_image_is_made_written_with_its_recipe_and_told_in_one_line() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = text(&out.stdout);
    assert!(
        line.starts_with("images/cover.png model=flux-3-image-klein seed=7 time="),
        "{line}"
    );
    assert!(line.ends_with("s swap\n"), "{line}");
    assert_eq!(line.lines().count(), 1, "{line}");
    assert_eq!(text(&out.stderr), "");

    let png = std::fs::read(run.path("work/images/cover.png")).unwrap();
    let b64 = image_answer()["data"][0]["b64_json"]
        .as_str()
        .unwrap()
        .len();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(&png[12..24], b"IHDR\0\0\x01\0\0\0\x01\0");
    assert!(png.ends_with(b"IEND\xaeB`\x82"));
    assert!((b64 / 4 * 3 - 2..=b64 / 4 * 3).contains(&png.len()));

    let recipe: Value = serde_json::from_slice(
        &std::fs::read(run.path("work/images/cover.png.recipe.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(recipe["model"], MODEL);
    assert_eq!(recipe["build"], "master-1307-0a45f1e");
    assert_eq!(recipe["route"], "/v1/images/generations");
    assert_eq!(recipe["generation_info"]["prompt"], PROMPT);
    assert_eq!(recipe["generation_info"]["width"], 256);
    assert_eq!(
        run.names("work/images"),
        ["cover.png", "cover.png.recipe.json"]
    );

    let sent: Vec<(String, &[u8])> = requests.iter().map(|request| split(request)).collect();
    assert_eq!(
        sent.iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>(),
        [
            "GET /v1/models HTTP/1.0",
            "GET /running HTTP/1.0",
            "POST /v1/images/generations HTTP/1.0",
            "GET /running HTTP/1.0",
        ]
    );
    assert_eq!(sent[2].1, REQUEST);
    for request in &requests {
        assert!(text(request).contains(&format!("\r\nAuthorization: Bearer {KEY}\r\n")));
    }
    assert!(!another);
    assert_eq!(stub.pids().len(), 1);

    let record = run.record();
    assert_eq!(record.len(), 1);
    let entry = &record[0];
    assert_eq!(entry["task"], "image");
    assert_eq!(entry["model"], MODEL);
    let work = std::fs::canonicalize(run.path("work")).unwrap();
    let absolute = |path: &str| work.join(path).display().to_string();
    assert_eq!(entry["inputs"], serde_json::json!([absolute("prompt.txt")]));
    assert_eq!(entry["output"], absolute("images/cover.png"));
    assert_eq!(entry["tokens"], Value::Null);
    assert_eq!(entry["swap"], true);
    assert_eq!(entry["status"], 0);
}

#[test]
fn the_model_the_command_line_names_is_asked_over_the_setting() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some("qwen-image-2.1"));

    let out = run.ai_task(&generate(&["--seed", "7", "--model", MODEL]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(split(&requests[2]).1, REQUEST);
}

#[test]
fn without_a_model_named_or_set_the_image_models_are_named_and_no_image_is_asked() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, None);

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    for model in ["fibo-2.0-dev", MODEL, "qwen-image-2.1"] {
        assert!(err.contains(&format!("`{model}`")), "{model}: {err}");
    }
    assert!(err.contains("`models.image`"), "{err}");
    assert_eq!(requests.len(), 1);
    assert!(run.names("work/images").is_empty());
}

#[test]
fn an_answer_to_another_request_writes_nothing_and_fails_with_status_1() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    std::fs::write(run.path("work/prompt.txt"), "A green apple").unwrap();

    let out = run.ai_task(&generate(&["--seed", "7"]));

    server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(err.starts_with("error: "), "{err}");
    assert!(err.contains("another prompt"), "{err}");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(run.names("work/images").is_empty());
    let entry = &run.record()[0];
    assert_eq!(entry["model"], MODEL);
    assert_eq!(entry["swap"], true);
    assert_eq!(entry["status"], 1);
}

#[test]
fn without_a_seed_one_below_2_to_the_31_is_drawn_and_sent() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));

    let out = run.ai_task(&generate(&[]));

    let (requests, _) = server.finish();
    let seed = seed_sent(split(&requests[2]).1);
    assert!(seed < 1 << 31, "{seed}");
    // The capture ran seed 7: an answer to another seed is refused.
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains(&format!("seed {seed} was sent")), "{err}");
}

#[test]
fn an_image_or_a_recipe_that_exists_is_kept_and_nothing_is_asked() {
    for existing in ["cover.png", "cover.png.recipe.json"] {
        let server = Server::serve(answers());
        let stub = server.manager();
        let run = image_run(&stub, Some(MODEL));
        std::fs::write(run.path(&format!("work/images/{existing}")), "kept").unwrap();

        let out = run.ai_task(&generate(&["--seed", "7"]));

        let (requests, _) = server.finish();
        assert_eq!(out.status.code(), Some(1), "{existing}");
        let err = text(&out.stderr);
        assert!(err.contains("`--force`"), "{existing}: {err}");
        assert!(requests.is_empty(), "{existing}");
        assert_eq!(run.names("work/images"), [existing], "{existing}");
        let entry = &run.record()[0];
        assert_eq!(entry["model"], Value::Null, "{existing}");
        assert_eq!(entry["swap"], Value::Null, "{existing}");
        assert_eq!(entry["status"], 1, "{existing}");
    }
}

#[test]
fn the_prompt_is_never_replaced_by_its_image_even_with_force() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    let mut args = generate(&["--force"]);
    args[5] = "prompt.txt";

    let out = run.ai_task(&args);

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("own input"), "{err}");
    assert!(requests.is_empty());
    let prompt = std::fs::read_to_string(run.path("work/prompt.txt")).unwrap();
    assert_eq!(prompt, format!("{PROMPT}\n"));
}

#[test]
fn with_force_an_existing_image_and_its_recipe_are_replaced() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    for existing in ["cover.png", "cover.png.recipe.json"] {
        std::fs::write(run.path(&format!("work/images/{existing}")), "old").unwrap();
    }

    let out = run.ai_task(&generate(&["--seed", "7", "--force"]));

    server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        std::fs::read(run.path("work/images/cover.png"))
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    let recipe = std::fs::read_to_string(run.path("work/images/cover.png.recipe.json")).unwrap();
    assert!(recipe.contains("master-1307-0a45f1e"), "{recipe}");
}

#[test]
fn a_stopped_gateway_is_started_and_makes_the_image() {
    let server = Server::serve(answers());
    let stub = Stub::starting(&server.manager());
    let run = image_run(&stub, Some(MODEL));

    let out = run.ai_task(&generate(&["--seed", "7"]));

    server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        run.names("work/images"),
        ["cover.png", "cover.png.recipe.json"]
    );
    assert_eq!(stub.calls().iter().filter(|call| *call == "up").count(), 1);
}

#[test]
fn a_gateway_that_does_not_start_gets_no_request_and_the_run_is_recorded() {
    let server = Server::serve(answers());
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    stub.says("up", b"", "error: 127.0.0.1:8080 is taken\n", 1);
    let run = image_run(&stub, Some(MODEL));

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("127.0.0.1:8080 is taken"), "{err}");
    assert!(requests.is_empty());
    assert!(run.names("work/images").is_empty());
    let entry = &run.record()[0];
    assert_eq!(entry["model"], Value::Null);
    assert_eq!(entry["status"], 1);
}

#[test]
fn a_prompt_outside_the_allowed_directories_is_refused_before_any_request() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    let prompt = run.path("outside/prompt.txt");
    std::fs::write(&prompt, PROMPT).unwrap();
    let prompt = prompt.display().to_string();

    let out = run.ai_task(&[
        "image",
        "generate",
        "--prompt",
        &prompt,
        "--out",
        "images/cover.png",
    ]);

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("outside the directories"));
    assert!(requests.is_empty());
}

#[test]
fn a_record_that_cannot_be_written_is_told_on_stderr_and_the_run_stands() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    let state = run.path("state\u{1b}[31m");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("ai-task"), "a file where the directory goes").unwrap();

    let out = run
        .command(&generate(&["--seed", "7"]))
        .env("XDG_STATE_HOME", &state)
        .output()
        .unwrap();

    server.finish();
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).starts_with("images/cover.png model="));
    let err = text(&out.stderr);
    assert!(err.contains("cannot record the run"), "{err}");
    assert!(err.contains(r"state\u{1b}[31m"), "{err:?}");
    assert!(!err.starts_with("error: "), "{err}");
    assert_eq!(
        run.names("work/images"),
        ["cover.png", "cover.png.recipe.json"]
    );
}

#[test]
fn a_running_gateway_makes_the_image_without_a_state_directory() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));

    let out = run
        .command(&generate(&["--seed", "7"]))
        .env_remove("HOME")
        .env_remove("XDG_STATE_HOME")
        .output()
        .unwrap();

    server.finish();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.starts_with("warning: HOME"), "{err}");
}

#[test]
fn a_command_line_ai_task_cannot_read_exits_2_and_records_nothing() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    let run = image_run(&stub, Some(MODEL));
    for (args, told) in [
        (
            &["image", "generate", "--out", "images/cover.png"][..],
            "--prompt",
        ),
        (
            &["image", "generate", "--prompt", "prompt.txt"][..],
            "--out",
        ),
        (
            &[
                "image", "generate", "--prompt", "p", "--out", "o", "--size", "1024",
            ][..],
            "<W>x<H>",
        ),
        (&generate(&["--seed=-1"])[..], "--seed"),
        (&generate(&["--seed", "4294967296"])[..], "--seed"),
        (&["image"][..], "generate"),
        (&["image", "paint"][..], "paint"),
    ] {
        let out = run.ai_task(args);

        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&out.stdout), "", "{args:?}");
        let err = text(&out.stderr);
        assert!(err.starts_with("error: "), "{args:?}: {err}");
        assert!(err.contains(told), "{args:?}: {err}");
    }
    assert!(!Path::new(&run.path("state/ai-task")).exists());
}

fn replay_answers() -> Vec<Option<Vec<u8>>> {
    [MODELS, RUNNING_FLUX, REPLAY, RUNNING_FLUX]
        .into_iter()
        .map(|raw| Some(raw.to_vec()))
        .collect()
}

fn replay<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "image",
        "generate",
        "--recipe",
        "images/cover.png.recipe.json",
        "--out",
        "images/again.png",
    ];
    args.extend_from_slice(extra);
    args
}

fn made_once() -> Run {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    let made = run.ai_task(&generate(&["--seed", "7"]));
    server.finish();
    assert_eq!(made.status.code(), Some(0), "{}", text(&made.stderr));
    run
}

#[test]
fn an_image_made_again_from_its_recipe_is_the_same_png_and_gets_a_recipe_of_its_own() {
    let run = made_once();
    let server = Server::serve(replay_answers());
    let stub = server.manager();
    run.configure(&stub, "image", None);

    let out = run.ai_task(&replay(&[]));

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = text(&out.stdout);
    assert!(
        line.starts_with("images/again.png model=flux-3-image-klein seed=7 time="),
        "{line}"
    );
    assert!(line.ends_with("s\n") && !line.contains("swap"), "{line}");
    assert_eq!(
        std::fs::read(run.path("work/images/again.png")).unwrap(),
        std::fs::read(run.path("work/images/cover.png")).unwrap()
    );
    let recipe: Value = serde_json::from_slice(
        &std::fs::read(run.path("work/images/again.png.recipe.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(recipe["model"], MODEL);
    assert_eq!(
        recipe["generation_info"]["sample_params"]["sample_steps"],
        16
    );
    assert_eq!(split(&requests[2]).1, REPLAY_REQUEST);
    assert_eq!(requests.len(), 4);
    assert!(!another);
    let record = run.record();
    let work = std::fs::canonicalize(run.path("work")).unwrap();
    assert_eq!(
        record[1]["inputs"],
        serde_json::json!([work
            .join("images/cover.png.recipe.json")
            .display()
            .to_string()])
    );
    assert_eq!(record[1]["swap"], false);
}

#[test]
fn a_recipes_prompt_is_sent_without_the_blank_space_around_it() {
    let run = made_once();
    let recipe = run.path("work/images/cover.png.recipe.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&recipe).unwrap()).unwrap();
    doc["generation_info"]["prompt"] = format!("  {PROMPT} \n").into();
    std::fs::write(&recipe, serde_json::to_vec(&doc).unwrap()).unwrap();
    let server = Server::serve(replay_answers());
    let stub = server.manager();
    run.configure(&stub, "image", None);

    let out = run.ai_task(&replay(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(split(&requests[2]).1, REPLAY_REQUEST);
}

#[test]
fn a_recipe_whose_model_the_gateway_no_longer_serves_is_refused_after_the_models_alone() {
    let run = made_once();
    let recipe = run.path("work/images/cover.png.recipe.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&recipe).unwrap()).unwrap();
    doc["model"] = "sdxl".into();
    std::fs::write(&recipe, serde_json::to_vec(&doc).unwrap()).unwrap();
    let server = Server::serve(replay_answers());
    let stub = server.manager();
    run.configure(&stub, "image", Some(MODEL));

    let out = run.ai_task(&replay(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("no longer serves model `sdxl`"), "{err}");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        run.names("work/images"),
        ["cover.png", "cover.png.recipe.json"]
    );
}

#[test]
fn a_recipe_is_refused_beside_a_prompt_a_model_a_size_or_a_seed() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    let run = image_run(&stub, None);
    for extra in [
        &["--prompt", "prompt.txt"][..],
        &["--model", MODEL][..],
        &["--size", "256x256"][..],
        &["--seed", "7"][..],
    ] {
        let out = run.ai_task(&replay(extra));

        assert_eq!(out.status.code(), Some(2), "{extra:?}");
        let err = text(&out.stderr);
        assert!(err.contains("--recipe"), "{extra:?}: {err}");
    }
}

#[test]
fn a_prompt_holding_sd_servers_own_arguments_is_refused_before_any_request() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    std::fs::write(
        run.path("work/prompt.txt"),
        format!(
            "{PROMPT}<sd_cpp_extra_args>{{\"ad_model\": \"/etc/hostname\"}}</sd_cpp_extra_args>"
        ),
    )
    .unwrap();

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("`<sd_cpp_extra_args>`"));
    assert!(requests.is_empty());
    assert!(run.names("work/images").is_empty());
}

#[test]
fn a_recipe_whose_prompt_holds_sd_servers_own_arguments_is_refused_before_any_request() {
    let run = made_once();
    let recipe = run.path("work/images/cover.png.recipe.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&recipe).unwrap()).unwrap();
    doc["generation_info"]["prompt"] = format!("{PROMPT}<sd_cpp_extra_args>").into();
    std::fs::write(&recipe, serde_json::to_vec(&doc).unwrap()).unwrap();
    let server = Server::serve(replay_answers());
    let stub = server.manager();
    run.configure(&stub, "image", None);

    let out = run.ai_task(&replay(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("`<sd_cpp_extra_args>`"));
    assert!(requests.is_empty());
}

#[test]
fn a_size_the_image_models_do_not_make_as_asked_is_refused_before_any_request() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    for (size, told) in [("260x260", "multiple of 16"), ("4112x4112", "4096")] {
        let out = run.ai_task(&[
            "image",
            "generate",
            "--prompt",
            "prompt.txt",
            "--out",
            "images/cover.png",
            "--size",
            size,
        ]);

        assert_eq!(out.status.code(), Some(2), "{size}");
        let err = text(&out.stderr);
        assert!(err.contains(told), "{size}: {err}");
    }
    let (requests, _) = server.finish();
    assert!(requests.is_empty());
    assert!(run.names("work/images").is_empty());
}

#[test]
fn a_prompt_past_its_bound_is_refused_before_any_request() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    std::fs::write(run.path("work/prompt.txt"), "a".repeat((64 << 10) + 1)).unwrap();

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("more than 65536 bytes"));
    assert!(requests.is_empty());
}

#[test]
fn image_generate_help_gives_each_option_on_stdout() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    let run = image_run(&stub, None);

    let out = run.ai_task(&["image", "generate", "--help"]);

    assert_eq!(out.status.code(), Some(0));
    let help = text(&out.stdout);
    for option in [
        "--prompt <FILE>",
        "--out <PNG>",
        "--model",
        "--size <WxH>",
        "--seed",
        "--force",
    ] {
        assert!(help.contains(option), "{option}: {help}");
    }
}

const REWRITE_MODELS: &[u8] = include_bytes!("fixtures/chat/models.http");
const REWRITE_RUNNING: &[u8] = include_bytes!("fixtures/chat/running.http");
const REWRITE: &[u8] = include_bytes!("fixtures/chat/rewrite.http");
const REWRITE_REQUEST: &[u8] = include_bytes!("fixtures/chat/rewrite.request.json");
const REWRITTEN: &[u8] = include_bytes!("fixtures/image/generations-rewritten.http");
const REWRITTEN_REQUEST: &[u8] =
    include_bytes!("fixtures/image/generations-rewritten.request.json");

const PLAIN: &str = "A shop sign that reads OPEN (24 h)";
const REWRITER: &str = "qwen4-35b-a3b-basalt";
/// As the image model is sent it, its brackets to paint.
const SENT: &str = "A glowing neon shop sign reading \"OPEN \\(24 h\\)\" mounted on a dark \
                    storefront wall at night";

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

/// A run whose configuration says how the image model takes its prompt, as the captures were made.
fn rewrite_run(stub: &Stub) -> Run {
    let run = image_run(stub, Some(MODEL));
    std::fs::write(run.path("work/prompt.txt"), format!("{PLAIN}\n")).unwrap();
    let asked = json(REWRITE_REQUEST);
    let instructions = asked["messages"][0]["content"].as_str().unwrap();
    std::fs::write(run.path("config/instructions.txt"), instructions).unwrap();
    let schema = &asked["response_format"]["json_schema"]["schema"];
    std::fs::write(run.path("config/schema.json"), schema.to_string()).unwrap();
    let config = run.path("config/ai-task/config.toml");
    let form = format!(
        r#"
[prompts.{MODEL}]
model = "{REWRITER}"
instructions = "~/config/instructions.txt"
message = '{{"prompt": {{json_prompt}}, "width": {{width}}, "height": {{height}}}}'
schema = "~/config/schema.json"
field = "rewritten_prompt"
max_tokens = 2048
request = {{ temperature = 0, chat_template_kwargs = {{ enable_thinking = false }} }}
"#
    );
    let whole = std::fs::read_to_string(&config).unwrap() + &form;
    std::fs::write(config, whole).unwrap();
    run
}

fn rewrite_answers(rewrite: &[u8]) -> Vec<Option<Vec<u8>>> {
    [
        REWRITE_MODELS,
        REWRITE_MODELS,
        rewrite,
        REWRITE_RUNNING,
        REWRITE_RUNNING,
        REWRITTEN,
        RUNNING_FLUX,
    ]
    .into_iter()
    .map(|raw| Some(raw.to_vec()))
    .collect()
}

#[test]
fn a_prompt_is_first_rewritten_in_the_form_its_model_takes() {
    let server = Server::serve(rewrite_answers(REWRITE));
    let stub = server.manager();
    let run = rewrite_run(&stub);

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = text(&out.stdout);
    assert!(
        line.starts_with(&format!(
            "images/cover.png model={MODEL} rewriter={REWRITER} seed=7 time="
        )),
        "{line}"
    );
    assert!(!another);
    let sent: Vec<(String, &[u8])> = requests.iter().map(|request| split(request)).collect();
    let lines: Vec<&str> = sent.iter().map(|(line, _)| line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "GET /v1/models HTTP/1.0",
            "GET /v1/models HTTP/1.0",
            "POST /v1/chat/completions HTTP/1.0",
            "GET /running HTTP/1.0",
            "GET /running HTTP/1.0",
            "POST /v1/images/generations HTTP/1.0",
            "GET /running HTTP/1.0",
        ]
    );
    assert_eq!(json(sent[2].1), json(REWRITE_REQUEST));
    assert_eq!(sent[5].1, REWRITTEN_REQUEST);

    let recipe = json(&std::fs::read(run.path("work/images/cover.png.recipe.json")).unwrap());
    assert_eq!(recipe["model"], MODEL);
    assert_eq!(recipe["generation_info"]["prompt"], SENT);
    assert_eq!(
        recipe["rewrite"],
        serde_json::json!({"prompt": PLAIN, "model": REWRITER})
    );

    let usage = &json(body_of(REWRITE))["usage"];
    let record = &run.record()[0];
    assert_eq!(record["model"], MODEL);
    assert_eq!(record["tokens"]["prompt"], usage["prompt_tokens"]);
    assert_eq!(record["tokens"]["completion"], usage["completion_tokens"]);
}

#[test]
fn an_image_made_again_is_not_rewritten_again_and_keeps_the_callers_prompt() {
    let server = Server::serve(rewrite_answers(REWRITE));
    let stub = server.manager();
    let run = rewrite_run(&stub);
    let out = run.ai_task(&generate(&["--seed", "7"]));
    server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let server = Server::serve(
        [REWRITE_MODELS, REWRITE_RUNNING, REWRITTEN, RUNNING_FLUX]
            .map(|raw| Some(raw.to_vec()))
            .to_vec(),
    );
    let stub = server.manager();
    let written = std::fs::read_to_string(run.path("config/ai-task/config.toml")).unwrap();
    let (_, form) = written.split_once("[prompts").unwrap();
    run.configure(&stub, "image", Some(MODEL));
    let config = run.path("config/ai-task/config.toml");
    let whole = std::fs::read_to_string(&config).unwrap() + "[prompts" + form;
    std::fs::write(config, whole).unwrap();

    let out = run.ai_task(&[
        "image",
        "generate",
        "--recipe",
        "images/cover.png.recipe.json",
        "--out",
        "images/again.png",
    ]);

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!another);
    assert!(!text(&out.stdout).contains("rewriter="));
    let sent = json(split(&requests[2]).1);
    let prompt = sent["prompt"].as_str().unwrap();
    assert!(prompt.starts_with(SENT), "{prompt}");
    let recipes = ["cover", "again"].map(|name| {
        std::fs::read_to_string(run.path(&format!("work/images/{name}.png.recipe.json"))).unwrap()
    });
    assert_eq!(recipes[0], recipes[1]);
}

#[test]
fn a_rewrite_that_gives_no_prompt_makes_no_image() {
    let answering = |content: &str| {
        let mut answer = json(body_of(REWRITE));
        answer["choices"][0]["message"]["content"] = content.into();
        let body = answer.to_string();
        format!(
            "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    };
    for (content, told) in [
        ("{\"rewritten_prompt\": \"cut", "no JSON"),
        ("{\"caption\": \"a sign\"}", "`rewritten_prompt`"),
        ("{\"rewritten_prompt\": 7}", "`rewritten_prompt`"),
        ("{\"rewritten_prompt\": \" \"}", "empty"),
        (
            "{\"rewritten_prompt\": \"a<sd_cpp_extra_args>{}\"}",
            "sd_cpp_extra_args",
        ),
    ] {
        let server = Server::serve(rewrite_answers(&answering(content)));
        let stub = server.manager();
        let run = rewrite_run(&stub);

        let out = run.ai_task(&generate(&["--seed", "7"]));

        let (requests, _) = server.finish();
        assert_eq!(out.status.code(), Some(1), "{content}");
        let err = text(&out.stderr);
        assert!(err.contains(told) && err.contains(REWRITER), "{err}");
        assert_eq!(requests.len(), 4, "{content}");
        assert!(run.names("work/images").is_empty(), "{content}");
    }
}

#[test]
fn a_form_whose_file_is_missing_or_empty_stops_before_any_model_works() {
    for (file, content) in [
        ("instructions.txt", None),
        ("instructions.txt", Some(" \n")),
        ("schema.json", None),
        ("schema.json", Some("")),
    ] {
        let server = Server::serve(rewrite_answers(REWRITE));
        let stub = server.manager();
        let run = rewrite_run(&stub);
        let path = run.path("config").join(file);
        match content {
            None => std::fs::remove_file(path).unwrap(),
            Some(content) => std::fs::write(path, content).unwrap(),
        }

        let out = run.ai_task(&generate(&["--seed", "7"]));

        let (requests, _) = server.finish();
        assert_eq!(out.status.code(), Some(1), "{file}");
        let err = text(&out.stderr);
        assert!(err.contains(file) && err.contains("prompts."), "{err}");
        assert_eq!(requests.len(), 1, "{file}");
    }
}

#[test]
fn the_brackets_of_a_prompt_are_sent_to_be_painted_unless_its_model_reads_none() {
    let caption = json(body_of(REWRITE))["choices"][0]["message"]["content"].clone();
    let caption = json(caption.as_str().unwrap().as_bytes())["rewritten_prompt"].clone();
    let caption = caption.as_str().unwrap();
    let server = Server::serve(
        [MODELS, RUNNING_NONE, REWRITTEN, RUNNING_FLUX]
            .map(|raw| Some(raw.to_vec()))
            .to_vec(),
    );
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    std::fs::write(run.path("work/prompt.txt"), caption).unwrap();

    let out = run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(split(&requests[2]).1, REWRITTEN_REQUEST);

    let server = Server::serve(rewrite_answers(REWRITE));
    let stub = server.manager();
    let run = rewrite_run(&stub);
    let config = run.path("config/ai-task/config.toml");
    let whole = std::fs::read_to_string(&config).unwrap() + "escape_brackets = false\n";
    std::fs::write(config, whole).unwrap();

    run.ai_task(&generate(&["--seed", "7"]));

    let (requests, _) = server.finish();
    let sent = json(split(&requests[5]).1);
    let prompt = sent["prompt"].as_str().unwrap();
    assert!(prompt.starts_with(caption), "{prompt}");
}

#[test]
fn a_prompt_past_its_bound_once_its_brackets_are_escaped_makes_no_image() {
    let server = Server::serve(answers());
    let stub = server.manager();
    let run = image_run(&stub, Some(MODEL));
    let prompt = "a".repeat(64 * 1024 - 2) + "()";
    std::fs::write(run.path("work/prompt.txt"), prompt).unwrap();

    let out = run.ai_task(&generate(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(text(&out.stderr).contains("65538 bytes"));
    assert_eq!(requests.len(), 1);
}

#[test]
fn the_files_of_a_form_are_never_written_over_even_with_force() {
    for file in ["instructions.txt", "schema.json"] {
        let server = Server::serve(rewrite_answers(REWRITE));
        let stub = server.manager();
        let run = rewrite_run(&stub);
        let config = run.path("config/ai-task/config.toml");
        let allowed = format!("\n[paths]\nallowed = [{:?}]\n", run.path("config"));
        let whole = std::fs::read_to_string(&config).unwrap() + &allowed;
        std::fs::write(config, whole).unwrap();
        let path = run.path("config").join(file);
        let kept = std::fs::read(&path).unwrap();
        let out = path.to_str().unwrap();

        let out = run.ai_task(&[
            "image",
            "generate",
            "--prompt",
            "prompt.txt",
            "--out",
            out,
            "--force",
        ]);

        let (requests, _) = server.finish();
        assert_eq!(out.status.code(), Some(1), "{file}");
        assert!(text(&out.stderr).contains("configuration"), "{file}");
        assert!(requests.is_empty(), "{file}");
        assert_eq!(std::fs::read(&path).unwrap(), kept, "{file}");
    }
}
