mod common;

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use ai_task::infrastructure::deadline::seconds;
use ai_task::infrastructure::http::Content;
use common::{Gateway as Server, KEY, Stub, body_of, busy, locate};

const UNAUTHORIZED: &[u8] = include_bytes!("fixtures/gateway/unauthorized.http");
const UNKNOWN_MODEL: &[u8] = include_bytes!("fixtures/gateway/unknown-model.http");
const START_FAILED: &[u8] = include_bytes!("fixtures/gateway/start-failed.http");
const LOAD_TIMED_OUT: &[u8] = include_bytes!("fixtures/gateway/load-timed-out.http");
const BACKEND_DIED: &[u8] = include_bytes!("fixtures/gateway/backend-died.http");
const BACKEND_400: &[u8] = include_bytes!("fixtures/gateway/fake-backend-400.http");
const BACKEND_500: &[u8] = include_bytes!("fixtures/gateway/fake-backend-500.http");
const CHAT: &[u8] = include_bytes!("fixtures/gateway/chat-completion.http");
const CHAT_REQUEST: &[u8] = include_bytes!("fixtures/gateway/chat-completion.request.json");
const MODELS: &[u8] = include_bytes!("fixtures/gateway/models.http");

const ROUTE: &str = "/v1/chat/completions";
const MODEL: &str = "qwen3.8-27b";
const TIMEOUT: Duration = Duration::from_secs(30);

fn post(
    answers: Vec<Option<Vec<u8>>>,
    model: &str,
    timeout: Duration,
    limit: usize,
) -> (Result<Vec<u8>, String>, Vec<Vec<u8>>, bool) {
    let server = Server::serve(answers);
    let stub = server.manager();
    let config = stub.config(timeout);

    let result = locate(&config)
        .and_then(|gateway| gateway.post(ROUTE, model, Content::json(CHAT_REQUEST), limit))
        .map_err(|err| format!("{err:#}"));

    let (requests, another) = server.finish();
    (result, requests, another)
}

/// The budget pays the stub manager's start too, which a loaded machine makes longer than any fixed
/// one: it doubles until a request reaches the gateway.
fn once_the_gateway_is_reached<T>(attempt: impl Fn(Duration) -> Option<T>) -> (T, String) {
    let mut budget = Duration::from_millis(250);
    loop {
        if let Some(outcome) = attempt(budget) {
            return (outcome, seconds(budget));
        }
        budget *= 2;
        assert!(budget < TIMEOUT, "no request reached the gateway");
    }
}

#[test]
fn an_answer_from_the_model_asked_gives_its_body() {
    let (result, requests, another) = post(vec![Some(CHAT.to_vec())], MODEL, TIMEOUT, 1 << 20);

    assert_eq!(result.as_deref(), Ok(body_of(CHAT)));
    assert_eq!(requests.len(), 1);
    assert!(!another);
}

#[test]
fn the_request_carries_the_key_as_a_bearer_token_and_the_body_as_given() {
    let (_, requests, _) = post(vec![Some(CHAT.to_vec())], MODEL, TIMEOUT, 1 << 20);

    let request = String::from_utf8(requests[0].clone()).unwrap();
    assert!(
        request.starts_with("POST /v1/chat/completions HTTP/1.0\r\n"),
        "{request}"
    );
    assert!(
        request.contains(&format!("\r\nAuthorization: Bearer {KEY}\r\n")),
        "{request}"
    );
    assert!(!request.contains("Basic"), "{request}");
    assert!(request.ends_with(std::str::from_utf8(CHAT_REQUEST).unwrap()));
}

#[test]
fn each_failure_the_gateway_answers_is_told_as_what_to_do_and_not_sent_again() {
    for (raw, told) in [
        (UNAUTHORIZED, "`gateway.key_file`"),
        (UNKNOWN_MODEL, "run the command again"),
        (START_FAILED, "upstream command exited prematurely"),
        (LOAD_TIMED_OUT, "health check timed out"),
        (BACKEND_DIED, "without an answer"),
        (BACKEND_400, "refused the request"),
        (BACKEND_500, "fake failure 500"),
    ] {
        let (result, requests, another) = post(vec![Some(raw.to_vec())], MODEL, TIMEOUT, 1 << 20);

        let err = result.unwrap_err();
        assert!(err.contains(told), "{told}: {err}");
        assert!(!err.contains(KEY), "{told}: {err}");
        assert_eq!(requests.len(), 1, "{told}");
        assert!(!another, "{told}");
    }
}

