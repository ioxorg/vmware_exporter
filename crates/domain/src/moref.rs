//! Managed object reference value object.

use std::fmt;

/// vSphere managed object id (`vm-42`, `host-12`, `datastore-7`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MoRef(String);

impl MoRef {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_and_exposes_the_raw_id() {
        let id = MoRef::new("vm-42");
        assert_eq!(id.as_str(), "vm-42");
        assert_eq!(id.to_string(), "vm-42");
    }
}
