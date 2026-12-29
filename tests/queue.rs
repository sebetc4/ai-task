mod common;

use std::process::{Child, Output, Stdio};
use std::time::{Duration, SystemTime};

use ai_task::application::Turns;
use ai_task::domain::model::Model;
use ai_task::domain::queue::{Level, State};
use ai_task::infrastructure::queue::{Asking, LOOK, TaskTurns};
use common::{Gateway as Server, Run, Stub, body_of, locate, split, text};
use serde_json::{Value, json};

const MODELS: &[u8] = include_bytes!("fixtures/chat/models.http");
const LOADED: &[u8] = include_bytes!("fixtures/chat/running.http");
const ANSWER: &[u8] = include_bytes!("fixtures/chat/reasoning.http");
const MODEL: &str = "qwen4-35b-a3b-basalt";

struct Bench {
    run: Run,
    stub: Stub,
    server: Server,
}

impl Bench {
    fn new(answers: &[&[u8]]) -> Bench {
        let server = Server::serve(answers.iter().map(|raw| Some(raw.to_vec())).collect());
        let stub = server.manager();
        let run = Run::new(&stub, "text", Some(MODEL));
        Bench { run, stub, server }
    }

    fn starts(&self, args: &[&str], session: Option<&str>) -> Child {
        let mut command = self.run.command(args);
        command
            .envs(session.map(|number| ("AI_TASK_SESSION", number)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().unwrap()
    }

    /// Asks an answer on a text whose words are its name.
    fn asks(&self, name: &str, options: &[&str], session: Option<&str>) -> Child {
        let (file, out) = (format!("{name}.txt"), format!("{name}.json"));
        std::fs::write(self.run.path("work").join(&file), name).unwrap();
        let args = [
            "text",
            "generate",
            "--instruction",
            &file,
            "--text",
            &file,
            "--out",
            &out,
        ];
        self.starts(&[&args[..], options].concat(), session)
    }

    /// A file of requests, one a name.
    fn asks_each(&self, names: &[&str]) -> Child {
        let work = self.run.path("work");
        let mut lines = String::new();
        for name in names {
            std::fs::write(work.join(format!("{name}.txt")), name).unwrap();
            let line = json!({"text": format!("{name}.txt"), "out": format!("{name}.json")});
            lines.push_str(&format!("{line}\n"));
        }
        std::fs::write(work.join("each.txt"), "each").unwrap();
        std::fs::write(work.join("requests.jsonl"), lines).unwrap();
        let args = [
            "text",
            "generate",
            "--instruction",
            "each.txt",
            "--requests",
            "requests.jsonl",
        ];
        self.starts(&args, None)
    }

    /// Once `child` is in the queue, behind the demand that a test keeps there.
    fn queues(&self, mut child: Child) -> Child {
        while !self
            .run
            .queued()
            .iter()
            .any(|demand| demand.pid == child.id())
        {
            assert_eq!(child.try_wait().unwrap(), None, "it ended before");
            std::thread::yield_now();
        }
        child
    }

    /// The names of the texts answered, in their order.
    fn answered(self) -> Vec<String> {
        let (requests, another) = self.server.finish();
        assert!(!another, "a request past the answers planned");
        let sent = requests.iter().map(|sent| split(sent));
        sent.filter(|(line, _)| line.starts_with("POST"))
            .map(|(_, body)| {
                let body: Value = serde_json::from_slice(body).unwrap();
                let message = body["messages"][0]["content"].as_str().unwrap();
                message.split('\n').next().unwrap().to_owned()
            })
            .collect()
    }
}

fn ends_well(child: Child) -> Output {
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    out
}

/// The model as a peer's, whose load is asked of no one: what a run asks does not depend on the moment
/// its turn comes.
fn peers_models() -> Vec<u8> {
    let mut list: Value = serde_json::from_slice(body_of(MODELS)).unwrap();
    for model in list["data"].as_array_mut().unwrap() {
        model.as_object_mut().unwrap().remove("status");
    }
    format!("HTTP/1.0 200 OK\r\n\r\n{list}").into_bytes()
}

#[test]
fn of_two_levels_the_higher_is_answered_first_and_none_is_lost() {
    for (lower, higher) in [
        ("background", "normal"),
        ("background", "interactive"),
        ("normal", "interactive"),
    ] {
        let models = peers_models();
        let bench = Bench::new(&[&models, &models, ANSWER, LOADED, ANSWER, LOADED]);
        let mut before = bench.run.session_at_rest("1", MODEL, Level::Interactive);
        assert_eq!(before.take(SystemTime::now()), None);
        let first = bench.queues(bench.asks("lower", &["--priority", lower], None));
        let second = bench.queues(bench.asks("higher", &["--priority", higher], None));

        drop(before);

        ends_well(first);
        ends_well(second);
        assert_eq!(bench.run.queued(), []);
        assert_eq!(bench.answered(), ["higher", "lower"], "{lower}, {higher}");
    }
}

#[test]
fn a_turn_that_was_waited_for_is_told_in_the_line_and_the_record() {
    let bench = Bench::new(&[&peers_models(), ANSWER, LOADED]);
    let before = bench.run.session_at_rest("1", MODEL, Level::Interactive);
    let child = bench.queues(bench.asks("text", &[], None));
    std::thread::sleep(LOOK);
    drop(before);

    let line = text(&ends_well(child).stdout);

    assert!(line.contains(" waited="), "{line}");
    assert!(bench.run.record()[0]["waited"].as_f64().unwrap() > 0.0);
    assert_eq!(bench.answered(), ["text"]);
}

#[test]
fn a_file_of_requests_tells_the_waits_of_them_all() {
    let bench = Bench::new(&[&peers_models(), ANSWER, LOADED, ANSWER]);
    let before = bench.run.session_at_rest("1", MODEL, Level::Interactive);
    let child = bench.queues(bench.asks_each(&["one", "two"]));
    std::thread::sleep(LOOK);
    drop(before);

    let line = text(&ends_well(child).stdout);

    assert!(line.contains(" waited="), "{line}");
    assert_eq!(bench.answered(), ["one", "two"]);
}

#[test]
fn a_gateway_that_restarted_while_a_task_waited_is_found_again() {
    let first = Bench::new(&[&peers_models()]);
    let before = first.run.session_at_rest("1", MODEL, Level::Interactive);
    let child = first.queues(first.asks("text", &["--priority", "background"], None));
    let second = Server::serve(vec![Some(ANSWER.to_vec()), Some(LOADED.to_vec())]);
    first.stub.says("", &second.manager().stdout(), "", 0);
    std::thread::sleep(LOOK);
    drop(before);

    ends_well(child);

    assert_eq!(first.answered(), [""; 0]);
    let (requests, another) = second.finish();
    assert!(!another);
    assert_eq!(split(&requests[0]).0, "POST /v1/chat/completions HTTP/1.0");
}

#[test]
fn a_turn_that_comes_at_once_tells_no_wait() {
    let bench = Bench::new(&[MODELS, ANSWER, LOADED]);

    let line = text(&ends_well(bench.asks("text", &[], None)).stdout);

    assert!(!line.contains("waited"), "{line}");
    assert_eq!(bench.run.record()[0]["waited"], 0.0);
    assert_eq!(bench.answered(), ["text"]);
}

#[test]
fn a_demand_comes_at_the_level_asked_else_at_its_sessions_else_at_its_own() {
    let bench = Bench::new(&[MODELS; 5]);
    let mut session = bench
        .run
        .session_at_rest("7", "another", Level::Interactive);
    assert_eq!(session.take(SystemTime::now()), None);
    let children = [
        bench.asks("a", &[], None),
        bench.asks_each(&["b"]),
        bench.asks("inside", &[], Some("7")),
        bench.asks("inside-lower", &["--priority", "background"], Some("7")),
        bench.asks("inside-another", &[], Some("9")),
    ]
    .map(|child| bench.queues(child));

    let mut levels: Vec<(String, Level, Option<String>)> = bench
        .run
        .queued()
        .into_iter()
        .filter(|demand| demand.state == State::Waiting)
        .map(|demand| {
            let label = demand.label.unwrap();
            let name = label.rsplit('/').next().unwrap().to_owned();
            (name, demand.level, demand.inside)
        })
        .collect();
    levels.sort_by(|a, b| a.0.cmp(&b.0));
    let inside = |number: &str| Some(number.to_owned());
    assert_eq!(
        levels,
        [
            ("a.json".to_owned(), Level::Normal, None),
            ("b.json".to_owned(), Level::Background, None),
            ("inside-another.json".to_owned(), Level::Normal, inside("9")),
            (
                "inside-lower.json".to_owned(),
                Level::Background,
                inside("7")
            ),
            ("inside.json".to_owned(), Level::Interactive, inside("7")),
        ]
    );
    for mut child in children {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    drop(session);
    // Killed, they left their places.
    assert_eq!(bench.run.queued(), []);
    bench.server.finish();
}

#[test]
fn the_queue_is_listed_without_the_gateway_and_recorded_nowhere() {
    let bench = Bench::new(&[MODELS]);
    let list = |args: &[&str]| {
        let out = bench.run.ai_task(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    assert_eq!(list(&["queue"]), "nothing runs, nothing waits\n");
    assert_eq!(list(&["queue", "--json"]), "[]\n");

    let _session = bench
        .run
        .session_at_rest("1", "another", Level::Interactive);
    let mut waiting = bench.queues(bench.asks("a", &[], None));

    let listed = list(&["queue"]);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "{listed}");
    assert!(
        lines[0].starts_with(
            "resting session priority=interactive model=another label=thermostat time="
        ) && lines[0].ends_with("s pid=4242"),
        "{listed}"
    );
    let own = format!("waiting text priority=normal model={MODEL} label=/");
    assert!(
        lines[1].starts_with(&own) && lines[1].contains("/work/a.json time="),
        "{listed}"
    );
    let listed: Value = serde_json::from_str(&list(&["queue", "--json"])).unwrap();
    assert_eq!(listed[0]["state"], "resting");
    assert_eq!(listed[1]["state"], "waiting");
    assert_eq!(listed[1]["pid"], json!(waiting.id()));
    waiting.kill().unwrap();
    waiting.wait().unwrap();
    assert!(!bench.run.state().join("delegations.jsonl").exists());
    bench.server.finish();
}

#[test]
fn a_background_demand_has_the_whole_time_of_a_run_once_its_turn_comes() {
    let server = Server::serve(Vec::new());
    let stub = server.manager();
    let config = stub.config(Duration::from_secs(30));
    let model = Model {
        id: MODEL.to_owned(),
        status: Some("loaded".to_owned()),
        ..Model::default()
    };
    for (level, renewed) in [(Level::Normal, false), (Level::Background, true)] {
        let gateway = locate(&config).unwrap();
        let begun = gateway.deadline();
        let turns = TaskTurns {
            dir: Some(stub.state()),
            asking: Asking {
                task: "text",
                level,
                label: None,
                inside: None,
            },
            gateway: &gateway,
        };

        let (turn, waited) = turns.wait(&model).unwrap();

        assert!(turn.is_some() && waited.is_zero());
        let left = begun.left();
        assert_eq!(gateway.deadline().left() > left, renewed, "{level}");
    }
    server.finish();
}