#[test]
fn a_failure_the_gateways_log_explains_names_the_command_that_prints_it() {
    for raw in [START_FAILED, LOAD_TIMED_OUT, BACKEND_DIED, BACKEND_500] {
        let server = Server::serve(vec![Some(raw.to_vec())]);
        let stub = server.manager();
        let config = stub.config(TIMEOUT);

        let err = locate(&config)
            .and_then(|gateway| gateway.post(ROUTE, MODEL, Content::json(CHAT_REQUEST), 1 << 20))
            .map_err(|err| format!("{err:#}"))
            .unwrap_err();

        server.finish();
        let command = format!("`{} logs`", stub.manager().display());
        assert!(err.contains(&command), "{err}");
    }
}

#[test]
fn no_answer_in_time_is_told_as_a_load_and_the_request_not_sent_again() {
    let ((result, requests, another), budget) = once_the_gateway_is_reached(|budget| {
        let outcome = post(vec![None], MODEL, budget, 1 << 20);
        let sent_whole = outcome.1.iter().any(|sent| sent.ends_with(CHAT_REQUEST));
        sent_whole.then_some(outcome)
    });

    let err = result.unwrap_err();
    assert!(err.contains(&budget), "{err}");
    assert!(err.contains("loading"), "{err}");
    assert!(err.contains(&format!("`{MODEL}`")), "{err}");
    assert_eq!(requests.len(), 1);
    assert!(!another);
}

#[test]
fn a_success_whose_body_is_an_error_is_the_body_since_the_status_alone_tells_a_failure() {
    // The 500 capture given the status of a success, as llama-swap v271 answered a backend's
    // error to a request sent with `Expect: 100-continue`.
    let raw = [b"HTTP/1.0 200 OK", &BACKEND_500[25..]].concat();

    let (result, _, _) = post(vec![Some(raw.clone())], MODEL, TIMEOUT, 1 << 20);

    assert_eq!(result.as_deref(), Ok(body_of(&raw)));
}

#[test]
fn an_answer_past_the_limit_is_refused() {
    let (result, _, _) = post(vec![Some(CHAT.to_vec())], MODEL, TIMEOUT, 100);

    let err = result.unwrap_err();
    assert!(err.contains("612 bytes"), "{err}");
}

#[test]
fn a_redirect_is_not_followed() {
    let raw = b"HTTP/1.0 302 Found\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\n\r\n";

    let (result, requests, another) = post(vec![Some(raw.to_vec())], MODEL, TIMEOUT, 1 << 20);

    let err = result.unwrap_err();
    assert!(err.contains("redirect"), "{err}");
    assert_eq!(requests.len(), 1);
    assert!(!another);
}

#[test]
fn the_models_are_read_from_the_gateway() {
    let server = Server::serve(vec![Some(MODELS.to_vec())]);
    let stub = server.manager();
    let config = stub.config(TIMEOUT);

    let models = locate(&config)
        .and_then(|gateway| gateway.models())
        .map_err(|err| format!("{err:#}"));

    let (requests, _) = server.finish();
    let ids: Vec<String> = models.unwrap().into_iter().map(|model| model.id).collect();
    assert_eq!(ids, ["crash", "fake", "never", "slow"]);
    let request = String::from_utf8(requests[0].clone()).unwrap();
    assert!(
        request.starts_with("GET /v1/models HTTP/1.0\r\n"),
        "{request}"
    );
}

fn post_until_free(answers: Vec<Option<Vec<u8>>>) -> (Result<Vec<u8>, String>, Vec<Vec<u8>>) {
    let server = Server::serve(answers);
    let stub = server.manager();
    let config = stub.config(TIMEOUT);

    let result = locate(&config)
        .and_then(|gateway| gateway.post_until_free(ROUTE, MODEL, CHAT_REQUEST, 1 << 20))
        .map_err(|err| format!("{err:#}"));

    let (requests, _) = server.finish();
    (result, requests)
}

#[test]
fn a_request_a_busy_model_refuses_is_sent_again_until_it_is_taken() {
    let (result, requests) =
        post_until_free(vec![Some(busy(0)), Some(busy(0)), Some(CHAT.to_vec())]);

    assert_eq!(result.as_deref(), Ok(body_of(CHAT)));
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| *request == requests[0]));
}

