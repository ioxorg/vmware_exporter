//! Exporter configuration: upstream-compatible YAML and `VSPHERE_*` environment variables.

use std::{collections::BTreeMap, time::Duration};

use secrecy::SecretString;
use serde::Deserialize;
use vmware_exporter_domain::{
    options::{CollectOnly, ScrapeOptions},
    perf::{PerfCounter, PerfEntityKind},
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("invalid configuration file: {0}")]
    Yaml(String),
    #[error("configuration file must have a `default` section")]
    MissingDefault,
    #[error("`{var}` is not a valid {expected}: `{value}`")]
    Invalid {
        var: String,
        expected: &'static str,
        value: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
    NoTarget,
    NotAllowed(String),
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTarget => f.write_str("No vsphere_host or target defined!"),
            Self::NotAllowed(t) => write!(f, "target `{t}` is not allowed"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum SpecsSize {
    Int(u64),
    Text(String),
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawCollectOnly {
    vms: Option<bool>,
    vmguests: Option<bool>,
    datastores: Option<bool>,
    hosts: Option<bool>,
    snapshots: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawSection {
    vsphere_host: Option<String>,
    vsphere_user: Option<String>,
    vsphere_password: Option<String>,
    ignore_ssl: Option<bool>,
    specs_size: Option<SpecsSize>,
    fetch_custom_attributes: Option<bool>,
    fetch_tags: Option<bool>,
    fetch_alarms: Option<bool>,
    collect_only: Option<RawCollectOnly>,
    allowed_targets: Option<Vec<String>>,
    scrape_timeout: Option<u64>,
    cache_ttl: Option<u64>,
    metadata_ttl: Option<u64>,
    vm_perf_counters: Option<Vec<String>>,
    host_perf_counters: Option<Vec<String>>,
}

fn pick<T>(base: Option<T>, over: Option<T>) -> Option<T> {
    over.or(base)
}

impl RawSection {
    /// Fields set in `over` win.
    fn overlay(self, over: Self) -> Self {
        let (a, b) = (
            self.collect_only.unwrap_or_default(),
            over.collect_only.unwrap_or_default(),
        );
        Self {
            vsphere_host: pick(self.vsphere_host, over.vsphere_host),
            vsphere_user: pick(self.vsphere_user, over.vsphere_user),
            vsphere_password: pick(self.vsphere_password, over.vsphere_password),
            ignore_ssl: pick(self.ignore_ssl, over.ignore_ssl),
            specs_size: pick(self.specs_size, over.specs_size),
            fetch_custom_attributes: pick(
                self.fetch_custom_attributes,
                over.fetch_custom_attributes,
            ),
            fetch_tags: pick(self.fetch_tags, over.fetch_tags),
            fetch_alarms: pick(self.fetch_alarms, over.fetch_alarms),
            collect_only: Some(RawCollectOnly {
                vms: pick(a.vms, b.vms),
                vmguests: pick(a.vmguests, b.vmguests),
                datastores: pick(a.datastores, b.datastores),
                hosts: pick(a.hosts, b.hosts),
                snapshots: pick(a.snapshots, b.snapshots),
            }),
            allowed_targets: pick(self.allowed_targets, over.allowed_targets),
            scrape_timeout: pick(self.scrape_timeout, over.scrape_timeout),
            cache_ttl: pick(self.cache_ttl, over.cache_ttl),
            metadata_ttl: pick(self.metadata_ttl, over.metadata_ttl),
            vm_perf_counters: pick(self.vm_perf_counters, over.vm_perf_counters),
            host_perf_counters: pick(self.host_perf_counters, over.host_perf_counters),
        }
    }

    fn resolve(self, name: &str) -> Result<Section, ConfigError> {
        let specs_size = match self.specs_size {
            None => DEFAULT_SPECS_SIZE,
            Some(SpecsSize::Int(n)) => n,
            Some(SpecsSize::Text(t)) => t.trim().parse().map_err(|_| ConfigError::Invalid {
                var: format!("{name}.specs_size"),
                expected: "positive integer",
                value: t,
            })?,
        };
        if specs_size == 0 {
            return Err(ConfigError::Invalid {
                var: format!("{name}.specs_size"),
                expected: "positive integer",
                value: "0".to_owned(),
            });
        }
        let c = self.collect_only.unwrap_or_default();
        let d = CollectOnly::default();
        Ok(Section {
            vsphere_host: self.vsphere_host.filter(|h| !h.is_empty() && h != "None"),
            user: self.vsphere_user,
            password: self.vsphere_password.map(SecretString::from),
            ignore_ssl: self.ignore_ssl.unwrap_or(false),
            specs_size: usize::try_from(specs_size).unwrap_or(usize::MAX),
            options: ScrapeOptions {
                collect: CollectOnly {
                    vms: c.vms.unwrap_or(d.vms),
                    vmguests: c.vmguests.unwrap_or(d.vmguests),
                    datastores: c.datastores.unwrap_or(d.datastores),
                    hosts: c.hosts.unwrap_or(d.hosts),
                    snapshots: c.snapshots.unwrap_or(d.snapshots),
                },
                fetch_tags: self.fetch_tags.unwrap_or(false),
                fetch_custom_attributes: self.fetch_custom_attributes.unwrap_or(false),
                fetch_alarms: self.fetch_alarms.unwrap_or(false),
            },
            allowed_targets: self.allowed_targets.unwrap_or_default(),
            scrape_timeout: Duration::from_secs(
                self.scrape_timeout.unwrap_or(DEFAULT_SCRAPE_TIMEOUT_SECS),
            ),
            cache_ttl: Duration::from_secs(self.cache_ttl.unwrap_or(0)),
            metadata_ttl: Duration::from_secs(
                self.metadata_ttl.unwrap_or(DEFAULT_METADATA_TTL_SECS),
            ),
            vm_perf_counters: counters(PerfEntityKind::Vm, self.vm_perf_counters, name)?,
            host_perf_counters: counters(PerfEntityKind::Host, self.host_perf_counters, name)?,
        })
    }
}

pub const DEFAULT_SPECS_SIZE: u64 = 5000;
pub const DEFAULT_SCRAPE_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_METADATA_TTL_SECS: u64 = 300;

/// Validates a counter list against the counters this exporter has metric families for; `None` selects all.
fn counters(
    kind: PerfEntityKind,
    wanted: Option<Vec<String>>,
    section: &str,
) -> Result<Vec<PerfCounter>, ConfigError> {
    let Some(wanted) = wanted else {
        return Ok(kind
            .counters()
            .iter()
            .filter_map(|c| PerfCounter::parse(c).ok())
            .collect());
    };
    let key = match kind {
        PerfEntityKind::Vm => "vm_perf_counters",
        PerfEntityKind::Host => "host_perf_counters",
    };
    wanted
        .iter()
        .map(|c| {
            let known = kind.counters().contains(&c.as_str());
            PerfCounter::parse(c)
                .ok()
                .filter(|_| known)
                .ok_or_else(|| ConfigError::Invalid {
                    var: format!("{section}.{key}"),
                    expected: "one of the supported counters (see docs/METRICS.md)",
                    value: c.clone(),
                })
        })
        .collect()
}

/// One named section (`default`, `esx`, ...).
#[derive(Debug, Clone)]
pub struct Section {
    pub vsphere_host: Option<String>,
    pub user: Option<String>,
    pub password: Option<SecretString>,
    pub ignore_ssl: bool,
    pub specs_size: usize,
    pub options: ScrapeOptions,
    /// When non-empty, only these hosts may be requested through `?target=`.
    pub allowed_targets: Vec<String>,
    pub scrape_timeout: Duration,
    /// How long a finished scrape is served again without asking vSphere (0 = always scrape fresh).
    pub cache_ttl: Duration,
    /// How long hierarchy, custom field and alarm names are kept (0 = never cache).
    pub metadata_ttl: Duration,
    /// Performance counters to query for powered-on VMs; empty disables VM performance metrics.
    pub vm_perf_counters: Vec<PerfCounter>,
    /// Performance counters to query for powered-on hosts; empty disables host performance metrics.
    pub host_perf_counters: Vec<PerfCounter>,
}

impl Section {
    /// The vSphere host to scrape: the section's own host wins (upstream rule), otherwise the request's.
    pub fn resolve_target(&self, requested: Option<&str>) -> Result<String, TargetError> {
        if let Some(host) = &self.vsphere_host {
            return Ok(host.clone());
        }
        let requested = requested
            .filter(|t| !t.is_empty())
            .ok_or(TargetError::NoTarget)?;
        if !self.allowed_targets.is_empty() && !self.allowed_targets.iter().any(|a| a == requested)
        {
            return Err(TargetError::NotAllowed(requested.to_owned()));
        }
        Ok(requested.to_owned())
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    sections: BTreeMap<String, Section>,
}

fn parse_bool(var: &str, raw: &str) -> bool {
    let _ = var;
    raw.eq_ignore_ascii_case("true")
}

fn env_section(prefix: &str, env: &BTreeMap<String, String>) -> Result<RawSection, ConfigError> {
    let get = |name: &str| env.get(&format!("{prefix}_{name}")).cloned();
    let flag = |name: &str| get(name).map(|v| parse_bool(name, &v));
    let allowed = get("ALLOWED_TARGETS").map(|v| {
        v.split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let timeout = match get("SCRAPE_TIMEOUT") {
        None => None,
        Some(v) => Some(v.trim().parse().map_err(|_| ConfigError::Invalid {
            var: format!("{prefix}_SCRAPE_TIMEOUT"),
            expected: "number of seconds",
            value: v,
        })?),
    };
    let list = |name: &str| {
        get(name).map(|v| {
            v.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
    };
    let seconds = |name: &str| -> Result<Option<u64>, ConfigError> {
        get(name)
            .map(|v| {
                v.trim().parse().map_err(|_| ConfigError::Invalid {
                    var: format!("{prefix}_{name}"),
                    expected: "number of seconds",
                    value: v,
                })
            })
            .transpose()
    };
    Ok(RawSection {
        vsphere_host: get("HOST"),
        vsphere_user: get("USER"),
        vsphere_password: get("PASSWORD"),
        ignore_ssl: flag("IGNORE_SSL"),
        specs_size: get("SPECS_SIZE").map(SpecsSize::Text),
        fetch_custom_attributes: flag("FETCH_CUSTOM_ATTRIBUTES"),
        fetch_tags: flag("FETCH_TAGS"),
        fetch_alarms: flag("FETCH_ALARMS"),
        collect_only: Some(RawCollectOnly {
            vms: flag("COLLECT_VMS"),
            vmguests: flag("COLLECT_VMGUESTS"),
            datastores: flag("COLLECT_DATASTORES"),
            hosts: flag("COLLECT_HOSTS"),
            snapshots: flag("COLLECT_SNAPSHOTS"),
        }),
        allowed_targets: allowed,
        scrape_timeout: timeout,
        cache_ttl: seconds("CACHE_TTL")?,
        metadata_ttl: seconds("METADATA_TTL")?,
        vm_perf_counters: list("VM_PERF_COUNTERS"),
        host_perf_counters: list("HOST_PERF_COUNTERS"),
    })
}

/// `default` always exists; every `VSPHERE_<NAME>_USER` (except `VSPHERE_USER`) adds section `<name>`.
fn env_sections(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Result<BTreeMap<String, RawSection>, ConfigError> {
    let env: BTreeMap<String, String> = vars
        .into_iter()
        .filter(|(k, _)| k.starts_with("VSPHERE_"))
        .collect();
    let mut sections = BTreeMap::from([("default".to_owned(), env_section("VSPHERE", &env)?)]);
    for key in env.keys() {
        if key == "VSPHERE_USER" || !key.ends_with("_USER") {
            continue;
        }
        let name = &key["VSPHERE_".len()..key.len() - "_USER".len()];
        if name.is_empty() {
            continue;
        }
        sections.insert(
            name.to_lowercase(),
            env_section(&format!("VSPHERE_{name}"), &env)?,
        );
    }
    Ok(sections)
}

impl Config {
    fn finish(raw: BTreeMap<String, RawSection>) -> Result<Self, ConfigError> {
        let sections = raw
            .into_iter()
            .map(|(name, s)| s.resolve(&name).map(|s| (name, s)))
            .collect::<Result<_, _>>()?;
        Ok(Self { sections })
    }

    fn yaml_sections(yaml: &str) -> Result<BTreeMap<String, RawSection>, ConfigError> {
        let raw: BTreeMap<String, RawSection> =
            serde_norway::from_str(yaml).map_err(|e| ConfigError::Yaml(e.to_string()))?;
        if !raw.contains_key("default") {
            return Err(ConfigError::MissingDefault);
        }
        Ok(raw)
    }

    pub fn from_yaml(yaml: &str) -> Result<Self, ConfigError> {
        Self::finish(Self::yaml_sections(yaml)?)
    }

    pub fn from_env(vars: impl IntoIterator<Item = (String, String)>) -> Result<Self, ConfigError> {
        Self::finish(env_sections(vars)?)
    }

    /// File values with set environment variables layered on top.
    pub fn from_yaml_and_env(
        yaml: &str,
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let mut raw = Self::yaml_sections(yaml)?;
        for (name, over) in env_sections(vars)? {
            let base = raw.remove(&name).unwrap_or_default();
            raw.insert(name, base.overlay(over));
        }
        Self::finish(raw)
    }

    /// Section by name; unknown names fall back to `default`.
    pub fn section(&self, name: &str) -> (&str, &Section) {
        match self.sections.get_key_value(name) {
            Some((k, v)) => (k.as_str(), v),
            None => ("default", &self.sections["default"]),
        }
    }

    pub fn section_names(&self) -> impl Iterator<Item = &str> {
        self.sections.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    const README_YAML: &str = r#"
default:
    vsphere_host: "vcenter"
    vsphere_user: "user"
    vsphere_password: "password"
    ignore_ssl: False
    specs_size: 5000
    fetch_custom_attributes: True
    fetch_tags: True
    fetch_alarms: True
    collect_only:
        vms: True
        vmguests: True
        datastores: True
        hosts: True
        snapshots: True

esx:
    vsphere_host: vc.example2.com
    vsphere_user: 'root'
    vsphere_password: 'password'
    ignore_ssl: True
    specs_size: "2000"
    collect_only:
        vms: False
        datastores: False

limited:
    vsphere_user: 'administrator@vsphere.local'
    vsphere_host: "None"
    allowed_targets: [vc1, vc2]
    scrape_timeout: 5
"#;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn parses_the_upstream_readme_example() {
        let c = Config::from_yaml(README_YAML).unwrap();
        let (name, d) = c.section("default");
        assert_eq!(name, "default");
        assert_eq!(d.vsphere_host.as_deref(), Some("vcenter"));
        assert!(
            !d.ignore_ssl
                && d.options.fetch_tags
                && d.options.fetch_alarms
                && d.options.fetch_custom_attributes
        );
        assert_eq!(d.specs_size, 5000);
        assert_eq!(
            d.password
                .as_ref()
                .map(|p| p.expose_secret().to_owned())
                .as_deref(),
            Some("password")
        );
        let (_, esx) = c.section("esx");
        assert!(esx.ignore_ssl);
        assert_eq!(esx.specs_size, 2000);
        assert!(!esx.options.collect.vms && !esx.options.collect.datastores);
        assert!(
            esx.options.collect.hosts
                && esx.options.collect.vmguests
                && esx.options.collect.snapshots
        );
        let (_, limited) = c.section("limited");
        assert_eq!(limited.vsphere_host, None, "the string None means unset");
        assert_eq!(limited.scrape_timeout, Duration::from_secs(5));
        assert_eq!(
            c.section_names().collect::<Vec<_>>(),
            ["default", "esx", "limited"]
        );
    }

    #[test]
    fn unknown_sections_fall_back_to_default() {
        let c = Config::from_yaml(README_YAML).unwrap();
        assert_eq!(c.section("nope").0, "default");
    }

    #[test]
    fn applies_defaults_when_keys_are_missing() {
        let c = Config::from_yaml("default: {}").unwrap();
        let (_, s) = c.section("default");
        assert_eq!(s.specs_size, 5000);
        assert_eq!(s.scrape_timeout, Duration::from_secs(30));
        assert_eq!(s.options, ScrapeOptions::default());
        assert!(s.allowed_targets.is_empty() && s.user.is_none() && s.password.is_none());
    }

    #[test]
    fn rejects_files_without_default_and_bad_values() {
        assert_eq!(
            Config::from_yaml("esx: {}").unwrap_err(),
            ConfigError::MissingDefault
        );
        assert!(matches!(
            Config::from_yaml("[1, 2").unwrap_err(),
            ConfigError::Yaml(_)
        ));
        assert!(matches!(
            Config::from_yaml("default: {specs_size: abc}").unwrap_err(),
            ConfigError::Invalid { .. }
        ));
        assert!(matches!(
            Config::from_yaml("default: {specs_size: 0}").unwrap_err(),
            ConfigError::Invalid { .. }
        ));
    }

    #[test]
    fn env_defaults_match_the_upstream_table() {
        let c = Config::from_env(env(&[("PATH", "/bin")])).unwrap();
        let (_, d) = c.section("default");
        assert_eq!(d.vsphere_host, None);
        assert_eq!(d.specs_size, 5000);
        assert_eq!(d.options, ScrapeOptions::default());
        assert_eq!(c.section_names().collect::<Vec<_>>(), ["default"]);
    }

    #[test]
    fn reads_default_section_variables() {
        let c = Config::from_env(env(&[
            ("VSPHERE_HOST", "vc"),
            ("VSPHERE_USER", "u"),
            ("VSPHERE_PASSWORD", "p"),
            ("VSPHERE_IGNORE_SSL", "TRUE"),
            ("VSPHERE_SPECS_SIZE", "2000"),
            ("VSPHERE_FETCH_TAGS", "true"),
            ("VSPHERE_FETCH_ALARMS", "yes"),
            ("VSPHERE_COLLECT_VMS", "False"),
            ("VSPHERE_ALLOWED_TARGETS", "a, b,,c"),
            ("VSPHERE_SCRAPE_TIMEOUT", "10"),
        ]))
        .unwrap();
        let (_, d) = c.section("default");
        assert_eq!(d.vsphere_host.as_deref(), Some("vc"));
        assert!(d.ignore_ssl && d.options.fetch_tags);
        assert!(!d.options.fetch_alarms, "only `true` enables a flag");
        assert!(!d.options.collect.vms && d.options.collect.hosts);
        assert_eq!(d.specs_size, 2000);
        assert_eq!(d.allowed_targets, ["a", "b", "c"]);
        assert_eq!(d.scrape_timeout, Duration::from_secs(10));
    }

    #[test]
    fn discovers_sections_by_user_variable() {
        let c = Config::from_env(env(&[
            ("VSPHERE_USER", "default-user"),
            ("VSPHERE_LIMITED_USER", "lu"),
            ("VSPHERE_LIMITED_HOST", "slow"),
            ("VSPHERE_LIMITED_COLLECT_HOSTS", "false"),
            ("VSPHERE_MY_TEAM_USER", "t"),
            ("VSPHERE__USER", "ignored"),
            ("VSPHERE_ORPHAN_HOST", "no user, no section"),
        ]))
        .unwrap();
        assert_eq!(
            c.section_names().collect::<Vec<_>>(),
            ["default", "limited", "my_team"]
        );
        let (_, l) = c.section("limited");
        assert_eq!(l.vsphere_host.as_deref(), Some("slow"));
        assert!(!l.options.collect.hosts && l.options.collect.vms);
        assert_eq!(c.section("my_team").0, "my_team");
    }

    #[test]
    fn rejects_malformed_numbers_in_env() {
        assert!(matches!(
            Config::from_env(env(&[("VSPHERE_SPECS_SIZE", "x")])).unwrap_err(),
            ConfigError::Invalid { .. }
        ));
        assert!(matches!(
            Config::from_env(env(&[("VSPHERE_SCRAPE_TIMEOUT", "x")])).unwrap_err(),
            ConfigError::Invalid { .. }
        ));
    }

    #[test]
    fn merge_mode_lets_set_variables_override_the_file() {
        let c = Config::from_yaml_and_env(
            README_YAML,
            env(&[
                ("VSPHERE_PASSWORD", "from-env"),
                ("VSPHERE_COLLECT_HOSTS", "false"),
                ("VSPHERE_NEWSEC_USER", "n"),
            ]),
        )
        .unwrap();
        let (_, d) = c.section("default");
        assert_eq!(
            d.password
                .as_ref()
                .map(|p| p.expose_secret().to_owned())
                .as_deref(),
            Some("from-env")
        );
        assert_eq!(
            d.vsphere_host.as_deref(),
            Some("vcenter"),
            "file value kept when env is unset"
        );
        assert!(!d.options.collect.hosts && d.options.collect.vms);
        assert_eq!(c.section("newsec").0, "newsec");
        assert!(c.section("esx").1.ignore_ssl);
    }

    #[test]
    fn target_resolution_follows_the_upstream_order() {
        let c = Config::from_yaml(README_YAML).unwrap();
        assert_eq!(
            c.section("default")
                .1
                .resolve_target(Some("other"))
                .unwrap(),
            "vcenter"
        );
        let limited = c.section("limited").1;
        assert_eq!(limited.resolve_target(Some("vc1")).unwrap(), "vc1");
        assert_eq!(
            limited.resolve_target(Some("evil")).unwrap_err(),
            TargetError::NotAllowed("evil".into())
        );
        assert_eq!(
            limited.resolve_target(None).unwrap_err(),
            TargetError::NoTarget
        );
        assert_eq!(
            limited.resolve_target(Some("")).unwrap_err(),
            TargetError::NoTarget
        );
        assert_eq!(
            TargetError::NoTarget.to_string(),
            "No vsphere_host or target defined!"
        );
        assert!(
            TargetError::NotAllowed("x".into())
                .to_string()
                .contains("not allowed")
        );
    }

    #[test]
    fn unrestricted_sections_accept_any_requested_target() {
        let c = Config::from_env(env(&[])).unwrap();
        assert_eq!(
            c.section("default").1.resolve_target(Some("any")).unwrap(),
            "any"
        );
    }

    #[test]
    fn debug_output_never_contains_the_password() {
        let c = Config::from_yaml(README_YAML).unwrap();
        assert!(!format!("{c:?}").contains("password\""), "{c:?}");
        assert!(!format!("{c:?}").contains("password: \"password"));
    }

    #[test]
    fn new_tuning_keys_have_safe_defaults() {
        let c = Config::from_yaml("default: {}").unwrap();
        let (_, d) = c.section("default");
        assert_eq!(d.cache_ttl, Duration::ZERO);
        assert_eq!(d.metadata_ttl, Duration::from_secs(300));
        assert_eq!(
            (d.vm_perf_counters.len(), d.host_perf_counters.len()),
            (24, 24)
        );
    }

    #[test]
    fn parses_ttls_and_counter_lists_from_yaml() {
        let c = Config::from_yaml(
            "default:\n  cache_ttl: 45\n  metadata_ttl: 0\n  vm_perf_counters: [cpu.usagemhz.average, mem.usage.average]\n  host_perf_counters: []\n",
        )
        .unwrap();
        let (_, d) = c.section("default");
        assert_eq!(
            (d.cache_ttl, d.metadata_ttl),
            (Duration::from_secs(45), Duration::ZERO)
        );
        let names: Vec<_> = d.vm_perf_counters.iter().map(PerfCounter::as_str).collect();
        assert_eq!(names, ["cpu.usagemhz.average", "mem.usage.average"]);
        assert!(
            d.host_perf_counters.is_empty(),
            "an empty list disables host performance"
        );
    }

    #[test]
    fn rejects_unsupported_or_misplaced_counters() {
        let unknown =
            Config::from_yaml("default: {vm_perf_counters: [cpu.nope.average]}").unwrap_err();
        assert!(
            matches!(&unknown, ConfigError::Invalid { var, value, .. } if var == "default.vm_perf_counters" && value == "cpu.nope.average")
        );
        // net.bytesRx.average only has a metric family for hosts
        let wrong_kind =
            Config::from_yaml("default: {vm_perf_counters: [net.bytesRx.average]}").unwrap_err();
        assert!(matches!(wrong_kind, ConfigError::Invalid { .. }));
        assert!(Config::from_yaml("default: {host_perf_counters: [net.bytesRx.average]}").is_ok());
        let malformed = Config::from_yaml("default: {host_perf_counters: ['cpu']}").unwrap_err();
        assert!(
            matches!(&malformed, ConfigError::Invalid { var, .. } if var == "default.host_perf_counters")
        );
    }

    #[test]
    fn reads_tuning_variables_from_the_environment() {
        let c = Config::from_env(env(&[
            ("VSPHERE_CACHE_TTL", "30"),
            ("VSPHERE_METADATA_TTL", "600"),
            (
                "VSPHERE_VM_PERF_COUNTERS",
                "cpu.usage.average, mem.usage.average,",
            ),
            ("VSPHERE_HOST_PERF_COUNTERS", ""),
        ]))
        .unwrap();
        let (_, d) = c.section("default");
        assert_eq!(
            (d.cache_ttl, d.metadata_ttl),
            (Duration::from_secs(30), Duration::from_secs(600))
        );
        assert_eq!(d.vm_perf_counters.len(), 2);
        assert!(
            d.host_perf_counters.is_empty(),
            "an empty variable disables host performance"
        );
    }

    #[test]
    fn rejects_malformed_tuning_variables() {
        for var in ["VSPHERE_CACHE_TTL", "VSPHERE_METADATA_TTL"] {
            assert!(
                matches!(
                    Config::from_env(env(&[(var, "soon")])).unwrap_err(),
                    ConfigError::Invalid { .. }
                ),
                "{var}"
            );
        }
        assert!(Config::from_env(env(&[("VSPHERE_VM_PERF_COUNTERS", "bogus")])).is_err());
    }

    #[test]
    fn merge_mode_layers_tuning_keys_too() {
        let c = Config::from_yaml_and_env(
            "default:\n  cache_ttl: 10\n  vm_perf_counters: [cpu.usage.average]\n",
            env(&[("VSPHERE_CACHE_TTL", "99")]),
        )
        .unwrap();
        let (_, d) = c.section("default");
        assert_eq!(d.cache_ttl, Duration::from_secs(99));
        assert_eq!(
            d.vm_perf_counters.len(),
            1,
            "file value kept when the variable is unset"
        );
    }
}
