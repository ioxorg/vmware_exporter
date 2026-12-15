//! Per-section scrape options (what to collect, which optional data to fetch).

/// `collect_only` flags; everything defaults to enabled.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per upstream collect_only key"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectOnly {
    pub vms: bool,
    pub vmguests: bool,
    pub datastores: bool,
    pub hosts: bool,
    pub snapshots: bool,
}

impl Default for CollectOnly {
    fn default() -> Self {
        Self {
            vms: true,
            vmguests: true,
            datastores: true,
            hosts: true,
            snapshots: true,
        }
    }
}

impl CollectOnly {
    /// True when VM inventory is needed for any VM-related family.
    pub fn any_vm_data(&self) -> bool {
        self.vms || self.vmguests || self.snapshots
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrapeOptions {
    pub collect: CollectOnly,
    pub fetch_tags: bool,
    pub fetch_custom_attributes: bool,
    pub fetch_alarms: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_enable_every_collector_and_no_extras() {
        let o = ScrapeOptions::default();
        assert!(o.collect.vms && o.collect.vmguests && o.collect.datastores);
        assert!(o.collect.hosts && o.collect.snapshots);
        assert!(!o.fetch_tags && !o.fetch_custom_attributes && !o.fetch_alarms);
    }

    #[test]
    fn any_vm_data_is_true_for_each_vm_flag_alone() {
        let none = CollectOnly {
            vms: false,
            vmguests: false,
            datastores: true,
            hosts: true,
            snapshots: false,
        };
        assert!(!none.any_vm_data());
        assert!(CollectOnly { vms: true, ..none }.any_vm_data());
        assert!(
            CollectOnly {
                vmguests: true,
                ..none
            }
            .any_vm_data()
        );
        assert!(
            CollectOnly {
                snapshots: true,
                ..none
            }
            .any_vm_data()
        );
    }
}
