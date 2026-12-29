mod common;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ai_task::infrastructure::deadline::Deadline;
use ai_task::infrastructure::place::{Holder, SessionPlace};
use common::{Gateway as Server, KEY, Run, STOPPED, Stub, split, text};
use serde_json::{Value, json};

const MODELS: &[u8] = include_bytes!("fixtures/chat/models.http");
const LOADED: &[u8] = include_bytes!("fixtures/chat/running.http");
const MESSAGES: &[u8] = include_bytes!("fixtures/session/messages.http");
const MODEL: &str = "qwen4-35b-a3b-basalt";

/// A client of three lines: one request to its model, the answer thrown away.
const ASKS_ONCE: &str = r#"exec 3<>"/dev/tcp/127.0.0.1/${AI_TASK_URL##*:}"
body="{\"model\": \"$AI_TASK_MODEL\"}"
printf 'POST /v1/messages HTTP/1.1\r\nAuthorization: Bearer %s\r\nContent-Length: %s\r\n\r\n%s' "$AI_TASK_TOKEN" "${#body}" "$body" >&3
cat <&3 >/dev/null"#;

struct Bench {
    run: Run,
    stub: Stub,
    server: Option<Server>,
}

impl Bench {
    fn new(answers: Vec<&[u8]>) -> Bench {
        let answers = answers.into_iter().map(|answer| Some(answer.to_vec()));
        Bench::over(Server::serve(answers.collect()))
    }

    fn over(server: Server) -> Bench {
        let stub = server.manager();
        let run = Run::new(&stub, "session", Some(MODEL));
        Bench {
            run,
            stub,
            server: Some(server),
        }
    }

    fn lead(&self, before: &[&str], command: &[&str]) -> Command {
        self.run
            .command(&[&["run"], before, &["--"], command].concat())
    }

    fn state(&self) -> PathBuf {
        self.run.path("state/ai-task")
    }

    fn wait_at_most(&self, seconds: u32) {
        let config = self.run.path("config/ai-task/config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        let text = text.replace("timeout = 30\n", &format!("timeout = {seconds}\n"));
        std::fs::write(&config, text).unwrap();
    }

    fn finish(mut self) -> Vec<String> {
        let (requests, another) = self.server.take().unwrap().finish();
        assert!(!another, "a request past the answers planned");
        requests.iter().map(|sent| split(sent).0).collect()
    }
}

fn holds_the_place(bench: &Bench, number: &str) -> SessionPlace {
    let holder = Holder {
        number: number.to_owned(),
        model: Some(MODEL.to_owned()),
        label: Some("thermostat".to_owned()),
    };
    let deadline = Deadline::starting_now(Duration::ZERO);
    SessionPlace::take(&bench.state(), None, holder, deadline).unwrap()
}

/// The place is free once a session can take it, which waits for no one.
fn assert_place_is_free(bench: &Bench) {
    drop(holds_the_place(bench, "after"));
}

/// Each would lead Claude Code past the session: another credential, model or provider.
const TAKEN_AWAY: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_VERTEX",
];

