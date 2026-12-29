mod common;

use common::{Gateway as Server, Run, body_of, split, text};
use serde_json::{Value, json};

const MODELS: &[u8] = include_bytes!("fixtures/chat/models.http");

/// The capture, its first model given as a peer's, without what a peer leaves out.
fn with_a_peers_model() -> Vec<u8> {
    let mut list: Value = serde_json::from_slice(body_of(MODELS)).unwrap();
    let peers = list["data"][0].as_object_mut().unwrap();
    for field in ["status", "context_length", "capabilities"] {
        peers.remove(field).unwrap();
    }
    peers["id"] = "a peer's".into();
    format!("HTTP/1.0 200 OK\r\n\r\n{list}").into_bytes()
}

fn list(args: &[&str]) -> (String, Run) {
    let server = Server::serve(vec![Some(with_a_peers_model())]);
    let stub = server.manager();
    let run = Run::new(&stub, "text", None);

    let out = run.ai_task(args);

    let (requests, another) = server.finish();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(split(&requests[0]).0, "GET /v1/models HTTP/1.0");
    assert!(!another);
    (text(&out.stdout), run)
}

#[test]
fn each_model_is_listed_with_what_it_declares_and_unknown_for_what_it_does_not() {
    let (listed, run) = list(&["models"]);

    assert_eq!(listed.lines().count(), 25, "{listed}");
    for line in [
        "\"a peer's\" window=unknown status=unknown capabilities=none",
        "qwen4-35b-a3b-basalt window=524288 status=loaded capabilities=function_calling,vision",
        "gemma-4-31b window=26624 status=unloaded capabilities=function_calling",
        "flux-3-image-klein window=unknown status=unloaded \
         capabilities=image_generation,image_to_image,vision",
    ] {
        assert!(
            listed.lines().any(|listed| listed == line),
            "{line}\n{listed}"
        );
    }
    assert!(run.names("state").is_empty());
}

#[test]
fn the_models_are_listed_in_json_with_null_for_what_one_does_not_declare() {
    let (listed, _) = list(&["models", "--json"]);

    assert_eq!(listed.lines().count(), 1);
    let listed: Vec<Value> = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed.len(), 25);
    assert_eq!(
        listed[0],
        json!({"model": "a peer's", "window": null, "status": null, "capabilities": []})
    );
    let reader = json!({
        "model": "qwen4-35b-a3b-basalt",
        "window": 524_288,
        "status": "loaded",
        "capabilities": ["function_calling", "vision"],
    });
    assert!(listed.contains(&reader));
}

#[test]
fn a_gateway_that_refuses_the_list_is_told() {
    let server = Server::serve(vec![Some(
        include_bytes!("fixtures/gateway/unauthorized.http").to_vec(),
    )]);
    let stub = server.manager();
    let run = Run::new(&stub, "text", None);

    let out = run.ai_task(&["models"]);

    server.finish();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    assert!(text(&out.stderr).contains("`gateway.key_file`"));
}
