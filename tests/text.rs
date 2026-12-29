mod common;

use common::{Gateway as Server, Run, body_of, busy, split, text};
use serde_json::{Value, json};

const MODELS: &str = include_str!("fixtures/chat/models.http");
const RUNNING: &[u8] = include_bytes!("fixtures/chat/running.http");
const REASONING: &[u8] = include_bytes!("fixtures/chat/reasoning.http");
const REASONING_REQUEST: &str = include_str!("fixtures/chat/reasoning.request.json");
const IMAGE: &[u8] = include_bytes!("fixtures/chat/image-and-schema.http");
const IMAGE_REQUEST: &str = include_str!("fixtures/chat/image-and-schema.request.json");
const BOUND: &[u8] = include_bytes!("fixtures/chat/bound.http");
const PAST_WINDOW: &[u8] = include_bytes!("fixtures/chat/past-window.http");
const SCHEMA_REFUSED: &[u8] = include_bytes!("fixtures/chat/schema-refused.http");

const MODEL: &str = "qwen4-35b-a3b-basalt";
const IDENTITY: &str = "basalt/v0.11.0 Qwen4-35B-A3B-NVFP4.basalt";
const TITLE: &str = "Coffee and Wet Earth";

const ONE: [&str; 8] = [
    "text",
    "generate",
    "--instruction",
    "instruction.md",
    "--text",
    "note.txt",
    "--out",
    "answer.json",
];
const MANY: [&str; 6] = [
    "text",
    "generate",
    "--instruction",
    "instruction.md",
    "--requests",
    "requests.jsonl",
];

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

/// The text and the instruction of the captured request.
fn note() -> (String, String) {
    let message = json_of(REASONING_REQUEST.as_bytes())["messages"][0]["content"].clone();
    let (note, instruction) = message.as_str().unwrap().split_once("\n\n").unwrap();
    (note.to_owned(), instruction.to_owned())
}

fn models() -> Vec<u8> {
    MODELS.as_bytes().to_vec()
}

fn tokens(raw: &[u8]) -> (u64, u64) {
    let usage = &json_of(body_of(raw))["usage"];
    let count = |field: &str| usage[field].as_u64().unwrap();
    (count("prompt_tokens"), count("completion_tokens"))
}

struct Outcome {
    status: i32,
    stdout: String,
    stderr: String,
    run: Run,
    requests: Vec<Vec<u8>>,
    manager_runs: usize,
}

impl Outcome {
    fn written(&self, name: &str) -> Value {
        json_of(&std::fs::read(self.run.path("work").join(name)).unwrap())
    }

    fn sent(&self) -> Vec<String> {
        self.requests.iter().map(|sent| split(sent).0).collect()
    }

    fn body(&self, index: usize) -> &[u8] {
        split(&self.requests[index]).1
    }

    fn absolute(&self, name: &str) -> String {
        let work = std::fs::canonicalize(self.run.path("work")).unwrap();
        work.join(name).display().to_string()
    }

    fn assert_refused_with(&self, told: &str) {
        assert_eq!(self.status, 1, "{}", self.stderr);
        assert_eq!(self.stdout, "");
        assert!(self.stderr.contains(told), "{told}: {}", self.stderr);
        assert_eq!(self.stderr.lines().count(), 1, "{}", self.stderr);
        assert!(!self.run.names("work").contains(&"answer.json".to_owned()));
    }

    fn assert_refused_unasked_with(&self, told: &str) {
        self.assert_refused_with(told);
        assert_eq!(self.manager_runs, 0);
    }
}

fn generate_with(
    setting: Option<&str>,
    args: &[&str],
    answers: Vec<Vec<u8>>,
    prepare: impl FnOnce(&Run),
) -> Outcome {
    let server = Server::serve(answers.into_iter().map(Some).collect());
    let stub = server.manager();
    let run = Run::new(&stub, "text", setting);
    let (note, instruction) = note();
    std::fs::write(run.path("work/note.txt"), note + "\n").unwrap();
    std::fs::write(run.path("work/instruction.md"), instruction + "\n").unwrap();
    prepare(&run);

    let out = run.ai_task(args);

    let (requests, another) = server.finish();
    assert!(!another, "a request past the answers planned");
    Outcome {
        status: out.status.code().unwrap(),
        stdout: text(&out.stdout),
        stderr: text(&out.stderr),
        run,
        requests,
        manager_runs: stub.pids().len(),
    }
}