#[test]
fn the_command_finds_its_access_its_model_and_its_window_and_never_the_key() {
    let bench = Bench::new(vec![MODELS]);

    let out = bench
        .lead(&["--label", "a trial"], &["env", "-0"])
        .envs(TAKEN_AWAY.map(|name| (name, "the user's own")))
        .env("KEPT", "as it was")
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let printed = text(&out.stdout);
    let found: BTreeMap<&str, &str> = printed
        .split_terminator('\0')
        .map(|line| line.split_once('=').unwrap())
        .collect();
    let (url, token) = (found["AI_TASK_URL"], found["AI_TASK_TOKEN"]);
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert_eq!(token.len(), 64);
    assert_ne!(found["AI_TASK_SESSION"], token);
    for (name, value) in [
        ("AI_TASK_MODEL", MODEL),
        ("AI_TASK_WINDOW", "524288"),
        ("ANTHROPIC_BASE_URL", url),
        ("ANTHROPIC_AUTH_TOKEN", token),
        ("ANTHROPIC_MODEL", MODEL),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", MODEL),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", MODEL),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", MODEL),
        ("ANTHROPIC_DEFAULT_FABLE_MODEL", MODEL),
        ("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "524288"),
        ("KEPT", "as it was"),
    ] {
        assert_eq!(found[name], value, "{name}");
    }
    for name in TAKEN_AWAY {
        assert!(!found.contains_key(name), "{name}");
    }
    assert!(!printed.contains(KEY));
    let account = text(&out.stderr);
    assert!(
        !account.contains(KEY) && !account.contains(token),
        "{account}"
    );
    assert!(
        account.starts_with(&format!(
            "session model={MODEL} label=\"a trial\" requests=0 tokens=0+0 cached=0% loads=0 waited="
        )),
        "{account}"
    );
    assert_eq!(account.lines().count(), 1);
    assert_eq!(bench.finish(), ["GET /v1/models HTTP/1.0"]);
}

#[test]
fn a_model_without_a_window_leaves_the_two_variables_out() {
    let bench = Bench::new(vec![MODELS]);
    let command = [
        "sh",
        "-c",
        "echo ${AI_TASK_WINDOW-none} ${CLAUDE_CODE_MAX_CONTEXT_TOKENS-none}",
    ];

    let out = bench
        .lead(&["--model", "flux-3-image-klein"], &command)
        .output()
        .unwrap();

    assert_eq!(text(&out.stdout), "none none\n");
    bench.finish();
}

#[test]
fn a_session_asks_its_model_through_its_access_and_is_recorded_with_its_account() {
    let bench = Bench::new(vec![MODELS, LOADED, MESSAGES]);

    let out = bench
        .lead(&["--label", "thermostat"], &["bash", "-c", ASKS_ONCE])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let account = text(&out.stderr);
    assert!(
        account.contains(" requests=1 tokens=11838+64 cached=99% loads=0 "),
        "{account}"
    );
    let record = bench.run.record();
    assert_eq!(record.len(), 1);
    for (field, value) in [
        ("task", json!("session")),
        ("model", json!(MODEL)),
        ("label", json!("thermostat")),
        ("inputs", json!([])),
        ("output", Value::Null),
        ("tokens", json!({"prompt": 11_838, "completion": 64})),
        ("requests", json!(1)),
        ("cached", json!(11_782)),
        ("uncounted", json!(0)),
        ("loads", json!(0)),
        ("swap", json!(false)),
        ("status", json!(0)),
    ] {
        assert_eq!(record[0][field], value, "{field}");
    }
    let line = std::fs::read_to_string(bench.state().join("delegations.jsonl")).unwrap();
    assert!(!line.contains("bash") && !line.contains(KEY), "{line}");
    assert_eq!(
        bench.finish(),
        [
            "GET /v1/models HTTP/1.0",
            "GET /running HTTP/1.0",
            "POST /v1/messages HTTP/1.0"
        ]
    );
}

#[test]
fn a_session_whose_model_was_not_loaded_is_recorded_with_its_load() {
    let bench = Bench::new(vec![MODELS, NONE_RUN, MESSAGES]);

    let out = bench
        .lead(&[], &["bash", "-c", ASKS_ONCE])
        .output()
        .unwrap();

    assert!(text(&out.stderr).contains(" loads=1 "));
    let record = bench.run.record();
    assert_eq!(record[0]["swap"], true);
    assert_eq!(record[0]["loads"], 1);
    assert_eq!(record[0]["label"], Value::Null);
    bench.finish();
}

