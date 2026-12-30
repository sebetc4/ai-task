use std::cell::Cell;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::application::embedding::EmbeddingGateway;
use crate::application::image::ImageGateway;
use crate::application::text::TextGateway;
use crate::domain::config::Config;
use crate::domain::embedding::Embeddings;
use crate::domain::gateway::{Running, Status, loopback_destination};
use crate::domain::image::{Made, Request};
use crate::domain::model::Model;
use crate::domain::text::{Answer as TextAnswer, Prompt};
use crate::infrastructure::deadline::{Deadline, seconds};
use crate::infrastructure::http::{self, Answer, Connection, Content, Sent};
use crate::infrastructure::{
    chat, key_file, llama_server, llama_swap, manager, queue, sd_server, sockets, state,
};

const MODELS_LIMIT: usize = 1 << 20;

const RUNNING_LIMIT: usize = 1 << 20;

/// sd-server and llama-server keep the gateway's connection 5 s after their answer.
pub const REST_WAIT: Duration = Duration::from_secs(6);

const REST_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct Gateway<'a> {
    config: &'a Config,
    deadline: Cell<Deadline>,
    /// Its address and its PID, which change when it restarts.
    process: Cell<(SocketAddr, u32)>,
}

impl<'a> Gateway<'a> {
    pub fn locate_or_start(
        config: &'a Config,
        state: impl FnOnce() -> Result<PathBuf>,
    ) -> Result<Gateway<'a>> {
        let deadline = Deadline::starting_now(config.timeout);
        let ask = || manager::status(&config.manager, deadline);
        let mut status = ask()?;
        let listens = match status {
            Status::Running { listen, pid } => holds_socket(listen, pid)?,
            Status::Stopped { .. } => false,
        };
        if !listens {
            let _changing = state::lock(&state()?, deadline)?;
            // Another run may have started it while this one waited for the lock.
            status = ask()?;
            if let Status::Stopped { leftovers } = &status {
                if !leftovers.is_empty() {
                    bail!(
                        "the gateway is not running, and ai-task does not start it beside {}, which \
                         runs without it and may be another session's work: run the command again \
                         once it has ended",
                        leftovers.join(", ")
                    );
                }
                manager::start(&config.manager, deadline)?;
                status = ask()?;
            }
        }
        match status {
            Status::Running { listen, pid } => Ok(Gateway {
                config,
                deadline: Cell::new(deadline),
                process: Cell::new((listen, pid)),
            }),
            Status::Stopped { .. } => bail!(
                "the gateway is not running, although `{} up` started it: `{} logs` tells why it \
                 stopped",
                config.manager.display(),
                config.manager.display()
            ),
        }
    }

    /// After a wait, during which it may have stopped or restarted.
    pub fn find_again(&self, state: impl FnOnce() -> Result<PathBuf>) -> Result<()> {
        let found = Gateway::locate_or_start(self.config, state)?;
        self.process.set(found.process.get());
        Ok(())
    }

    /// Gives the next requests a `gateway.timeout` of their own.
    pub fn renew_deadline(&self) {
        self.deadline
            .set(Deadline::starting_now(self.config.timeout));
    }

    pub fn deadline(&self) -> Deadline {
        self.deadline.get()
    }

    /// For a session, which outlives the gateway it began on: one that restarted is found again, one
    /// that stopped is left so.
    pub fn running_in_session(&self) -> Result<Vec<Running>> {
        self.renew_deadline();
        self.running().or_else(|_| {
            let manager = &self.config.manager;
            let Status::Running { listen, pid } = manager::status(manager, self.deadline())? else {
                bail!(
                    "the gateway stopped since the session began, and a session does not start it \
                     again: `{} up` does, and the session's next request then goes on",
                    manager.display()
                );
            };
            self.process.set((listen, pid));
            self.running()
        })
    }

    /// The answer is the caller's to read, as it comes.
    pub fn send_in_session(&self, route: &str, json: &[u8]) -> Result<Sent> {
        http::send(self.connect()?, route, json, self.deadline())
    }

    pub fn stop(config: &'a Config, state: &Path, rest_wait: Duration) -> Result<bool> {
        let deadline = Deadline::starting_now(config.timeout);
        let _empty = queue::close(state)?;
        let _changing = state::lock(state, deadline)?;
        let Status::Running { listen, pid } = manager::status(&config.manager, deadline)? else {
            return Ok(false);
        };
        let gateway = Gateway {
            config,
            deadline: Cell::new(deadline),
            process: Cell::new((listen, pid)),
        };
        let rest = Deadline::starting_now(rest_wait);
        loop {
            let work = gateway.models_at_work()?;
            if work.is_empty() {
                break;
            }
            let left = rest.left();
            if left.is_zero() {
                bail!(
                    "the gateway was left running: {}, which a stop would cut, whoever asked it; run the \
                     command again once it has ended",
                    work.join(", ")
                );
            }
            std::thread::sleep(left.min(REST_POLL));
        }
        manager::stop(&config.manager, deadline)?;
        Ok(true)
    }

    fn models_at_work(&self) -> Result<Vec<String>> {
        let mut work = Vec::new();
        for Running {
            model,
            state,
            proxy,
            ..
        } in self.running()?
        {
            if state != "ready" {
                work.push(format!("`{model}` is {state}"));
            } else if connected_to(&proxy).with_context(|| {
                format!(
                    "the gateway was left running: cannot tell whether `{model}` answers a request"
                )
            })? {
                work.push(format!("`{model}` answers a request"));
            }
        }
        Ok(work)
    }

    pub fn models(&self) -> Result<Vec<Model>> {
        let body = self.send("/v1/models", None, None, MODELS_LIMIT)?;
        llama_swap::models(&body)
    }

    pub fn running(&self) -> Result<Vec<Running>> {
        let body = self.send("/running", None, None, RUNNING_LIMIT)?;
        llama_swap::running(&body)
    }

    pub fn post(
        &self,
        route: &str,
        model: &str,
        content: Content,
        limit: usize,
    ) -> Result<Vec<u8>> {
        self.send(route, Some(content), Some(model), limit)
    }

    /// llama-swap passes a request it refuses as busy to no model: no work is done twice.
    pub fn post_until_free(
        &self,
        route: &str,
        model: &str,
        json: &[u8],
        limit: usize,
    ) -> Result<Vec<u8>> {
        loop {
            let answer = self.exchange(route, Some(Content::json(json)), Some(model), limit)?;
            let Some(wait) = llama_swap::delay_if_busy(&answer) else {
                return self.body_of_success(answer, route, Some(model));
            };
            if wait >= self.deadline().left() {
                bail!(
                    "model `{model}` is busy: it takes one request at a time, and other clients \
                     kept it, or it was still loading, until the run's `gateway.timeout` of {} was \
                     spent; run the command again later",
                    seconds(self.deadline().budget())
                );
            }
            std::thread::sleep(wait);
        }
    }

    fn send(
        &self,
        route: &str,
        content: Option<Content>,
        model: Option<&str>,
        limit: usize,
    ) -> Result<Vec<u8>> {
        self.body_of_success(self.exchange(route, content, model, limit)?, route, model)
    }

    fn body_of_success(&self, answer: Answer, route: &str, model: Option<&str>) -> Result<Vec<u8>> {
        if !(200..300).contains(&answer.status) {
            return Err(llama_swap::refusal(
                &answer,
                route,
                model,
                &self.config.manager,
            ));
        }
        Ok(answer.body)
    }

    fn exchange(
        &self,
        route: &str,
        content: Option<Content>,
        model: Option<&str>,
        limit: usize,
    ) -> Result<Answer> {
        let deadline = self.deadline();
        let connection = self.connect()?;
        http::exchange(connection, route, content, deadline, limit)?
            .ok_or_else(|| llama_swap::no_answer(route, model, deadline.budget()))
    }

    /// The key is read once the gateway's own process is known to hold the socket: while it is down,
    /// any account can bind its port. Checked before the connection, the port could change hands in
    /// between.
    pub fn connect(&self) -> Result<Connection> {
        let config = self.config;
        let (listen, pid) = self.process.get();
        let deadline = self.deadline();
        let to = loopback_destination(listen)?;
        let left = deadline.left();
        if left.is_zero() {
            bail!(
                "no time was left to connect to the gateway at {to}: the run's `gateway.timeout` of \
                 {} ran out",
                seconds(deadline.budget())
            );
        }
        let stream = TcpStream::connect_timeout(&to, left)
            .with_context(|| format!("cannot connect to the gateway at {to}"))?;
        if !holds_socket(listen, pid)? {
            bail!(
                "no socket listening on {listen} is held by the gateway's process {pid}, as `{} \
                 status --json` gave it: the gateway stopped or restarted since, or another program \
                 holds its port; no key was sent; run the command again, which asks the manager anew",
                config.manager.display()
            );
        }
        let key = key_file::read(&config.key_file)?;
        Ok(Connection { stream, key })
    }
}