fn generate(args: &[&str], answers: Vec<Vec<u8>>) -> Outcome {
    generate_with(Some(MODEL), args, answers, |_| {})
}

/// A run over the note, once for each name, written as `<name>.json`.
fn generate_each(names: &[&str], answers: Vec<Vec<u8>>, prepare: impl FnOnce(&Run)) -> Outcome {
    let lines: String = names
        .iter()
        .map(|name| {
            format!(
                "{}\n",
                json!({"text": "note.txt", "out": format!("{name}.json")})
            )
        })
        .collect();
    generate_with(Some(MODEL), &MANY, answers, |run| {
        std::fs::write(run.path("work/requests.jsonl"), lines).unwrap();
        prepare(run);
    })
}

/// The image, the schema and the texts of the captured request, in their files.
fn write_captured_image(run: &Run) {
    let sent = json_of(IMAGE_REQUEST.as_bytes());
    let parts = &sent["messages"][0]["content"];
    let url = parts[0]["image_url"]["url"].as_str().unwrap();
    let mut image = std::fs::File::create(run.path("work/sheet.jpg")).unwrap();
    let base64 = url.strip_prefix("data:image/jpeg;base64,").unwrap();
    ai_task::infrastructure::base64::decode(base64.as_bytes(), &mut image).unwrap();
    std::fs::write(run.path("work/schema.json"), captured_schema()).unwrap();
    let message = parts[1]["text"].as_str().unwrap();
    let (text, instruction) = message.split_once("\n\n").unwrap();
    std::fs::write(run.path("work/note.txt"), text).unwrap();
    std::fs::write(run.path("work/instruction.md"), instruction).unwrap();
}

