use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::domain::gateway::Status;
use crate::infrastructure::deadline::{Deadline, seconds};

const STDOUT_LIMIT: u64 = 1 << 20;

const STDERR_LIMIT: u64 = 4 << 10;

#[derive(Deserialize)]
struct Document {
    running: bool,
    gateway: Option<Gateway>,
    leftovers: Vec<Leftover>,
}

#[derive(Deserialize)]
struct Gateway {
    listen: String,
    pid: u32,
}

#[derive(Deserialize)]
struct Leftover {
    name: String,
    pid: u32,
}

#[derive(Deserialize)]
struct Diagnosis {
    sections: Vec<Section>,
}

#[derive(Deserialize)]
struct Section {
    name: String,
    checks: Vec<Check>,
}

/// Its `remedy` is not read: it may end a process, which is for the user to decide.
#[derive(Deserialize)]
struct Check {
    name: String,
    status: String,
    detail: String,
}

struct Ran {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// `None` when a signal ended it.
    code: Option<i32>,
}

const EXIT_POLL: Duration = Duration::from_millis(2);

pub fn status(program: &Path, deadline: Deadline) -> Result<Status> {
    run(program, &["status", "--json"], deadline)
        .and_then(|ran| parse(&ran))
        .with_context(|| {
            format!(
                "asking `{} status --json` whether the gateway runs",
                program.display()
            )
        })
}

pub fn start(program: &Path, deadline: Deadline) -> Result<()> {
    run_or_diagnose(program, "up", deadline)
        .context("the gateway is not running, and ai-task could not start it")
}

pub fn stop(program: &Path, deadline: Deadline) -> Result<()> {
    run_or_diagnose(program, "down", deadline).context("ai-task could not stop the gateway")
}

fn run_or_diagnose(program: &Path, command: &str, deadline: Deadline) -> Result<()> {
    let manager = program.display();
    let ran = run(program, &[command], deadline)
        .with_context(|| format!("running `{manager} {command}`"))?;
    if ran.code == Some(0) {
        return Ok(());
    }
    let failed = run(program, &["doctor", "--json"], deadline)
        .and_then(|ran| failed_checks(&ran.stdout).with_context(|| failure(&ran)))
        .unwrap_or_else(|err| vec![format!("it gave no diagnosis: {err:#}")]);
    bail!(
        "`{manager} {command}`: {}; `{manager} doctor` finds: {}; what it says to do is the user's \
         to run",
        failure(&ran),
        match failed.as_slice() {
            [] => "no failed check".to_owned(),
            failed => failed.join("; "),
        }
    )
}

fn run(program: &Path, args: &[&str], deadline: Deadline) -> Result<Ran> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "cannot run the gateway's manager {}, which `gateway.manager` names",
                program.display()
            )
        })?;
    // Each pipe is read on a thread of its own, so that neither fills while the other is read, and
    // so that a process the manager leaves holding one cannot hold ai-task past the deadline.
    let stdout = child
        .stdout
        .take()
        .map(|pipe| read_on_thread(pipe.take(STDOUT_LIMIT + 1), u64::MAX));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| read_on_thread(pipe, STDERR_LIMIT));
    let stdout = match stdout.map(|read| read.recv_timeout(deadline.left())) {
        None => Vec::new(),
        Some(Ok(read)) => read?,
        Some(Err(_)) => return Err(timed_out(&mut child, deadline)),
    };
    if stdout.len() as u64 > STDOUT_LIMIT {
        kill(&mut child);
        bail!("it printed more than {STDOUT_LIMIT} bytes");
    }
    let Some(exit) = wait_until(&mut child, deadline)? else {
        return Err(timed_out(&mut child, deadline));
    };
    let stderr = match stderr.map(|read| read.recv_timeout(deadline.left())) {
        Some(Ok(Ok(stderr))) => stderr,
        _ => Vec::new(),
    };
    Ok(Ran {
        stdout,
        stderr,
        code: exit.code(),
    })
}

