use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::json;

use crate::domain::gateway::would_load;
use crate::domain::model::Model;
use crate::domain::session::{Account, Usage};
use crate::infrastructure::deadline::Deadline;
use crate::infrastructure::gateway::Gateway;
use crate::infrastructure::http::{self, DeadlineStream, Head, Sent};
use crate::infrastructure::queue::{LOOK, Ticket, waited_since};
use crate::infrastructure::usage::UsageReader;

/// The three on which an agent's client asks a model.
const ROUTES: [&str; 3] = ["/v1/messages", "/v1/chat/completions", "/v1/responses"];

const BODY_LIMIT: usize = 128 << 20;

/// For the head of a request, and for a client refused to leave: closing at once, its body unread,
/// could lose it the answer.
const HEAD_TIME: Duration = Duration::from_secs(10);

/// Left to the requests of a client that ended, whose connections are closed with it.
const SETTLING_TIME: Duration = Duration::from_secs(1);

const SETTLING_POLL: Duration = Duration::from_millis(5);

/// Left before another try when the system gives no connection, for want of descriptors.
const ACCEPT_REST: Duration = Duration::from_millis(100);

/// Within the 300 s after which a client gives up, with room for a load and a full window read.
pub const HOLD: Duration = Duration::from_secs(240);

/// Of those that gave the token, and again of those that have not yet.
const CONNECTIONS: usize = 32;

/// What an agent's client reaches the gateway through while its session lasts.
pub struct Relay {
    gateway: Mutex<Gateway<'static>>,
    model: String,
    runs_here: bool,
    token: String,
    account: Mutex<Account>,
    ticket: Mutex<Ticket>,
    line: Line,
    hold: Duration,
    unproven: Arc<AtomicUsize>,
    served: Arc<AtomicUsize>,
}

struct Refusal(u16, String);

fn refused(status: u16, told: impl Into<String>) -> Refusal {
    Refusal(status, told.into())
}

impl From<anyhow::Error> for Refusal {
    /// The client asks again for a while, then shows the message.
    fn from(cause: anyhow::Error) -> Refusal {
        Refusal(503, format!("ai-task: {cause:#}"))
    }
}