fn captured_schema() -> &'static str {
    let (_, schema) = IMAGE_REQUEST.split_once(r#""schema": "#).unwrap();
    schema.split_once(r#"}}, "reasoning_effort""#).unwrap().0
}

#[test]
fn an_answer_is_written_with_what_gave_it_and_told_in_one_line() {
    let outcome = generate(&ONE, vec![models(), REASONING.to_vec(), RUNNING.to_vec()]);

    let (read, wrote) = tokens(REASONING);
    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    let told = format!("answer.json model={MODEL} tokens={read}+{wrote} time=");
    assert!(outcome.stdout.starts_with(&told), "{}", outcome.stdout);
    assert!(outcome.stdout.ends_with("s\n"), "{}", outcome.stdout);
    assert_eq!(outcome.stdout.lines().count(), 1);
    assert_eq!(
        outcome.written("answer.json"),
        json!({"model": MODEL, "identity": IDENTITY, "answer": TITLE})
    );
    assert_eq!(
        outcome.sent(),
        [
            "GET /v1/models HTTP/1.0",
            "POST /v1/chat/completions HTTP/1.0",
            "GET /running HTTP/1.0"
        ]
    );
    assert_eq!(
        json_of(outcome.body(1)),
        json_of(REASONING_REQUEST.as_bytes())
    );
    assert_eq!(outcome.manager_runs, 1);

    let record = outcome.run.record();
    assert_eq!(record.len(), 1);
    assert_eq!(record[0]["task"], "text");
    assert_eq!(record[0]["model"], MODEL);
    assert_eq!(
        record[0]["inputs"],
        json!([
            outcome.absolute("instruction.md"),
            outcome.absolute("note.txt")
        ])
    );
    assert_eq!(record[0]["output"], outcome.absolute("answer.json"));
    assert_eq!(
        record[0]["tokens"],
        json!({"prompt": read, "completion": wrote})
    );
    assert_eq!(record[0]["swap"], false);
    assert_eq!(record[0]["status"], 0);
}

#[test]
fn an_image_and_a_schema_go_with_the_text_as_their_files_hold_them() {
    let args = [
        &ONE[..],
        &[
            "--image",
            "sheet.jpg",
            "--schema",
            "schema.json",
            "--no-reasoning",
            "--max-tokens",
            "16000",
        ],
    ]
    .concat();

    let outcome = generate_with(
        Some(MODEL),
        &args,
        vec![models(), IMAGE.to_vec(), RUNNING.to_vec()],
        write_captured_image,
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    let mut sent = json_of(IMAGE_REQUEST.as_bytes());
    sent["max_tokens"] = 16_000.into();
    assert_eq!(json_of(outcome.body(1)), sent);
    assert!(text(outcome.body(1)).contains(captured_schema()));
    let answer = outcome.written("answer.json")["answer"].clone();
    assert_eq!(
        json_of(answer.as_str().unwrap().as_bytes())["parts"][3]["shape"],
        "hexagon"
    );
    assert_eq!(
        outcome.run.record()[0]["inputs"],
        json!(
            ["instruction.md", "note.txt", "sheet.jpg", "schema.json"]
                .map(|name| outcome.absolute(name))
        )
    );
}

#[test]
fn without_a_model_named_or_set_the_models_to_choose_from_are_told_and_nothing_is_sent() {
    let outcome = generate_with(None, &ONE, vec![models()], |_| {});
    outcome.assert_refused_with("`models.text`");
    assert!(
        outcome.stderr.contains("`gemma-4-31b`"),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("`flux-3-image-klein`"));

    let with_image = [&ONE[..], &["--image", "sheet.jpg"]].concat();
    let outcome = generate_with(None, &with_image, vec![models()], write_captured_image);
    outcome.assert_refused_with("`vision`");
    assert!(
        !outcome.stderr.contains("`gemma-4-31b`"),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("`flux-3-image-klein`"));
}

#[test]
fn the_model_the_command_line_names_is_taken_over_the_setting() {
    let args = [&ONE[..], &["--model", MODEL]].concat();

    let outcome = generate_with(
        Some("gemma-4-31b"),
        &args,
        vec![models(), REASONING.to_vec(), RUNNING.to_vec()],
        |_| {},
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(json_of(outcome.body(1))["model"], MODEL);
}

#[test]
fn an_answer_cut_on_its_bound_or_from_another_model_is_refused_and_never_written() {
    let mut other = json_of(body_of(REASONING));
    other["model"] = "gemma-4-31b".into();
    let other = format!("HTTP/1.0 200 OK\r\n\r\n{other}").into_bytes();
    for (answer, told) in [
        (BOUND.to_vec(), "cut after 16 tokens"),
        (other, "`gemma-4-31b`"),
    ] {
        let outcome = generate(&ONE, vec![models(), answer]);

        outcome.assert_refused_with(told);
        assert!(!outcome.stderr.contains("kettle"), "{}", outcome.stderr);
        let record = outcome.run.record();
        assert_eq!(record[0]["status"], 1);
        assert_eq!(record[0]["model"], MODEL);
        assert_eq!(record[0]["tokens"], Value::Null);
    }
}

#[test]
fn a_prompt_past_the_window_is_told_with_its_size_the_window_and_what_to_do() {
    let outcome = generate(&ONE, vec![models(), PAST_WINDOW.to_vec()]);

    outcome.assert_refused_with("526311 tokens");
    assert!(outcome.stderr.contains("524288"), "{}", outcome.stderr);
    assert!(outcome.stderr.contains("shorten"), "{}", outcome.stderr);
}

#[test]
fn a_model_busy_with_another_request_is_asked_again() {
    let outcome = generate(
        &ONE,
        vec![models(), busy(0), REASONING.to_vec(), RUNNING.to_vec()],
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.requests.len(), 4);
}

#[test]
fn an_image_outside_the_allowed_directories_too_large_or_of_another_type_is_refused_unasked() {
    for (image, bytes, told) in [
        ("../outside/a.jpg", &b"\xff\xd8\xff"[..], "`paths.allowed`"),
        (
            "a.jpg",
            &[&b"\xff\xd8\xff"[..], &[0; 8 << 20]].concat(),
            "8388608 bytes",
        ),
        ("a.webp", b"RIFF\0\0\0\0WEBP", "no JPEG and no PNG"),
    ] {
        let args = [&ONE[..], &["--image", image]].concat();

        let outcome = generate_with(Some(MODEL), &args, Vec::new(), |run| {
            std::fs::write(run.path("work").join(image), bytes).unwrap();
        });

        outcome.assert_refused_unasked_with(told);
    }
}

#[test]
fn an_input_that_says_nothing_or_cannot_be_read_is_refused_unasked_by_its_name() {
    for (name, content, told) in [
        ("note.txt", &b" \n"[..], "the text is empty"),
        ("instruction.md", b"\n", "the instruction is empty"),
        ("note.txt", b"\xff\xfe", "no UTF-8 text"),
        ("schema.json", b"[]", "no JSON object"),
    ] {
        let args = [&ONE[..], &["--schema", "schema.json"]].concat();

        let outcome = generate_with(Some(MODEL), &args, Vec::new(), |run| {
            std::fs::write(run.path("work/schema.json"), "{}").unwrap();
            std::fs::write(run.path("work").join(name), content).unwrap();
        });

        outcome.assert_refused_unasked_with(told);
        assert!(outcome.stderr.contains(name), "{}", outcome.stderr);
    }
}

#[test]
fn a_request_that_fails_loses_no_other_answer_and_is_told_by_its_line() {
    let unloaded = MODELS.replace(
        r#""status":{"value":"loaded"}"#,
        r#""status":{"value":"unloaded"}"#,
    );
    let outcome = generate_each(
        &["first", "second", "third"],
        vec![
            unloaded.into_bytes(),
            REASONING.to_vec(),
            RUNNING.to_vec(),
            BOUND.to_vec(),
            REASONING.to_vec(),
        ],
        |_| {},
    );

    assert_eq!(outcome.status, 1, "{}", outcome.stdout);
    let (read, wrote) = tokens(REASONING);
    let told = format!(
        "requests.jsonl model={MODEL} answered=2 failed=1 tokens={}+{} time=",
        2 * read,
        2 * wrote
    );
    assert!(outcome.stdout.starts_with(&told), "{}", outcome.stdout);
    assert!(outcome.stdout.ends_with("s swap\n"), "{}", outcome.stdout);
    assert_eq!(outcome.stderr.lines().count(), 1, "{}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .starts_with("error: line 2: the answer of model"),
        "{}",
        outcome.stderr
    );
    assert_eq!(
        outcome.run.names("work"),
        [
            "first.json",
            "instruction.md",
            "note.txt",
            "requests.jsonl",
            "third.json"
        ]
    );
    for name in ["first.json", "third.json"] {
        assert_eq!(outcome.written(name)["answer"], TITLE);
        assert_eq!(outcome.written(name)["identity"], IDENTITY);
    }
    assert_eq!(outcome.manager_runs, 1);

    let record = outcome.run.record();
    let told =
        |field: &str| -> Vec<Value> { record.iter().map(|line| line[field].clone()).collect() };
    assert_eq!(told("status"), [0, 1, 0]);
    assert_eq!(told("swap"), [true, false, false]);
    assert_eq!(
        told("output"),
        ["first.json", "second.json", "third.json"].map(|name| outcome.absolute(name))
    );
}

#[test]
fn each_request_has_a_time_of_its_own() {
    // Each waits 1 s for a busy model: the three outlast the 3 s that one alone may take.
    let outcome = generate_each(
        &["first", "second", "third"],
        vec![
            models(),
            busy(1),
            REASONING.to_vec(),
            RUNNING.to_vec(),
            busy(1),
            REASONING.to_vec(),
            busy(1),
            REASONING.to_vec(),
        ],
        |run| {
            let config = run.path("config/ai-task/config.toml");
            let text = std::fs::read_to_string(&config).unwrap();
            assert!(text.contains("timeout = 30\n"));
            std::fs::write(&config, text.replace("timeout = 30\n", "timeout = 3\n")).unwrap();
        },
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
}

#[test]
fn every_request_answered_exits_0() {
    let outcome = generate_each(
        &["first", "second"],
        vec![
            models(),
            REASONING.to_vec(),
            RUNNING.to_vec(),
            REASONING.to_vec(),
        ],
        |_| {},
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert!(
        outcome.stdout.contains(" answered=2 failed=0 "),
        "{}",
        outcome.stdout
    );
    assert!(!outcome.stdout.contains("swap"), "{}", outcome.stdout);
}

#[test]
fn an_answer_already_there_is_kept_and_the_others_written() {
    let outcome = generate_each(
        &["first", "second"],
        vec![models(), REASONING.to_vec(), RUNNING.to_vec()],
        |run| std::fs::write(run.path("work/first.json"), "\"kept\"").unwrap(),
    );

    assert_eq!(outcome.status, 1);
    assert!(
        outcome.stderr.starts_with("error: line 1: ") && outcome.stderr.contains("`--force`"),
        "{}",
        outcome.stderr
    );
    assert_eq!(outcome.written("first.json"), "kept");
    assert_eq!(outcome.written("second.json")["answer"], TITLE);
}

#[test]
fn a_run_that_answered_none_ends_after_three_failures_in_a_row_for_one_cause() {
    let refused = || SCHEMA_REFUSED.to_vec();
    let outcome = generate_each(
        &["a", "b", "c", "d", "e", "f", "g", "h"],
        vec![
            models(),
            BOUND.to_vec(),
            BOUND.to_vec(),
            refused(),
            refused(),
            refused(),
        ],
        |_| {},
    );

    assert_eq!(outcome.status, 1);
    assert_eq!(outcome.stdout, "");
    let told: Vec<&str> = outcome.stderr.lines().collect();
    assert_eq!(told.len(), 7, "{}", outcome.stderr);
    assert!(told[4].contains("line 5"), "{}", outcome.stderr);
    assert!(
        told[5].contains("3 of 8 requests not sent"),
        "{}",
        outcome.stderr
    );
    assert_eq!(outcome.run.record().len(), 5);
}

#[test]
fn failures_that_are_each_requests_own_end_no_run_once_one_was_answered() {
    let image_refused = include_bytes!("fixtures/chat/image-refused.http").to_vec();
    for own in [BOUND.to_vec(), image_refused] {
        let outcome = generate_each(
            &["a", "b", "c", "d", "e"],
            vec![
                models(),
                REASONING.to_vec(),
                RUNNING.to_vec(),
                own.clone(),
                own.clone(),
                own,
                REASONING.to_vec(),
            ],
            |_| {},
        );

        assert!(
            outcome.stdout.contains(" answered=2 failed=3 "),
            "{}{}",
            outcome.stdout,
            outcome.stderr
        );
        assert!(!outcome.stderr.contains("not sent:"), "{}", outcome.stderr);
    }
}

#[test]
fn a_gateway_that_fails_three_requests_in_a_row_ends_the_run_whatever_was_answered() {
    let failed = include_bytes!("fixtures/gateway/start-failed.http").to_vec();

    let outcome = generate_each(
        &["a", "b", "c", "d", "e", "f"],
        vec![
            models(),
            REASONING.to_vec(),
            RUNNING.to_vec(),
            failed.clone(),
            failed.clone(),
            failed,
        ],
        |_| {},
    );

    assert!(
        outcome.stdout.contains(" answered=1 failed=3 "),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stderr.contains("2 of 6 requests not sent"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn two_requests_never_share_an_output_nor_read_one_another_writes_however_named() {
    for (lines, told) in [
        (
            "{\"text\": \"note.txt\", \"out\": \"answers/a.json\"}\n\
             {\"text\": \"note.txt\", \"out\": \"linked/../answers/a.json\"}\n",
            "line 2",
        ),
        (
            "{\"text\": \"note.txt\", \"out\": \"answers/a.json\"}\n\
             {\"text\": \"note.txt\", \"out\": \"linked/a.json\"}\n",
            "line 2",
        ),
        (
            "{\"text\": \"note.txt\", \"out\": \"answers/b.txt\"}\n\
             {\"text\": \"linked/b.txt\", \"out\": \"c.json\"}\n",
            "own input",
        ),
    ] {
        let args = [&MANY[..], &["--force"]].concat();

        let outcome = generate_with(Some(MODEL), &args, Vec::new(), |run| {
            std::fs::create_dir(run.path("work/answers")).unwrap();
            std::os::unix::fs::symlink("answers", run.path("work/linked")).unwrap();
            std::fs::write(run.path("work/requests.jsonl"), lines).unwrap();
        });

        outcome.assert_refused_unasked_with(told);
    }
}

#[test]
fn a_run_whose_last_three_requests_failed_for_one_cause_left_none_unsent() {
    let outcome = generate_each(
        &["a", "b", "c"],
        [&[models()][..], &vec![SCHEMA_REFUSED.to_vec(); 3]].concat(),
        |_| {},
    );

    assert_eq!(outcome.status, 1);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr.lines().count(), 4, "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("not sent:"), "{}", outcome.stderr);
}

#[test]
fn failures_for_causes_of_their_own_end_no_run_and_a_run_without_an_answer_prints_no_line() {
    let lines: String = (1..=4)
        .map(|n| format!("{{\"text\": \"missing-{n}\", \"out\": \"{n}.json\"}}\n"))
        .collect();

    let outcome = generate_with(Some(MODEL), &MANY, Vec::new(), |run| {
        std::fs::write(run.path("work/requests.jsonl"), lines).unwrap();
    });

    assert_eq!(outcome.status, 1);
    assert_eq!(outcome.stdout, "");
    let told: Vec<&str> = outcome.stderr.lines().collect();
    assert_eq!(told.len(), 5, "{}", outcome.stderr);
    for (index, line) in told[..4].iter().enumerate() {
        let number = index + 1;
        assert!(line.contains(&format!("line {number}: ")), "{line}");
        assert!(line.contains(&format!("missing-{number}")), "{line}");
    }
    assert!(told[4].contains("no request of requests.jsonl was answered"));
    assert_eq!(outcome.manager_runs, 0);
}

#[test]
fn a_model_that_reads_images_is_asked_as_soon_as_one_request_has_one() {
    let outcome = generate_with(None, &MANY, vec![models(); 1], |run| {
        write_captured_image(run);
        let lines = "{\"text\": \"note.txt\", \"out\": \"a.json\"}\n\
                     {\"text\": \"gone\", \"image\": \"sheet.jpg\", \"out\": \"b.json\"}\n";
        std::fs::write(run.path("work/requests.jsonl"), lines).unwrap();
    });

    assert!(outcome.stderr.contains("`vision`"), "{}", outcome.stderr);
}

#[test]
fn a_file_of_requests_that_cannot_be_read_is_refused_unasked_and_recorded_once() {
    let outcome = generate_each(&["a", "b", "a"], Vec::new(), |_| {});

    outcome.assert_refused_unasked_with("line 3");
    assert!(
        outcome.stderr.contains("requests.jsonl"),
        "{}",
        outcome.stderr
    );
    let record = outcome.run.record();
    assert_eq!(record.len(), 1);
    assert_eq!(record[0]["output"], Value::Null);
    assert_eq!(
        record[0]["inputs"],
        json!([
            outcome.absolute("instruction.md"),
            outcome.absolute("requests.jsonl")
        ])
    );
}

#[test]
fn a_file_the_run_reads_is_never_replaced_even_with_force() {
    for input in [
        "instruction.md",
        "note.txt",
        "schema.json",
        "sheet.jpg",
        "requests.jsonl",
        "other.txt",
    ] {
        let args = [&MANY[..], &["--schema", "schema.json", "--force"]].concat();
        let lines = format!(
            "{}\n{}\n",
            json!({"text": "note.txt", "image": "sheet.jpg", "out": input}),
            json!({"text": "other.txt", "out": "b.json"})
        );

        let outcome = generate_with(Some(MODEL), &args, Vec::new(), |run| {
            write_captured_image(run);
            std::fs::write(run.path("work/other.txt"), "another text").unwrap();
            std::fs::write(run.path("work/requests.jsonl"), &lines).unwrap();
        });

        outcome.assert_refused_unasked_with("own input");
    }
}

#[test]
fn an_answer_is_replaced_with_force() {
    let args = [&ONE[..], &["--force"]].concat();

    let outcome = generate_with(
        Some(MODEL),
        &args,
        vec![models(), REASONING.to_vec(), RUNNING.to_vec()],
        |run| std::fs::write(run.path("work/answer.json"), "old").unwrap(),
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.written("answer.json")["answer"], TITLE);
}

#[test]
fn a_command_line_that_names_no_request_or_two_kinds_exits_2() {
    let without_out = &ONE[..6];
    let both = [&ONE[..], &MANY[4..]].concat();
    let no_token = [&ONE[..], &["--max-tokens", "0"]].concat();
    for (args, told) in [
        (without_out, "--out"),
        (&MANY[..4], "--text"),
        (&both, "--requests"),
        (&no_token, "--max-tokens"),
    ] {
        let outcome = generate(args, Vec::new());

        assert_eq!(outcome.status, 2, "{}", outcome.stderr);
        assert!(outcome.stderr.contains(told), "{told}: {}", outcome.stderr);
    }
}
