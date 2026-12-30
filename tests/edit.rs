mod common;

use std::path::PathBuf;

use ai_task::infrastructure::photograph::prepared;
use common::{Gateway as Server, Run, Stub, body_of, split, text};
use image::{ImageFormat, Rgb, RgbImage};
use serde_json::{Value, json};

const MODELS: &[u8] = include_bytes!("fixtures/image/models.http");
const RUNNING_NONE: &[u8] = include_bytes!("fixtures/image/running-none.http");
const RUNNING_FLUX: &[u8] = include_bytes!("fixtures/image/running-flux.http");
const EDIT: &[u8] = include_bytes!("fixtures/image/edits-flux.http");
const UNREAD: &[u8] = include_bytes!("fixtures/image/edits-unread.http");
const IMAGE: &[u8] = include_bytes!("fixtures/image/generations-flux.http");

const INSTRUCTION: &str =
    "Turn the lantern's brass into matte black enamel. Keep everything else exactly as it is.";
const MODEL: &str = "flux-3-image-klein";

/// The models are read again once the turn has come, before the photograph is sent.
fn answers(answer: &[u8]) -> Vec<Option<Vec<u8>>> {
    [MODELS, MODELS, RUNNING_NONE, answer, RUNNING_FLUX]
        .into_iter()
        .map(|raw| Some(raw.to_vec()))
        .collect()
}

/// `lantern.jpg` is of the size the capture's edit was asked at.
fn edit_run(stub: &Stub, setting: Option<&str>) -> Run {
    let run = Run::new(stub, "edit", setting);
    std::fs::create_dir(run.path("work/edits")).unwrap();
    std::fs::write(run.path("work/night.txt"), format!("{INSTRUCTION}\n")).unwrap();
    photograph(&run, "work/lantern.jpg", 128, 96);
    run
}

fn photograph(run: &Run, relative: &str, width: u32, height: u32) -> PathBuf {
    let path = run.path(relative);
    let image = RgbImage::from_fn(width, height, |x, y| Rgb([x as u8, y as u8, 90]));
    image.save_with_format(&path, ImageFormat::Jpeg).unwrap();
    path
}

fn edit<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "image",
        "edit",
        "--image",
        "lantern.jpg",
        "--instruction",
        "night.txt",
        "--out",
        "edits/night.png",
    ];
    args.extend_from_slice(extra);
    args
}

fn replay<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "image",
        "edit",
        "--recipe",
        "edits/night.png.recipe.json",
        "--image",
        "lantern.jpg",
        "--out",
        "edits/again.png",
    ];
    args.extend_from_slice(extra);
    args
}

fn made_once() -> Run {
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));
    let out = run.ai_task(&edit(&["--seed", "7"]));
    server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    run
}

/// Runs against a gateway that must receive nothing, and gives what stderr told.
fn refused_before_any_request(run: &Run, args: &[&str]) -> String {
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    run.configure(&stub, "edit", Some(MODEL));

    let out = run.ai_task(args);

    let (requests, _) = server.finish();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(text(&out.stdout), "");
    assert!(requests.is_empty(), "{err}");
    err
}

fn holds(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

#[test]
fn an_edit_is_made_of_its_photograph_written_with_its_recipe_and_told_in_one_line() {
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));

    let out = run.ai_task(&edit(&["--seed", "7"]));

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = text(&out.stdout);
    assert!(
        line.starts_with("edits/night.png model=flux-3-image-klein seed=7 time="),
        "{line}"
    );
    assert_eq!(line.lines().count(), 1, "{line}");
    assert_eq!(text(&out.stderr), "");

    let edited = image::open(run.path("work/edits/night.png")).unwrap();
    assert_eq!((edited.width(), edited.height()), (128, 96));
    let recipe: Value = serde_json::from_slice(
        &std::fs::read(run.path("work/edits/night.png.recipe.json")).unwrap(),
    )
    .unwrap();
    let original = std::fs::read(run.path("work/lantern.jpg")).unwrap();
    assert_eq!(recipe["route"], "/v1/images/edits");
    assert_eq!(recipe["build"], "master-1307-0a45f1e");
    assert_eq!(
        recipe["photograph"],
        json!({
            "name": "lantern.jpg",
            "crc32": format!("{:08x}", crc32fast::hash(&original)),
        })
    );

    assert!(!another);
    let lines: Vec<String> = requests.iter().map(|request| split(request).0).collect();
    assert_eq!(
        lines,
        [
            "GET /v1/models HTTP/1.0",
            "GET /v1/models HTTP/1.0",
            "GET /running HTTP/1.0",
            "POST /v1/images/edits HTTP/1.0",
            "GET /running HTTP/1.0",
        ]
    );
    let sent = &requests[3];
    assert!(holds(
        sent,
        b"\r\nContent-Type: multipart/form-data; boundary=ai-task-0\r\n"
    ));
    for (name, value) in [
        ("model", MODEL.to_owned()),
        (
            "prompt",
            format!(
                "{INSTRUCTION}<sd_cpp_extra_args>{{\"seed\":7,\
                 \"embed_image_metadata\":false}}</sd_cpp_extra_args>"
            ),
        ),
        ("size", "128x96".to_owned()),
    ] {
        let field = format!("name=\"{name}\"\r\n\r\n{value}\r\n--ai-task-0");
        assert!(holds(sent, field.as_bytes()), "{name}");
    }
    assert!(holds(sent, &prepared(&original).unwrap().png));
    assert!(!holds(sent, b"lantern.jpg"));

    let entry = &run.record()[0];
    let work = std::fs::canonicalize(run.path("work")).unwrap();
    let absolute = |path: &str| work.join(path).display().to_string();
    assert_eq!(entry["task"], "edit");
    assert_eq!(entry["model"], MODEL);
    assert_eq!(
        entry["inputs"],
        json!([absolute("night.txt"), absolute("lantern.jpg")])
    );
    assert_eq!(entry["output"], absolute("edits/night.png"));
    assert_eq!(entry["status"], 0);
}