/// One connection counted among the `CONNECTIONS` until it is dropped.
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(count: &Arc<AtomicUsize>) -> Option<Place> {
        let place = Place(Arc::clone(count));
        (count.fetch_add(1, Ordering::SeqCst) < CONNECTIONS).then_some(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Relay {
    /// `ticket` is the session's, begun; `hold` how long one of its requests waits for its turn before
    /// it is refused.
    pub fn new(
        gateway: Gateway<'static>,
        model: &Model,
        ticket: Ticket,
        hold: Duration,
    ) -> Result<Relay> {
        Ok(Relay {
            gateway: Mutex::new(gateway),
            model: model.id.clone(),
            runs_here: model.runs_here(),
            token: random_hexadecimal::<32>()?,
            account: Mutex::default(),
            ticket: Mutex::new(ticket),
            line: Line::default(),
            hold,
            unproven: Arc::default(),
            served: Arc::default(),
        })
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Listens until the process ends.
    pub fn listen(self: Arc<Relay>) -> Result<SocketAddr> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("cannot listen on the loopback for the session's client")?;
        let address = listener.local_addr()?;
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else {
                    std::thread::sleep(ACCEPT_REST);
                    continue;
                };
                // Dropped, a connection past the bound is closed.
                let Some(unproven) = Place::take(&self.unproven) else {
                    continue;
                };
                let relay = Arc::clone(&self);
                // Without a thread to serve it, the connection is closed.
                let _ = std::thread::Builder::new().spawn(move || relay.serve(&client, unproven));
            }
        });
        Ok(address)
    }

    fn serve(&self, client: &TcpStream, unproven: Place) {
        let mut method = String::new();
        let mut unproven = Some(unproven);
        // A client that is gone is told nothing.
        let _ = client.set_nodelay(true);
        if let Err(refusal) = self.answer(client, &mut unproven, &mut method) {
            let _ = tell(client, &refusal, &method);
        }
        let _ = client.shutdown(Shutdown::Both);
    }

    fn answer(
        &self,
        client: &TcpStream,
        unproven: &mut Option<Place>,
        method: &mut String,
    ) -> Result<(), Refusal> {
        let mut timed = DeadlineStream::new(client, Deadline::starting_now(HEAD_TIME));
        let (head, body) = http::split_head(&mut timed, "the request")
            .map_err(|cause| refused(400, format!("{cause:#}")))?;
        let asked = Asked::read(&head)
            .ok_or_else(|| refused(400, "the request's head is no HTTP that ai-task reads"))?;
        method.clone_from(&asked.method);
        if !self.is_token(asked.token.as_deref()) {
            return Err(refused(
                401,
                "the request does not give the session's token, `AI_TASK_TOKEN`, as a Bearer one",
            ));
        }
        let _served = Place::take(&self.served)
            .ok_or_else(|| refused(503, format!("{CONNECTIONS} requests are under way already")))?;
        *unproven = None;
        client.set_read_timeout(None).map_err(anyhow::Error::from)?;
        let route = ROUTES
            .iter()
            .find(|route| asked.method == "POST" && asked.path == **route)
            .ok_or_else(|| {
                refused(
                    404,
                    format!("a session asks its model by POST on {}", ROUTES.join(", ")),
                )
            })?;
        let body = read_body(client, body, asked.length)?;
        if !asks_alone(&body, &self.model) {
            return Err(refused(
                403,
                format!(
                    "the session runs on the model `{}`, which the request's body must name, once, \
                     as its `model`",
                    self.model
                ),
            ));
        }
        self.hand_on(client, route, &body)
    }

    fn is_token(&self, given: Option<&str>) -> bool {
        let given = given.unwrap_or_default().as_bytes();
        let token = self.token.as_bytes();
        // Every byte is compared, so that the time taken tells nothing of the first that differs.
        let differing = given
            .iter()
            .zip(token)
            .fold(0, |differing, (a, b)| differing | (a ^ b));
        given.len() == token.len() && differing == 0
    }

    fn hand_on(&self, client: &TcpStream, route: &str, body: &[u8]) -> Result<(), Refusal> {
        let mut turn = self.turn(client)?;
        let answered = self.hand_on_at_its_turn(client, route, body);
        let usage = answered.as_ref().ok().copied().flatten();
        turn.rest(usage.map(|Usage { tokens, .. }| tokens.prompt + tokens.completion));
        answered.map(|_| ())
    }

    /// The requests of a session go one at a time, in their order, each at its turn in the queue.
    fn turn(&self, client: &TcpStream) -> Result<MutexGuard<'_, Ticket>, Refusal> {
        let (start, asked) = (Instant::now(), SystemTime::now());
        let in_line = self.line.join();
        let mut first_since = None;
        loop {
            let mut ticket = match in_line.is_first().then(|| self.ticket.try_lock()) {
                Some(Ok(ticket)) => Some(ticket),
                Some(Err(TryLockError::Poisoned(ticket))) => Some(ticket.into_inner()),
                Some(Err(TryLockError::WouldBlock)) | None => None,
            };
            let now = SystemTime::now();
            if let Some(ticket) = ticket.take_if(|ticket| {
                first_since.get_or_insert_with(Instant::now);
                ticket.ask(asked, now);
                ticket.take(now).is_none()
            }) {
                lock(&self.account).held += first_since.map(waited_since).unwrap_or_default();
                return Ok(ticket);
            }
            let left = has_left(client);
            if left || start.elapsed() >= self.hold {
                if let Some(ticket) = &mut ticket {
                    ticket.withdraw(now, !left);
                }
                return Err(refused(
                    503,
                    "the session's request waited too long for its turn, and is to be asked again; \
                     `ai-task queue` tells what runs",
                ));
            }
            drop(ticket);
            std::thread::sleep(LOOK);
        }
    }

    fn hand_on_at_its_turn(
        &self,
        client: &TcpStream,
        route: &str,
        body: &[u8],
    ) -> Result<Option<Usage>, Refusal> {
        let gateway = lock(&self.gateway).clone();
        let running = gateway.running_in_session()?;
        let Sent {
            stream: mut upstream,
            cut_short,
        } = gateway.send_in_session(route, body)?;
        *lock(&self.gateway) = gateway;
        lock(&self.account).begins_request(self.runs_here && would_load(&running, &self.model));
        let closing = upstream.try_clone().map_err(anyhow::Error::from)?;
        let leaving = client.try_clone().map_err(anyhow::Error::from)?;
        // Ends once the client leaves, or once its connection is closed after the answer.
        std::thread::spawn(move || {
            let _ = io::copy(&mut &leaving, &mut io::sink());
            let _ = closing.shutdown(Shutdown::Both);
        });
        let (head, start) = match http::read_head(&mut upstream) {
            Ok(head) => head,
            Err(cause) => {
                lock(&self.account).ends_request(true, None);
                return Err(cut_short.unwrap_or(cause).into());
            }
        };
        let mut usage = UsageReader::default();
        // Past its head, an answer that breaks off reaches the client as it broke off.
        let _ = write_head(client, &head)
            .and_then(|()| pass(&mut start.chain(&mut upstream), client, &mut usage));
        let refused = !(200..300).contains(&head.status);
        let usage = usage.finish();
        lock(&self.account).ends_request(refused, usage);
        Ok(usage)
    }

    /// Once the client has ended, and its requests with it.
    pub fn final_account(&self) -> Account {
        let settling = Deadline::starting_now(SETTLING_TIME);
        while self.served.load(Ordering::SeqCst) > 0 && !settling.left().is_zero() {
            std::thread::sleep(SETTLING_POLL);
        }
        self.account()
    }

    pub fn account(&self) -> Account {
        lock(&self.account).clone()
    }
}

