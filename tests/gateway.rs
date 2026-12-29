mod common;

use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use ai_task::domain::gateway::Status;
use ai_task::infrastructure::deadline::Deadline;
use ai_task::infrastructure::gateway::Gateway;
use ai_task::infrastructure::http::Connection;
use ai_task::infrastructure::{manager, state};
use common::{
    DOCTOR, Gateway as Server, KEY, LEFTOVERS, RUNNING, Run, SCRIPT, STOPPED, Stub, body_of,
    locate, text,
};
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(30);

fn deadline() -> Deadline {
    Deadline::starting_now(TIMEOUT)
}

fn check(stub: &Stub, key_mode: Option<u32>) -> Result<Connection, String> {
    locate(&stub.config_with_key(TIMEOUT, key_mode))
        .and_then(|gateway| gateway.connect())
        .map_err(|err| format!("{err:#}"))
}

/// Never blocks: a connection shows as soon as `connect` returns, the kernel having queued it.
fn gateway() -> (TcpListener, SocketAddr) {
    LazyLock::force(&SCRIPT);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let listen = listener.local_addr().unwrap();
    (listener, listen)
}

fn no_connection(listener: &TcpListener) -> bool {
    matches!(listener.accept(), Err(err) if err.kind() == ErrorKind::WouldBlock)
}

/// `None` when no connection came.
fn received(listener: &TcpListener) -> Option<Vec<u8>> {
    let (mut client, _) = listener.accept().ok()?;
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

#[test]
fn a_stopped_gateway_gets_no_connection_and_its_key_file_is_never_read() {
    let (listener, _) = gateway();
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);

    let err = check(&stub, None).unwrap_err();

    assert!(err.contains("not running"), "{err}");
    assert!(no_connection(&listener));
}

const ASKED: &str = "status --json";

fn ensure_running(stub: &Stub) -> Result<(), String> {
    locate(&stub.config(TIMEOUT))
        .map(|_| ())
        .map_err(|err| format!("{err:#}"))
}

#[test]
fn a_stopped_gateway_is_started_and_then_takes_the_connection() {
    let (_listener, listen) = gateway();
    let stub = Stub::starting(&Stub::running(listen, std::process::id()));

    let connection = check(&stub, Some(0o600));

    assert!(connection.is_ok(), "{:?}", connection.err());
    assert_eq!(stub.calls(), [ASKED, ASKED, "up", ASKED]);
}

#[test]
fn a_gateway_that_stops_once_started_is_told_with_its_log() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    stub.says("up", b"", "", 0);

    let err = ensure_running(&stub).unwrap_err();

    assert!(
        err.contains(&format!("{} logs", stub.manager().display())),
        "{err}"
    );
}

#[test]
fn a_running_gateway_is_not_started() {
    let (_listener, listen) = gateway();
    let stub = Stub::running(listen, std::process::id());

    let started = ensure_running(&stub);

    assert_eq!(started, Ok(()));
    assert_eq!(stub.calls(), [ASKED]);
}

#[test]
fn a_gateway_another_run_started_meanwhile_is_not_started_again() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    stub.says("then", RUNNING.as_bytes(), "", 0);

    let started = ensure_running(&stub);

    assert_eq!(started, Ok(()));
    assert_eq!(stub.calls(), [ASKED, ASKED]);
}

#[test]
fn a_gateway_another_run_is_starting_is_waited_for_until_it_listens() {
    let (_listener, listen) = gateway();
    let unbound = "127.0.0.3:1".parse().unwrap();
    let stub = Stub::running(unbound, std::process::id());
    stub.says(
        "then",
        &Stub::running(listen, std::process::id()).stdout(),
        "",
        0,
    );

    let connection = check(&stub, Some(0o600));

    assert!(connection.is_ok(), "{:?}", connection.err());
    assert_eq!(stub.calls(), [ASKED, ASKED]);
}