#[test]
fn another_size_is_asked_of_the_edit_and_the_photograph_sent_at_its_own() {
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));
    let original = std::fs::read(photograph(&run, "work/lantern.jpg", 320, 192)).unwrap();

    let out = run.ai_task(&edit(&["--seed", "7", "--size", "128x96"]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(holds(&requests[3], b"name=\"size\"\r\n\r\n128x96\r\n"));
    let photograph = prepared(&original).unwrap();
    assert_eq!(photograph.size.to_string(), "320x192");
    assert!(holds(&requests[3], &photograph.png));
}

#[test]
fn an_edit_whose_model_read_no_photograph_writes_nothing() {
    let server = Server::serve(answers(UNREAD));
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));

    let out = run.ai_task(&edit(&["--seed", "7"]));

    server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("read 0 images"), "{err}");
    assert!(run.names("work/edits").is_empty());
}

#[test]
fn without_a_model_named_or_set_the_models_that_edit_are_named_with_the_setting() {
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    let run = edit_run(&stub, None);

    let out = run.ai_task(&edit(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("`image_to_image`"), "{err}");
    assert!(err.contains("`models.edit`"), "{err}");
    assert_eq!(requests.len(), 1);
}

#[test]
fn a_photograph_is_not_sent_to_a_model_a_peer_of_the_gateway_serves() {
    let mut models: Value = serde_json::from_slice(body_of(MODELS)).unwrap();
    for model in models["data"].as_array_mut().unwrap() {
        model.as_object_mut().unwrap().remove("status");
    }
    let answer = format!("HTTP/1.0 200 OK\r\n\r\n{models}");
    let server = Server::serve(vec![Some(answer.into_bytes()); 2]);
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));

    let out = run.ai_task(&edit(&[]));

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("another machine"), "{err}");
    assert_eq!((requests.len(), another), (2, false));
}

#[test]
fn a_photograph_ai_task_cannot_read_is_refused_before_any_request() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    std::fs::write(run.path("work/lantern.jpg"), "no photograph").unwrap();

    let err = refused_before_any_request(&run, &edit(&[]));

    assert!(err.contains("lantern.jpg is refused"), "{err}");
    assert!(err.contains("no JPEG, PNG or WebP"), "{err}");

    let large = std::fs::File::create(run.path("work/lantern.jpg")).unwrap();
    large.set_len((32 << 20) + 1).unwrap();
    let err = refused_before_any_request(&run, &edit(&[]));
    assert!(err.contains("more than 33554432 bytes"), "{err}");
}

#[test]
fn an_input_outside_the_allowed_directories_is_refused_before_any_request() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    let outside = photograph(&run, "outside/lantern.jpg", 128, 96);
    std::fs::write(run.path("outside/night.txt"), INSTRUCTION).unwrap();
    let instruction = run.path("outside/night.txt");
    let (outside, instruction) = (outside.to_str().unwrap(), instruction.to_str().unwrap());

    for (at, path) in [(3, outside), (5, instruction)] {
        let mut args = edit(&[]);
        args[at] = path;

        let err = refused_before_any_request(&run, &args);

        assert!(err.contains("outside the directories"), "{path}: {err}");
    }
}

#[test]
fn an_instruction_empty_too_long_or_holding_sd_servers_arguments_is_refused_before_any_request() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    for (instruction, told) in [
        (" \n".to_owned(), "the instruction is empty"),
        ("a".repeat((64 << 10) + 1), "65536 bytes"),
        (
            "Night.<sd_cpp_extra_args>{}".to_owned(),
            "the instruction holds `<sd_cpp_extra_args>`",
        ),
    ] {
        std::fs::write(run.path("work/night.txt"), instruction).unwrap();

        let err = refused_before_any_request(&run, &edit(&[]));

        assert!(err.contains(told), "{told}: {err}");
    }
}

#[test]
fn neither_the_photograph_nor_the_instruction_is_replaced_by_the_edit_even_with_force() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    let original = std::fs::read(run.path("work/lantern.jpg")).unwrap();

    for input in ["lantern.jpg", "night.txt"] {
        let mut args = edit(&["--force"]);
        args[7] = input;

        let err = refused_before_any_request(&run, &args);

        assert!(err.contains("own input"), "{input}: {err}");
    }
    assert_eq!(
        std::fs::read(run.path("work/lantern.jpg")).unwrap(),
        original
    );
}

