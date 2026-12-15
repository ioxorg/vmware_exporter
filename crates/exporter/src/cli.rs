//! Command line, compatible with upstream (`-c -a -p -l -v`) plus two opt-in switches.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use clap::{ArgAction, Parser};

#[derive(Debug, Clone, Parser, PartialEq, Eq)]
#[command(
    name = "vmware_exporter",
    version,
    about = "VMware metrics exporter for Prometheus",
    disable_version_flag = true
)]
pub struct Args {
    /// Configuration file (YAML). Without it the `VSPHERE_*` environment variables are used.
    #[arg(short = 'c', long = "config")]
    pub config: Option<std::path::PathBuf>,
    /// HTTP address to expose metrics on (default: all interfaces).
    #[arg(short = 'a', long = "address", default_value = "")]
    pub address: String,
    /// HTTP port to expose metrics on.
    #[arg(short = 'p', long = "port", default_value_t = 9272)]
    pub port: u16,
    /// Log level: INFO, DEBUG, ... (`RUST_LOG` takes precedence).
    #[arg(short = 'l', long = "loglevel", default_value = "INFO")]
    pub loglevel: String,
    /// Print version and exit.
    #[arg(short = 'v', long = "version", action = ArgAction::Version)]
    version: Option<bool>,
    /// With a config file, let `VSPHERE_*` environment variables override its values.
    #[arg(long = "merge-env")]
    pub merge_env: bool,
    /// Use corrected names for the two upstream typos (`uncommitted`, `provisioned`).
    #[arg(long = "fixed-metric-names")]
    pub fixed_metric_names: bool,
}

impl Args {
    pub fn bind_addr(&self) -> Result<SocketAddr, std::net::AddrParseError> {
        let ip = if self.address.is_empty() {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            self.address.trim_matches(['[', ']']).parse()?
        };
        Ok(SocketAddr::new(ip, self.port))
    }

    /// `tracing` filter directive derived from `-l`.
    pub fn log_directive(&self) -> String {
        self.loglevel.to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("vmware_exporter").chain(args.iter().copied()))
            .unwrap()
    }

    #[test]
    fn defaults_match_upstream() {
        let a = parse(&[]);
        assert_eq!(a.bind_addr().unwrap(), "0.0.0.0:9272".parse().unwrap());
        assert_eq!((a.loglevel.as_str(), a.config.is_none()), ("INFO", true));
        assert!(!a.merge_env && !a.fixed_metric_names);
    }

    #[test]
    fn short_and_long_flags() {
        let a = parse(&[
            "-c",
            "/etc/c.yml",
            "-a",
            "127.0.0.1",
            "-p",
            "9999",
            "-l",
            "DEBUG",
            "--merge-env",
            "--fixed-metric-names",
        ]);
        assert_eq!(
            a.config.as_deref(),
            Some(std::path::Path::new("/etc/c.yml"))
        );
        assert_eq!(a.bind_addr().unwrap(), "127.0.0.1:9999".parse().unwrap());
        assert_eq!(a.log_directive(), "debug");
        assert!(a.merge_env && a.fixed_metric_names);
        let b = parse(&[
            "--config",
            "x",
            "--address",
            "::1",
            "--port",
            "1",
            "--loglevel",
            "info",
        ]);
        assert_eq!(b.bind_addr().unwrap(), "[::1]:1".parse().unwrap());
        assert_eq!(
            parse(&["-a", "[::1]"])
                .bind_addr()
                .unwrap()
                .ip()
                .to_string(),
            "::1"
        );
    }

    #[test]
    fn rejects_bad_addresses() {
        assert!(parse(&["-a", "not-an-ip"]).bind_addr().is_err());
    }

    #[test]
    fn version_flag_prints_name_and_version_then_exits() {
        let err = Args::try_parse_from(["vmware_exporter", "-v"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion);
        assert!(err.to_string().starts_with("vmware_exporter "), "{err}");
    }

    #[test]
    fn command_definition_is_valid() {
        Args::command().debug_assert();
    }
}
