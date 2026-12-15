//! `PropertyCollector` results: objects with their property values, merged across pages.

use std::collections::HashMap;

use vmware_exporter_domain::moref::MoRef;

use super::xml::Node;

/// One managed object with the properties that were requested.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectContent {
    pub kind: String,
    props: HashMap<String, Node>,
}

impl ObjectContent {
    pub fn val(&self, name: &str) -> Option<&Node> {
        self.props.get(name)
    }

    pub fn string(&self, name: &str) -> Option<String> {
        self.val(name).map(|v| v.trimmed().to_owned())
    }

    pub fn int(&self, name: &str) -> Option<i64> {
        self.val(name)?.trimmed().parse().ok()
    }

    pub fn uint(&self, name: &str) -> Option<u64> {
        self.val(name)?.trimmed().parse().ok()
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        match self.val(name)?.trimmed() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }

    /// Managed object reference value as `(type, id)`.
    pub fn moref(&self, name: &str) -> Option<(String, MoRef)> {
        let v = self.val(name)?;
        Some((v.attr("type")?.to_owned(), MoRef::new(v.trimmed())))
    }

    /// Elements of an array-valued property.
    pub fn items(&self, name: &str) -> &[Node] {
        self.val(name).map_or(&[], |v| v.children.as_slice())
    }
}

/// Objects in first-seen order. Large objects may be split over several `objects` elements; their
/// properties are merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectSet {
    order: Vec<MoRef>,
    map: HashMap<MoRef, ObjectContent>,
}

impl ObjectSet {
    pub fn iter(&self) -> impl Iterator<Item = (&MoRef, &ObjectContent)> {
        self.order
            .iter()
            .filter_map(|id| self.map.get(id).map(|o| (id, o)))
    }

    pub fn get(&self, id: &MoRef) -> Option<&ObjectContent> {
        self.map.get(id)
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Adds the objects of one `RetrievePropertiesEx`/`Continue...` response; returns its paging token.
    pub fn absorb(&mut self, response: &Node) -> Option<String> {
        let result = response.child("returnval")?;
        for objects in result.children_named("objects") {
            let Some(obj) = objects.child("obj") else {
                continue;
            };
            let id = MoRef::new(obj.trimmed());
            let entry = self.map.entry(id.clone()).or_insert_with(|| {
                self.order.push(id);
                ObjectContent {
                    kind: obj.attr("type").unwrap_or_default().to_owned(),
                    props: HashMap::new(),
                }
            });
            for prop in objects.children_named("propSet") {
                if let (Some(name), Some(val)) = (prop.child_text("name"), prop.child("val")) {
                    entry.props.insert(name.to_owned(), val.clone());
                }
            }
        }
        result.child_text("token").map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vim::soap::parse_response;

    fn load(xml: &str) -> Node {
        parse_response(xml).unwrap()
    }

    #[test]
    fn reads_scalars_morefs_and_arrays_from_recorded_vms() {
        let mut set = ObjectSet::default();
        let token = set.absorb(&load(include_str!("../../tests/fixtures/vms_page1.xml")));
        assert!(token.is_some());
        assert_eq!(set.len(), 2);
        let (id, vm) = set.iter().next().unwrap();
        assert_eq!(id.as_str(), "vm-54");
        assert_eq!(vm.kind, "VirtualMachine");
        assert_eq!(vm.string("name").as_deref(), Some("DC0_H0_VM0"));
        assert_eq!(vm.uint("summary.config.memorySizeMB"), Some(32));
        assert_eq!(vm.int("summary.config.numCpu"), Some(1));
        assert_eq!(vm.boolean("summary.config.template"), Some(false));
        let (kind, host) = vm.moref("runtime.host").unwrap();
        assert_eq!((kind.as_str(), host.as_str()), ("HostSystem", "host-21"));
        assert!(vm.items("guest.disk").is_empty());
        assert!(vm.val("nope").is_none());
        assert!(vm.moref("name").is_none());
        assert!(vm.int("name").is_none());
    }

    #[test]
    fn pages_accumulate_and_get_finds_objects() {
        let mut set = ObjectSet::default();
        set.absorb(&load(include_str!("../../tests/fixtures/vms_page1.xml")));
        let token = set.absorb(&load(include_str!("../../tests/fixtures/vms_page2.xml")));
        assert!(token.is_some());
        assert_eq!(set.len(), 4);
        assert!(set.get(&MoRef::new("vm-63")).is_some());
        assert!(!set.is_empty());
    }

    #[test]
    fn split_objects_are_merged() {
        let xml = r#"<R><returnval>
            <objects><obj type="HostSystem">host-1</obj><propSet><name>a</name><val>1</val></propSet></objects>
            <objects><obj type="HostSystem">host-1</obj><propSet><name>b</name><val>true</val></propSet></objects>
            <objects><propSet><name>orphan</name><val>x</val></propSet></objects>
        </returnval></R>"#;
        let mut set = ObjectSet::default();
        assert_eq!(set.absorb(&Node::parse(xml).unwrap()), None);
        assert_eq!(set.len(), 1);
        let o = set.get(&MoRef::new("host-1")).unwrap();
        assert_eq!(o.int("a"), Some(1));
        assert_eq!(o.boolean("b"), Some(true));
    }

    #[test]
    fn response_without_returnval_is_empty() {
        let mut set = ObjectSet::default();
        assert_eq!(set.absorb(&Node::parse("<R/>").unwrap()), None);
        assert!(set.is_empty());
    }

    #[test]
    fn boolean_accepts_numeric_forms_and_rejects_garbage() {
        let xml = r#"<R><returnval><objects><obj type="X">x-1</obj>
            <propSet><name>t</name><val>1</val></propSet><propSet><name>f</name><val>0</val></propSet>
            <propSet><name>g</name><val>maybe</val></propSet></objects></returnval></R>"#;
        let mut set = ObjectSet::default();
        set.absorb(&Node::parse(xml).unwrap());
        let o = set.get(&MoRef::new("x-1")).unwrap();
        assert_eq!(
            (o.boolean("t"), o.boolean("f"), o.boolean("g")),
            (Some(true), Some(false), None)
        );
    }
}
