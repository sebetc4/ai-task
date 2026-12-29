mod common;

use common::{Gateway as Server, Run, Stub, body_of, busy, split, text};
use serde_json::{Value, json};

const MODELS: &[u8] = include_bytes!("fixtures/embedding/models.http");
const PAIR: &[u8] = include_bytes!("fixtures/embedding/embeddinggemma-2-two-documents.http");
const PAIR_REQUEST: &[u8] =
    include_bytes!("fixtures/embedding/embeddinggemma-2-two-documents.request.json");
const QUERY: &[u8] = include_bytes!("fixtures/embedding/qwen3-embedding-0.6b-query.http");
const QUERY_REQUEST: &[u8] =
    include_bytes!("fixtures/embedding/qwen3-embedding-0.6b-query.request.json");
const COUNT_PAST_WINDOW: &[u8] =
    include_bytes!("fixtures/embedding/embeddinggemma-2-tokenize-past-window.http");

const GEMMA: &str = "embeddinggemma-2";
const QWEN: &str = "qwen3-embedding-0.6b";
const GEMMA_DOCUMENT_FORM: &str = "title: none | text: ";
const FILE_LIMIT: usize = 256 << 10;

const EMBED_DOCUMENTS: [&str; 8] = [
    "text",
    "embed",
    "--texts",
    "texts.jsonl",
    "--as",
    "document",
    "--out",
    "vectors.json",
];

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

fn lines(texts: &[&str]) -> String {
    (1..)
        .zip(texts)
        .map(|(line, text)| format!("{}\n", json!({"id": format!("text-{line}"), "text": text})))
        .collect()
}