#[test]
fn a_session_hands_back_its_commands_status_and_its_place_however_it_ends() {
    for (command, status) in [
        (&["sh", "-c", "exit 7"][..], 7),
        (&["sh", "-c", "kill -9 $$"], 137),
        (&["no-such-command"], 127),
        (&["/etc/passwd"], 126),
    ] {
        let bench = Bench::new(vec![MODELS]);

        let out = bench.lead(&[], command).output().unwrap();

        assert_eq!(out.status.code(), Some(status), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains("session model="));
        assert_eq!(bench.run.record()[0]["status"], status);
        assert_place_is_free(&bench);
        bench.finish();
    }
}

#[test]
fn the_command_reads_ai_tasks_own_input_and_the_access_ends_with_it() {
    let bench = Bench::new(vec![MODELS]);
    let mut child = bench
        .lead(&[], &["sh", "-c", "cat; echo $AI_TASK_URL"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"typed\n").unwrap();

    let out = child.wait_with_output().unwrap();

    let printed = text(&out.stdout);
    let (typed, url) = printed.trim_end().split_once('\n').unwrap();
    assert_eq!(typed, "typed");
    let address = url.strip_prefix("http://").unwrap();
    assert!(std::net::TcpStream::connect(address).is_err());
    bench.finish();
}

/// A session under way, the PID of its command told on its first line.
struct Underway {
    ai_task: Child,
    command: String,
}

fn begin(bench: &Bench) -> Underway {
    let command = ["sh", "-c", "echo $$; exec sleep 600"];
    underway(bench.lead(&["--label", "thermostat"], &command))
}

fn underway(mut session: Command) -> Underway {
    let mut ai_task = session
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut command = String::new();
    BufReader::new(ai_task.stdout.as_mut().unwrap())
        .read_line(&mut command)
        .unwrap();
    Underway {
        ai_task,
        command: command.trim().to_owned(),
    }
}

fn send(signal: &str, pid: &str) {
    let sent = Command::new("kill").args([signal, pid]).status().unwrap();
    assert!(sent.success());
}

impl Underway {
    fn ends_with(mut self) -> (Option<i32>, String) {
        let status = self.ai_task.wait().unwrap();
        let mut told = String::new();
        let mut stderr = self.ai_task.stderr.take().unwrap();
        // Ends once the command has closed its own end too.
        stderr.read_to_string(&mut told).unwrap();
        (status.code(), told)
    }

    fn pid(&self) -> String {
        self.ai_task.id().to_string()
    }
}

#[test]
fn a_session_told_to_end_writes_its_account_and_ends_its_command() {
    for (signal, status) in [("-TERM", 143), ("-HUP", 129)] {
        let bench = Bench::new(vec![MODELS]);
        let session = begin(&bench);

        send(signal, &session.pid());

        let (ended, told) = session.ends_with();
        assert_eq!(ended, Some(status));
        assert!(told.starts_with("session model="), "{told}");
        assert_eq!(bench.run.record()[0]["status"], status);
        assert_place_is_free(&bench);
        bench.finish();
    }
}

fn is_gone(pid: &str) -> bool {
    let mut asked = Command::new("kill");
    asked.args(["-0", pid]).stderr(Stdio::null());
    !asked.status().unwrap().success()
}

#[test]
fn a_session_told_to_end_waits_for_its_command_to_end_and_kills_one_that_does_not() {
    for (on_term, said) in [("sleep 0.3; echo ended; exit 0", "ended\n"), ("", "")] {
        let bench = Bench::new(vec![MODELS]);
        let command = format!("trap '{on_term}' TERM; echo $$; while :; do sleep 0.05; done");
        let mut session = underway(bench.lead(&[], &["sh", "-c", &command]));

        send("-TERM", &session.pid());

        assert_eq!(
            session.ai_task.wait().unwrap().code(),
            Some(143),
            "{on_term}"
        );
        assert!(is_gone(&session.command), "{on_term}");
        let mut last = String::new();
        let mut stdout = session.ai_task.stdout.take().unwrap();
        stdout.read_to_string(&mut last).unwrap();
        assert_eq!(last, said);
        bench.finish();
    }
}

#[test]
fn a_session_begun_under_nohup_outlives_its_terminal() {
    let bench = Bench::new(vec![MODELS]);
    let led = bench.lead(&[], &["sh", "-c", "echo $$; exec sleep 600"]);
    let mut nohup = Command::new("nohup");
    nohup
        .arg(led.get_program())
        .args(led.get_args())
        .current_dir(led.get_current_dir().unwrap())
        .env_clear()
        .envs(
            led.get_envs()
                .filter_map(|(name, value)| Some((name, value?))),
        );
    let session = underway(nohup);

    send("-HUP", &session.pid());
    send("-HUP", &session.command);
    assert!(!is_gone(&session.command));
    send("-KILL", &session.command);

    assert_eq!(session.ends_with().0, Some(137));
    bench.finish();
}

#[test]
fn an_interruption_is_the_commands_to_answer_and_ai_task_waits_for_its_end() {
    for signal in ["-INT", "-QUIT"] {
        let bench = Bench::new(vec![MODELS]);
        let session = begin(&bench);

        send(signal, &session.pid());
        send("-KILL", &session.command);

        let (ended, told) = session.ends_with();
        assert_eq!(ended, Some(137), "{signal}");
        assert!(told.starts_with("session model="), "{told}");
        bench.finish();
    }
}

#[test]
fn ai_task_killed_ends_its_command_and_gives_the_place_back() {
    let bench = Bench::new(vec![MODELS]);
    let session = begin(&bench);

    send("-KILL", &session.pid());

    // Its end is read once the command, which held the other end, is gone.
    let (ended, told) = session.ends_with();
    assert_eq!(ended, None);
    assert_eq!(told, "");
    assert_place_is_free(&bench);
    bench.finish();
}

#[test]
fn a_stop_asked_between_two_requests_of_a_session_is_refused_and_names_it() {
    let bench = Bench::new(vec![MODELS]);
    let session = begin(&bench);

    let stop = bench.run.ai_task(&["gateway", "stop"]);

    assert_eq!(stop.status.code(), Some(1));
    let told = text(&stop.stderr);
    assert!(
        told.contains("`thermostat`") && told.contains(MODEL),
        "{told}"
    );
    assert!(!bench.stub.calls().contains(&"down".to_owned()));
    send("-KILL", &session.command);
    session.ends_with();
    bench.finish();
}

#[test]
fn a_second_session_waits_within_its_time_then_says_who_holds_the_place() {
    let bench = Bench::new(vec![]);
    bench.wait_at_most(1);
    let _first = holds_the_place(&bench, "1");

    let out = bench.lead(&[], &["true"]).output().unwrap();

    assert_eq!(out.status.code(), Some(1));
    let told = text(&out.stderr);
    assert!(
        told.starts_with("error: ") && told.contains("`thermostat`"),
        "{told}"
    );
    assert_eq!(bench.run.record()[0]["status"], 1);
    assert!(bench.stub.calls().is_empty());
    bench.finish();
}

#[test]
fn a_session_inside_another_is_refused() {
    let bench = Bench::new(vec![]);
    let _outer = holds_the_place(&bench, "1");

    let out = bench
        .lead(&[], &["true"])
        .env("AI_TASK_SESSION", "1")
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("inside another"));
    bench.finish();
}

