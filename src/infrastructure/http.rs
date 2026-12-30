use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::infrastructure::deadline::{Deadline, seconds};
use crate::infrastructure::key_file::Key;

const HEAD_LIMIT: usize = 64 << 10;

#[derive(Debug)]
pub struct Connection {
    pub stream: TcpStream,
    pub key: Key,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
pub struct Content<'a> {
    pub kind: &'a str,
    pub bytes: &'a [u8],
}

impl<'a> Content<'a> {
    pub fn json(bytes: &'a [u8]) -> Content<'a> {
        Content {
            kind: "application/json",
            bytes,
        }
    }
}

/// One HTTP/1.0 request, to which llama-swap answers without chunks; `None` when no answer came
/// before `deadline`.
pub fn exchange(
    connection: Connection,
    path: &str,
    content: Option<Content>,
    deadline: Deadline,
    limit: usize,
) -> Result<Option<Answer>> {
    let Connection { stream, key } = connection;
    let method = method(content);
    let host = address_of(&stream)?;
    let mut timed = DeadlineStream::new(&stream, deadline);
    let sent = write_request(&mut timed, host, key.secret(), path, content);
    drop(key);
    if let Err(err) = sent {
        if timed.expired {
            return Err(anyhow!(
                "the gateway did not take the request whole before the run's `gateway.timeout` \
                 of {} ran out: it runs nothing for {method} {path}, and the request is not sent \
                 again",
                seconds(deadline.budget())
            ));
        }
        // A gateway may answer, a refused key among others, and close before it reads a large body,
        // the rest of which the write then fails on: that answer says what to do.
        return read_answer(&mut timed, limit).map(Some).or_else(|_| {
            Err(err).with_context(|| format!("cannot send {method} {path} to the gateway"))
        });
    }
    match read_answer(&mut timed, limit) {
        Err(_) if timed.expired => Ok(None),
        result => result
            .map(Some)
            .with_context(|| format!("reading the gateway's answer to {method} {path}")),
    }
}

fn address_of(stream: &TcpStream) -> Result<SocketAddr> {
    stream
        .peer_addr()
        .context("cannot read the gateway's address from its connection")
}

/// A request whose answer is the caller's to read, as it comes, `read_head` first.
#[derive(Debug)]
pub struct Sent {
    pub stream: TcpStream,
    /// A gateway may answer, and close, before it reads a large body: the answer, when there is one,
    /// says more than this.
    pub cut_short: Option<anyhow::Error>,
}

pub fn send(connection: Connection, path: &str, json: &[u8], deadline: Deadline) -> Result<Sent> {
    let Connection { stream, key } = connection;
    let host = address_of(&stream)?;
    let mut timed = DeadlineStream::new(&stream, deadline);
    let sent = write_request(
        &mut timed,
        host,
        key.secret(),
        path,
        Some(Content::json(json)),
    )
    .with_context(|| format!("cannot send POST {path} to the gateway"));
    let cut_short = match sent {
        // The gateway read nothing in time: it has no answer to give.
        Err(cause) if timed.expired => return Err(cause),
        sent => sent.err(),
    };
    stream.set_read_timeout(None)?;
    Ok(Sent { stream, cut_short })
}

pub struct DeadlineStream<'a> {
    stream: &'a TcpStream,
    deadline: Deadline,
    expired: bool,
}

impl<'a> DeadlineStream<'a> {
    pub fn new(stream: &'a TcpStream, deadline: Deadline) -> DeadlineStream<'a> {
        DeadlineStream {
            stream,
            deadline,
            expired: false,
        }
    }

    fn left(&mut self) -> io::Result<Duration> {
        let left = self.deadline.left();
        if left.is_zero() {
            self.expired = true;
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }

    fn note_expiry<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(err) = &result
            && matches!(
                err.kind(),
                // A socket tells its timeout as `WouldBlock`.
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        {
            self.expired = true;
        }
        result
    }
}

impl Read for DeadlineStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        self.stream.set_read_timeout(Some(left))?;
        let result = (&mut &*self.stream).read(buf);
        self.note_expiry(result)
    }
}

impl Write for DeadlineStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        self.stream.set_write_timeout(Some(left))?;
        let result = (&mut &*self.stream).write(buf);
        self.note_expiry(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn method(content: Option<Content>) -> &'static str {
    match content {
        Some(_) => "POST",
        None => "GET",
    }
}