#[test]
fn no_gateway_is_started_beside_model_servers_running_without_it() {
    let stub = Stub::new(LEFTOVERS.as_bytes(), "", 3);

    let err = ensure_running(&stub).unwrap_err();

    assert!(err.contains("llama-server (PID 4055734)"), "{err}");
    assert!(!err.contains("kill"), "{err}");
    assert_eq!(stub.calls(), [ASKED, ASKED]);
}

#[test]
fn a_start_that_fails_is_told_with_the_managers_words_and_the_checks_its_doctor_fails() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    stub.says("up", b"", "error: 127.0.0.1:8080 is taken\n", 1);
    stub.says("doctor", DOCTOR.as_bytes(), "", 1);

    let err = ensure_running(&stub).unwrap_err();

    assert!(err.contains("127.0.0.1:8080 is taken"), "{err}");
    assert!(
        err.contains("Gateway, Leftovers: left by an earlier gateway: PID 4055734"),
        "{err}"
    );
    assert!(!err.contains("earlyoom"), "{err}");
    assert!(!err.contains("kill"), "{err}");
    assert_eq!(stub.calls(), [ASKED, ASKED, "up", "doctor --json"]);
}

#[test]
fn a_start_that_fails_keeps_the_managers_words_when_its_doctor_cannot_be_read() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    stub.says("up", b"", "error: 127.0.0.1:8080 is taken\n", 1);
    stub.says("doctor", b"", "error: no inventory\n", 1);

    let err = ensure_running(&stub).unwrap_err();

    assert!(err.contains("127.0.0.1:8080 is taken"), "{err}");
    assert!(err.contains("no inventory"), "{err}");
}

#[test]
fn a_start_another_run_still_makes_when_the_time_is_spent_is_told_so() {
    let state = tempfile::tempdir().unwrap();
    let _held = state::lock(state.path(), deadline()).unwrap();

    let err = state::lock(state.path(), Deadline::starting_now(Duration::ZERO)).unwrap_err();

    assert!(format!("{err:#}").contains("another run"), "{err:#}");
}

#[test]
fn a_run_starts_the_gateway_once_another_is_done_with_it() {
    let state = tempfile::tempdir().unwrap();
    let held = state::lock(state.path(), deadline()).unwrap();

    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| state::lock(state.path(), deadline()).is_ok());
        drop(held);

        assert!(waiting.join().unwrap());
    });
}

const RUNNING_FLUX: &[u8] = include_bytes!("fixtures/image/running-flux.http");

fn flux_running(state: &str, proxy: &str) -> Option<Vec<u8>> {
    let mut doc: Value = serde_json::from_slice(body_of(RUNNING_FLUX)).unwrap();
    let mut flux = doc["running"][1].take();
    flux["state"] = state.into();
    flux["proxy"] = proxy.into();
    doc["running"] = vec![flux].into();
    Some(format!("HTTP/1.0 200 OK\r\n\r\n{doc}").into_bytes())
}

fn model_server() -> (TcpListener, String) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", server.local_addr().unwrap());
    (server, proxy)
}

fn stop(stub: &Stub, quiet: Duration) -> Result<bool, String> {
    Gateway::stop(&stub.config(TIMEOUT), &stub.state(), quiet).map_err(|err| format!("{err:#}"))
}

#[test]
fn a_gateway_at_rest_is_stopped() {
    let (_model, proxy) = model_server();
    let server = Server::serve(vec![flux_running("ready", &proxy)]);
    let stub = server.manager();
    stub.says("down", b"", "", 0);

    let stopped = stop(&stub, Duration::ZERO);

    server.finish();
    assert_eq!(stopped, Ok(true));
    assert_eq!(stub.calls(), [ASKED, "down"]);
}

#[test]
fn a_gateway_already_stopped_is_left_so() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);

    let stopped = stop(&stub, Duration::ZERO);

    assert_eq!(stopped, Ok(false));
    assert_eq!(stub.calls(), [ASKED]);
}

