//! Folder / datacenter / cluster / datastore-cluster tree, resolved in memory from one query.

use std::collections::HashMap;

use vmware_exporter_domain::moref::MoRef;

use super::objects::ObjectSet;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entity {
    kind: String,
    name: String,
    parent: Option<MoRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hierarchy {
    entities: HashMap<MoRef, Entity>,
}

/// Names a host or datastore is filed under.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location {
    pub datacenter: String,
    /// Cluster (hosts) or datastore cluster (datastores); empty when not clustered.
    pub cluster: String,
}

/// Guards against cycles in malformed data.
const MAX_DEPTH: usize = 64;

impl Hierarchy {
    /// Built from objects that carry `name` and `parent`.
    pub fn from_objects(objects: &ObjectSet) -> Self {
        let entities = objects
            .iter()
            .map(|(id, o)| {
                (
                    id.clone(),
                    Entity {
                        kind: o.kind.clone(),
                        name: o.string("name").unwrap_or_default(),
                        parent: o.moref("parent").map(|(_, p)| p),
                    },
                )
            })
            .collect();
        Self { entities }
    }

    fn datacenter_of(&self, start: &MoRef) -> String {
        let mut cursor = Some(start);
        for _ in 0..MAX_DEPTH {
            let Some(entity) = cursor.and_then(|id| self.entities.get(id)) else {
                break;
            };
            if entity.kind == "Datacenter" {
                return entity.name.clone();
            }
            cursor = entity.parent.as_ref();
        }
        String::new()
    }

    /// Location of a host (or datastore) given its `parent`, named after the enclosing cluster kind.
    pub fn locate(&self, parent: &MoRef, cluster_kind: &str) -> Location {
        let cluster = self
            .entities
            .get(parent)
            .filter(|e| e.kind == cluster_kind)
            .map(|e| e.name.clone())
            .unwrap_or_default();
        Location {
            datacenter: self.datacenter_of(parent),
            cluster,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vim::soap::parse_response;

    fn recorded() -> Hierarchy {
        let mut set = ObjectSet::default();
        set.absorb(&parse_response(include_str!("../../tests/fixtures/hierarchy.xml")).unwrap());
        Hierarchy::from_objects(&set)
    }

    #[test]
    fn locates_cluster_member_host() {
        let loc = recorded().locate(&MoRef::new("domain-c28"), "ClusterComputeResource");
        assert_eq!(
            loc,
            Location {
                datacenter: "DC0".into(),
                cluster: "DC0_C0".into()
            }
        );
    }

    #[test]
    fn standalone_compute_resource_has_empty_cluster() {
        let loc = recorded().locate(&MoRef::new("domain-s24"), "ClusterComputeResource");
        assert_eq!(
            loc,
            Location {
                datacenter: "DC0".into(),
                cluster: String::new()
            }
        );
    }

    #[test]
    fn datastore_folder_has_no_storage_pod() {
        let loc = recorded().locate(&MoRef::new("group-4"), "StoragePod");
        assert_eq!(
            loc,
            Location {
                datacenter: "DC0".into(),
                cluster: String::new()
            }
        );
    }

    #[test]
    fn unknown_parent_resolves_to_empty_names() {
        assert_eq!(
            recorded().locate(&MoRef::new("nope"), "StoragePod"),
            Location::default()
        );
    }

    #[test]
    fn cycles_terminate() {
        let xml = r#"<R><returnval>
          <objects><obj type="Folder">a</obj><propSet><name>name</name><val>A</val></propSet><propSet><name>parent</name><val type="Folder">b</val></propSet></objects>
          <objects><obj type="Folder">b</obj><propSet><name>name</name><val>B</val></propSet><propSet><name>parent</name><val type="Folder">a</val></propSet></objects>
        </returnval></R>"#;
        let mut set = ObjectSet::default();
        set.absorb(&crate::vim::xml::Node::parse(xml).unwrap());
        let h = Hierarchy::from_objects(&set);
        assert_eq!(h.locate(&MoRef::new("a"), "Folder").datacenter, "");
        assert_eq!(h.locate(&MoRef::new("a"), "Folder").cluster, "A");
    }
}
