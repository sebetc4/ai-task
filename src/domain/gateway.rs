use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running {
        listen: SocketAddr,
        pid: u32,
    },
    /// `leftovers` names each model server that runs without the gateway, with its PID.
    Stopped {
        leftovers: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub model: String,
    pub state: String,
    pub command_line: String,
    pub proxy: String,
}

pub fn would_load(running: &[Running], model: &str) -> bool {
    !running
        .iter()
        .any(|run| run.model == model && matches!(run.state.as_str(), "ready" | "starting"))
}

pub fn loopback_destination(listen: SocketAddr) -> Result<SocketAddr> {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip if ip.is_loopback() => ip,
        ip => bail!(
            "the gateway listens on {ip}, not a loopback address: ai-task sends its key to no \
             other, since it would cross the network in clear"
        ),
    };
    Ok(SocketAddr::new(ip, listen.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(model: &str, state: &str, command_line: &str) -> Running {
        Running {
            model: model.to_owned(),
            state: state.to_owned(),
            command_line: command_line.to_owned(),
            proxy: String::new(),
        }
    }

    #[test]
    fn a_request_loads_a_model_unless_it_is_ready_or_starting() {
        let other = run("qwen3.8-27b", "ready", "");
        for (running, loads_it) in [
            (vec![], true),
            (vec![other.clone()], true),
            (vec![other.clone(), run("flux", "ready", "")], false),
            (vec![run("flux", "starting", "")], false),
            (vec![run("flux", "stopping", "")], true),
            (vec![run("flux", "shutdown", "")], true),
        ] {
            assert_eq!(would_load(&running, "flux"), loads_it, "{running:?}");
        }
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_loopback_address_is_kept_as_given() {
        for listen in ["127.0.0.1:8080", "127.0.0.2:8080", "[::1]:8080"] {
            assert_eq!(
                loopback_destination(addr(listen)).ok(),
                Some(addr(listen)),
                "{listen}"
            );
        }
    }

    #[test]
    fn the_unspecified_address_is_reached_on_the_loopback_of_its_family() {
        for (listen, to) in [
            ("0.0.0.0:8080", "127.0.0.1:8080"),
            ("[::]:8080", "[::1]:8080"),
        ] {
            assert_eq!(
                loopback_destination(addr(listen)).ok(),
                Some(addr(to)),
                "{listen}"
            );
        }
    }

    #[test]
    fn any_other_address_is_refused_as_not_loopback() {
        for listen in [
            "192.168.1.10:8080",
            "10.0.0.1:8080",
            "[fe80::1]:8080",
            "[::ffff:127.0.0.1]:8080",
        ] {
            let err = format!("{:#}", loopback_destination(addr(listen)).unwrap_err());

            assert!(err.contains("loopback"), "{listen}: {err}");
            assert!(
                err.contains(&addr(listen).ip().to_string()),
                "{listen}: {err}"
            );
        }
    }
}
