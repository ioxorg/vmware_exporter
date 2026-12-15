//! Instantiates the enabled families for one scrape and collects samples into them.

use std::collections::HashMap;

use crate::{
    catalog::Catalog,
    error::SchemaError,
    label::{Group, LabelSchema},
    metric::MetricFamily,
    model::{Datastore, Host, Vm},
    options::ScrapeOptions,
};

/// Label schemas for the three object groups, built from the fetched inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schemas {
    pub vm: LabelSchema,
    pub datastore: LabelSchema,
    pub host: LabelSchema,
}

impl Schemas {
    /// Custom attribute labels are the union of attribute names seen on each object type.
    pub fn new(
        options: &ScrapeOptions,
        vms: &[Vm],
        hosts: &[Host],
        datastores: &[Datastore],
    ) -> Self {
        let custom = options.fetch_custom_attributes;
        let keys = |maps: Vec<&std::collections::BTreeMap<String, String>>| -> Vec<String> {
            if custom {
                maps.into_iter().flat_map(|m| m.keys().cloned()).collect()
            } else {
                Vec::new()
            }
        };
        Self {
            vm: LabelSchema::new(
                Group::Vm,
                options.fetch_tags,
                keys(vms.iter().map(|v| &v.custom).collect()),
            ),
            datastore: LabelSchema::new(
                Group::Datastore,
                options.fetch_tags,
                keys(datastores.iter().map(|d| &d.custom).collect()),
            ),
            host: LabelSchema::new(
                Group::Host,
                options.fetch_tags,
                keys(hosts.iter().map(|h| &h.custom).collect()),
            ),
        }
    }

    pub fn for_group(&self, group: Group) -> &LabelSchema {
        match group {
            Group::Vm => &self.vm,
            Group::Datastore => &self.datastore,
            Group::Host => &self.host,
        }
    }
}

#[derive(Debug)]
pub struct Registry {
    families: Vec<MetricFamily>,
    index: HashMap<String, usize>,
}

impl Registry {
    pub fn new(catalog: &Catalog, options: &ScrapeOptions, schemas: &Schemas) -> Self {
        let mut families = Vec::new();
        let mut index = HashMap::new();
        for spec in catalog.specs().iter().filter(|s| s.enabled(options)) {
            let names = schemas.for_group(spec.group).label_names(spec.extras);
            index.insert(spec.name.clone(), families.len());
            families.push(spec.new_family(names));
        }
        Self { families, index }
    }

    /// Pushes a sample whose labels are `base` followed by `extras`.
    pub fn push(
        &mut self,
        name: &str,
        base: &[String],
        extras: &[&str],
        value: f64,
    ) -> Result<(), SchemaError> {
        let &i = self
            .index
            .get(name)
            .ok_or_else(|| SchemaError::UnknownMetric(name.to_owned()))?;
        let mut labels = base.to_vec();
        labels.extend(extras.iter().map(|s| (*s).to_owned()));
        self.families[i].push(labels, value)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    /// Families that received at least one sample, in catalog order.
    pub fn into_families(self) -> Vec<MetricFamily> {
        self.families
            .into_iter()
            .filter(|f| !f.samples.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog::names, moref::MoRef};

    fn schemas(options: ScrapeOptions) -> Schemas {
        Schemas::new(&options, &[], &[], &[])
    }

    #[test]
    fn instantiates_only_enabled_families() {
        let mut o = ScrapeOptions::default();
        o.collect.datastores = false;
        let r = Registry::new(&Catalog::standard(), &o, &schemas(o));
        assert!(r.contains(names::VM_POWER_STATE));
        assert!(!r.contains(names::DATASTORE_HOSTS));
        assert!(!r.contains(names::HOST_RED_ALARMS));
    }

    #[test]
    fn push_appends_extras_after_base() {
        let o = ScrapeOptions::default();
        let mut r = Registry::new(&Catalog::standard(), &o, &schemas(o));
        let base: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        r.push(names::HOST_PRODUCT_INFO, &base, &["7.0", "123"], 1.0)
            .unwrap();
        let f = r.into_families();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].samples[0].labels, ["a", "b", "c", "7.0", "123"]);
        assert_eq!(f[0].label_names.len(), 5);
    }

    #[test]
    fn push_to_unknown_or_disabled_metric_fails() {
        let o = ScrapeOptions::default();
        let mut r = Registry::new(&Catalog::standard(), &o, &schemas(o));
        assert_eq!(
            r.push("nope", &[], &[], 1.0),
            Err(SchemaError::UnknownMetric("nope".into()))
        );
        assert!(r.push(names::HOST_RED_ALARMS, &[], &[], 1.0).is_err());
    }

    #[test]
    fn push_with_wrong_label_count_fails() {
        let o = ScrapeOptions::default();
        let mut r = Registry::new(&Catalog::standard(), &o, &schemas(o));
        let err = r.push(names::HOST_CPU_USAGE, &["x".to_owned()], &[], 1.0);
        assert!(matches!(err, Err(SchemaError::LabelCount { .. })));
    }

    #[test]
    fn empty_families_are_dropped() {
        let o = ScrapeOptions::default();
        let r = Registry::new(&Catalog::standard(), &o, &schemas(o));
        assert_eq!(r.into_families().len(), 0);
    }

    #[test]
    fn schemas_collect_custom_attribute_names_only_when_enabled() {
        let mut vm = Vm::new(MoRef::new("vm-1"), "v");
        vm.custom.insert("owner".into(), "x".into());
        let mut host = Host::new(MoRef::new("h-1"), "h");
        host.custom.insert("rack".into(), "1".into());
        let mut ds = Datastore::new(MoRef::new("d-1"), "d");
        ds.custom.insert("tier".into(), "gold".into());

        let off = Schemas::new(
            &ScrapeOptions::default(),
            &[vm.clone()],
            &[host.clone()],
            &[ds.clone()],
        );
        assert_eq!(off.vm.label_names(&[]).len(), 5);

        let on = ScrapeOptions {
            fetch_custom_attributes: true,
            fetch_tags: true,
            ..ScrapeOptions::default()
        };
        let s = Schemas::new(&on, &[vm], &[host], &[ds]);
        assert_eq!(s.vm.label_names(&[])[5..], ["tags", "owner"]);
        assert_eq!(s.host.label_names(&[])[3..], ["tags", "rack"]);
        assert_eq!(s.datastore.label_names(&[])[3..], ["tags", "tier"]);
        assert_eq!(s.for_group(Group::Host), &s.host);
        assert_eq!(s.for_group(Group::Vm), &s.vm);
        assert_eq!(s.for_group(Group::Datastore), &s.datastore);
    }
}