fn pair_lines() -> String {
    let sent = json_of(PAIR_REQUEST);
    let texts: Vec<&str> = sent["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| input.as_str().unwrap())
        .map(|input| input.strip_prefix(GEMMA_DOCUMENT_FORM).unwrap())
        .collect();
    lines(&texts)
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
    fn output(&self) -> Value {
        json_of(&std::fs::read(self.run.path("work/vectors.json")).unwrap())
    }

    fn request_lines(&self) -> Vec<String> {
        self.requests.iter().map(|sent| split(sent).0).collect()
    }

    fn assert_refused_with(&self, told: &str) {
        assert_eq!(self.status, 1, "{}", self.stderr);
        assert_eq!(self.stdout, "");
        assert!(self.stderr.contains(told), "{told}: {}", self.stderr);
        assert_eq!(self.stderr.lines().count(), 1, "{}", self.stderr);
        assert_eq!(self.run.names("work"), ["texts.jsonl"]);
    }
}

fn embed_with(
    setting: Option<&str>,
    args: &[&str],
    texts: &str,
    answers: Vec<Vec<u8>>,
    prepare: impl FnOnce(&Run),
) -> Outcome {
    let server = Server::serve(answers.into_iter().map(Some).collect());
    let stub: Stub = server.manager();
    let run = Run::new(&stub, "embedding", setting);
    std::fs::write(run.path("work/texts.jsonl"), texts).unwrap();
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

fn embed_documents(texts: &str, answers: Vec<Vec<u8>>) -> Outcome {
    embed_with(Some(GEMMA), &EMBED_DOCUMENTS, texts, answers, |_| {})
}

fn pair_with(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut answer = json_of(body_of(PAIR));
    edit(&mut answer);
    format!("HTTP/1.0 200 OK\r\n\r\n{answer}").into_bytes()
}

#[test]
fn documents_are_embedded_in_one_request_written_with_what_made_them_and_told_in_one_line() {
    let outcome = embed_documents(&pair_lines(), vec![MODELS.to_vec(), PAIR.to_vec()]);

    let answer = json_of(body_of(PAIR));
    let tokens = &answer["usage"]["prompt_tokens"];
    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    let told = format!(
        "vectors.json model={GEMMA} role=document texts=2 dimension=768 tokens={tokens} time="
    );
    assert!(outcome.stdout.starts_with(&told), "{}", outcome.stdout);
    assert!(outcome.stdout.ends_with("s\n"), "{}", outcome.stdout);
    assert_eq!(outcome.stdout.lines().count(), 1);
    assert_eq!(outcome.stderr, "");

    let models = json_of(body_of(MODELS));
    let published = &models["data"][0]["meta"]["llamaswap"]["embedding"];
    let written = outcome.output();
    assert_eq!(written["model"], GEMMA);
    for field in ["identity", "dimension", "normalized"] {
        assert_eq!(written[field], published[field], "{field}");
    }
    assert_eq!(
        written["forms"],
        json!({"document": published["document"], "query": published["query"]})
    );
    assert_eq!(written["role"], "document");
    let vectors = written["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 2);
    for (index, vector) in vectors.iter().enumerate() {
        assert_eq!(vector["id"], format!("text-{}", index + 1));
        let components = |of: &Value| -> Vec<f32> { serde_json::from_value(of.clone()).unwrap() };
        assert_eq!(
            components(&vector["vector"]),
            components(&answer["data"][index]["embedding"])
        );
    }

    assert_eq!(
        outcome.request_lines(),
        ["GET /v1/models HTTP/1.0", "POST /v1/embeddings HTTP/1.0"]
    );
    assert_eq!(
        json_of(split(&outcome.requests[1]).1),
        json_of(PAIR_REQUEST)
    );
    assert_eq!(outcome.manager_runs, 1);

    let record = outcome.run.record();
    assert_eq!(record.len(), 1);
    let work = std::fs::canonicalize(outcome.run.path("work")).unwrap();
    let absolute = |path: &str| work.join(path).display().to_string();
    assert_eq!(record[0]["task"], "embedding");
    assert_eq!(record[0]["model"], GEMMA);
    assert_eq!(record[0]["inputs"], json!([absolute("texts.jsonl")]));
    assert_eq!(record[0]["output"], absolute("vectors.json"));
    assert_eq!(
        record[0]["tokens"],
        json!({"prompt": tokens, "completion": 0})
    );
    assert_eq!(record[0]["swap"], false);
    assert_eq!(record[0]["status"], 0);
}

#[test]
fn a_query_goes_in_its_form_to_the_model_the_command_line_names_over_the_setting() {
    let sent = json_of(QUERY_REQUEST);
    let (_, query) = sent["input"]
        .as_str()
        .unwrap()
        .split_once("Query:")
        .unwrap();
    let args = [
        "text",
        "embed",
        "--texts",
        "texts.jsonl",
        "--as",
        "query",
        "--out",
        "vectors.json",
        "--model",
        QWEN,
    ];

    let outcome = embed_with(
        Some(GEMMA),
        &args,
        &lines(&[query]),
        vec![MODELS.to_vec(), QUERY.to_vec()],
        |_| {},
    );

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains("role=query texts=1 dimension=1024 tokens=43"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.ends_with("s swap\n"), "{}", outcome.stdout);
    let body = json_of(split(&outcome.requests[1]).1);
    assert_eq!(body, json!({"model": QWEN, "input": [sent["input"]]}));
    assert_eq!(outcome.output()["role"], "query");
}

#[test]
fn without_a_model_named_or_set_the_embedding_models_are_named_and_no_text_is_sent() {
    let outcome = embed_with(
        None,
        &EMBED_DOCUMENTS,
        &pair_lines(),
        vec![MODELS.to_vec()],
        |_| {},
    );

    outcome.assert_refused_with("`models.embedding`");
    for model in [GEMMA, QWEN] {
        assert!(outcome.stderr.contains(&format!("`{model}`")), "{model}");
    }
}

#[test]
fn a_busy_model_is_asked_again_until_it_answers() {
    let outcome = embed_documents(&pair_lines(), vec![MODELS.to_vec(), busy(0), PAIR.to_vec()]);

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.requests.len(), 3);
    assert_eq!(outcome.requests[1], outcome.requests[2]);
}

#[test]
fn a_model_busy_past_the_budget_is_told_as_busy_and_nothing_is_written() {
    let outcome = embed_documents(&pair_lines(), vec![MODELS.to_vec(), busy(3600)]);

    outcome.assert_refused_with("is busy");
    assert_eq!(outcome.run.record()[0]["status"], 1);
}

#[test]
fn a_text_past_the_window_is_counted_in_its_form_and_refused_before_any_embedding() {
    let long = "a text that fills the window ".repeat(300);

    let outcome = embed_documents(
        &lines(&["a short text", &long]),
        vec![MODELS.to_vec(), busy(0), COUNT_PAST_WINDOW.to_vec()],
    );

    outcome.assert_refused_with("line 2 (14973 tokens)");
    assert_eq!(
        outcome.request_lines(),
        [
            "GET /v1/models HTTP/1.0",
            "POST /upstream/embeddinggemma-2/tokenize HTTP/1.0",
            "POST /upstream/embeddinggemma-2/tokenize HTTP/1.0",
        ]
    );
    assert_eq!(
        json_of(split(&outcome.requests[1]).1),
        json!({"content": format!("{GEMMA_DOCUMENT_FORM}{long}"), "add_special": true})
    );
}

#[test]
fn an_answer_that_is_not_the_one_asked_writes_nothing() {
    let another_model = pair_with(|answer| answer["model"] = QWEN.into());
    let missing_vector = pair_with(|answer| {
        answer["data"].as_array_mut().unwrap().pop();
    });
    let short_vector = pair_with(|answer| {
        answer["data"][0]["embedding"].as_array_mut().unwrap().pop();
    });
    for (answer, told) in [
        (another_model, "`qwen3-embedding-0.6b`"),
        (missing_vector, "one vector for each of the 2 texts"),
        (short_vector, "line 1 holds 767 components"),
    ] {
        let outcome = embed_documents(&pair_lines(), vec![MODELS.to_vec(), answer]);

        outcome.assert_refused_with(told);
    }
}

#[test]
fn a_file_of_texts_that_is_refused_is_told_by_its_line_and_the_gateway_not_asked() {
    let twice =
        "{\"id\": \"secret\", \"text\": \"one\"}\n{\"id\": \"secret\", \"text\": \"two\"}\n";
    for (texts, told) in [
        (String::new(), "no text"),
        ("{\"id\": \"a\"}\n".to_owned(), "line 1"),
        (twice.to_owned(), "line 2"),
        (lines(&["secret"; 1025]), "1025 texts"),
        (lines(&[&"secret".repeat(FILE_LIMIT / 6)]), "262144 bytes"),
    ] {
        let outcome = embed_documents(&texts, Vec::new());

        outcome.assert_refused_with(told);
        assert!(outcome.stderr.contains("texts.jsonl"), "{}", outcome.stderr);
        assert!(!outcome.stderr.contains("secret"), "{}", outcome.stderr);
        assert_eq!(outcome.manager_runs, 0, "{told}");
    }
}

#[test]
fn a_file_of_texts_at_its_bound_is_embedded() {
    let mut texts = pair_lines();
    texts.insert_str(0, &" ".repeat(FILE_LIMIT - texts.len()));

    let outcome = embed_documents(&texts, vec![MODELS.to_vec(), PAIR.to_vec()]);

    assert_eq!(outcome.status, 0, "{}", outcome.stderr);
}

#[test]
fn a_file_of_texts_outside_the_allowed_directories_is_refused_before_the_gateway_is_asked() {
    let mut args = EMBED_DOCUMENTS;
    args[3] = "../outside/texts.jsonl";

    let outcome = embed_with(Some(GEMMA), &args, "", Vec::new(), |run| {
        std::fs::write(run.path("outside/texts.jsonl"), pair_lines()).unwrap();
    });

    outcome.assert_refused_with("`paths.allowed`");
    assert_eq!(outcome.manager_runs, 0);
}

#[test]
fn existing_vectors_are_kept_unasked_and_replaced_with_force() {
    let keep = |run: &Run| std::fs::write(run.path("work/vectors.json"), "kept").unwrap();

    let kept = embed_with(
        Some(GEMMA),
        &EMBED_DOCUMENTS,
        &pair_lines(),
        Vec::new(),
        keep,
    );
    assert_eq!(kept.status, 1);
    assert!(kept.stderr.contains("`--force`"), "{}", kept.stderr);
    assert_eq!(kept.manager_runs, 0);
    let vectors = std::fs::read(kept.run.path("work/vectors.json")).unwrap();
    assert_eq!(vectors, b"kept");

    let forced = embed_with(
        Some(GEMMA),
        &[&EMBED_DOCUMENTS[..], &["--force"]].concat(),
        &pair_lines(),
        vec![MODELS.to_vec(), PAIR.to_vec()],
        keep,
    );
    assert_eq!(forced.status, 0, "{}", forced.stderr);
    assert_eq!(forced.output()["model"], GEMMA);
}

#[test]
fn the_texts_are_never_replaced_by_their_vectors_even_with_force() {
    for name in ["texts.jsonl", "linked.jsonl"] {
        let mut args = [&EMBED_DOCUMENTS[..], &["--force"]].concat();
        args[7] = name;

        let outcome = embed_with(Some(GEMMA), &args, &pair_lines(), Vec::new(), |run| {
            let texts = run.path("work/texts.jsonl");
            std::fs::hard_link(texts, run.path("work/linked.jsonl")).unwrap();
        });

        assert_eq!(outcome.status, 1, "{}", outcome.stdout);
        assert!(outcome.stderr.contains("own input"), "{}", outcome.stderr);
        assert_eq!(outcome.manager_runs, 0);
        let texts = std::fs::read_to_string(outcome.run.path("work/texts.jsonl")).unwrap();
        assert_eq!(texts, pair_lines());
    }
}

#[test]
fn a_role_left_out_or_unknown_exits_2() {
    let without_role = [&EMBED_DOCUMENTS[..4], &EMBED_DOCUMENTS[6..]].concat();
    let mut unknown = EMBED_DOCUMENTS;
    unknown[5] = "passage";
    for (args, told) in [(&without_role[..], "--as"), (&unknown[..], "`document`")] {
        let outcome = embed_with(Some(GEMMA), args, &pair_lines(), Vec::new(), |_| {});

        assert_eq!(outcome.status, 2, "{}", outcome.stderr);
        assert!(outcome.stderr.contains(told), "{}", outcome.stderr);
    }
}