#[test]
fn a_model_busy_past_the_budget_is_told_as_busy_and_not_as_an_error() {
    let (result, requests) = post_until_free(vec![Some(busy(3600))]);

    let err = result.unwrap_err();
    assert!(err.contains(&format!("model `{MODEL}` is busy")), "{err}");
    assert!(err.contains("`gateway.timeout` of 30 s"), "{err}");
    assert!(err.contains("run the command again"), "{err}");
    assert_eq!(requests.len(), 1);
}

#[test]
fn a_failure_other_than_a_busy_model_is_sent_once() {
    for raw in [BACKEND_500, START_FAILED, UNAUTHORIZED] {
        let (result, requests) = post_until_free(vec![Some(raw.to_vec()), Some(CHAT.to_vec())]);

        assert!(result.is_err());
        assert_eq!(requests.len(), 1);
    }
}

#[test]
fn a_request_that_does_not_wait_for_a_busy_model_is_sent_once() {
    let (result, requests, another) = post(
        vec![Some(busy(0)), Some(CHAT.to_vec())],
        MODEL,
        TIMEOUT,
        1 << 20,
    );

    let err = result.unwrap_err();
    assert!(err.contains("429"), "{err}");
    assert_eq!(requests.len(), 1);
    assert!(!another);
}

/// Larger than the loopback's socket buffers, so that its writing waits on the gateway's reading.
fn large_body() -> Vec<u8> {
    let mut body = b"{\"prompt\": \"".to_vec();
    body.resize(32 << 20, b'a');
    body.extend_from_slice(b"\"}");
    body
}

#[test]
fn a_timeout_past_the_clocks_range_is_no_deadline() {
    let server = Server::serve(vec![Some(MODELS.to_vec())]);
    let stub = server.manager();
    let config = stub.config(Duration::MAX);

    let models = locate(&config)
        .and_then(|gateway| gateway.models())
        .map_err(|err| format!("{err:#}"));

    server.finish();
    assert_eq!(models.map(|models| models.len()), Ok(4));
}

#[test]
fn an_answer_sent_before_a_large_body_is_read_is_told_not_the_broken_write() {
    LazyLock::force(&common::SCRIPT);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(listener.local_addr().unwrap(), std::process::id());
    let config = stub.config(TIMEOUT);
    // The gateway reads the head alone, answers 401 and closes, the body left unread.
    let gateway = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        stream.write_all(UNAUTHORIZED).unwrap();
    });

    let err = locate(&config)
        .and_then(|gateway| gateway.post(ROUTE, MODEL, Content::json(&large_body()), 1 << 20))
        .map_err(|err| format!("{err:#}"))
        .unwrap_err();

    gateway.join().unwrap();
    assert!(err.contains("401"), "{err}");
    assert!(err.contains("`gateway.key_file`"), "{err}");
}

#[test]
fn a_gateway_that_does_not_take_the_request_in_time_is_told_so_not_as_a_load() {
    LazyLock::force(&common::SCRIPT);
    // The kernel takes the connection, and nothing reads it before the request has failed.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let stub = Stub::running(listener.local_addr().unwrap(), std::process::id());
    let body = large_body();

    let (err, budget) = once_the_gateway_is_reached(|budget| {
        let config = stub.config(budget);
        let err = locate(&config)
            .and_then(|gateway| gateway.post(ROUTE, MODEL, Content::json(&body), 1 << 20))
            .map_err(|err| format!("{err:#}"))
            .unwrap_err();
        let (mut stream, _) = listener.accept().ok()?;
        stream.read_exact(&mut [0]).ok()?;
        Some(err)
    });

    assert!(err.contains("did not take the request whole"), "{err}");
    assert!(err.contains(&budget), "{err}");
    assert!(!err.contains("loading"), "{err}");
}

#[test]
fn a_manager_that_gives_no_answer_in_time_is_told_so_within_the_timeout() {
    let stub = Stub::new(b"", "", 0);
    // The stub prints its `stdout` file, here a FIFO no one writes: the manager hangs.
    let fifo = stub.manager().with_file_name("stdout");
    std::fs::remove_file(&fifo).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let config = stub.config(Duration::from_millis(250));

    let err = locate(&config)
        .and_then(|gateway| gateway.models())
        .map_err(|err| format!("{err:#}"))
        .unwrap_err();

    let pid = &stub.pids()[0];
    let stopped = !Path::new("/proc").join(pid).exists();
    // Opening the FIFO's other end lets the stub's `cat`, which outlives its shell, end.
    drop(OpenOptions::new().write(true).open(&fifo).unwrap());
    assert!(stopped, "the manager {pid} still runs");
    assert!(err.contains("manager"), "{err}");
    assert!(err.contains("0.25 s"), "{err}");
    assert!(err.contains("`gateway.timeout`"), "{err}");
}