/// What a thread that panicked left is still true.
fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One that closed its sending side alone is taken for gone: nothing tells the two apart.
fn has_left(client: &TcpStream) -> bool {
    let next = client
        .set_nonblocking(true)
        .and_then(|()| client.peek(&mut [0]));
    let _ = client.set_nonblocking(false);
    match next {
        Ok(read) => read == 0,
        Err(cause) => cause.kind() != io::ErrorKind::WouldBlock,
    }
}

fn pass(from: &mut impl Read, mut client: &TcpStream, usage: &mut UsageReader) -> io::Result<()> {
    let mut buffer = [0; 64 << 10];
    loop {
        let read = from.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        client.write_all(&buffer[..read])?;
        usage.read(&buffer[..read]);
    }
}

pub fn random_hexadecimal<const BYTES: usize>() -> Result<String> {
    let mut bytes = [0; BYTES];
    File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .context("cannot draw the session's secrets from /dev/urandom")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Asked {
    method: String,
    /// As it is written, up to its `?`.
    path: String,
    token: Option<String>,
    length: Option<usize>,
}

impl Asked {
    fn read(head: &[u8]) -> Option<Asked> {
        let mut lines = std::str::from_utf8(head).ok()?.split("\r\n");
        let (method, rest) = lines.next()?.split_once(' ')?;
        let (target, version) = rest.split_once(' ')?;
        if !version.starts_with("HTTP/1.") {
            return None;
        }
        let mut asked = Asked {
            method: method.to_owned(),
            path: target.split('?').next()?.to_owned(),
            token: None,
            length: None,
        };
        let mut chunked = false;
        for line in lines {
            let (name, value) = line.split_once(':')?;
            let value = value.trim();
            if name.eq_ignore_ascii_case("authorization") {
                asked.token = value.strip_prefix("Bearer ").map(str::to_owned);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = true;
            } else if name.eq_ignore_ascii_case("content-length") {
                let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
                if !digits || asked.length.is_some() {
                    return None;
                }
                asked.length = Some(value.parse().ok()?);
            }
        }
        if chunked {
            asked.length = None;
        }
        Some(asked)
    }
}

fn read_body(
    client: &TcpStream,
    mut body: Vec<u8>,
    length: Option<usize>,
) -> Result<Vec<u8>, Refusal> {
    let length = length.ok_or_else(|| refused(411, "the request gives no `Content-Length`"))?;
    if length > BODY_LIMIT {
        return Err(refused(
            413,
            format!("the request's body is longer than the {BODY_LIMIT} bytes ai-task hands on"),
        ));
    }
    let missing = length.saturating_sub(body.len());
    client
        .take(missing as u64)
        .read_to_end(&mut body)
        .map_err(anyhow::Error::from)?;
    if body.len() != length {
        return Err(refused(
            400,
            "the request's body does not hold the length it gives",
        ));
    }
    Ok(body)
}

/// A server may read a key whatever its case, and keep the last of two: none other may stand beside
/// the session's.
fn asks_alone(body: &[u8], model: &str) -> bool {
    struct Models<'a>(&'a str);

    impl<'de> Visitor<'de> for Models<'_> {
        type Value = bool;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut named = 0;
            let mut right = true;
            while let Some(key) = map.next_key::<String>()? {
                if key.eq_ignore_ascii_case("model") {
                    named += 1;
                    right &= key == "model" && map.next_value::<String>()? == self.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(named == 1 && right)
        }
    }

    let mut read = serde_json::Deserializer::from_slice(body);
    let alone = read.deserialize_map(Models(model)).unwrap_or(false);
    alone && read.end().is_ok()
}

