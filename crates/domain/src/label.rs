//! Label names, label schemas and value composition.

use std::collections::{BTreeMap, BTreeSet};

/// Value used when a label has no data.
pub const NOT_AVAILABLE: &str = "n/a";

/// Which kind of object a metric describes; selects the base label set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Vm,
    Datastore,
    Host,
}

impl Group {
    /// Base labels, always first and always present.
    pub const fn base_labels(self) -> &'static [&'static str] {
        match self {
            Self::Vm => &["vm_name", "ds_name", "host_name", "dc_name", "cluster_name"],
            Self::Datastore => &["ds_name", "dc_name", "ds_cluster"],
            Self::Host => &["host_name", "dc_name", "cluster_name"],
        }
    }

    /// Every metric-specific label used by some family of this group. Custom attributes may not shadow them.
    const fn reserved_extras(self) -> &'static [&'static str] {
        match self {
            Self::Vm => &[
                "partition",
                "tools_status",
                "tools_version",
                "tools_version_status",
                "vm_snapshot_name",
                "alarms",
            ],
            Self::Datastore => &["mode", "ds_type", "alarms"],
            Self::Host => &[
                "standby_mode_state",
                "state",
                "version",
                "build",
                "hardware_model",
                "hardware_cpu_model",
                "name",
                "type",
                "alarms",
            ],
        }
    }
}

/// Replaces every character outside `[a-zA-Z0-9_]` with `_`; a leading digit (or empty input)
/// gets a `_` prefix so the result is always a valid Prometheus label name.
#[must_use]
pub fn sanitize_label_name(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CustomLabel {
    raw: String,
    name: String,
}

/// Label layout of every family in one [`Group`]: base labels, optional `tags`, custom attributes
/// (sorted by sanitized name), then the metric's own extra labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelSchema {
    group: Group,
    with_tags: bool,
    custom: Vec<CustomLabel>,
}