const RUNNING_FLUX: &[u8] = include_bytes!("fixtures/image/running-flux.http");
const MODELS_TO_THE_CLOSE: &[u8] = include_bytes!("fixtures/image/models.http");

#[test]
fn the_requests_of_one_gateway_share_one_budget() {
    let server = Server::serve(vec![Some(MODELS.to_vec()), Some(RUNNING_FLUX.to_vec())]);
    let stub = server.manager();

    let (errors, budget) = once_the_gateway_is_reached(|budget| {
        let config = stub.config(budget);
        let gateway = locate(&config).ok()?;
        std::thread::sleep(budget);
        Some([
            gateway.models().unwrap_err(),
            gateway.running().unwrap_err(),
        ])
    });

    let (requests, another) = server.finish();
    for err in errors {
        let err = format!("{err:#}");
        assert!(
            err.contains(&format!("the run's `gateway.timeout` of {budget} ran out")),
            "{err}"
        );
    }
    assert!(requests.is_empty());
    assert!(!another);
}

#[test]
fn a_renewed_deadline_gives_the_next_request_a_whole_budget() {
    let server = Server::serve(vec![Some(MODELS.to_vec()); 8]);
    let stub = server.manager();

    let (models, _) = once_the_gateway_is_reached(|budget| {
        let config = stub.config(budget);
        let gateway = locate(&config).ok()?;
        std::thread::sleep(budget);
        gateway.renew_deadline();
        gateway.models().ok()
    });

    server.finish();
    assert!(!models.is_empty());
}

#[test]
fn a_run_of_several_requests_asks_the_manager_once() {
    let server = Server::serve(vec![
        Some(MODELS.to_vec()),
        Some(RUNNING_FLUX.to_vec()),
        Some(CHAT.to_vec()),
    ]);
    let stub = server.manager();
    let config = stub.config(TIMEOUT);
    let gateway = locate(&config).unwrap();

    gateway.models().unwrap();
    gateway.running().unwrap();
    gateway
        .post(ROUTE, MODEL, Content::json(CHAT_REQUEST), 1 << 20)
        .unwrap();

    let (requests, _) = server.finish();
    assert_eq!(requests.len(), 3);
    assert_eq!(stub.pids().len(), 1);
}

#[test]
fn a_socket_another_process_holds_at_a_later_request_is_refused_and_the_key_not_read() {
    LazyLock::force(&common::SCRIPT);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = listener.local_addr().unwrap();
    let stub = Stub::running(listen, std::process::id());
    let config = stub.config(TIMEOUT);
    let answering = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        common::read_request(&mut stream);
        stream.write_all(MODELS).unwrap();
        listener
    });
    let gateway = locate(&config).unwrap();
    gateway.models().unwrap();
    let mut other = Command::new("sleep")
        .arg("600")
        .stdin(OwnedFd::from(answering.join().unwrap()))
        .spawn()
        .unwrap();
    std::fs::remove_file(&config.key_file).unwrap();

    let result = gateway.running();

    other.kill().unwrap();
    other.wait().unwrap();
    let err = format!("{:#}", result.unwrap_err());
    assert!(err.contains(&listen.to_string()), "{err}");
    assert!(err.contains("no key was sent"), "{err}");
    assert!(err.contains("run the command again"), "{err}");
}

#[test]
fn running_gives_each_model_the_gateway_runs_through_a_check_of_its_own() {
    let server = Server::serve(vec![
        Some(MODELS_TO_THE_CLOSE.to_vec()),
        Some(RUNNING_FLUX.to_vec()),
    ]);
    let stub = server.manager();
    let config = stub.config(TIMEOUT);
    let gateway = locate(&config).unwrap();

    let models = gateway.models().unwrap();
    let running = gateway.running().unwrap();

    let (requests, _) = server.finish();
    assert_eq!(models.len(), 13);
    let models_running: Vec<&str> = running.iter().map(|run| run.model.as_str()).collect();
    assert_eq!(models_running, ["embeddinggemma-2", "flux-3-image-klein"]);
    assert!(running.iter().all(|run| run.state == "ready"));
    assert!(requests[0].starts_with(b"GET /v1/models HTTP/1.0\r\n"));
    assert!(requests[1].starts_with(b"GET /running HTTP/1.0\r\n"));
}
