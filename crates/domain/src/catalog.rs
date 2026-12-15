//! Typed metric catalog: the single owner of every family's name, help, label schema and emit rules.

use crate::{
    label::Group,
    metric::MetricFamily,
    options::{CollectOnly, ScrapeOptions},
    perf::PerfEntityKind,
};

/// Metric family names that inventory projections push to.
pub mod names {
    pub const VM_POWER_STATE: &str = "vmware_vm_power_state";
    pub const VM_BOOT_TIMESTAMP_SECONDS: &str = "vmware_vm_boot_timestamp_seconds";
    pub const VM_NUM_CPU: &str = "vmware_vm_num_cpu";
    pub const VM_MEMORY_MAX: &str = "vmware_vm_memory_max";
    pub const VM_MAX_CPU_USAGE: &str = "vmware_vm_max_cpu_usage";
    pub const VM_TEMPLATE: &str = "vmware_vm_template";
    pub const VM_GUEST_DISK_FREE: &str = "vmware_vm_guest_disk_free";
    pub const VM_GUEST_DISK_CAPACITY: &str = "vmware_vm_guest_disk_capacity";
    pub const VM_GUEST_TOOLS_RUNNING_STATUS: &str = "vmware_vm_guest_tools_running_status";
    pub const VM_GUEST_TOOLS_VERSION: &str = "vmware_vm_guest_tools_version";
    pub const VM_GUEST_TOOLS_VERSION_STATUS: &str = "vmware_vm_guest_tools_version_status";
    pub const VM_SNAPSHOTS: &str = "vmware_vm_snapshots";
    pub const VM_SNAPSHOT_TIMESTAMP_SECONDS: &str = "vmware_vm_snapshot_timestamp_seconds";
    pub const DATASTORE_CAPACITY_SIZE: &str = "vmware_datastore_capacity_size";
    pub const DATASTORE_FREESPACE_SIZE: &str = "vmware_datastore_freespace_size";
    pub const DATASTORE_UNCOMMITED_SIZE: &str = "vmware_datastore_uncommited_size";
    pub const DATASTORE_PROVISONED_SIZE: &str = "vmware_datastore_provisoned_size";
    pub const DATASTORE_HOSTS: &str = "vmware_datastore_hosts";
    pub const DATASTORE_VMS: &str = "vmware_datastore_vms";
    pub const DATASTORE_MAINTENANCE_MODE: &str = "vmware_datastore_maintenance_mode";
    pub const DATASTORE_TYPE: &str = "vmware_datastore_type";
    pub const DATASTORE_ACCESSIBLE: &str = "vmware_datastore_accessible";
    pub const HOST_POWER_STATE: &str = "vmware_host_power_state";
    pub const HOST_STANDBY_MODE: &str = "vmware_host_standby_mode";
    pub const HOST_CONNECTION_STATE: &str = "vmware_host_connection_state";
    pub const HOST_MAINTENANCE_MODE: &str = "vmware_host_maintenance_mode";
    pub const HOST_BOOT_TIMESTAMP_SECONDS: &str = "vmware_host_boot_timestamp_seconds";
    pub const HOST_CPU_USAGE: &str = "vmware_host_cpu_usage";
    pub const HOST_CPU_MAX: &str = "vmware_host_cpu_max";
    pub const HOST_NUM_CPU: &str = "vmware_host_num_cpu";
    pub const HOST_MEMORY_USAGE: &str = "vmware_host_memory_usage";
    pub const HOST_MEMORY_MAX: &str = "vmware_host_memory_max";
    pub const HOST_PRODUCT_INFO: &str = "vmware_host_product_info";
    pub const HOST_HARDWARE_INFO: &str = "vmware_host_hardware_info";
    pub const HOST_SENSOR_STATE: &str = "vmware_host_sensor_state";
    pub const HOST_SENSOR_FAN: &str = "vmware_host_sensor_fan";
    pub const HOST_SENSOR_TEMPERATURE: &str = "vmware_host_sensor_temperature";
    pub const HOST_SENSOR_POWER_VOLTAGE: &str = "vmware_host_sensor_power_voltage";
    pub const HOST_SENSOR_POWER_CURRENT: &str = "vmware_host_sensor_power_current";
    pub const HOST_SENSOR_POWER_WATT: &str = "vmware_host_sensor_power_watt";
    pub const HOST_SENSOR_REDUNDANCY: &str = "vmware_host_sensor_redundancy";
    pub const HOST_RED_ALARMS: &str = "vmware_host_red_alarms";
    pub const HOST_YELLOW_ALARMS: &str = "vmware_host_yellow_alarms";
    pub const DATASTORE_RED_ALARMS: &str = "vmware_datastore_red_alarms";
    pub const DATASTORE_YELLOW_ALARMS: &str = "vmware_datastore_yellow_alarms";
    pub const VM_RED_ALARMS: &str = "vmware_vm_red_alarms";
    pub const VM_YELLOW_ALARMS: &str = "vmware_vm_yellow_alarms";
}

