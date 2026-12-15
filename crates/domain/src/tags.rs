//! Tags attached to inventory objects.

use std::collections::HashMap;

use crate::moref::MoRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagTarget {
    Vm,
    Host,
    Datastore,
}

/// Tag names per object; names are kept sorted and unique for deterministic labels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagIndex {
    by_object: HashMap<(TagTarget, MoRef), Vec<String>>,
}

impl TagIndex {
    pub fn insert(&mut self, target: TagTarget, id: MoRef, tag: impl Into<String>) {
        let tag = tag.into();
        let tags = self.by_object.entry((target, id)).or_default();
        if let Err(pos) = tags.binary_search(&tag) {
            tags.insert(pos, tag);
        }
    }

    pub fn get(&self, target: TagTarget, id: &MoRef) -> &[String] {
        self.by_object
            .get(&(target, id.clone()))
            .map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_sorted_unique_tags() {
        let mut idx = TagIndex::default();
        let id = MoRef::new("vm-1");
        idx.insert(TagTarget::Vm, id.clone(), "b");
        idx.insert(TagTarget::Vm, id.clone(), "a");
        idx.insert(TagTarget::Vm, id.clone(), "b");
        assert_eq!(idx.get(TagTarget::Vm, &id), ["a", "b"]);
    }

    #[test]
    fn separates_targets_and_defaults_to_empty() {
        let mut idx = TagIndex::default();
        let id = MoRef::new("x-1");
        idx.insert(TagTarget::Host, id.clone(), "t");
        assert!(idx.get(TagTarget::Vm, &id).is_empty());
        assert_eq!(idx.get(TagTarget::Host, &id), ["t"]);
    }
}