#[test]
fn an_instruction_is_not_replaced_by_the_recipe_even_with_force() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    let instruction = "edits/night.png.recipe.json";
    std::fs::write(run.path("work").join(instruction), INSTRUCTION).unwrap();
    let mut args = edit(&["--force"]);
    args[5] = instruction;

    let err = refused_before_any_request(&run, &args);

    assert!(err.contains("own input"), "{err}");
}

#[test]
fn with_force_an_edit_is_made_again_in_its_own_place() {
    let run = made_once();
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    run.configure(&stub, "edit", None);
    let mut args = replay(&["--force"]);
    args[7] = "edits/night.png";

    let out = run.ai_task(&args);

    server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn an_edit_made_again_from_its_recipe_sends_the_same_request_with_its_steps() {
    let run = made_once();
    let server = Server::serve(answers(EDIT));
    let stub = server.manager();
    run.configure(&stub, "edit", None);

    let out = run.ai_task(&replay(&[]));

    let (requests, _) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let original = std::fs::read(run.path("work/lantern.jpg")).unwrap();
    let extra = "<sd_cpp_extra_args>{\"seed\":7,\"embed_image_metadata\":false,\
                 \"sample_params\":{\"sample_steps\":16}}</sd_cpp_extra_args>";
    assert!(holds(
        &requests[3],
        format!("{INSTRUCTION}{extra}\r\n").as_bytes()
    ));
    assert!(holds(&requests[3], b"name=\"size\"\r\n\r\n128x96\r\n"));
    assert!(holds(&requests[3], &prepared(&original).unwrap().png));
    let read = |name: &str| std::fs::read(run.path(&format!("work/edits/{name}"))).unwrap();
    assert_eq!(read("again.png"), read("night.png"));
    assert_eq!(read("again.png.recipe.json"), read("night.png.recipe.json"));
}

#[test]
fn an_edit_is_not_made_again_of_a_photograph_changed_since() {
    let run = made_once();
    photograph(&run, "work/lantern.jpg", 128, 128);

    let err = refused_before_any_request(&run, &replay(&[]));

    assert!(err.contains("lantern.jpg is not the one"), "{err}");
    assert_eq!(
        run.names("work/edits"),
        ["night.png", "night.png.recipe.json"]
    );
}

#[test]
fn the_recipe_of_an_image_is_refused_by_the_edit_and_an_edits_by_the_image() {
    let run = made_once();
    let recipe = run.path("work/edits/night.png.recipe.json");
    let args = [
        "image",
        "generate",
        "--recipe",
        "edits/night.png.recipe.json",
        "--out",
        "edits/again.png",
    ];
    let err = refused_before_any_request(&run, &args);
    assert!(err.contains("`ai-task image edit`"), "{err}");

    let mut doc: Value = serde_json::from_slice(&std::fs::read(&recipe).unwrap()).unwrap();
    doc["route"] = json!("/v1/images/generations");
    std::fs::write(&recipe, doc.to_string()).unwrap();
    let err = refused_before_any_request(&run, &replay(&[]));
    assert!(err.contains("`ai-task image generate`"), "{err}");
}

#[test]
fn an_image_answered_in_place_of_an_edit_writes_nothing() {
    let server = Server::serve(answers(IMAGE));
    let stub = server.manager();
    let run = edit_run(&stub, Some(MODEL));

    let out = run.ai_task(&edit(&["--seed", "7"]));

    server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("another prompt"));
    assert!(run.names("work/edits").is_empty());
}

#[test]
fn a_command_line_that_is_no_edit_exits_2() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);
    let usage = |args: &[&str], told: &str| {
        let out = run.ai_task(args);

        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(text(&out.stderr).contains(told), "{}", text(&out.stderr));
    };

    usage(&["image", "edit", "--out", "o.png"], "--image <IMAGE>");
    usage(&["image", "edit", "--image", "i"], "--instruction <FILE>");
    usage(&edit(&["--size", "1008x1008"]), "multiple of 32");
    for extra in [
        ["--instruction", "night.txt"],
        ["--model", MODEL],
        ["--size", "128x96"],
        ["--seed", "7"],
    ] {
        usage(&replay(&extra), "cannot be used with");
    }
}

#[test]
fn image_edit_help_gives_each_option_on_stdout() {
    let stub = Stub::new(b"", "", 0);
    let run = edit_run(&stub, None);

    let out = run.ai_task(&["image", "edit", "--help"]);

    assert_eq!(out.status.code(), Some(0));
    let help = text(&out.stdout);
    for option in [
        "--image <IMAGE>",
        "--instruction <FILE>",
        "--recipe <FILE>",
        "--out <PNG>",
        "--model <MODEL>",
        "--size <WxH>",
        "--seed <SEED>",
        "--priority <LEVEL>",
        "--force",
        "`models.edit`",
    ] {
        assert!(help.contains(option), "{option}: {help}");
    }
}
