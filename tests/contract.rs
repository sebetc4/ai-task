mod common;

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ai_task::domain::gateway::{Status, loopback_destination};
use ai_task::domain::model::choose;
use ai_task::infrastructure::deadline::Deadline;
use ai_task::infrastructure::manager;
use common::{Gateway as Server, KEY, Stub, locate};

const TIMEOUT: Duration = Duration::from_secs(30);

fn deadline() -> Deadline {
    Deadline::starting_now(TIMEOUT)
}

const IMAGE: &str = "image_generation";

/// tests/fixtures/README.md says how to run the suite on another manager's captures.
fn folder() -> PathBuf {
    match std::env::var_os("AI_TASK_CONTRACT_DIR") {
        Some(dir) if dir.is_empty() => panic!(
            "AI_TASK_CONTRACT_DIR is set but empty: name the folder of captures, or unset it to \
             read ai-task's fixtures"
        ),
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
    }
}

fn read(path: &str) -> Vec<u8> {
    let file = folder().join(path);
    std::fs::read(&file)
        .unwrap_or_else(|err| panic!("cannot read the capture {}: {err}", file.display()))
}

struct Run {
    stdout: Vec<u8>,
    exit: i32,
}

fn run(name: &str) -> Run {
    let stdout = read(&format!("manager/{name}.json"));
    let exit = read(&format!("manager/{name}.exit"));
    let exit = std::str::from_utf8(&exit)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or_else(|| {
            panic!(
                "manager/{name}.exit holds no exit status: `{}`",
                exit.escape_ascii()
            )
        });
    Run { stdout, exit }
}

fn replay(run: &Run, stdout: &[u8]) -> Stub {
    Stub::new(stdout, "", run.exit)
}

/// Nothing is added, so that a field the capture lacks stays lacking.
fn rebased(stdout: &[u8], listen: SocketAddr, pid: u32) -> Vec<u8> {
    let Ok(mut doc) = serde_json::from_slice::<serde_json::Value>(stdout) else {
        return stdout.to_vec();
    };
    if let Some(gateway) = doc
        .get_mut("gateway")
        .and_then(serde_json::Value::as_object_mut)
    {
        let values: [(&str, serde_json::Value); 2] =
            [("listen", listen.to_string().into()), ("pid", pid.into())];
        for (field, value) in values {
            if let Some(held) = gateway.get_mut(field) {
                *held = value;
            }
        }
    }
    serde_json::to_vec_pretty(&doc).unwrap()
}

fn models_answer() -> Vec<u8> {
    let body = read("gateway/models.json");
    let mut answer = format!(
        "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(&body);
    answer
}

#[test]
fn the_running_status_gives_a_gateway_on_the_loopback() {
    let running = run("status-running");
    let stub = replay(&running, &running.stdout);

    let status = manager::status(&stub.manager(), deadline()).map_err(|err| format!("{err:#}"));

    let Ok(Status::Running { listen, .. }) = status else {
        panic!("the running capture is not read as a running gateway: {status:?}");
    };
    assert!(
        loopback_destination(listen).is_ok(),
        "the running capture's gateway listens on {listen}, off the loopback"
    );
}

#[test]
fn the_stopped_status_gets_no_connection_and_its_key_file_is_never_read() {
    let stopped = run("status-stopped");
    let stub = replay(&stopped, &stopped.stdout);

    let config = stub.config_with_key(TIMEOUT, None);

    let err = format!("{:#}", locate(&config).unwrap_err());
    assert!(err.contains("not running"), "{err}");
}

#[test]
fn the_running_status_gets_the_connection_and_the_key() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = listener.local_addr().unwrap();
    let running = run("status-running");
    let stub = replay(
        &running,
        &rebased(&running.stdout, listen, std::process::id()),
    );

    let config = stub.config(TIMEOUT);

    let connection = locate(&config)
        .and_then(|gateway| gateway.connect())
        .unwrap_or_else(|err| panic!("refused: {err:#}"));

    assert_eq!(connection.key.secret(), KEY);
    assert_eq!(connection.stream.peer_addr().unwrap(), listen);
}

#[test]
fn the_image_task_chooses_among_the_models_declaring_its_capability() {
    let server = Server::serve(vec![Some(models_answer())]);
    let running = run("status-running");
    let stub = replay(
        &running,
        &rebased(&running.stdout, server.listen, std::process::id()),
    );
    let config = stub.config(TIMEOUT);

    let models = locate(&config).and_then(|gateway| gateway.models());
    server.finish();

    let models = models.unwrap_or_else(|err| panic!("{err:#}"));
    let declaring: Vec<&str> = models
        .iter()
        .filter(|model| model.capabilities.contains(IMAGE))
        .map(|model| model.id.as_str())
        .collect();
    match choose("image", &[IMAGE], None, &models) {
        Ok(chosen) => assert_eq!([chosen.id.as_str()], declaring.as_slice()),
        Err(err) => {
            let err = format!("{err:#}");
            assert!(
                declaring.len() > 1,
                "{} model(s) declare `{IMAGE}`: {err}",
                declaring.len()
            );
            for id in &declaring {
                assert!(err.contains(&format!("`{id}`")), "{id}: {err}");
            }
        }
    }
    for id in declaring {
        assert_eq!(choose("image", &[IMAGE], Some(id), &models).unwrap().id, id);
    }
}
