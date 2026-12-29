mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, SystemTime};

use ai_task::domain::model::Model;
use ai_task::domain::queue::{Demand, Level, State};
use ai_task::infrastructure::deadline::Deadline;
use ai_task::infrastructure::queue::{self, Asking, Ticket};
use ai_task::infrastructure::relay::{HOLD, Relay};
use common::{Gateway as Server, KEY, RUNNING, STOPPED, Stub, locate, read_request, split, text};
use serde_json::{Value, json};

const MODEL: &str = "qwen4-35b-a3b-basalt";
const STREAM: &str =
    "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\nX-Accel-Buffering: no\r\n\r\n";

fn model() -> Model {
    Model {
        id: MODEL.to_owned(),
        status: Some("loaded".to_owned()),
        ..Model::default()
    }
}

struct Session {
    address: SocketAddr,
    token: String,
    relay: Arc<Relay>,
    state: tempfile::TempDir,
}

fn asking(task: &'static str, level: Level) -> Asking {
    Asking {
        task,
        level,
        label: None,
        inside: None,
    }
}

impl Session {
    /// The relay outlives the test's process alone, so that what it reads does too.
    fn begin(stub: &Stub) -> Session {
        Session::begin_with(stub, &model(), HOLD)
    }

    fn begin_with(stub: &Stub, model: &Model, hold: Duration) -> Session {
        let state = tempfile::tempdir().unwrap();
        let demand = asking("session", Level::Normal).of(model).unwrap();
        let mut ticket = Ticket::enter(state.path(), demand);
        assert_eq!(ticket.take(SystemTime::now()), None);
        ticket.rest(None);
        let config = Box::leak(Box::new(stub.config(Duration::from_secs(30))));
        let relay = Relay::new(locate(config).unwrap(), model, ticket, hold).unwrap();
        let relay = Arc::new(relay);
        let token = relay.token().to_owned();
        Session {
            address: Arc::clone(&relay).listen().unwrap(),
            token,
            relay,
            state,
        }
    }

    /// As the other processes see it.
    fn queued(&self) -> Demand {
        let demands = queue::read(self.state.path()).demands;
        let mut sessions = demands.into_iter().filter(Demand::is_session);
        sessions.next().unwrap()
    }

    fn is_soon(&self, state: State) {
        let deadline = Deadline::starting_now(Duration::from_secs(10));
        while self.queued().state != state {
            assert!(!deadline.left().is_zero(), "never {state:?}");
            std::thread::yield_now();
        }
    }

    /// An image someone waits for.
    fn image(&self) -> Ticket {
        let flux = Model {
            id: "flux".to_owned(),
            ..model()
        };
        let demand = asking("image", Level::Interactive).of(&flux).unwrap();
        Ticket::enter(self.state.path(), demand)
    }

    /// Asked, its answer not read yet.
    fn send(&self) -> TcpStream {
        let mut client = self.connect();
        let request = self.request("POST /v1/messages", "", &asked());
        client.write_all(request.as_bytes()).unwrap();
        client
    }

    fn connect(&self) -> TcpStream {
        TcpStream::connect(self.address).unwrap()
    }

    fn request(&self, line: &str, headers: &str, body: &str) -> String {
        format!(
            "{line} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            self.address,
            self.token,
            body.len()
        )
    }

    fn ask(&self, line: &str, body: &str) -> (u16, String) {
        exchange(self.connect(), &self.request(line, "", body))
    }
}

fn exchange(mut client: TcpStream, request: &str) -> (u16, String) {
    client.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).unwrap_or("0").parse().unwrap();
    (status, answer)
}

/// The client's side ends with its request: a body announced longer never comes.
fn exchange_and_end(client: TcpStream, request: &str) -> (u16, String) {
    (&client).write_all(request.as_bytes()).unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    exchange(client, "")
}

fn message_of(answer: &str) -> String {
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["type"], "error");
    body["error"]["message"].as_str().unwrap().to_owned()
}

fn asked() -> String {
    json!({"model": MODEL, "stream": true, "messages": []}).to_string()
}