#[test]
fn a_gateway_another_run_is_starting_is_not_stopped_meanwhile() {
    let stub = Stub::new(STOPPED.as_bytes(), "", 3);
    let _starting = state::lock(&stub.state(), deadline()).unwrap();

    let err =
        Gateway::stop(&stub.config(Duration::ZERO), &stub.state(), Duration::ZERO).unwrap_err();

    assert!(format!("{err:#}").contains("another run"), "{err:#}");
    assert_eq!(stub.calls(), [""; 0]);
}

#[test]
fn a_gateway_whose_model_answers_a_request_is_left_running() {
    let (model, proxy) = model_server();
    let _request = TcpStream::connect(model.local_addr().unwrap()).unwrap();
    let server = Server::serve(vec![flux_running("ready", &proxy)]);
    let stub = server.manager();

    let err = stop(&stub, Duration::ZERO).unwrap_err();

    server.finish();
    assert!(err.contains("left running"), "{err}");
    assert!(err.contains("`flux-3-image-klein`"), "{err}");
    assert_eq!(stub.calls(), [ASKED]);
}

#[test]
fn a_gateway_whose_model_loads_is_left_running() {
    let (_model, proxy) = model_server();
    let server = Server::serve(vec![flux_running("starting", &proxy)]);
    let stub = server.manager();

    let err = stop(&stub, Duration::ZERO).unwrap_err();

    server.finish();
    assert!(err.contains("`flux-3-image-klein` is starting"), "{err}");
    assert_eq!(stub.calls(), [ASKED]);
}

#[test]
fn a_gateway_whose_work_ends_meanwhile_is_stopped() {
    let (_model, proxy) = model_server();
    let server = Server::serve(vec![
        flux_running("starting", &proxy),
        flux_running("ready", &proxy),
    ]);
    let stub = server.manager();
    stub.says("down", b"", "", 0);

    let stopped = stop(&stub, Duration::from_secs(30));

    server.finish();
    assert_eq!(stopped, Ok(true));
    assert_eq!(stub.calls(), [ASKED, "down"]);
}

#[test]
fn a_gateway_whose_models_server_cannot_be_told_is_left_running() {
    let server = Server::serve(vec![flux_running("ready", "")]);
    let stub = server.manager();

    let err = stop(&stub, Duration::ZERO).unwrap_err();

    server.finish();
    assert!(err.contains("`flux-3-image-klein`"), "{err}");
    assert_eq!(stub.calls(), [ASKED]);
}

#[test]
fn a_stop_that_fails_is_told_with_the_managers_words_and_the_checks_its_doctor_fails() {
    let (_model, proxy) = model_server();
    let server = Server::serve(vec![flux_running("ready", &proxy)]);
    let stub = server.manager();
    stub.says("down", b"", "error: PID 4055734 is still there\n", 1);
    stub.says("doctor", DOCTOR.as_bytes(), "", 1);

    let err = stop(&stub, Duration::ZERO).unwrap_err();

    server.finish();
    assert!(err.contains("PID 4055734 is still there"), "{err}");
    assert!(
        err.contains("Gateway, Leftovers: left by an earlier gateway: PID 4055734"),
        "{err}"
    );
    assert_eq!(stub.calls(), [ASKED, "down", "doctor --json"]);
}

#[test]
fn the_stop_is_told_in_one_line_and_never_recorded_as_a_delegation() {
    let (_model, proxy) = model_server();
    let server = Server::serve(vec![flux_running("ready", &proxy)]);
    let running = server.manager();
    running.says("down", b"", "", 0);
    let stopped = Stub::new(STOPPED.as_bytes(), "", 3);

    for (stub, line) in [
        (&running, "gateway stopped\n"),
        (&stopped, "gateway already stopped\n"),
    ] {
        let run = Run::new(stub, "image", None);

        let out = run.ai_task(&["gateway", "stop"]);

        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert_eq!(text(&out.stdout), line);
        assert_eq!(run.names("state/ai-task"), ["gateway.lock", "session.lock"]);
    }
    server.finish();
}