impl LabelSchema {
    /// Builds the schema. Custom attribute names are sanitized, de-duplicated, sorted, and dropped when
    /// they would collide with a base, `tags` or metric-specific label.
    pub fn new<I, S>(group: Group, with_tags: bool, custom_names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut raws: Vec<String> = custom_names
            .into_iter()
            .map(|s| s.as_ref().to_owned())
            .collect();
        raws.sort();
        raws.dedup();

        let mut taken: BTreeSet<String> = group
            .base_labels()
            .iter()
            .chain(group.reserved_extras())
            .map(|s| (*s).to_owned())
            .collect();
        if with_tags {
            taken.insert("tags".to_owned());
        }

        let mut custom: Vec<CustomLabel> = raws
            .into_iter()
            .filter_map(|raw| {
                let name = sanitize_label_name(&raw);
                taken
                    .insert(name.clone())
                    .then_some(CustomLabel { raw, name })
            })
            .collect();
        custom.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            group,
            with_tags,
            custom,
        }
    }

    pub fn group(&self) -> Group {
        self.group
    }

    /// Label names for a family that adds `extras` after the shared prefix.
    pub fn label_names(&self, extras: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = self
            .group
            .base_labels()
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if self.with_tags {
            names.push("tags".to_owned());
        }
        names.extend(self.custom.iter().map(|c| c.name.clone()));
        names.extend(extras.iter().map(|s| (*s).to_owned()));
        names
    }

    /// Label values for one object: `base` (must match the group's base labels), tags joined by `,`
    /// (`n/a` when empty) and custom attribute values (`n/a` when missing).
    pub fn values(
        &self,
        base: Vec<String>,
        tags: &[String],
        custom: &BTreeMap<String, String>,
    ) -> Vec<String> {
        let mut values = base;
        if self.with_tags {
            values.push(if tags.is_empty() {
                NOT_AVAILABLE.to_owned()
            } else {
                tags.join(",")
            });
        }
        values.extend(self.custom.iter().map(|c| {
            custom
                .get(&c.raw)
                .cloned()
                .unwrap_or_else(|| NOT_AVAILABLE.to_owned())
        }));
        values
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    mod sanitize {
        use super::*;

        #[test]
        fn replaces_forbidden_characters_with_underscore() {
            assert_eq!(sanitize_label_name("Cost Center-1.x"), "Cost_Center_1_x");
        }

        #[test]
        fn keeps_valid_names_unchanged() {
            assert_eq!(sanitize_label_name("env_2"), "env_2");
        }

        #[test]
        fn prefixes_leading_digit() {
            assert_eq!(sanitize_label_name("1st"), "_1st");
        }

        #[test]
        fn maps_empty_to_underscore() {
            assert_eq!(sanitize_label_name(""), "_");
        }

        #[test]
        fn replaces_each_non_ascii_character_with_one_underscore() {
            assert_eq!(sanitize_label_name("é-ü"), "___");
        }

        proptest! {
            #[test]
            fn output_is_always_a_valid_label_name(raw in ".*") {
                let out = sanitize_label_name(&raw);
                prop_assert!(!out.is_empty());
                prop_assert!(out.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
                prop_assert!(!out.starts_with(|c: char| c.is_ascii_digit()));
            }

            #[test]
            fn is_idempotent(raw in ".*") {
                let once = sanitize_label_name(&raw);
                prop_assert_eq!(sanitize_label_name(&once), once);
            }
        }
    }

    mod schema {
        use super::*;

        #[test]
        fn exposes_group_base_labels() {
            let s = LabelSchema::new(Group::Datastore, false, Vec::<String>::new());
            assert_eq!(s.group(), Group::Datastore);
            assert_eq!(s.label_names(&[]), ["ds_name", "dc_name", "ds_cluster"]);
        }

        #[test]
        fn orders_base_tags_custom_extras() {
            let s = LabelSchema::new(Group::Host, true, ["zone", "Env"]);
            assert_eq!(
                s.label_names(&["name"]),
                [
                    "host_name",
                    "dc_name",
                    "cluster_name",
                    "tags",
                    "Env",
                    "zone",
                    "name"
                ]
            );
        }

        #[test]
        fn sorts_custom_by_sanitized_name_and_deduplicates() {
            let s = LabelSchema::new(Group::Vm, false, ["b b", "a", "b b", "a"]);
            assert_eq!(&s.label_names(&[])[5..], ["a", "b_b"]);
        }

        #[test]
        fn drops_custom_names_colliding_after_sanitizing() {
            let s = LabelSchema::new(Group::Vm, false, ["x y", "x-y"]);
            assert_eq!(&s.label_names(&[])[5..], ["x_y"]);
        }

        #[test]
        fn drops_custom_names_shadowing_reserved_labels() {
            let s = LabelSchema::new(Group::Vm, true, ["host name", "tags", "partition", "ok"]);
            assert_eq!(&s.label_names(&[])[5..], ["tags", "ok"]);
        }

        #[test]
        fn values_follow_schema_with_na_defaults() {
            let s = LabelSchema::new(Group::Datastore, true, ["owner", "team"]);
            let custom = BTreeMap::from([("owner".to_owned(), "ops".to_owned())]);
            let v = s.values(vec!["d".into(), "dc".into(), String::new()], &[], &custom);
            assert_eq!(v, ["d", "dc", "", "n/a", "ops", "n/a"]);
        }

        #[test]
        fn values_join_tags_with_comma() {
            let s = LabelSchema::new(Group::Host, true, Vec::<String>::new());
            let v = s.values(
                vec!["h".into(), "dc".into(), "c".into()],
                &["a".to_owned(), "b".to_owned()],
                &BTreeMap::new(),
            );
            assert_eq!(v[3], "a,b");
        }

        #[test]
        fn values_skip_tags_when_disabled() {
            let s = LabelSchema::new(Group::Host, false, Vec::<String>::new());
            let v = s.values(
                vec!["h".into(), "dc".into(), "c".into()],
                &["a".to_owned()],
                &BTreeMap::new(),
            );
            assert_eq!(v.len(), 3);
        }
    }
}