const LOADED: &[u8] = include_bytes!("fixtures/chat/running.http");
const UNLOADED: &[u8] = include_bytes!("fixtures/image/running-none.http");

/// Each answer comes after the model's state, which the relay asks before each request.
fn serve(answers: Vec<Vec<u8>>) -> Server {
    Server::serve(serve_answers(answers))
}

fn serve_answers(answers: Vec<Vec<u8>>) -> Vec<Option<Vec<u8>>> {
    let each = |answer| [Some(LOADED.to_vec()), Some(answer)];
    answers.into_iter().flat_map(each).collect()
}

/// The requests of the client, without what the relay asks for itself.
fn handed_on(server: Server) -> Vec<Vec<u8>> {
    let (requests, another) = server.finish();
    assert!(!another);
    let (running, handed_on) = requests
        .into_iter()
        .partition::<Vec<_>, _>(|request| request.starts_with(b"GET /running HTTP/1.0"));
    assert_eq!(running.len(), handed_on.len());
    handed_on
}

fn with_server(answers: Vec<Vec<u8>>) -> (Server, Stub, Session) {
    let server = serve(answers);
    let stub = server.manager();
    let session = Session::begin(&stub);
    (server, stub, session)
}

fn accept_after_its_state(gateway: &TcpListener) -> (TcpStream, SocketAddr) {
    let (mut state, _) = gateway.accept().unwrap();
    read_request(&mut state);
    state.write_all(LOADED).unwrap();
    drop(state);
    gateway.accept().unwrap()
}

fn assert_nothing_sent(server: Server) {
    let (requests, another) = server.finish();
    assert!(requests.is_empty() && !another, "{requests:?}");
}

#[test]
fn a_request_goes_on_with_its_body_alone_under_the_gateways_key_and_its_answer_comes_back() {
    for route in ["/v1/messages", "/v1/chat/completions", "/v1/responses"] {
        let sent = format!("{STREAM}data: one\n\ndata: [DONE]\n\n");
        let (server, _stub, session) = with_server(vec![sent.into_bytes()]);
        let headers =
            "anthropic-beta: a-form\r\nX-Api-Key: sk-ant-the-users-own\r\nCookie: a=b\r\n";
        let request = session.request(&format!("POST {route}?beta=true"), headers, &asked());

        let (status, answer) = exchange(session.connect(), &request);

        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "data: one\n\ndata: [DONE]\n\n");
        assert!(head.contains("Content-Type: text/event-stream"), "{head}");
        assert!(head.contains("Connection: close"), "{head}");
        assert!(!head.contains("X-Accel"), "{head}");

        let requests = handed_on(server);
        let (line, body) = split(&requests[0]);
        assert_eq!(line, format!("POST {route} HTTP/1.0"));
        assert_eq!(text(body), asked());
        let sent = text(&requests[0]);
        assert!(sent.contains(&format!("Authorization: Bearer {KEY}\r\n")));
        for left in ["anthropic-beta", "sk-ant", "Cookie", session.token.as_str()] {
            assert!(!sent.contains(left), "{left}: {sent}");
        }
    }
}

#[test]
fn an_answers_length_and_its_delay_are_handed_on_with_its_status() {
    let busy = common::busy(7);
    let (server, _stub, session) = with_server(vec![busy.clone()]);

    let (status, answer) = session.ask("POST /v1/messages", &asked());

    server.finish();
    let body = text(common::body_of(&busy));
    assert_eq!(status, 429);
    assert!(answer.contains("Retry-After: 7\r\n"), "{answer}");
    assert!(
        answer.contains(&format!("Content-Length: {}\r\n", body.len())),
        "{answer}"
    );
    assert!(answer.ends_with(&body), "{answer}");
}