#[test]
fn a_session_that_finds_the_gateway_stopped_as_it_begins_starts_it() {
    let bench = Bench::new(vec![MODELS]);
    let running = bench.stub.stdout();
    bench.stub.says("", STOPPED.as_bytes(), "", 3);
    bench.stub.says("up", b"", "", 0);
    bench.stub.says("up/then", &running, "", 0);

    let out = bench.lead(&[], &["true"]).output().unwrap();

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(bench.stub.calls().contains(&"up".to_owned()));
    bench.finish();
}

const IMAGE_MODELS: &[u8] = include_bytes!("fixtures/image/models.http");
const NONE_RUN: &[u8] = include_bytes!("fixtures/image/running-none.http");
const FLUX_RUNS: &[u8] = include_bytes!("fixtures/image/running-flux.http");
const FLUX_MADE: &[u8] = include_bytes!("fixtures/image/generations-flux.http");
const FLUX_ASKED: &str = include_str!("fixtures/image/generations-flux.request.json");

fn makes_an_image(bench: &Bench) -> Command {
    let asked: Value = serde_json::from_str(FLUX_ASKED).unwrap();
    let prompt = asked["prompt"].as_str().unwrap();
    let (prompt, _) = prompt.split_once('<').unwrap();
    std::fs::write(bench.run.path("work/prompt.txt"), prompt).unwrap();
    bench.run.command(&[
        "image",
        "generate",
        "--prompt",
        "prompt.txt",
        "--out",
        "a.png",
        "--size",
        "256x256",
        "--seed",
        "7",
        "--model",
        "flux-3-image-klein",
    ])
}

