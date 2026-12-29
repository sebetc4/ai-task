use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use anyhow::{Context, Result, bail};

/// The kernel's `TCP_LISTEN` and `TCP_ESTABLISHED`, as its tables write them.
const LISTEN: &str = "0A";

const ESTABLISHED: &str = "01";

pub fn held_by(listen: SocketAddr, pid: u32) -> Result<bool> {
    let inodes = in_table(listen, listening)?;
    let fds = format!("/proc/{pid}/fd");
    let entries = match std::fs::read_dir(&fds) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        entries => entries
            .with_context(|| format!("cannot read the descriptors of process {pid}, {fds}"))?,
    };
    Ok(entries
        .flatten()
        // A descriptor closed meanwhile holds no socket any more.
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter_map(|target| socket_inode(&target))
        .any(|inode| inodes.contains(&inode)))
}

pub fn connected_to(server: SocketAddr) -> Result<bool> {
    in_table(server, connected)
}

fn in_table<T>(address: SocketAddr, find: fn(&str, SocketAddr) -> Result<T>) -> Result<T> {
    let table = match address {
        SocketAddr::V4(_) => "/proc/net/tcp",
        SocketAddr::V6(_) => "/proc/net/tcp6",
    };
    std::fs::read_to_string(table)
        .map_err(anyhow::Error::from)
        .and_then(|text| find(&text, address))
        .with_context(|| format!("cannot read {table}"))
}

struct Socket<'a> {
    local: (IpAddr, u16),
    remote: (IpAddr, u16),
    state: &'a str,
    inode: u64,
}

fn sockets(table: &str) -> Result<Vec<Socket<'_>>> {
    table
        .lines()
        .enumerate()
        // The first line names the columns.
        .skip(1)
        .map(|(index, line)| socket(line).with_context(|| format!("line {}", index + 1)))
        .collect()
}

fn socket(line: &str) -> Result<Socket<'_>> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let [_, local, remote, state, _, _, _, _, _, inode, ..] = fields[..] else {
        bail!("fewer fields than a socket has");
    };
    Ok(Socket {
        local: address(local)?,
        remote: address(remote)?,
        state,
        inode: inode
            .parse()
            .with_context(|| format!("`{inode}` is no inode"))?,
    })
}

fn connected(table: &str, server: SocketAddr) -> Result<bool> {
    let server = (server.ip(), server.port());
    Ok(sockets(table)?
        .iter()
        .any(|socket| socket.state == ESTABLISHED && socket.remote == server))
}

fn listening(table: &str, listen: SocketAddr) -> Result<Vec<u64>> {
    let listen = (listen.ip(), listen.port());
    Ok(sockets(table)?
        .into_iter()
        .filter(|socket| socket.state == LISTEN && socket.local == listen)
        .map(|socket| socket.inode)
        .collect())
}

/// `<ip>:<port>` in hexadecimal: the port as a number, the IP as the kernel stores it, in 32-bit
/// words of the host's byte order.
fn address(field: &str) -> Result<(IpAddr, u16)> {
    let unreadable = || format!("`{field}` is no socket address");
    let (ip, port) = field.split_once(':').with_context(unreadable)?;
    let port = u16::from_str_radix(port, 16).with_context(unreadable)?;
    let words: Option<Vec<u32>> = (0..ip.len())
        .step_by(8)
        .map(|at| {
            ip.get(at..at + 8)
                .and_then(|word| u32::from_str_radix(word, 16).ok())
        })
        .collect();
    let bytes: Vec<u8> = words
        .with_context(unreadable)?
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .collect();
    let ip = match <[u8; 4]>::try_from(bytes.as_slice()) {
        Ok(v4) => IpAddr::from(v4),
        Err(_) => IpAddr::from(<[u8; 16]>::try_from(bytes.as_slice()).with_context(unreadable)?),
    };
    Ok((ip, port))
}

