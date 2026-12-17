//! Command line.

use std::ffi::OsString;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage:
  oneosx-print-server [--data-dir DIR] [--port N] [--tls-cert PEM --tls-key PEM]
  oneosx-print-server reset-password [--data-dir DIR]

Options:
  --data-dir DIR   Configuration, logs and the admin password. Default: data/
                   next to the executable if it exists, else the user's
                   configuration directory.
  --port N         Listen on port N only (default: first free of 19100-19109).
  --tls-cert PEM   Serve HTTPS with this certificate chain ...
  --tls-key PEM    ... and this private key.
  -h, --help       Show this help.
  -V, --version    Show the version.

reset-password clears the admin password; the next start prints a new
setup code.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run(RunOptions),
    ResetPassword { data_dir: Option<PathBuf> },
    Help,
    Version,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub data_dir: Option<PathBuf>,
    pub port: Option<u16>,
    pub tls: Option<TlsFiles>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// Parses the arguments after the program name. `--name value` and
/// `--name=value` are both accepted. Errors are one-line messages for
/// stderr, shown with [`USAGE`].
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let mut reset = false;
    let mut data_dir = None;
    let mut port = None;
    let mut cert = None;
    let mut key = None;
    let mut first = true;
    while let Some(arg) = args.next() {
        let text = arg
            .to_str()
            .ok_or_else(|| format!("invalid argument {arg:?}"))?
            .to_owned();
        if first && text == "reset-password" {
            reset = true;
            first = false;
            continue;
        }
        first = false;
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
            "--data-dir" => set_once(&mut data_dir, &name, PathBuf::from(value()?))?,
            "--port" => {
                let raw = value()?;
                let parsed = raw
                    .to_str()
                    .and_then(|raw| raw.parse::<u16>().ok())
                    .filter(|&port| port != 0)
                    .ok_or_else(|| format!("--port must be 1-65535, got {raw:?}"))?;
                set_once(&mut port, &name, parsed)?;
            }
            "--tls-cert" => set_once(&mut cert, &name, PathBuf::from(value()?))?,
            "--tls-key" => set_once(&mut key, &name, PathBuf::from(value()?))?,
            _ => return Err(format!("unknown argument {name:?}")),
        }
    }
    if reset {
        if port.is_some() || cert.is_some() || key.is_some() {
            return Err("reset-password only takes --data-dir".to_owned());
        }
        return Ok(Command::ResetPassword { data_dir });
    }
    let tls = match (cert, key) {
        (Some(cert), Some(key)) => Some(TlsFiles { cert, key }),
        (None, None) => None,
        _ => return Err("--tls-cert and --tls-key go together".to_owned()),
    };
    Ok(Command::Run(RunOptions {
        data_dir,
        port,
        tls,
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

    fn parse_str(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn run_options_accept_both_value_forms() {
        assert_eq!(parse_str(&[]), Ok(Command::Run(RunOptions::default())));
        assert_eq!(
            parse_str(&[
                "--data-dir",
                "/var/lib/x",
                "--port=8080",
                "--tls-cert=c.pem",
                "--tls-key",
                "k.pem"
            ]),
            Ok(Command::Run(RunOptions {
                data_dir: Some(PathBuf::from("/var/lib/x")),
                port: Some(8080),
                tls: Some(TlsFiles {
                    cert: PathBuf::from("c.pem"),
                    key: PathBuf::from("k.pem"),
                }),
            }))
        );
    }

    #[test]
    fn reset_password_is_a_leading_subcommand() {
        assert_eq!(
            parse_str(&["reset-password", "--data-dir", "d"]),
            Ok(Command::ResetPassword {
                data_dir: Some(PathBuf::from("d"))
            })
        );
        assert_eq!(
            parse_str(&["reset-password"]),
            Ok(Command::ResetPassword { data_dir: None })
        );
        // Not a subcommand anywhere else.
        assert!(parse_str(&["--port", "1", "reset-password"]).is_err());
        assert!(parse_str(&["reset-password", "--port", "1"]).is_err());
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        for args in [
            &["--port"][..],
            &["--port", "0"],
            &["--port", "65536"],
            &["--port", "x"],
            &["--data-dir="],
            &["--data-dir", "a", "--data-dir", "b"],
            &["--tls-cert", "c.pem"],
            &["--tls-key", "k.pem"],
            &["--verbose"],
            &["serve"],
        ] {
            assert!(parse_str(args).is_err(), "{args:?} should be rejected");
        }
        assert_eq!(parse_str(&["--port", "1", "-h"]), Ok(Command::Help));
        assert_eq!(parse_str(&["--version"]), Ok(Command::Version));
    }
}