fn write_head(mut client: &TcpStream, head: &Head) -> io::Result<()> {
    let mut lines = format!("HTTP/1.1 {} \r\nConnection: close\r\n", head.status);
    if let Some(kind) = &head.content_type {
        lines.push_str(&format!("Content-Type: {kind}\r\n"));
    }
    if let Some(length) = head.length {
        lines.push_str(&format!("Content-Length: {length}\r\n"));
    }
    if let Some(delay) = head.retry_after {
        lines.push_str(&format!("Retry-After: {}\r\n", delay.as_secs()));
    }
    lines.push_str("\r\n");
    client.write_all(lines.as_bytes())
}

/// The form of an error that the clients of the three routes read.
fn tell(mut client: &TcpStream, refusal: &Refusal, method: &str) -> io::Result<()> {
    let Refusal(status, message) = refusal;
    let error = json!({"type": "error", "error": {"type": "ai_task_error", "message": message}});
    let body = error.to_string();
    write_head(
        client,
        &Head {
            status: *status,
            length: Some(body.len()),
            retry_after: None,
            content_type: Some("application/json".to_owned()),
        },
    )?;
    if method != "HEAD" {
        client.write_all(body.as_bytes())?;
    }
    client.shutdown(Shutdown::Write)?;
    let mut rest = DeadlineStream::new(client, Deadline::starting_now(HEAD_TIME));
    io::copy(&mut rest, &mut io::sink()).map(|_| ())
}

/// The requests of a session that wait, in the order they came.
#[derive(Default)]
struct Line(Mutex<VecDeque<Arc<()>>>);

/// One place in the line until it is dropped.
struct InLine<'a> {
    line: &'a Line,
    place: Arc<()>,
}

impl Line {
    fn join(&self) -> InLine<'_> {
        let place = Arc::default();
        lock(&self.0).push_back(Arc::clone(&place));
        InLine { line: self, place }
    }
}

impl InLine<'_> {
    fn is_first(&self) -> bool {
        lock(&self.line.0)
            .front()
            .is_some_and(|first| Arc::ptr_eq(first, &self.place))
    }
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        lock(&self.line.0).retain(|place| !Arc::ptr_eq(place, &self.place));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_of_a_line_is_the_one_that_came_first_among_those_that_stay() {
        let line = Line::default();
        let [first, second, third] = [line.join(), line.join(), line.join()];
        let firsts = |those: &[&InLine]| those.iter().map(|it| it.is_first()).collect::<Vec<_>>();
        assert_eq!(firsts(&[&first, &second, &third]), [true, false, false]);

        drop(second);
        assert_eq!(firsts(&[&first, &third]), [true, false]);
        drop(first);
        let fourth = line.join();
        assert_eq!(firsts(&[&third, &fourth]), [true, false]);
        drop(third);
        assert!(fourth.is_first());
    }
}