fn failure(ran: &Ran) -> String {
    let Some(code) = ran.code else {
        return "the manager was ended by a signal".to_owned();
    };
    match String::from_utf8_lossy(&ran.stderr).trim() {
        "" => format!("the manager failed with exit status {code}"),
        stderr => format!("the manager failed with exit status {code}: {stderr}"),
    }
}

fn failed_checks(stdout: &[u8]) -> Result<Vec<String>> {
    let doc: Diagnosis = serde_json::from_slice(stdout)
        .context("the manager's `doctor --json` is no document ai-task can read")?;
    Ok(doc
        .sections
        .iter()
        .flat_map(|section| section.checks.iter().map(move |check| (section, check)))
        .filter(|(_, check)| check.status == "fail")
        .map(|(section, check)| format!("{}, {}: {}", section.name, check.name, check.detail))
        .collect())
}

fn read_on_thread(
    pipe: impl Read + Send + 'static,
    limit: u64,
) -> Receiver<std::io::Result<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        // The receiver may have given up past the deadline.
        let _ = send.send(read_first(pipe, limit));
    });
    receive
}

fn wait_until(child: &mut Child, deadline: Deadline) -> std::io::Result<Option<ExitStatus>> {
    loop {
        if let Some(exit) = child.try_wait()? {
            return Ok(Some(exit));
        }
        let left = deadline.left();
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(EXIT_POLL));
    }
}

fn kill(child: &mut Child) {
    // Killing a process that has exited fails harmlessly.
    let _ = child.kill();
    let _ = child.wait();
}

fn timed_out(child: &mut Child, deadline: Deadline) -> anyhow::Error {
    kill(child);
    anyhow::anyhow!(
        "the gateway's manager gave no answer before the run's `gateway.timeout` of {} ran out, \
         and was stopped",
        seconds(deadline.budget())
    )
}

fn read_first(mut pipe: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    (&mut pipe).take(limit).read_to_end(&mut kept)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(kept)
}