/// The time given pays the stub manager's start too, which a loaded machine makes longer than any
/// fixed one: it doubles until the task has come to the place.
fn told_to_wait(answers: &[&[u8]], asks: impl Fn(&Bench) -> Command) -> (String, Vec<String>) {
    let mut seconds = 1;
    loop {
        let server = Server::serve(answers.iter().map(|answer| Some(answer.to_vec())).collect());
        let bench = Bench::over(server);
        bench.wait_at_most(seconds);
        let _session = holds_the_place(&bench, "1");

        let out = asks(&bench).output().unwrap();

        assert_eq!(out.status.code(), Some(1));
        let told = text(&out.stderr);
        if told.contains("`thermostat`") {
            return (told, bench.finish());
        }
        seconds *= 2;
        assert!(seconds < 60, "{told}");
    }
}

#[test]
fn an_image_asked_between_two_requests_of_a_session_waits_within_its_time_then_is_told_why() {
    let (told, asked) = told_to_wait(&[IMAGE_MODELS, NONE_RUN], makes_an_image);

    for name in [MODEL, "`flux-3-image-klein`", "`gateway.timeout`"] {
        assert!(told.contains(name), "{name}: {told}");
    }
    assert_eq!(asked, ["GET /v1/models HTTP/1.0", "GET /running HTTP/1.0"]);
}

#[test]
fn an_image_asked_from_inside_the_session_is_made_at_once() {
    let bench = Bench::new(vec![IMAGE_MODELS, NONE_RUN, FLUX_MADE, FLUX_RUNS]);
    let _session = holds_the_place(&bench, "1");

    let out = makes_an_image(&bench)
        .env("AI_TASK_SESSION", "1")
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    bench.finish();
}

fn writes_a_text(bench: &Bench, model: &str) -> Command {
    std::fs::write(bench.run.path("work/a.txt"), "a text").unwrap();
    bench.run.command(&[
        "text",
        "generate",
        "--instruction",
        "a.txt",
        "--text",
        "a.txt",
        "--out",
        "a.json",
        "--model",
        model,
    ])
}

#[test]
fn a_text_that_would_load_its_model_waits_and_one_on_the_sessions_model_does_not() {
    let (told, _) = told_to_wait(&[MODELS, LOADED], |bench| {
        writes_a_text(bench, "gemma-4-31b")
    });
    assert!(told.contains("`gemma-4-31b`"), "{told}");

    let reasoning = include_bytes!("fixtures/chat/reasoning.http");
    let bench = Bench::new(vec![MODELS, reasoning, LOADED]);
    let _session = holds_the_place(&bench, "1");

    let out = writes_a_text(&bench, MODEL).output().unwrap();

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    bench.finish();
}

#[test]
fn a_command_line_without_a_command_exits_2() {
    let bench = Bench::new(vec![]);
    for args in [&["run"][..], &["run", "--"], &["run", "true"]] {
        assert_eq!(bench.run.ai_task(args).status.code(), Some(2), "{args:?}");
    }
    bench.finish();
}