#[test]
fn a_port_another_process_holds_is_sent_nothing_and_the_key_file_is_never_read() {
    let (listener, listen) = gateway();
    // A child inherits no socket of std's, all opened close-on-exec.
    let mut other = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let stub = Stub::running(listen, other.id());

    let result = check(&stub, None);
    drop(other.stdin.take());
    other.wait().unwrap();

    let err = result.unwrap_err();
    assert!(err.contains(&listen.to_string()), "{err}");
    assert!(err.contains(&other.id().to_string()), "{err}");
    assert!(err.contains("no key"), "{err}");
    assert_eq!(received(&listener), Some(Vec::new()));
}

#[test]
fn a_gateway_whose_process_holds_its_socket_gets_the_connection_and_the_key() {
    let (listener, listen) = gateway();
    let stub = Stub::running(listen, std::process::id());

    let connection = check(&stub, Some(0o600));

    let connection = match connection {
        Ok(connection) => connection,
        Err(err) => panic!("refused: {err}"),
    };
    assert_eq!(connection.key.secret(), KEY);
    assert_eq!(connection.stream.peer_addr().unwrap(), listen);
    let (_, from) = listener.accept().unwrap();
    assert_eq!(from, connection.stream.local_addr().unwrap());
}

#[test]
fn a_key_file_another_account_can_read_is_not_sent() {
    let (listener, listen) = gateway();
    let stub = Stub::running(listen, std::process::id());

    let err = check(&stub, Some(0o644)).unwrap_err();

    assert!(err.contains("another account"), "{err}");
    assert!(!err.contains(KEY), "{err}");
    assert_eq!(received(&listener), Some(Vec::new()));
}

#[test]
fn a_gateway_on_an_address_off_the_loopback_gets_no_connection() {
    let stub = Stub::running("192.0.2.1:8080".parse().unwrap(), std::process::id());

    let err = check(&stub, Some(0o600)).unwrap_err();

    assert!(err.contains("loopback"), "{err}");
}

#[test]
fn the_managers_failure_is_told_with_its_stderr() {
    let stub = Stub::new(b"", "the gateway's record is unreadable\n", 1);

    let err = format!(
        "{:#}",
        manager::status(&stub.manager(), deadline()).unwrap_err()
    );

    assert!(err.contains("exit status 1"), "{err}");
    assert!(err.contains("the gateway's record is unreadable"), "{err}");
}

#[test]
fn a_manager_that_cannot_run_is_told_with_its_setting() {
    // Its spawn forks too: the script is written before it.
    LazyLock::force(&SCRIPT);
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("manager");

    let err = format!("{:#}", manager::status(&missing, deadline()).unwrap_err());

    assert!(err.contains(&missing.display().to_string()), "{err}");
    assert!(err.contains("gateway.manager"), "{err}");
}

#[test]
fn a_document_at_the_bound_is_read() {
    let mut stdout = RUNNING.as_bytes().to_vec();
    // JSON allows whitespace after the document: the capture padded to the bound, 1 MiB.
    stdout.resize(1 << 20, b' ');
    let stub = Stub::new(&stdout, "", 0);

    let status = manager::status(&stub.manager(), deadline()).map_err(|err| format!("{err:#}"));

    assert!(
        matches!(status, Ok(Status::Running { pid: 3026875, .. })),
        "{status:?}"
    );
}

#[test]
fn a_manager_printing_past_the_bound_is_refused() {
    let stub = Stub::new(&vec![b' '; 2 << 20], "", 0);

    let err = format!(
        "{:#}",
        manager::status(&stub.manager(), deadline()).unwrap_err()
    );

    assert!(err.contains("more than"), "{err}");
}
