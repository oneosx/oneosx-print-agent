//! Command line and environment.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage:
  oneosx-print-relay [--listen ADDR] [--tls-cert PEM --tls-key PEM] [--trust-proxy]

Options:
  --listen ADDR    Listen on ADDR (default 127.0.0.1:8080, for a TLS reverse
                   proxy in front). Environment: ONEOSX_RELAY_LISTEN.
  --tls-cert PEM   Serve HTTPS with this certificate chain ...
                   Environment: ONEOSX_RELAY_TLS_CERT.
  --tls-key PEM    ... and this private key. Environment: ONEOSX_RELAY_TLS_KEY.
  --trust-proxy    Rate-limit by the last X-Forwarded-For address instead of
                   the connecting address. Only behind a reverse proxy that
                   sets it. Environment: ONEOSX_RELAY_TRUST_PROXY=1.
  -h, --help       Show this help.
  -V, --version    Show the version.

Arguments win over the environment.";

/// Default listen address: loopback, behind a reverse proxy doing TLS.
pub const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 8080);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run(RunOptions),
    Help,
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    pub listen: SocketAddr,
    pub tls: Option<TlsFiles>,
    pub trust_proxy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// Parses the arguments after the program name, with `env` (like
/// `std::env::var_os`) as the fallback for unset options. `--name value` and
/// `--name=value` are both accepted. Errors are one-line messages for
/// stderr, shown with [`USAGE`].
pub fn parse(
    args: impl IntoIterator<Item = OsString>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<Command, String> {
    let mut args = args.into_iter();
    let mut listen = None;
    let mut cert = None;
    let mut key = None;
    let mut trust_proxy = false;
    while let Some(arg) = args.next() {
        let text = arg
            .to_str()
            .ok_or_else(|| format!("invalid argument {arg:?}"))?
            .to_owned();
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) if name.starts_with("--") => {
                (name.to_owned(), Some(OsString::from(value)))
            }
            _ => (text, None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--listen" => set_once(&mut listen, &name, value()?)?,
            "--tls-cert" => set_once(&mut cert, &name, value()?)?,
            "--tls-key" => set_once(&mut key, &name, value()?)?,
            "--trust-proxy" if inline.is_none() => trust_proxy = true,
            _ => return Err(format!("unknown argument {name:?}")),
        }
    }

    let from_env = |name: &str| env(name).filter(|value| !value.is_empty());
    let listen = match listen.or_else(|| from_env("ONEOSX_RELAY_LISTEN")) {
        Some(raw) => raw
            .to_str()
            .and_then(|raw| raw.parse::<SocketAddr>().ok())
            .ok_or_else(|| format!("--listen must be an IP address and port, got {raw:?}"))?,
        None => DEFAULT_LISTEN,
    };
    let cert = cert.or_else(|| from_env("ONEOSX_RELAY_TLS_CERT"));
    let key = key.or_else(|| from_env("ONEOSX_RELAY_TLS_KEY"));
    let tls = match (cert, key) {
        (Some(cert), Some(key)) => Some(TlsFiles {
            cert: PathBuf::from(cert),
            key: PathBuf::from(key),
        }),
        (None, None) => None,
        _ => return Err("--tls-cert and --tls-key go together".to_owned()),
    };
    if !trust_proxy && let Some(raw) = from_env("ONEOSX_RELAY_TRUST_PROXY") {
        trust_proxy = match raw.to_str() {
            Some("1" | "true" | "yes") => true,
            Some("0" | "false" | "no") => false,
            _ => {
                return Err(format!(
                    "ONEOSX_RELAY_TRUST_PROXY must be 1 or 0, got {raw:?}"
                ));
            }
        };
    }
    Ok(Command::Run(RunOptions {
        listen,
        tls,
        trust_proxy,
    }))
}

fn set_once<T>(slot: &mut Option<T>, name: &str, value: T) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{name} given twice"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(args: &[&str], env: &[(&str, &str)]) -> Result<Command, String> {
        let env: Vec<(String, OsString)> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
            .collect();
        parse(args.iter().map(OsString::from), |name| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })
    }

    fn run(listen: &str, tls: Option<(&str, &str)>, trust_proxy: bool) -> Command {
        Command::Run(RunOptions {
            listen: listen.parse().unwrap(),
            tls: tls.map(|(cert, key)| TlsFiles {
                cert: PathBuf::from(cert),
                key: PathBuf::from(key),
            }),
            trust_proxy,
        })
    }

    #[test]
    fn defaults_arguments_and_environment() {
        assert_eq!(parse_with(&[], &[]), Ok(run("127.0.0.1:8080", None, false)));
        assert_eq!(
            parse_with(
                &[
                    "--listen=[::]:443",
                    "--tls-cert",
                    "c.pem",
                    "--tls-key=k.pem",
                    "--trust-proxy"
                ],
                &[]
            ),
            Ok(run("[::]:443", Some(("c.pem", "k.pem")), true))
        );
        assert_eq!(
            parse_with(
                &[],
                &[
                    ("ONEOSX_RELAY_LISTEN", "0.0.0.0:9000"),
                    ("ONEOSX_RELAY_TLS_CERT", "c.pem"),
                    ("ONEOSX_RELAY_TLS_KEY", "k.pem"),
                    ("ONEOSX_RELAY_TRUST_PROXY", "1"),
                ]
            ),
            Ok(run("0.0.0.0:9000", Some(("c.pem", "k.pem")), true))
        );
        // Arguments win.
        assert_eq!(
            parse_with(
                &["--listen", "127.0.0.1:1"],
                &[("ONEOSX_RELAY_LISTEN", "0.0.0.0:9000")]
            ),
            Ok(run("127.0.0.1:1", None, false))
        );
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        for args in [
            &["--listen"][..],
            &["--listen", "8080"],
            &["--listen", "localhost:8080"],
            &["--listen="],
            &["--listen", "127.0.0.1:1", "--listen", "127.0.0.1:2"],
            &["--tls-cert", "c.pem"],
            &["--tls-key", "k.pem"],
            &["--trust-proxy=1"],
            &["--verbose"],
            &["serve"],
        ] {
            assert!(
                parse_with(args, &[]).is_err(),
                "{args:?} should be rejected"
            );
        }
        assert!(parse_with(&[], &[("ONEOSX_RELAY_TLS_KEY", "k.pem")]).is_err());
        assert!(parse_with(&[], &[("ONEOSX_RELAY_TRUST_PROXY", "maybe")]).is_err());
        assert_eq!(parse_with(&["--listen", "x", "-h"], &[]), Ok(Command::Help));
        assert_eq!(parse_with(&["-V"], &[]), Ok(Command::Version));
    }
}