#[test]
fn a_stream_is_handed_on_as_it_comes_before_it_ends() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    let (received, first_was_received) = channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = accept_after_its_state(&gateway);
        read_request(&mut stream);
        stream.write_all(STREAM.as_bytes()).unwrap();
        stream.write_all(b"data: first\n\n").unwrap();
        first_was_received.recv().unwrap();
        stream.write_all(b"data: last\n\n").unwrap();
    });
    let mut client = session.connect();
    client
        .write_all(
            session
                .request("POST /v1/responses", "", &asked())
                .as_bytes(),
        )
        .unwrap();

    let mut read = Vec::new();
    let mut byte = [0];
    while !read.ends_with(b"data: first\n\n") {
        client.read_exact(&mut byte).unwrap();
        read.push(byte[0]);
    }
    received.send(()).unwrap();
    client.read_to_end(&mut read).unwrap();

    assert!(text(&read).ends_with("data: first\n\ndata: last\n\n"));
    server.join().unwrap();
}

#[test]
fn a_client_that_leaves_has_its_request_closed_at_the_gateway() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    for begun in [false, true] {
        let mut client = session.connect();
        client
            .write_all(
                session
                    .request("POST /v1/messages", "", &asked())
                    .as_bytes(),
            )
            .unwrap();
        let (mut stream, _) = accept_after_its_state(&gateway);
        read_request(&mut stream);
        if begun {
            stream.write_all(STREAM.as_bytes()).unwrap();
            client.read_exact(&mut [0; 8]).unwrap();
        }

        client.shutdown(Shutdown::Both).unwrap();

        // Returns once the relay has closed its end.
        let ended = stream.read(&mut [0; 8]);
        assert!(matches!(ended, Ok(0) | Err(_)), "{begun}: {ended:?}");
    }
}

#[test]
fn a_request_without_the_sessions_token_is_refused_its_body_unread_and_nothing_sent() {
    let (server, _stub, session) = with_server(Vec::new());
    let token = &session.token;
    let near = format!("{}0", &token[..token.len() - 1]);
    let near = if near == *token {
        format!("{}1", &token[..token.len() - 1])
    } else {
        near
    };
    // The same bit wrong twice, which a sum of the differences would not see.
    let twice: String = (0..)
        .zip(token.bytes())
        .map(|(index, byte)| char::from(if index < 2 { byte ^ 1 } else { byte }))
        .collect();
    for given in [
        String::new(),
        "Authorization: Bearer \r\n".to_owned(),
        format!("Authorization: Bearer {KEY}\r\n"),
        format!("Authorization: Bearer {near}\r\n"),
        format!("Authorization: Bearer {twice}\r\n"),
        format!("Authorization: Bearer {token}0\r\n"),
        format!("Authorization: Basic {token}\r\n"),
        format!("X-Api-Key: {token}\r\n"),
    ] {
        // The body announced never comes: an answer shows that none was waited for.
        let request = format!("POST /v1/messages HTTP/1.1\r\n{given}Content-Length: 4096\r\n\r\n");

        let (status, answer) = exchange(session.connect(), &request);

        assert_eq!(status, 401, "{given}");
        assert!(message_of(&answer).contains("token"), "{answer}");
    }
    assert_nothing_sent(server);
}