fn write_request(
    out: &mut impl Write,
    host: SocketAddr,
    key: &str,
    path: &str,
    content: Option<Content>,
) -> io::Result<()> {
    let mut head = format!("{} {path} HTTP/1.0\r\nHost: {host}\r\n", method(content));
    head.push_str("Authorization: Bearer ");
    head.push_str(key);
    head.push_str("\r\n");
    if let Some(Content { kind, bytes }) = content {
        head.push_str(&format!("Content-Type: {kind}\r\n"));
        head.push_str(&format!("Content-Length: {}\r\n", bytes.len()));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    out.write_all(content.map_or(&[], |content| content.bytes))
}

/// The bytes before the first blank line, then those already read after it. `whose` names them in an
/// error.
pub fn split_head(input: &mut impl Read, whose: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut received = Vec::new();
    let mut buffer = [0; 8192];
    let end = loop {
        if let Some(end) = received.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if received.len() > HEAD_LIMIT + 3 {
            bail!("{whose} has a head longer than {HEAD_LIMIT} bytes");
        }
        let read = input.read(&mut buffer)?;
        if read == 0 {
            bail!("{whose} ended before its head did, the connection closed");
        }
        received.extend_from_slice(&buffer[..read]);
    };
    if end > HEAD_LIMIT {
        bail!("{whose} has a head longer than {HEAD_LIMIT} bytes");
    }
    let after = received.split_off(end + 4);
    received.truncate(end);
    Ok((received, after))
}

pub fn read_head(input: &mut impl Read) -> Result<(Head, Vec<u8>)> {
    let (head, after) = split_head(input, "the gateway's answer")?;
    Ok((parse_head(&head)?, after))
}

fn read_answer(input: &mut impl Read, limit: usize) -> Result<Answer> {
    let (head, mut body) = read_head(input)?;
    let Head {
        status,
        length,
        retry_after,
        ..
    } = head;
    match length {
        Some(length) => {
            if length > limit {
                bail!(
                    "the gateway's answer holds {length} bytes, more than the {limit} ai-task reads"
                );
            }
            let missing = length.saturating_sub(body.len());
            input.take(missing as u64).read_to_end(&mut body)?;
            if body.len() < length {
                bail!(
                    "the gateway's answer ends after {} of its {length} bytes",
                    body.len()
                );
            }
            body.truncate(length);
        }
        None => {
            let room = (limit + 1).saturating_sub(body.len());
            input.take(room as u64).read_to_end(&mut body)?;
            if body.len() > limit {
                bail!("the gateway's answer runs past the {limit} bytes ai-task reads");
            }
        }
    }
    Ok(Answer {
        status,
        body,
        retry_after,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    pub length: Option<usize>,
    pub retry_after: Option<Duration>,
    pub content_type: Option<String>,
}

fn parse_head(head: &[u8]) -> Result<Head> {
    let head =
        std::str::from_utf8(head).context("the gateway's answer has a head that is no text")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = match status_line.splitn(3, ' ').collect::<Vec<_>>()[..] {
        [version, code, ..] if version.starts_with("HTTP/1.") && code.len() == 3 => {
            code.parse::<u16>().ok()
        }
        _ => None,
    }
    .with_context(|| format!("the gateway's answer starts with no HTTP status: {status_line:?}"))?;
    let mut length = None;
    let mut retry_after = None;
    let mut content_type = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            bail!("the gateway's answer has a header line that is none: {line:?}");
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.parse::<usize>().with_context(|| {
                format!("the gateway's answer gives a length that is no number: {value:?}")
            })?);
        } else if name.eq_ignore_ascii_case("retry-after") {
            retry_after = value.parse().ok().map(Duration::from_secs);
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            bail!(
                "the gateway's answer comes in a transfer encoding, {value:?}, which an answer \
                 to HTTP/1.0 never has"
            );
        }
    }
    Ok(Head {
        status,
        length,
        retry_after,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::captures::body_of;

    const UNAUTHORIZED: &[u8] = include_bytes!("../../tests/fixtures/gateway/unauthorized.http");
    const UNKNOWN_MODEL: &[u8] = include_bytes!("../../tests/fixtures/gateway/unknown-model.http");
    const BACKEND_DIED: &[u8] = include_bytes!("../../tests/fixtures/gateway/backend-died.http");
    const CHAT: &[u8] = include_bytes!("../../tests/fixtures/gateway/chat-completion.http");

    fn read(raw: &[u8], limit: usize) -> Result<Answer> {
        read_answer(&mut &raw[..], limit)
    }

    fn err(raw: &[u8], limit: usize) -> String {
        format!("{:#}", read(raw, limit).unwrap_err())
    }

    /// Gives its bytes a few at a time, as a socket may.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.0.len()).min(7);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn each_capture_gives_its_status_and_its_body() {
        for (raw, status) in [
            (UNAUTHORIZED, 401),
            (UNKNOWN_MODEL, 404),
            (BACKEND_DIED, 502),
            (CHAT, 200),
        ] {
            let answer = read(raw, 1 << 20).unwrap();

            assert_eq!(answer.status, status);
            assert_eq!(answer.body, body_of(raw));
        }
    }

    #[test]
    fn a_request_the_gateway_does_not_take_in_time_is_an_error_and_no_answer_is_waited_for() {
        use std::os::unix::fs::PermissionsExt;

        let gateway = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "sk-0123456789abcdef").unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        let connection = Connection {
            stream: TcpStream::connect(gateway.local_addr().unwrap()).unwrap(),
            key: crate::infrastructure::key_file::read(file.path()).unwrap(),
        };

        let sent = send(
            connection,
            "/v1/messages",
            b"{}",
            Deadline::starting_now(Duration::ZERO),
        );

        assert!(format!("{:#}", sent.unwrap_err()).contains("/v1/messages"));
    }

    #[test]
    fn a_head_read_alone_gives_its_type_and_leaves_what_follows_it() {
        let raw =
            b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\n\r\ndata: 1";

        let (head, after) = read_head(&mut &raw[..]).unwrap();

        assert_eq!(
            head,
            Head {
                status: 200,
                length: None,
                retry_after: None,
                content_type: Some("text/event-stream; charset=utf-8".to_owned()),
            }
        );
        assert_eq!(after, b"data: 1");
    }

    const BUSY: &[u8] =
        include_bytes!("../../tests/fixtures/embedding/embeddinggemma-2-busy-embedding.http");

    #[test]
    fn a_busy_capture_gives_the_seconds_to_wait_and_an_answer_without_them_gives_none() {
        assert_eq!(
            read(BUSY, 1 << 20).unwrap().retry_after,
            Some(Duration::from_secs(1))
        );
        assert_eq!(read(CHAT, 1 << 20).unwrap().retry_after, None);

        let dated = b"HTTP/1.0 429 \r\nRetry-After: Sun, 27 Dec 2026 12:46:38 GMT\r\n\r\n";
        assert_eq!(read(dated, 1 << 20).unwrap().retry_after, None);
    }

    #[test]
    fn an_answer_arriving_in_pieces_is_read_whole() {
        let answer = read_answer(&mut Trickle(CHAT), 1 << 20).unwrap();

        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, body_of(CHAT));
    }

    #[test]
    fn a_body_past_its_content_length_is_cut_there() {
        let raw = [UNKNOWN_MODEL, b"trailing"].concat();

        assert_eq!(read(&raw, 1 << 20).unwrap().body, body_of(UNKNOWN_MODEL));
    }

    #[test]
    fn an_answer_ending_before_its_content_length_is_refused() {
        let raw = &CHAT[..CHAT.len() - 10];

        let err = err(raw, 1 << 20);

        assert!(err.contains("602 of its 612 bytes"), "{err}");
    }

    const MODELS_TO_THE_CLOSE: &[u8] = include_bytes!("../../tests/fixtures/image/models.http");

    #[test]
    fn the_capture_without_content_length_gives_its_body_to_the_close() {
        let answer = read(MODELS_TO_THE_CLOSE, 1 << 20).unwrap();

        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, body_of(MODELS_TO_THE_CLOSE));
        assert_eq!(answer.body.len(), 4343);
    }

    #[test]
    fn a_body_without_content_length_runs_to_the_close() {
        let raw = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nall of it";

        assert_eq!(read(raw, 1 << 20).unwrap().body, b"all of it");
    }

    #[test]
    fn a_body_at_the_limit_is_read() {
        let length = body_of(CHAT).len();
        assert_eq!(read(CHAT, length).unwrap().body, body_of(CHAT));

        let raw = b"HTTP/1.0 200 OK\r\n\r\n12345";
        assert_eq!(read(raw, 5).unwrap().body, b"12345");
    }

    #[test]
    fn a_body_past_the_limit_is_refused() {
        let length = body_of(CHAT).len();
        let refused = err(CHAT, length - 1);
        assert!(refused.contains("612 bytes"), "{refused}");
        assert!(refused.contains(&format!("{}", length - 1)), "{refused}");

        let refused = err(b"HTTP/1.0 200 OK\r\n\r\n123456", 5);
        assert!(refused.contains("5 bytes"), "{refused}");
    }

    #[test]
    fn a_connection_closed_before_the_head_ends_is_refused() {
        let err = err(b"HTTP/1.0 200 OK\r\nContent-Le", 1 << 20);

        assert!(err.contains("before"), "{err}");
    }

    #[test]
    fn a_head_past_its_bound_is_refused() {
        let raw = [
            &b"HTTP/1.0 200 OK\r\nX-Padding: "[..],
            &vec![b'a'; HEAD_LIMIT],
            b"\r\n\r\n",
        ]
        .concat();

        let err = err(&raw, 1 << 20);

        assert!(err.contains(&HEAD_LIMIT.to_string()), "{err}");
    }

    #[test]
    fn a_head_that_never_ends_is_refused_once_past_its_bound() {
        struct Endless(usize);

        impl Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                buf.fill(b'a');
                self.0 += buf.len();
                Ok(buf.len())
            }
        }

        let mut input = Endless(0);
        let err = format!("{:#}", read_answer(&mut input, 1 << 20).unwrap_err());

        assert!(err.contains(&HEAD_LIMIT.to_string()), "{err}");
        assert!(input.0 <= HEAD_LIMIT + 8192 + 3, "{} bytes read", input.0);
    }

    #[test]
    fn a_head_at_its_bound_whose_blank_line_arrives_split_is_read() {
        let line = b"HTTP/1.0 200 OK\r\nX-Padding: ";
        let padding = HEAD_LIMIT - line.len();
        let first = [&line[..], &vec![b'a'; padding], b"\r\n\r"].concat();

        let answer = read_answer(&mut first.chain(&b"\nbody"[..]), 1 << 20).unwrap();

        assert_eq!(answer.body, b"body");
    }

    #[test]
    fn a_body_without_content_length_arriving_after_its_head_is_bounded_by_the_limit() {
        let at = read_answer(&mut Trickle(b"HTTP/1.0 200 OK\r\n\r\n12345"), 5).unwrap();
        assert_eq!(at.body, b"12345");

        let past = read_answer(&mut Trickle(b"HTTP/1.0 200 OK\r\n\r\n123456"), 5).unwrap_err();
        assert!(format!("{past:#}").contains("5 bytes"), "{past:#}");
    }

    #[test]
    fn a_head_at_its_bound_is_read() {
        let line = b"HTTP/1.0 200 OK\r\nX-Padding: ";
        let padding = HEAD_LIMIT - line.len();
        let raw = [&line[..], &vec![b'a'; padding], b"\r\n\r\nbody"].concat();

        assert_eq!(read(&raw, 1 << 20).unwrap().body, b"body");
    }

    #[test]
    fn an_answer_that_is_no_http_is_refused() {
        for raw in [
            &b"SSH-2.0-OpenSSH_9.9\r\n\r\n"[..],
            b"HTTP/2 200\r\n\r\n",
            b"HTTP/1.0 OK\r\n\r\n",
            b"HTTP/1.0 20 OK\r\n\r\n",
            b"HTTP/1.0 200 OK\r\nno colon here\r\n\r\n",
            b"HTTP/1.0 200 OK\r\nContent-Length: many\r\n\r\n",
            b"HTTP/1.0 200 OK\r\n\xff: \xfe\r\n\r\n",
        ] {
            let err = err(raw, 1 << 20);

            assert!(err.contains("gateway"), "{}: {err}", raw.escape_ascii());
        }
    }

    #[test]
    fn a_status_line_without_a_reason_is_read() {
        assert_eq!(read(b"HTTP/1.1 204\r\n\r\n", 10).unwrap().status, 204);
    }

    #[test]
    fn a_chunked_answer_is_refused_since_http_1_0_has_none() {
        let raw = b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nbody\r\n0\r\n\r\n";

        let err = err(raw, 1 << 20);

        assert!(err.contains("chunked"), "{err}");
    }

    #[test]
    fn the_request_carries_the_key_as_a_bearer_token_and_its_body() {
        let mut out = Vec::new();
        let host: SocketAddr = "127.0.0.1:8080".parse().unwrap();

        write_request(
            &mut out,
            host,
            "sk-key",
            "/v1/chat/completions",
            Some(Content::json(b"{\"model\":\"m\"}")),
        )
        .unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "POST /v1/chat/completions HTTP/1.0\r\n\
             Host: 127.0.0.1:8080\r\n\
             Authorization: Bearer sk-key\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 13\r\n\
             \r\n\
             {\"model\":\"m\"}"
        );
    }

    #[test]
    fn a_request_without_body_sends_its_head_alone() {
        let mut out = Vec::new();
        let host: SocketAddr = "[::1]:8080".parse().unwrap();

        write_request(&mut out, host, "sk-key", "/v1/models", None).unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "GET /v1/models HTTP/1.0\r\n\
             Host: [::1]:8080\r\n\
             Authorization: Bearer sk-key\r\n\
             \r\n"
        );
    }
}