fn socket_inode(target: &Path) -> Option<u64> {
    target
        .to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::process::{Command, Stdio};

    use super::*;

    const TCP: &str = include_str!("../../tests/fixtures/proc/net-tcp.txt");
    const TCP6: &str = include_str!("../../tests/fixtures/proc/net-tcp6.txt");
    const FD_LINKS: &str = include_str!("../../tests/fixtures/proc/fd-links.txt");

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_listening_socket_is_found_by_its_address() {
        for (table, listen, inodes) in [
            (TCP, "127.0.0.1:8080", &[22839327][..]),
            (TCP, "127.0.0.1:44389", &[23943635][..]),
            (TCP, "0.0.0.0:57149", &[23943636][..]),
            (TCP6, "[::1]:41771", &[23943637][..]),
            (TCP6, "[::]:52793", &[23943638][..]),
        ] {
            assert_eq!(
                listening(table, addr(listen)).ok().as_deref(),
                Some(inodes),
                "{listen}"
            );
        }
    }

    #[test]
    fn a_socket_that_does_not_listen_or_listens_elsewhere_is_not_found() {
        for (table, listen) in [
            // Connected to, not listening.
            (TCP, "127.0.0.1:41444"),
            // The port of an unspecified listener, on another address.
            (TCP, "127.0.0.1:57149"),
            (TCP, "127.0.0.1:9999"),
            (TCP6, "[::1]:8080"),
        ] {
            assert_eq!(
                listening(table, addr(listen)).ok().as_deref(),
                Some(&[][..]),
                "{listen}"
            );
        }
    }

    #[test]
    fn a_connection_is_found_by_the_address_it_goes_to_and_a_listening_socket_is_none() {
        for (server, connection) in [
            ("127.0.0.1:44389", true),
            ("127.0.0.2:44389", false),
            ("127.0.0.1:8080", false),
            // Where the listening sockets of the table say they are connected.
            ("0.0.0.0:0", false),
        ] {
            assert_eq!(
                connected(TCP, addr(server)).ok(),
                Some(connection),
                "{server}"
            );
        }
    }

    #[test]
    fn a_server_is_connected_to_for_as_long_as_a_connection_to_it_is_open() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = listener.local_addr().unwrap();

        let before = connected_to(server).ok();
        let _client = TcpStream::connect(server).unwrap();
        let during = connected_to(server).ok();

        assert_eq!((before, during), (Some(false), Some(true)));
    }

    #[test]
    fn a_table_line_that_cannot_be_read_is_refused() {
        let table = format!(
            "{}\n   4: 0100007F 00000000:0000 0A\n",
            TCP.lines().next().unwrap()
        );

        assert!(listening(&table, addr("127.0.0.1:8080")).is_err());
    }

    #[test]
    fn a_descriptor_names_its_socket_by_inode_and_nothing_else_does() {
        let inodes: Vec<_> = FD_LINKS
            .lines()
            .filter_map(|line| line.split_once(" -> "))
            .filter_map(|(_, target)| socket_inode(Path::new(target)))
            .collect();

        assert_eq!(inodes, [6275204]);
    }

    #[test]
    fn a_socket_this_process_listens_on_is_held_by_it_alone() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = listener.local_addr().unwrap();
        // A child inherits no socket of std's, all opened close-on-exec.
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();

        let by_self = held_by(listen, std::process::id()).ok();
        let by_child = held_by(listen, child.id()).ok();
        let elsewhere = held_by(
            addr(&format!("127.0.0.3:{}", listen.port())),
            std::process::id(),
        )
        .ok();
        drop(child.stdin.take());
        child.wait().unwrap();

        assert_eq!(by_self, Some(true));
        assert_eq!(by_child, Some(false));
        assert_eq!(elsewhere, Some(false));
    }

    #[test]
    fn a_process_that_ended_holds_no_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut ended = Command::new("true").spawn().unwrap();
        ended.wait().unwrap();

        assert_eq!(
            held_by(listener.local_addr().unwrap(), ended.id()).ok(),
            Some(false)
        );
    }
}