/// The upstream collection units; `collect_only` flags switch them on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Collector {
    Vms,
    VmGuests,
    Snapshots,
    Datastores,
    Hosts,
    VmPerf,
    HostPerf,
}

impl Collector {
    pub const fn enabled(self, collect: &CollectOnly) -> bool {
        match self {
            Self::Vms | Self::VmPerf => collect.vms,
            Self::VmGuests => collect.vmguests,
            Self::Snapshots => collect.snapshots,
            Self::Datastores => collect.datastores,
            Self::Hosts | Self::HostPerf => collect.hosts,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricSpec {
    pub name: String,
    pub help: String,
    pub group: Group,
    /// Labels after the shared prefix (base + tags + custom attributes).
    pub extras: &'static [&'static str],
    /// The family exists when any of these collectors is enabled.
    pub owners: &'static [Collector],
    pub needs_alarms: bool,
}

impl MetricSpec {
    pub fn enabled(&self, options: &ScrapeOptions) -> bool {
        self.owners.iter().any(|c| c.enabled(&options.collect))
            && (!self.needs_alarms || options.fetch_alarms)
    }

    pub fn new_family(&self, label_names: Vec<String>) -> MetricFamily {
        MetricFamily::gauge(self.name.clone(), self.help.clone(), label_names)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    specs: Vec<MetricSpec>,
}

const VM_OWNERS: &[Collector] = &[Collector::Vms, Collector::VmGuests, Collector::Snapshots];

impl Catalog {
    /// All 95 upstream families, inventory first, then alarms, then performance.
    #[expect(
        clippy::too_many_lines,
        reason = "the catalog is a flat declarative table"
    )]
    pub fn standard() -> Self {
        use Collector as C;
        use Group as G;
        use names as n;

        let mut specs = Vec::with_capacity(95);
        let mut add = |name: &str,
                       help: &str,
                       group: Group,
                       extras: &'static [&'static str],
                       owners: &'static [Collector],
                       needs_alarms: bool| {
            specs.push(MetricSpec {
                name: name.to_owned(),
                help: help.to_owned(),
                group,
                extras,
                owners,
                needs_alarms,
            });
        };
        let vms: &[Collector] = &[C::Vms];
        let guests: &[Collector] = &[C::VmGuests];
        let snaps: &[Collector] = &[C::Snapshots];
        let ds: &[Collector] = &[C::Datastores];
        let hosts: &[Collector] = &[C::Hosts];

        add(
            n::VM_POWER_STATE,
            "VMWare VM Power state (On / Off)",
            G::Vm,
            &[],
            vms,
            false,
        );
        add(
            n::VM_BOOT_TIMESTAMP_SECONDS,
            "VMWare VM boot time in seconds",
            G::Vm,
            &[],
            vms,
            false,
        );
        add(
            n::VM_NUM_CPU,
            "VMWare Number of processors in the virtual machine",
            G::Vm,
            &[],
            vms,
            false,
        );
        add(
            n::VM_MEMORY_MAX,
            "VMWare VM Memory Max availability in Mbytes",
            G::Vm,
            &[],
            vms,
            false,
        );
        add(
            n::VM_MAX_CPU_USAGE,
            "VMWare VM Cpu Max availability in Mhz",
            G::Vm,
            &[],
            vms,
            false,
        );
        add(
            n::VM_TEMPLATE,
            "VMWare VM Template (true / false)",
            G::Vm,
            &[],
            vms,
            false,
        );

        add(
            n::VM_GUEST_DISK_FREE,
            "Disk metric per partition",
            G::Vm,
            &["partition"],
            guests,
            false,
        );
        add(
            n::VM_GUEST_DISK_CAPACITY,
            "Disk capacity metric per partition",
            G::Vm,
            &["partition"],
            guests,
            false,
        );
        add(
            n::VM_GUEST_TOOLS_RUNNING_STATUS,
            "VM tools running status",
            G::Vm,
            &["tools_status"],
            guests,
            false,
        );
        add(
            n::VM_GUEST_TOOLS_VERSION,
            "VM tools version",
            G::Vm,
            &["tools_version"],
            guests,
            false,
        );
        add(
            n::VM_GUEST_TOOLS_VERSION_STATUS,
            "VM tools version status",
            G::Vm,
            &["tools_version_status"],
            guests,
            false,
        );

        add(
            n::VM_SNAPSHOTS,
            "VMWare current number of existing snapshots",
            G::Vm,
            &[],
            snaps,
            false,
        );
        add(
            n::VM_SNAPSHOT_TIMESTAMP_SECONDS,
            "VMWare Snapshot creation time in seconds",
            G::Vm,
            &["vm_snapshot_name"],
            snaps,
            false,
        );

        add(
            n::DATASTORE_CAPACITY_SIZE,
            "VMWare Datastore capacity in bytes",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_FREESPACE_SIZE,
            "VMWare Datastore freespace in bytes",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_UNCOMMITED_SIZE,
            "VMWare Datastore uncommitted in bytes",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_PROVISONED_SIZE,
            "VMWare Datastore provisioned in bytes",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_HOSTS,
            "VMWare Hosts number using this datastore",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_VMS,
            "VMWare Virtual Machines count per datastore",
            G::Datastore,
            &[],
            ds,
            false,
        );
        add(
            n::DATASTORE_MAINTENANCE_MODE,
            "VMWare datastore maintenance mode (normal / inMaintenance / enteringMaintenance)",
            G::Datastore,
            &["mode"],
            ds,
            false,
        );
        add(
            n::DATASTORE_TYPE,
            "VMWare datastore type (VMFS, NetworkFileSystem, NetworkFileSystem41, CIFS, VFAT, VSAN, VFFS)",
            G::Datastore,
            &["ds_type"],
            ds,
            false,
        );
        add(
            n::DATASTORE_ACCESSIBLE,
            "VMWare datastore accessible (true / false)",
            G::Datastore,
            &[],
            ds,
            false,
        );

        add(
            n::HOST_POWER_STATE,
            "VMWare Host Power state (On / Off)",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_STANDBY_MODE,
            "VMWare Host Standby Mode (entering / exiting / in / none)",
            G::Host,
            &["standby_mode_state"],
            hosts,
            false,
        );
        add(
            n::HOST_CONNECTION_STATE,
            "VMWare Host connection state (connected / disconnected / notResponding)",
            G::Host,
            &["state"],
            hosts,
            false,
        );
        add(
            n::HOST_MAINTENANCE_MODE,
            "VMWare Host maintenance mode (true / false)",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_BOOT_TIMESTAMP_SECONDS,
            "VMWare Host boot time in seconds",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_CPU_USAGE,
            "VMWare Host CPU usage in Mhz",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_CPU_MAX,
            "VMWare Host CPU max availability in Mhz",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_NUM_CPU,
            "VMWare Number of processors in the Host",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_MEMORY_USAGE,
            "VMWare Host Memory usage in Mbytes",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_MEMORY_MAX,
            "VMWare Host Memory Max availability in Mbytes",
            G::Host,
            &[],
            hosts,
            false,
        );
        add(
            n::HOST_PRODUCT_INFO,
            "A metric with a constant \"1\" value labeled by version and build from os the host.",
            G::Host,
            &["version", "build"],
            hosts,
            false,
        );
        add(
            n::HOST_HARDWARE_INFO,
            "A metric with a constant \"1\" value labeled by model and cpu model from the host.",
            G::Host,
            &["hardware_model", "hardware_cpu_model"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_STATE,
            "VMWare sensor state value (0=red / 1=yellow / 2=green / 3=unknown) labeled by sensor name and type from the host.",
            G::Host,
            &["name", "type"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_FAN,
            "VMWare sensor fan speed value in RPM labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_TEMPERATURE,
            "VMWare sensor temperature value in degree C labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_POWER_VOLTAGE,
            "VMWare sensor power voltage value in volt labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_POWER_CURRENT,
            "VMWare sensor power current value in amp labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_POWER_WATT,
            "VMWare sensor power watt value in watt labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );
        add(
            n::HOST_SENSOR_REDUNDANCY,
            "VMWare sensor redundancy value (1=ok / 0=ko) labeled by sensor name from the host.",
            G::Host,
            &["name"],
            hosts,
            false,
        );

        add(
            n::HOST_YELLOW_ALARMS,
            "A metric with the amount of host yellow alarms and labeled with the list of alarm names",
            G::Host,
            &["alarms"],
            hosts,
            true,
        );
        add(
            n::HOST_RED_ALARMS,
            "A metric with the amount of host red alarms and labeled with the list of alarm names",
            G::Host,
            &["alarms"],
            hosts,
            true,
        );
        add(
            n::DATASTORE_YELLOW_ALARMS,
            "A metric with the amount of datastore yellow alarms and labeled with the list of alarm names",
            G::Datastore,
            &["alarms"],
            ds,
            true,
        );
        add(
            n::DATASTORE_RED_ALARMS,
            "A metric with the amount of datastore red alarms and labeled with the list of alarm names",
            G::Datastore,
            &["alarms"],
            ds,
            true,
        );
        add(
            n::VM_YELLOW_ALARMS,
            "A metric with the amount of virtual machine yellow alarms and labeled with the list of alarm names",
            G::Vm,
            &["alarms"],
            VM_OWNERS,
            true,
        );
        add(
            n::VM_RED_ALARMS,
            "A metric with the amount of virtual machine red alarms and labeled with the list of alarm names",
            G::Vm,
            &["alarms"],
            VM_OWNERS,
            true,
        );

        for (kind, group, owner) in [
            (PerfEntityKind::Vm, G::Vm, &[C::VmPerf]),
            (PerfEntityKind::Host, G::Host, &[C::HostPerf]),
        ] {
            for counter in kind.counters() {
                let name = format!("{}{}", kind.metric_prefix(), counter.replace('.', "_"));
                add(&name, &name, group, &[], owner, false);
            }
        }
        Self { specs }
    }

    pub fn specs(&self) -> &[MetricSpec] {
        &self.specs
    }

    pub fn get(&self, name: &str) -> Option<&MetricSpec> {
        self.specs.iter().find(|s| s.name == name)
    }

    /// Copy of the catalog without one family; lets tests exercise error propagation.
    #[cfg(test)]
    pub(crate) fn without(&self, name: &str) -> Self {
        Self {
            specs: self
                .specs
                .iter()
                .filter(|s| s.name != name)
                .cloned()
                .collect(),
        }
    }
}

/// Opt-in correction of the two upstream typos in family names.
pub fn fix_typos(families: &mut [MetricFamily]) {
    for family in families {
        match family.name.as_str() {
            names::DATASTORE_UNCOMMITED_SIZE => {
                "vmware_datastore_uncommitted_size".clone_into(&mut family.name);
            }
            names::DATASTORE_PROVISONED_SIZE => {
                "vmware_datastore_provisioned_size".clone_into(&mut family.name);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn has_95_unique_families() {
        let c = Catalog::standard();
        assert_eq!(c.specs().len(), 95);
        let unique: BTreeSet<_> = c.specs().iter().map(|s| &s.name).collect();
        assert_eq!(unique.len(), 95);
    }

    #[test]
    fn counts_per_kind_match_inventory() {
        let c = Catalog::standard();
        let count = |p: &str| c.specs().iter().filter(|s| s.name.starts_with(p)).count();
        assert_eq!(count("vmware_vm_"), 6 + 5 + 2 + 2 + 24);
        assert_eq!(count("vmware_datastore_"), 9 + 2);
        assert_eq!(count("vmware_host_"), 19 + 2 + 24);
    }

    #[test]
    fn keeps_upstream_typos_and_perf_naming() {
        let c = Catalog::standard();
        assert!(c.get("vmware_datastore_uncommited_size").is_some());
        assert!(c.get("vmware_datastore_provisoned_size").is_some());
        assert!(c.get("vmware_host_net_bytesRx_average").is_some());
        assert!(c.get("vmware_vm_disk_maxTotalLatency_latest").is_some());
        assert!(c.get("nope").is_none());
    }

    #[test]
    fn perf_help_is_the_metric_name() {
        let c = Catalog::standard();
        let s = c.get("vmware_vm_cpu_usage_average").unwrap();
        assert_eq!(s.help, s.name);
    }

    #[test]
    fn alarm_families_need_fetch_alarms() {
        let c = Catalog::standard();
        let spec = c.get(names::HOST_RED_ALARMS).unwrap();
        let mut o = ScrapeOptions::default();
        assert!(!spec.enabled(&o));
        o.fetch_alarms = true;
        assert!(spec.enabled(&o));
        o.collect.hosts = false;
        assert!(!spec.enabled(&o));
    }

    #[test]
    fn vm_alarms_follow_any_vm_collector() {
        let c = Catalog::standard();
        let spec = c.get(names::VM_RED_ALARMS).unwrap();
        let mut o = ScrapeOptions {
            fetch_alarms: true,
            ..ScrapeOptions::default()
        };
        o.collect.vms = false;
        o.collect.vmguests = false;
        assert!(spec.enabled(&o), "snapshots alone enables it");
        o.collect.snapshots = false;
        assert!(!spec.enabled(&o));
    }

    #[test]
    fn perf_families_follow_vms_and_hosts_flags() {
        let c = Catalog::standard();
        let vm = c.get("vmware_vm_cpu_usage_average").unwrap();
        let host = c.get("vmware_host_cpu_usage_average").unwrap();
        let mut o = ScrapeOptions::default();
        o.collect.vms = false;
        assert!(!vm.enabled(&o) && host.enabled(&o));
        o.collect.vms = true;
        o.collect.hosts = false;
        assert!(vm.enabled(&o) && !host.enabled(&o));
    }

    #[test]
    fn collector_enabled_maps_every_flag() {
        let all = CollectOnly::default();
        let none = CollectOnly {
            vms: false,
            vmguests: false,
            datastores: false,
            hosts: false,
            snapshots: false,
        };
        for c in [
            Collector::Vms,
            Collector::VmGuests,
            Collector::Snapshots,
            Collector::Datastores,
            Collector::Hosts,
            Collector::VmPerf,
            Collector::HostPerf,
        ] {
            assert!(c.enabled(&all));
            assert!(!c.enabled(&none));
        }
    }

    #[test]
    fn fix_typos_renames_only_the_two_families() {
        let mut f = vec![
            MetricFamily::gauge(names::DATASTORE_UNCOMMITED_SIZE, "h", vec![]),
            MetricFamily::gauge(names::DATASTORE_PROVISONED_SIZE, "h", vec![]),
            MetricFamily::gauge(names::DATASTORE_HOSTS, "h", vec![]),
        ];
        fix_typos(&mut f);
        let n: Vec<_> = f.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(
            n,
            [
                "vmware_datastore_uncommitted_size",
                "vmware_datastore_provisioned_size",
                "vmware_datastore_hosts"
            ]
        );
    }
}