fn parse(ran: &Ran) -> Result<Status> {
    let Some(code @ (0 | 3)) = ran.code else {
        bail!(failure(ran));
    };
    let doc: Document = serde_json::from_slice(&ran.stdout)
        .context("the manager's `status --json` is no document ai-task can read")?;
    match (code, doc.running, doc.gateway) {
        (0, true, Some(gateway)) => {
            let listen = gateway.listen.parse().with_context(|| {
                format!(
                    "the manager's `gateway.listen`, `{}`, is no socket address",
                    gateway.listen
                )
            })?;
            Ok(Status::Running {
                listen,
                pid: gateway.pid,
            })
        }
        (3, false, _) => Ok(Status::Stopped {
            leftovers: doc
                .leftovers
                .iter()
                .map(|left| format!("{} (PID {})", left.name, left.pid))
                .collect(),
        }),
        (code, running, gateway) => bail!(
            "the manager's `status --json` says `running` {running}{} with exit status {code}",
            if gateway.is_none() {
                " and no `gateway`"
            } else {
                ""
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &[u8] = include_bytes!("../../tests/fixtures/manager/status-running.json");
    const STOPPED: &[u8] = include_bytes!("../../tests/fixtures/manager/status-stopped.json");
    const LEFTOVERS: &[u8] = include_bytes!("../../tests/fixtures/manager/status-leftovers.json");
    const DOCTOR: &[u8] = include_bytes!("../../tests/fixtures/manager/doctor-leftovers.json");

    fn read(stdout: &[u8], code: Option<i32>, stderr: &[u8]) -> Result<Status> {
        parse(&Ran {
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
            code,
        })
    }

    fn err(stdout: &[u8], code: Option<i32>, stderr: &[u8]) -> String {
        format!("{:#}", read(stdout, code, stderr).unwrap_err())
    }

    fn stopped(leftovers: &[&str]) -> Option<Status> {
        Some(Status::Stopped {
            leftovers: leftovers.iter().map(|left| (*left).to_owned()).collect(),
        })
    }

    fn running_with(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut doc: serde_json::Value = serde_json::from_slice(RUNNING).unwrap();
        edit(&mut doc);
        serde_json::to_vec(&doc).unwrap()
    }

    #[test]
    fn a_running_gateway_gives_its_address_and_pid() {
        assert_eq!(
            read(RUNNING, Some(0), b"").ok(),
            Some(Status::Running {
                listen: "127.0.0.1:8080".parse().unwrap(),
                pid: 3026875
            })
        );
    }

    #[test]
    fn a_stopped_gateway_exits_3() {
        assert_eq!(read(STOPPED, Some(3), b"").ok(), stopped(&[]));
    }

    #[test]
    fn a_stopped_gateway_names_the_model_servers_that_run_without_it() {
        assert_eq!(
            read(LEFTOVERS, Some(3), b"").ok(),
            stopped(&["llama-server (PID 4055734)"])
        );
    }

    #[test]
    fn a_status_that_lists_no_leftovers_is_refused_with_the_field() {
        let mut doc: serde_json::Value = serde_json::from_slice(STOPPED).unwrap();
        doc.as_object_mut().unwrap().remove("leftovers");

        let err = err(&serde_json::to_vec(&doc).unwrap(), Some(3), b"");

        assert!(err.contains("leftovers"), "{err}");
    }

    #[test]
    fn a_diagnosis_gives_its_failed_checks_alone_and_no_remedy() {
        assert_eq!(
            failed_checks(DOCTOR).ok(),
            Some(vec![
                "Gateway, Leftovers: left by an earlier gateway: PID 4055734 (llama-server, 19748 \
                 MiB); `<manager> up` refuses to start until they are gone"
                    .to_owned()
            ])
        );
    }

    #[test]
    fn an_exit_status_the_document_contradicts_is_refused() {
        for (stdout, code) in [(STOPPED, 0), (RUNNING, 3)] {
            let err = err(stdout, Some(code), b"");

            assert!(err.contains(&format!("exit status {code}")), "{err}");
            assert!(err.contains("running"), "{err}");
        }
    }

    #[test]
    fn a_failure_is_told_with_the_managers_stderr() {
        let err = err(b"", Some(1), b"cannot read the gateway's record\n");

        assert!(err.contains("exit status 1"), "{err}");
        assert!(err.contains("cannot read the gateway's record"), "{err}");
    }

    #[test]
    fn an_exit_status_outside_the_contract_is_refused() {
        let err = err(RUNNING, Some(2), b"");

        assert_eq!(err, "the manager failed with exit status 2");
    }

    #[test]
    fn a_manager_ended_by_a_signal_is_refused() {
        let err = err(b"", None, b"");

        assert!(err.contains("signal"), "{err}");
    }

    #[test]
    fn a_running_document_lacking_the_address_or_the_pid_is_refused_with_the_field() {
        for field in ["listen", "pid"] {
            let stdout = running_with(|doc| {
                doc["gateway"].as_object_mut().unwrap().remove(field);
            });

            let err = err(&stdout, Some(0), b"");

            assert!(err.contains(field), "{field}: {err}");
        }
    }

    #[test]
    fn an_address_that_is_no_socket_address_is_refused() {
        for listen in ["localhost:8080", ":8080", "127.0.0.1"] {
            let stdout = running_with(|doc| doc["gateway"]["listen"] = listen.into());

            let err = err(&stdout, Some(0), b"");

            assert!(err.contains(listen), "{listen}: {err}");
        }
    }

    #[test]
    fn a_stdout_that_is_no_json_is_refused() {
        let err = err(
            b"Gateway     running on http://127.0.0.1:8080",
            Some(0),
            b"",
        );

        assert!(err.contains("status --json"), "{err}");
    }
}