impl ImageGateway for Gateway<'_> {
    type Answer = sd_server::Answer;

    fn models(&self) -> Result<Vec<Model>> {
        Gateway::models(self)
    }

    fn running(&self) -> Result<Vec<Running>> {
        Gateway::running(self)
    }

    fn generate(&self, model: &str, request: &Request) -> Result<(Made, sd_server::Answer)> {
        let body = sd_server::body(model, request)?;
        let content = Content {
            kind: &body.content_type,
            bytes: &body.bytes,
        };
        let answer = self.post(body.route, model, content, sd_server::ANSWER_LIMIT)?;
        sd_server::Answer::read(&answer)
    }
}

impl EmbeddingGateway for Gateway<'_> {
    fn models(&self) -> Result<Vec<Model>> {
        Gateway::models(self)
    }

    fn count_tokens(&self, model: &str, input: &str) -> Result<u64> {
        let answer = self.post_until_free(
            &llama_server::count_route(model),
            model,
            &llama_server::count_body(input),
            llama_server::COUNT_LIMIT,
        )?;
        llama_server::read_count(&answer)
    }

    fn embed(&self, model: &str, inputs: &[String], dimension: usize) -> Result<Embeddings> {
        let answer = self.post_until_free(
            llama_server::EMBEDDINGS_ROUTE,
            model,
            &llama_server::embeddings_body(model, inputs),
            llama_server::EMBEDDINGS_LIMIT,
        )?;
        llama_server::read_embeddings(&answer, model, inputs.len(), dimension)
    }
}

impl TextGateway for Gateway<'_> {
    fn models(&self) -> Result<Vec<Model>> {
        Gateway::models(self)
    }

    fn running(&self) -> Result<Vec<Running>> {
        Gateway::running(self)
    }

    fn answer(&self, model: &str, prompt: &Prompt) -> Result<TextAnswer> {
        let body = chat::body(model, prompt)?;
        let answer = self.post_until_free(chat::ROUTE, model, &body, chat::ANSWER_LIMIT)?;
        chat::read_answer(&answer, model, prompt)
    }
}

fn holds_socket(listen: SocketAddr, pid: u32) -> Result<bool> {
    sockets::held_by(listen, pid).with_context(|| {
        format!("cannot check that the gateway's process {pid} holds {listen}: no key was sent")
    })
}

fn connected_to(proxy: &str) -> Result<bool> {
    let addresses = proxy
        .strip_prefix("http://")
        .and_then(|server| server.to_socket_addrs().ok())
        .with_context(|| format!("its server's URL, `{proxy}`, gives no address"))?;
    for address in addresses {
        if sockets::connected_to(address)? {
            return Ok(true);
        }
    }
    Ok(false)
}
