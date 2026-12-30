#![allow(dead_code)]

use std::fs::Permissions;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use ai_task::domain::config::Config;
use ai_task::domain::queue::{Demand, Level, State};
use ai_task::infrastructure::gateway;
use ai_task::infrastructure::queue::{self, Ticket};
use serde_json::Value;

pub const RUNNING: &str = include_str!("../fixtures/manager/status-running.json");
pub const STOPPED: &str = include_str!("../fixtures/manager/status-stopped.json");
pub const LEFTOVERS: &str = include_str!("../fixtures/manager/status-leftovers.json");
pub const DOCTOR: &str = include_str!("../fixtures/manager/doctor-leftovers.json");
pub const KEY: &str = "sk-0123456789abcdef";

/// The stub manager: it adds its PID to `pids` and its arguments to `calls`, beside the path it was
/// run by, then answers with the `stdout`, `stderr` and `exit` files there, or with those of the
/// folder named after its command; what that folder's `then/` holds becomes its answers. Each test
/// links to this one script: an executable a test wrote could be open for writing when another
/// test spawns, and fail to run (ETXTBSY).
pub static SCRIPT: LazyLock<PathBuf> = LazyLock::new(|| {
    let script = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stub-manager");
    let staged = script.with_extension(format!("{}", std::process::id()));
    std::fs::write(
        &staged,
        "#!/bin/sh\n\
         dir=${0%/*}\n\
         echo $$ >> \"$dir/pids\"\n\
         echo \"$*\" >> \"$dir/calls\"\n\
         said=$dir\n\
         [ -d \"$dir/$1\" ] && said=$dir/$1\n\
         cat \"$said/stdout\"\n\
         cat \"$said/stderr\" >&2\n\
         exit=$(cat \"$said/exit\")\n\
         [ -d \"$said/then\" ] && cp \"$said/then/\"* \"$dir\"\n\
         exit \"$exit\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&staged, Permissions::from_mode(0o700)).unwrap();
    std::fs::rename(&staged, &script).unwrap();
    script
});

pub struct Stub {
    dir: tempfile::TempDir,
}

impl Stub {
    pub fn new(stdout: &[u8], stderr: &str, exit: i32) -> Stub {
        let script = SCRIPT.as_path();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(script, dir.path().join("manager")).unwrap();
        let stub = Stub { dir };
        stub.says("", stdout, stderr, exit);
        stub
    }

    pub fn starting(running: &Stub) -> Stub {
        let stub = Stub::new(STOPPED.as_bytes(), "", 3);
        stub.says("up", b"", "", 0);
        stub.says("up/then", &running.stdout(), "", 0);
        stub
    }

    /// `answers` names the folder of the command they answer: `""` for every command, `up` for that
    /// one, `up/then` for every other once `up` ran.
    pub fn says(&self, answers: &str, stdout: &[u8], stderr: &str, exit: i32) {
        let dir = self.dir.path().join(answers);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stdout"), stdout).unwrap();
        std::fs::write(dir.join("stderr"), stderr).unwrap();
        std::fs::write(dir.join("exit"), exit.to_string()).unwrap();
    }

    pub fn stdout(&self) -> Vec<u8> {
        std::fs::read(self.dir.path().join("stdout")).unwrap()
    }

    pub fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn running(listen: SocketAddr, pid: u32) -> Stub {
        let mut doc: serde_json::Value = serde_json::from_str(RUNNING).unwrap();
        doc["gateway"]["listen"] = listen.to_string().into();
        doc["gateway"]["url"] = format!("http://{listen}").into();
        doc["gateway"]["pid"] = pid.into();
        Stub::new(&serde_json::to_vec_pretty(&doc).unwrap(), "", 0)
    }

    pub fn manager(&self) -> PathBuf {
        self.dir.path().join("manager")
    }

    pub fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    pub fn pids(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("pids"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn key_file(&self, mode: Option<u32>) -> PathBuf {
        let file = self.dir.path().join("api-key");
        if let Some(mode) = mode {
            std::fs::write(&file, format!("{KEY}\n")).unwrap();
            std::fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
        }
        file
    }

    pub fn config(&self, timeout: Duration) -> Config {
        self.config_with_key(timeout, Some(0o600))
    }

    pub fn config_with_key(&self, timeout: Duration, mode: Option<u32>) -> Config {
        Config {
            manager: self.manager(),
            key_file: self.key_file(mode),
            timeout,
            allowed: Vec::new(),
            models: Default::default(),
            prompts: Default::default(),
        }
    }
}

pub fn locate(config: &Config) -> anyhow::Result<gateway::Gateway<'_>> {
    gateway::Gateway::locate_or_start(config, || Ok(config.key_file.with_file_name("state")))
}

const STOP: &[u8] = b"STOP";

/// Answers each connection in turn; `None` holds it unanswered until the server is finished.
pub struct Gateway {
    pub listen: SocketAddr,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    another: Arc<Mutex<bool>>,
    release: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Gateway {
    pub fn serve(answers: Vec<Option<Vec<u8>>>) -> Gateway {
        LazyLock::force(&SCRIPT);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let another = Arc::new(Mutex::new(false));
        let (release, released) = channel::<()>();
        let thread = {
            let requests = Arc::clone(&requests);
            let another = Arc::clone(&another);
            std::thread::spawn(move || {
                let mut answers = answers.into_iter();
                loop {
                    let (mut stream, _) = listener.accept().unwrap();
                    let request = read_request(&mut stream);
                    if request == STOP {
                        break;
                    }
                    let Some(answer) = answers.next() else {
                        *another.lock().unwrap() = true;
                        continue;
                    };
                    requests.lock().unwrap().push(request);
                    match answer {
                        Some(answer) => {
                            // A client that gave up has closed its end: the write may fail.
                            let _ = stream.write_all(&answer);
                        }
                        // Returns once the sender is dropped.
                        None => drop(released.recv()),
                    }
                }
            })
        };
        Gateway {
            listen,
            requests,
            another,
            release: Some(release),
            thread: Some(thread),
        }
    }

    pub fn manager(&self) -> Stub {
        Stub::running(self.listen, std::process::id())
    }

    /// The requests read, and whether a connection came past the answers.
    pub fn finish(mut self) -> (Vec<Vec<u8>>, bool) {
        drop(self.release.take());
        // The kernel queues connections in their order: the waker's comes after the client's.
        let mut waker = TcpStream::connect(self.listen).unwrap();
        waker.write_all(STOP).unwrap();
        drop(waker);
        self.thread.take().unwrap().join().unwrap();
        let requests = self.requests.lock().unwrap().clone();
        let another = *self.another.lock().unwrap();
        (requests, another)
    }
}

pub fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buffer = [0; 8192];
    let end = loop {
        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return request,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    };
    let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |value| value.trim().parse().unwrap());
    while request.len() < end + length {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    }
    request
}

const BUSY: &str = include_str!("../fixtures/embedding/embeddinggemma-2-busy-embedding.http");

pub fn busy(seconds: u32) -> Vec<u8> {
    BUSY.replace("Retry-After: 1\r\n", &format!("Retry-After: {seconds}\r\n"))
        .into_bytes()
}

pub fn body_of(raw: &[u8]) -> &[u8] {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    &raw[end + 4..]
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn split(request: &[u8]) -> (String, &[u8]) {
    let line_end = request.windows(2).position(|w| w == b"\r\n").unwrap();
    let head_end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (text(&request[..line_end]), &request[head_end + 4..])
}

pub struct Run {
    root: tempfile::TempDir,
}

impl Run {
    pub fn new(stub: &Stub, task: &str, setting: Option<&str>) -> Run {
        let root = tempfile::tempdir().unwrap();
        let run = Run { root };
        for dir in ["work", "config/ai-task", "state", "outside"] {
            std::fs::create_dir_all(run.path(dir)).unwrap();
        }
        run.configure(stub, task, setting);
        run
    }

    pub fn configure(&self, stub: &Stub, task: &str, setting: Option<&str>) {
        let mut config = format!(
            "[gateway]\nmanager = {:?}\nkey_file = {:?}\ntimeout = 30\n",
            stub.manager(),
            stub.key_file(Some(0o600))
        );
        if let Some(model) = setting {
            config.push_str(&format!("\n[models]\n{task} = {model:?}\n"));
        }
        std::fs::write(self.path("config/ai-task/config.toml"), config).unwrap();
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    pub fn ai_task(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ai-task"));
        command
            .args(args)
            .current_dir(self.path("work"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"));
        command
    }

    pub fn state(&self) -> PathBuf {
        self.path("state/ai-task")
    }

    /// The demands in the queue, as another process reads them.
    pub fn queued(&self) -> Vec<Demand> {
        queue::read(&self.state()).demands
    }

    /// A session of another process, between two of its requests.
    pub fn session_at_rest(&self, number: &str, model: &str, level: Level) -> Ticket {
        let demand = Demand {
            number: number.to_owned(),
            pid: 4242,
            task: "session".to_owned(),
            level,
            model: model.to_owned(),
            takes_the_place: true,
            label: Some("thermostat".to_owned()),
            inside: None,
            state: State::Waiting,
            since: SystemTime::now(),
            begun: None,
        };
        let mut ticket = Ticket::enter(&self.state(), demand);
        assert_eq!(ticket.take(SystemTime::now()), None);
        ticket.rest(None);
        ticket
    }

    pub fn record(&self) -> Vec<Value> {
        std::fs::read_to_string(self.path("state/ai-task/delegations.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    pub fn names(&self, relative: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.path(relative))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}