#[test]
fn a_token_is_long_drawn_anew_and_no_two_sessions_share_it() {
    let (server, stub, session) = with_server(Vec::new());
    let another = Session::begin(&stub);

    assert_eq!(session.token.len(), 64);
    assert!(session.token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(session.token, another.token);
    assert!(session.address.ip().is_loopback());
    server.finish();
}

#[test]
fn every_other_route_or_method_is_refused_and_nothing_sent() {
    let (server, _stub, session) = with_server(Vec::new());
    for line in [
        "POST /api/models/unload",
        "GET /api/models/unload",
        "POST /upstream/qwen4-35b-a3b-basalt/v1/messages",
        "GET /running",
        "GET /v1/models",
        "GET /v1/messages",
        "DELETE /v1/messages",
        "POST /v1/messages/count_tokens",
        "POST /v1/messages/",
        "POST /v1/messages/../../api/models/unload",
        "POST /V1/messages",
        "POST //v1/messages",
        "POST /v1/%6dessages",
        "POST http://127.0.0.1/v1/messages",
        "POST /v1/images/generations",
        "POST /",
    ] {
        let (status, answer) = session.ask(line, &asked());

        assert_eq!(status, 404, "{line}");
        assert!(message_of(&answer).contains("/v1/messages"), "{answer}");
    }
    let (status, answer) = session.ask("HEAD /api/hello", "");
    assert_eq!(status, 404);
    assert!(answer.ends_with("\r\n\r\n"), "a HEAD has no body: {answer}");
    assert_nothing_sent(server);
}

#[test]
fn a_body_that_does_not_ask_the_sessions_model_alone_is_refused_and_nothing_sent() {
    let (server, _stub, session) = with_server(Vec::new());
    for body in [
        r#"{"model": "flux-3-image-klein"}"#.to_owned(),
        r#"{"messages": []}"#.to_owned(),
        format!(r#"{{"model": "{MODEL}", "model": "flux"}}"#),
        format!(r#"{{"model": "flux", "model": "{MODEL}"}}"#),
        format!(r#"{{"model": "{MODEL}", "Model": "flux"}}"#),
        format!(r#"{{"model": "{MODEL}", "\u006dodel": "flux"}}"#),
        format!(r#"{{"MODEL": "{MODEL}"}}"#),
        format!(r#"{{"model": ["{MODEL}"]}}"#),
        format!(r#"["{MODEL}"]"#),
        format!(r#"{{"model": "{MODEL}"}} {{}}"#),
        format!(r#"{{"model": "{MODEL}""#),
        String::new(),
    ] {
        let (status, answer) = session.ask("POST /v1/messages", &body);

        assert_eq!(status, 403, "{body}");
        assert!(
            message_of(&answer).contains(&format!("`{MODEL}`")),
            "{answer}"
        );
    }
    assert_nothing_sent(server);
}

#[test]
fn a_body_that_only_speaks_of_another_model_within_goes_on() {
    let body = json!({
        "metadata": {"model": "flux", "Model": 1},
        "model": MODEL,
        "messages": [{"model": "another"}],
    })
    .to_string();
    let (server, _stub, session) = with_server(vec![STREAM.as_bytes().to_vec()]);

    let (status, _) = session.ask("POST /v1/messages", &body);

    assert_eq!(status, 200);
    assert_eq!(text(split(&handed_on(server)[0]).1), body);
}

#[test]
fn a_request_past_a_bound_or_without_a_length_is_refused_and_the_next_one_served() {
    let (server, _stub, session) = with_server(vec![STREAM.as_bytes().to_vec()]);
    let token = format!("Authorization: Bearer {}\r\n", session.token);
    for (status, request) in [
        (411, format!("POST /v1/messages HTTP/1.1\r\n{token}\r\n")),
        (
            411,
            format!(
                "POST /v1/messages HTTP/1.1\r\n{token}Transfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n{{}}"
            ),
        ),
        (
            400,
            format!(
                "POST /v1/messages HTTP/1.1\r\n{token}Content-Length: 2\r\nContent-Length: 3\r\n\r\n{{}}"
            ),
        ),
        (
            400,
            format!("POST /v1/messages HTTP/1.1\r\n{token}Content-Length: +2\r\n\r\n{{}}"),
        ),
        (
            413,
            format!(
                "POST /v1/messages HTTP/1.1\r\n{token}Content-Length: {}\r\n\r\n",
                (128 << 20) + 1
            ),
        ),
        (400, "no request\r\n\r\n".to_owned()),
        // As long as a body may be, and not all there.
        (
            400,
            format!(
                "POST /v1/messages HTTP/1.1\r\n{token}Content-Length: {}\r\n\r\n",
                128 << 20
            ),
        ),
        (
            400,
            format!(
                "POST /v1/messages HTTP/1.1\r\n{token}X: {}\r\n\r\n",
                "a".repeat(64 << 10)
            ),
        ),
    ] {
        let shown = &request[..request.len().min(160)];

        let (given, answer) = exchange_and_end(session.connect(), &request);

        assert_eq!(given, status, "{shown}: {answer}");
        assert!(!message_of(&answer).contains(&session.token), "{answer}");
    }
    let (status, _) = session.ask("POST /v1/messages", &asked());
    assert_eq!(status, 200);
    assert_eq!(handed_on(server).len(), 1);
}

#[test]
fn connections_that_give_no_token_are_bounded_and_one_past_them_closed_at_once() {
    let (server, _stub, session) = with_server(Vec::new());
    let silent: Vec<TcpStream> = (0..32).map(|_| session.connect()).collect();

    let read = session.connect().read(&mut [0; 8]);

    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    silent[31].set_nonblocking(true).unwrap();
    let still_open = (&silent[31]).read(&mut [0; 8]).unwrap_err();
    assert_eq!(still_open.kind(), std::io::ErrorKind::WouldBlock);
    drop(silent);
    assert_nothing_sent(server);
}

fn stops(stub: &Stub) {
    stub.says("", STOPPED.as_bytes(), "", 3);
}

fn moves_to(stub: &Stub, server: &Server) {
    let mut doc: Value = serde_json::from_str(RUNNING).unwrap();
    doc["gateway"]["listen"] = server.listen.to_string().into();
    doc["gateway"]["pid"] = std::process::id().into();
    stub.says("", doc.to_string().as_bytes(), "", 0);
}

#[test]
fn a_gateway_that_restarted_is_found_again_and_asked_once() {
    let (first, stub, session) = with_server(vec![STREAM.as_bytes().to_vec()]);
    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);
    first.finish();
    let second = serve(vec![STREAM.as_bytes().to_vec(); 2]);
    moves_to(&stub, &second);

    for _ in 0..2 {
        assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);
    }

    assert_eq!(handed_on(second).len(), 2);
    assert_eq!(stub.calls(), ["status --json", "status --json"]);
}

#[test]
fn a_gateway_that_stopped_is_told_to_the_client_and_never_started() {
    let (server, stub, session) = with_server(Vec::new());
    server.finish();
    stops(&stub);

    let (status, answer) = session.ask("POST /v1/messages", &asked());

    let told = message_of(&answer);
    assert_eq!(status, 503);
    assert!(told.contains("stopped"), "{told}");
    assert!(told.contains("manager up"), "{told}");
    assert!(
        !stub.calls().contains(&"up".to_owned()),
        "{:?}",
        stub.calls()
    );
}

#[test]
fn a_key_file_another_account_can_read_is_told_and_nothing_sent() {
    let (server, stub, session) = with_server(Vec::new());
    stub.key_file(Some(0o644));

    let (status, answer) = session.ask("POST /v1/messages", &asked());

    assert_eq!(status, 503);
    assert!(message_of(&answer).contains("another account"), "{answer}");
    assert!(!answer.contains(KEY), "{answer}");
    let (requests, _) = server.finish();
    assert!(requests.iter().all(Vec::is_empty), "{requests:?}");
}

#[test]
fn a_gateway_that_ends_without_an_answer_is_told_to_the_client() {
    let (server, _stub, session) = with_server(vec![Vec::new()]);

    let (status, answer) = session.ask("POST /v1/messages", &asked());

    assert_eq!(status, 503);
    assert!(message_of(&answer).contains("answer"), "{answer}");
    server.finish();
}

#[test]
fn a_sessions_account_adds_its_answers_and_counts_a_load_and_an_answer_without_a_count() {
    let captures = [
        include_bytes!("fixtures/session/messages.http").to_vec(),
        include_bytes!("fixtures/session/responses.http").to_vec(),
        STREAM.as_bytes().to_vec(),
        STREAM.as_bytes().to_vec(),
        include_bytes!("fixtures/chat/schema-refused.http").to_vec(),
    ];
    let mut answers = serve_answers(captures.to_vec());
    answers[0] = Some(UNLOADED.to_vec());
    let server = Server::serve(answers);
    let stub = server.manager();
    let session = Session::begin(&stub);

    let statuses: Vec<u16> = captures
        .iter()
        .map(|_| session.ask("POST /v1/messages", &asked()).0)
        .collect();

    server.finish();
    assert_eq!(statuses, [200, 200, 200, 200, 400]);
    let account = session.relay.account();
    assert_eq!(account.requests, 5);
    assert_eq!(account.tokens.prompt, 11_838 + 9_368);
    assert_eq!(account.tokens.completion, 64 + 25);
    assert_eq!(account.cached, 11_782 + 9_313);
    assert_eq!(account.uncounted, 2);
    assert_eq!(account.loads, 1);
}

#[test]
fn a_connection_that_ended_leaves_its_room_to_another() {
    let (server, _stub, session) = with_server(vec![STREAM.as_bytes().to_vec()]);
    for _ in 0..40 {
        assert_eq!(session.ask("POST /", "").0, 404);
        assert_eq!(exchange(session.connect(), "GET / HTTP/1.1\r\n\r\n").0, 401);
    }

    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);
    handed_on(server);
}

#[test]
fn a_connection_refused_keeps_its_room_until_its_client_leaves() {
    let (server, _stub, session) = with_server(Vec::new());
    let refused: Vec<TcpStream> = (0..32)
        .map(|_| {
            let mut client = session.connect();
            client.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
            client
        })
        .collect();

    let read = session.connect().read(&mut [0; 8]);

    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    drop(refused);
    assert_nothing_sent(server);
}

#[test]
fn a_gateway_that_refuses_a_large_body_before_it_read_it_has_its_answer_handed_on() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    let server = std::thread::spawn(move || {
        let (mut stream, _) = accept_after_its_state(&gateway);
        stream.read_exact(&mut [0; 64]).unwrap();
        stream
            .write_all(b"HTTP/1.0 413 Too Large\r\nContent-Length: 9\r\n\r\ntoo large")
            .unwrap();
    });
    let body = json!({"model": MODEL, "text": "a".repeat(32 << 20)}).to_string();

    let (status, answer) = session.ask("POST /v1/messages", &body);

    server.join().unwrap();
    assert_eq!(status, 413, "{answer}");
    assert!(answer.ends_with("too large"), "{answer}");
}

#[test]
fn a_client_that_ends_on_its_last_event_has_its_answer_counted() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    let mut client = session.connect();
    client
        .write_all(
            session
                .request("POST /v1/messages", "", &asked())
                .as_bytes(),
        )
        .unwrap();
    let (mut stream, _) = accept_after_its_state(&gateway);
    read_request(&mut stream);
    let last = "data: {\"usage\": {\"input_tokens\": 5, \"output_tokens\": 3}}\n\n";
    stream
        .write_all(format!("{STREAM}{last}").as_bytes())
        .unwrap();
    let mut read = Vec::new();
    let mut byte = [0];
    while !read.ends_with(last.as_bytes()) {
        client.read_exact(&mut byte).unwrap();
        read.push(byte[0]);
    }

    // The gateway has not closed its end.
    drop(client);

    let account = session.relay.final_account();
    assert_eq!((account.tokens.prompt, account.uncounted), (5, 0));
}

#[test]
fn a_peers_model_is_never_counted_as_loaded() {
    let server = Server::serve(vec![
        Some(UNLOADED.to_vec()),
        Some(STREAM.as_bytes().to_vec()),
    ]);
    let stub = server.manager();
    let peers = Model {
        status: None,
        ..model()
    };
    let session = Session::begin_with(&stub, &peers, HOLD);

    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);

    server.finish();
    assert_eq!(session.relay.account().loads, 0);
}

const COUNTED: &[u8] = include_bytes!("fixtures/session/messages.http");

#[test]
fn a_higher_demand_passes_between_two_requests_and_the_session_held_meanwhile_goes_on() {
    let (server, _stub, session) = with_server(vec![COUNTED.to_vec(); 2]);
    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);
    assert_eq!(session.queued().state, State::Resting);
    assert_eq!(session.queued().begun.unwrap().tokens, 11_838 + 64);
    assert_eq!(session.relay.account().held, Duration::ZERO);

    let mut image = session.image();
    assert_eq!(image.take(SystemTime::now()), None);
    let mut client = session.send();
    session.is_soon(State::Waiting);
    assert_eq!(session.relay.account().requests, 1);
    std::thread::sleep(queue::LOOK);
    drop(image);

    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    assert!(session.relay.account().held > Duration::ZERO);
    assert_eq!(session.queued().state, State::Resting);
    assert_eq!(handed_on(server).len(), 2);
}

#[test]
fn a_request_under_way_is_never_cut_by_a_higher_demand_which_goes_once_it_ends() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    let mut client = session.send();
    let (mut stream, _) = accept_after_its_state(&gateway);
    read_request(&mut stream);
    stream.write_all(STREAM.as_bytes()).unwrap();

    let mut image = session.image();
    let before = image.take(SystemTime::now()).unwrap();

    assert_eq!(before.number, session.queued().number);
    stream.write_all(b"data: whole\n\n").unwrap();
    drop(stream);
    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    assert!(answer.ends_with("data: whole\n\n"), "{answer}");
    session.is_soon(State::Resting);
    assert_eq!(image.take(SystemTime::now()), None);
}

#[test]
fn a_request_held_too_long_is_refused_and_asked_again_waits_since_its_first_try() {
    let server = serve(vec![STREAM.as_bytes().to_vec()]);
    let stub = server.manager();
    let session = Session::begin_with(&stub, &model(), Duration::ZERO);
    let mut image = session.image();
    assert_eq!(image.take(SystemTime::now()), None);

    let tries: Vec<(u16, SystemTime)> = (0..2)
        .map(|_| {
            let (status, answer) = session.ask("POST /v1/messages", &asked());
            assert!(message_of(&answer).contains("`ai-task queue`"), "{answer}");
            assert_eq!(session.queued().state, State::Resting);
            (status, session.queued().since)
        })
        .collect();

    assert_eq!(tries[0], (503, tries[1].1));
    drop(image);
    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 200);
    assert_eq!(handed_on(server).len(), 1);
}

#[test]
fn a_client_that_leaves_while_it_is_held_has_nothing_sent_and_gives_its_rank_up() {
    let (server, _stub, session) = with_server(Vec::new());
    let mut image = session.image();
    assert_eq!(image.take(SystemTime::now()), None);
    let mut since = Vec::new();

    for _ in 0..2 {
        let client = session.send();
        session.is_soon(State::Waiting);
        since.push(session.queued().since);
        drop(client);
        session.is_soon(State::Resting);
    }

    assert!(since[0] < since[1]);
    assert_eq!(session.relay.account().requests, 0);
    assert_nothing_sent(server);
}

#[test]
fn the_requests_of_a_session_go_one_at_a_time() {
    let gateway = TcpListener::bind("127.0.0.1:0").unwrap();
    let stub = Stub::running(gateway.local_addr().unwrap(), std::process::id());
    let session = Session::begin(&stub);
    let clients = [session.send(), session.send()];
    let kept_by_no_other_demand = Duration::ZERO;

    for left in [true, false] {
        let (mut stream, _) = accept_after_its_state(&gateway);
        read_request(&mut stream);
        gateway.set_nonblocking(true).unwrap();
        std::thread::sleep(queue::LOOK * 2);
        assert!(gateway.accept().is_err(), "{left}");
        gateway.set_nonblocking(false).unwrap();
        stream.write_all(STREAM.as_bytes()).unwrap();
    }

    for mut client in clients {
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }
    assert_eq!(session.relay.account().held, kept_by_no_other_demand);
}

#[test]
fn a_request_that_fails_leaves_the_session_at_rest() {
    let (server, stub, session) = with_server(Vec::new());
    server.finish();
    stops(&stub);

    assert_eq!(session.ask("POST /v1/messages", &asked()).0, 503);

    assert_eq!(session.queued().state, State::Resting);
    assert_eq!(session.image().take(SystemTime::now()), None);
}
