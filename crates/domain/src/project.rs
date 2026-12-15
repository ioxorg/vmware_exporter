//! Projection of inventory read models into metric samples (the emit rules of the contract).

use std::collections::HashMap;

use crate::{
    alarm::{AlarmSummary, TriggeredAlarm},
    catalog::names,
    error::SchemaError,
    model::{Datastore, Host, Vm},
    moref::MoRef,
    options::ScrapeOptions,
    perf::{PerfEntityKind, PerfSample},
    power::PowerState,
    registry::{Registry, Schemas},
    sensor::SensorUnit,
    snapshot::flatten,
    tags::{TagIndex, TagTarget},
};

#[derive(Debug, Clone, Copy)]
pub struct Projector<'a> {
    schemas: &'a Schemas,
    options: &'a ScrapeOptions,
}

fn flag(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

impl<'a> Projector<'a> {
    pub fn new(schemas: &'a Schemas, options: &'a ScrapeOptions) -> Self {
        Self { schemas, options }
    }

    fn tags<'t>(&self, index: &'t TagIndex, target: TagTarget, id: &MoRef) -> &'t [String] {
        if self.options.fetch_tags {
            index.get(target, id)
        } else {
            &[]
        }
    }

    /// Full label values (base, tags, custom attributes) shared by every VM and VM perf series.
    pub fn vm_labels(&self, vm: &Vm, tags: &TagIndex) -> Vec<String> {
        self.schemas.vm.values(
            vm.base_labels(),
            self.tags(tags, TagTarget::Vm, &vm.id),
            &vm.custom,
        )
    }

    pub fn host_labels(&self, host: &Host, tags: &TagIndex) -> Vec<String> {
        self.schemas.host.values(
            host.base_labels(),
            self.tags(tags, TagTarget::Host, &host.id),
            &host.custom,
        )
    }

    pub fn datastore_labels(&self, ds: &Datastore, tags: &TagIndex) -> Vec<String> {
        self.schemas.datastore.values(
            ds.base_labels(),
            self.tags(tags, TagTarget::Datastore, &ds.id),
            &ds.custom,
        )
    }

    fn alarms(
        reg: &mut Registry,
        (red, yellow): (&str, &str),
        labels: &[String],
        alarms: &[TriggeredAlarm],
    ) -> Result<(), SchemaError> {
        let summary = AlarmSummary::from_alarms(alarms);
        reg.push(
            red,
            labels,
            &[&summary.red_label()],
            summary.red_count() as f64,
        )?;
        reg.push(
            yellow,
            labels,
            &[&summary.yellow_label()],
            summary.yellow_count() as f64,
        )
    }

    /// VM, guest and snapshot families (each only when its collector is enabled).
    pub fn vm(&self, reg: &mut Registry, vm: &Vm, tags: &TagIndex) -> Result<(), SchemaError> {
        if vm.host.is_none() {
            return Ok(());
        }
        let c = &self.options.collect;
        let labels = self.vm_labels(vm, tags);

        if let Some(alarms) = &vm.alarms {
            Self::alarms(
                reg,
                (names::VM_RED_ALARMS, names::VM_YELLOW_ALARMS),
                &labels,
                alarms,
            )?;
        }

        if c.vms {
            if let Some(state) = vm.power_state {
                reg.push(names::VM_POWER_STATE, &labels, &[], state.gauge())?;
                if let (true, Some(boot)) = (state.is_on(), vm.boot_time) {
                    reg.push(names::VM_BOOT_TIMESTAMP_SECONDS, &labels, &[], boot)?;
                }
            }
            if let Some(n) = vm.num_cpu {
                reg.push(names::VM_NUM_CPU, &labels, &[], f64::from(n))?;
            }
            if let Some(n) = vm.memory_mb {
                reg.push(names::VM_MEMORY_MAX, &labels, &[], n as f64)?;
            }
            if let Some(n) = vm.max_cpu_mhz {
                reg.push(names::VM_MAX_CPU_USAGE, &labels, &[], n as f64)?;
            }
            if let Some(t) = vm.template {
                reg.push(names::VM_TEMPLATE, &labels, &[], flag(t))?;
            }
        }

        if c.vmguests {
            for disk in &vm.guest_disks {
                let part = [disk.path.as_str()];
                reg.push(
                    names::VM_GUEST_DISK_FREE,
                    &labels,
                    &part,
                    disk.free_bytes as f64,
                )?;
                reg.push(
                    names::VM_GUEST_DISK_CAPACITY,
                    &labels,
                    &part,
                    disk.capacity_bytes as f64,
                )?;
            }
            for (metric, value) in [
                (names::VM_GUEST_TOOLS_RUNNING_STATUS, &vm.tools_status),
                (names::VM_GUEST_TOOLS_VERSION, &vm.tools_version),
                (
                    names::VM_GUEST_TOOLS_VERSION_STATUS,
                    &vm.tools_version_status,
                ),
            ] {
                if let Some(v) = value {
                    reg.push(metric, &labels, &[v.as_str()], 1.0)?;
                }
            }
        }

        if c.snapshots {
            if let Some(tree) = &vm.snapshots {
                let flat = flatten(tree);
                reg.push(names::VM_SNAPSHOTS, &labels, &[], flat.len() as f64)?;
                for s in &flat {
                    reg.push(
                        names::VM_SNAPSHOT_TIMESTAMP_SECONDS,
                        &labels,
                        &[s.name.as_str()],
                        s.created_epoch_secs,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn datastore(
        &self,
        reg: &mut Registry,
        ds: &Datastore,
        tags: &TagIndex,
    ) -> Result<(), SchemaError> {
        let labels = self.datastore_labels(ds, tags);
        if let Some(alarms) = &ds.alarms {
            Self::alarms(
                reg,
                (names::DATASTORE_RED_ALARMS, names::DATASTORE_YELLOW_ALARMS),
                &labels,
                alarms,
            )?;
        }
        let capacity = ds.capacity_bytes.unwrap_or(0) as f64;
        let free = ds.free_bytes.unwrap_or(0) as f64;
        let uncommitted = ds.uncommitted_bytes.unwrap_or(0) as f64;
        reg.push(names::DATASTORE_CAPACITY_SIZE, &labels, &[], capacity)?;
        reg.push(names::DATASTORE_FREESPACE_SIZE, &labels, &[], free)?;
        reg.push(names::DATASTORE_UNCOMMITED_SIZE, &labels, &[], uncommitted)?;
        reg.push(
            names::DATASTORE_PROVISONED_SIZE,
            &labels,
            &[],
            capacity - free + uncommitted,
        )?;
        reg.push(names::DATASTORE_HOSTS, &labels, &[], ds.host_count as f64)?;
        reg.push(names::DATASTORE_VMS, &labels, &[], ds.vm_count as f64)?;
        reg.push(
            names::DATASTORE_MAINTENANCE_MODE,
            &labels,
            &[ds.maintenance_mode.as_deref().unwrap_or("unknown")],
            1.0,
        )?;
        reg.push(
            names::DATASTORE_TYPE,
            &labels,
            &[ds.ds_type.as_deref().unwrap_or("normal")],
            1.0,
        )?;
        if let Some(a) = ds.accessible {
            reg.push(names::DATASTORE_ACCESSIBLE, &labels, &[], flag(a))?;
        }
        Ok(())
    }

    pub fn host(
        &self,
        reg: &mut Registry,
        host: &Host,
        tags: &TagIndex,
    ) -> Result<(), SchemaError> {
        let labels = self.host_labels(host, tags);
        if let Some(alarms) = &host.alarms {
            Self::alarms(
                reg,
                (names::HOST_RED_ALARMS, names::HOST_YELLOW_ALARMS),
                &labels,
                alarms,
            )?;
        }

        for s in &host.sensors {
            reg.push(
                names::HOST_SENSOR_STATE,
                &labels,
                &[s.name.as_str(), s.kind.as_str()],
                s.status.code(),
            )?;
            let Some(r) = &s.reading else { continue };
            let metric = match r.unit {
                SensorUnit::Rpm => names::HOST_SENSOR_FAN,
                SensorUnit::DegreesC => names::HOST_SENSOR_TEMPERATURE,
                SensorUnit::Volts => names::HOST_SENSOR_POWER_VOLTAGE,
                SensorUnit::Amps => names::HOST_SENSOR_POWER_CURRENT,
                SensorUnit::Watts => names::HOST_SENSOR_POWER_WATT,
                SensorUnit::RedundancyDiscrete => names::HOST_SENSOR_REDUNDANCY,
                SensorUnit::Other => continue,
            };
            reg.push(metric, &labels, &[s.name.as_str()], r.gauge_value())?;
        }

        let standby = host.standby_mode.as_deref();
        reg.push(
            names::HOST_STANDBY_MODE,
            &labels,
            &[standby.unwrap_or("unknown")],
            flag(standby == Some("in")),
        )?;
        let power = host.power_state.unwrap_or(PowerState::Unknown);
        reg.push(names::HOST_POWER_STATE, &labels, &[], power.gauge())?;
        reg.push(
            names::HOST_CONNECTION_STATE,
            &labels,
            &[host.connection_state.as_deref().unwrap_or("unknown")],
            1.0,
        )?;
        if let Some(m) = host.in_maintenance {
            reg.push(names::HOST_MAINTENANCE_MODE, &labels, &[], flag(m))?;
        }
        if !power.is_on() {
            return Ok(());
        }

        if let Some(boot) = host.boot_time {
            reg.push(names::HOST_BOOT_TIMESTAMP_SECONDS, &labels, &[], boot)?;
        }
        if let Some(n) = host.cpu_usage_mhz {
            reg.push(names::HOST_CPU_USAGE, &labels, &[], n as f64)?;
        }
        let cores = host.num_cpu_cores.filter(|n| *n > 0);
        if let Some(n) = cores {
            reg.push(names::HOST_NUM_CPU, &labels, &[], f64::from(n))?;
        }
        if let (Some(n), Some(mhz)) = (cores, host.cpu_mhz.filter(|m| *m > 0)) {
            reg.push(
                names::HOST_CPU_MAX,
                &labels,
                &[],
                f64::from(n) * f64::from(mhz),
            )?;
        }
        if let Some(n) = host.memory_usage_mb {
            reg.push(names::HOST_MEMORY_USAGE, &labels, &[], n as f64)?;
        }
        if let Some(bytes) = host.memory_size_bytes {
            reg.push(
                names::HOST_MEMORY_MAX,
                &labels,
                &[],
                bytes as f64 / 1024.0 / 1024.0,
            )?;
        }
        reg.push(
            names::HOST_PRODUCT_INFO,
            &labels,
            &[
                host.product_version.as_deref().unwrap_or("unknown"),
                host.product_build.as_deref().unwrap_or("unknown"),
            ],
            1.0,
        )?;
        reg.push(
            names::HOST_HARDWARE_INFO,
            &labels,
            &[
                host.hardware_model.as_deref().unwrap_or("unknown"),
                host.cpu_model.as_deref().unwrap_or("unknown"),
            ],
            1.0,
        )?;
        Ok(())
    }

    /// Performance samples; `labels` maps entity id to its full label values.
    /// Samples of unknown entities are ignored.
    pub fn perf(
        reg: &mut Registry,
        kind: PerfEntityKind,
        labels: &HashMap<MoRef, Vec<String>>,
        samples: &[PerfSample],
    ) -> Result<(), SchemaError> {
        for s in samples {
            if let Some(l) = labels.get(&s.entity) {
                reg.push(
                    &s.counter.metric_name(kind.metric_prefix()),
                    l,
                    &[],
                    s.value,
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        alarm::AlarmStatus,
        catalog::Catalog,
        metric::MetricFamily,
        model::{GuestDisk, Placement},
        perf::PerfCounter,
        sensor::{NumericReading, SensorReading, SensorStatus},
        snapshot::SnapshotNode,
    };

    struct Fixture {
        options: ScrapeOptions,
    }

    impl Fixture {
        fn new(options: ScrapeOptions) -> Self {
            Self { options }
        }

        fn run(
            &self,
            vms: &[Vm],
            hosts: &[Host],
            datastores: &[Datastore],
            tags: &TagIndex,
        ) -> Vec<MetricFamily> {
            let schemas = Schemas::new(&self.options, vms, hosts, datastores);
            let mut reg = Registry::new(&Catalog::standard(), &self.options, &schemas);
            let p = Projector::new(&schemas, &self.options);
            for v in vms {
                p.vm(&mut reg, v, tags).unwrap();
            }
            for h in hosts {
                p.host(&mut reg, h, tags).unwrap();
            }
            for d in datastores {
                p.datastore(&mut reg, d, tags).unwrap();
            }
            reg.into_families()
        }
    }

    fn family<'a>(f: &'a [MetricFamily], name: &str) -> &'a MetricFamily {
        f.iter()
            .find(|x| x.name == name)
            .unwrap_or_else(|| panic!("family {name} missing"))
    }

    fn running_vm() -> Vm {
        let mut vm = Vm::new(MoRef::new("vm-1"), "web");
        vm.host = Some(MoRef::new("host-1"));
        vm.datastore = Some("ds1".into());
        vm.placement = Some(Placement {
            host_name: "esx1".into(),
            dc_name: "dc".into(),
            cluster_name: "cl".into(),
        });
        vm.power_state = Some(PowerState::PoweredOn);
        vm.boot_time = Some(60.0);
        vm.num_cpu = Some(2);
        vm.memory_mb = Some(1024);
        vm.max_cpu_mhz = Some(2400);
        vm.template = Some(false);
        vm
    }

    fn on_host() -> Host {
        let mut h = Host::new(MoRef::new("host-1"), "esx1");
        h.dc_name = "dc".into();
        h.cluster_name = "cl".into();
        h.power_state = Some(PowerState::PoweredOn);
        h.boot_time = Some(1000.0);
        h.cpu_usage_mhz = Some(500);
        h.num_cpu_cores = Some(12);
        h.cpu_mhz = Some(2000);
        h.memory_usage_mb = Some(2048);
        h.memory_size_bytes = Some(2048 * 1024 * 1024);
        h.product_version = Some("7.0".into());
        h.product_build = Some("123".into());
        h.cpu_model = Some("Xeon".into());
        h.hardware_model = Some("Dell".into());
        h.standby_mode = Some("none".into());
        h.connection_state = Some("connected".into());
        h.in_maintenance = Some(false);
        h
    }

    mod vm {
        use super::*;

        #[test]
        fn emits_core_series_for_running_vm() {
            let f = Fixture::new(ScrapeOptions::default()).run(
                &[running_vm()],
                &[],
                &[],
                &TagIndex::default(),
            );
            let power = family(&f, names::VM_POWER_STATE);
            assert_eq!(
                power.label_names,
                ["vm_name", "ds_name", "host_name", "dc_name", "cluster_name"]
            );
            assert_eq!(power.samples[0].labels, ["web", "ds1", "esx1", "dc", "cl"]);
            assert_eq!(power.samples[0].value, 1.0);
            assert_eq!(
                family(&f, names::VM_BOOT_TIMESTAMP_SECONDS).samples[0].value,
                60.0
            );
            assert_eq!(family(&f, names::VM_NUM_CPU).samples[0].value, 2.0);
            assert_eq!(family(&f, names::VM_MEMORY_MAX).samples[0].value, 1024.0);
            assert_eq!(family(&f, names::VM_MAX_CPU_USAGE).samples[0].value, 2400.0);
            assert_eq!(family(&f, names::VM_TEMPLATE).samples[0].value, 0.0);
        }

        #[test]
        fn powered_off_vm_has_no_boot_timestamp() {
            let mut vm = running_vm();
            vm.power_state = Some(PowerState::PoweredOff);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[vm], &[], &[], &TagIndex::default());
            assert_eq!(family(&f, names::VM_POWER_STATE).samples[0].value, 0.0);
            assert!(f.iter().all(|x| x.name != names::VM_BOOT_TIMESTAMP_SECONDS));
        }

        #[test]
        fn template_true_is_one() {
            let mut vm = running_vm();
            vm.template = Some(true);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[vm], &[], &[], &TagIndex::default());
            assert_eq!(family(&f, names::VM_TEMPLATE).samples[0].value, 1.0);
        }

        #[test]
        fn sparse_vm_emits_only_what_is_known() {
            let mut on = Vm::new(MoRef::new("vm-2"), "bare");
            on.host = Some(MoRef::new("host-1"));
            on.power_state = Some(PowerState::PoweredOn);
            let mut unknown = Vm::new(MoRef::new("vm-3"), "unknown");
            unknown.host = Some(MoRef::new("host-1"));
            let f = Fixture::new(ScrapeOptions::default()).run(
                &[on, unknown],
                &[],
                &[],
                &TagIndex::default(),
            );
            assert_eq!(f.len(), 1);
            assert_eq!(family(&f, names::VM_POWER_STATE).samples.len(), 1);
        }

        #[test]
        fn vm_without_host_is_skipped() {
            let mut vm = running_vm();
            vm.host = None;
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[vm], &[], &[], &TagIndex::default());
            assert_eq!(f.len(), 0);
        }

        #[test]
        fn guest_disks_and_tools_emit_with_extra_labels() {
            let mut vm = running_vm();
            vm.guest_disks = vec![GuestDisk {
                path: "/".into(),
                free_bytes: 10,
                capacity_bytes: 100,
            }];
            vm.tools_status = Some("guestToolsRunning".into());
            vm.tools_version = Some("12352".into());
            vm.tools_version_status = Some("guestToolsCurrent".into());
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[vm], &[], &[], &TagIndex::default());
            let cap = family(&f, names::VM_GUEST_DISK_CAPACITY);
            assert_eq!(cap.samples[0].labels.last().unwrap(), "/");
            assert_eq!(cap.samples[0].value, 100.0);
            assert_eq!(family(&f, names::VM_GUEST_DISK_FREE).samples[0].value, 10.0);
            let t = family(&f, names::VM_GUEST_TOOLS_RUNNING_STATUS);
            assert_eq!(t.samples[0].labels.last().unwrap(), "guestToolsRunning");
            assert_eq!(
                family(&f, names::VM_GUEST_TOOLS_VERSION).samples[0].value,
                1.0
            );
            assert_eq!(
                family(&f, names::VM_GUEST_TOOLS_VERSION_STATUS).samples[0].value,
                1.0
            );
        }

        #[test]
        fn snapshots_emit_count_and_one_series_per_snapshot() {
            let mut vm = running_vm();
            vm.snapshots = Some(vec![SnapshotNode {
                name: "a".into(),
                created_epoch_secs: 120.0,
                children: vec![SnapshotNode {
                    name: "b".into(),
                    created_epoch_secs: 60.0,
                    children: vec![],
                }],
            }]);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[vm], &[], &[], &TagIndex::default());
            assert_eq!(family(&f, names::VM_SNAPSHOTS).samples[0].value, 2.0);
            let ts = family(&f, names::VM_SNAPSHOT_TIMESTAMP_SECONDS);
            assert_eq!(ts.samples.len(), 2);
            assert_eq!(ts.samples[1].labels.last().unwrap(), "b");
            assert_eq!(ts.samples[1].value, 60.0);
        }

        #[test]
        fn respects_collect_only_flags() {
            let mut o = ScrapeOptions::default();
            o.collect.vms = false;
            o.collect.snapshots = false;
            let mut vm = running_vm();
            vm.tools_status = Some("x".into());
            vm.snapshots = Some(vec![]);
            let f = Fixture::new(o).run(&[vm], &[], &[], &TagIndex::default());
            assert!(
                f.iter()
                    .all(|x| x.name == names::VM_GUEST_TOOLS_RUNNING_STATUS)
            );
        }

        #[test]
        fn guest_series_are_skipped_when_vmguests_disabled() {
            let mut o = ScrapeOptions::default();
            o.collect.vmguests = false;
            let mut vm = running_vm();
            vm.tools_status = Some("x".into());
            let f = Fixture::new(o).run(&[vm], &[], &[], &TagIndex::default());
            assert!(f.iter().all(|x| !x.name.contains("guest")));
        }

        #[test]
        fn alarms_emit_red_and_yellow_with_names() {
            let o = ScrapeOptions {
                fetch_alarms: true,
                ..ScrapeOptions::default()
            };
            let mut vm = running_vm();
            vm.alarms = Some(vec![
                TriggeredAlarm {
                    name: "A".into(),
                    status: AlarmStatus::Red,
                },
                TriggeredAlarm {
                    name: "B".into(),
                    status: AlarmStatus::Red,
                },
            ]);
            let f = Fixture::new(o).run(&[vm], &[], &[], &TagIndex::default());
            let red = family(&f, names::VM_RED_ALARMS);
            assert_eq!(red.samples[0].value, 2.0);
            assert_eq!(red.samples[0].labels.last().unwrap(), "A,B");
            let yellow = family(&f, names::VM_YELLOW_ALARMS);
            assert_eq!(yellow.samples[0].value, 0.0);
            assert_eq!(yellow.samples[0].labels.last().unwrap(), "n/a");
        }

        #[test]
        fn tags_and_custom_attributes_extend_labels_in_order() {
            let o = ScrapeOptions {
                fetch_tags: true,
                fetch_custom_attributes: true,
                ..ScrapeOptions::default()
            };
            let mut vm = running_vm();
            vm.custom.insert("owner".into(), "ops".into());
            vm.guest_disks = vec![GuestDisk {
                path: "/".into(),
                free_bytes: 1,
                capacity_bytes: 2,
            }];
            let mut tags = TagIndex::default();
            tags.insert(TagTarget::Vm, MoRef::new("vm-1"), "gold");
            let f = Fixture::new(o).run(&[vm], &[], &[], &tags);
            let disk = family(&f, names::VM_GUEST_DISK_FREE);
            assert_eq!(disk.label_names[5..], ["tags", "owner", "partition"]);
            assert_eq!(disk.samples[0].labels[5..], ["gold", "ops", "/"]);
        }

        #[test]
        fn tags_are_ignored_when_disabled() {
            let mut tags = TagIndex::default();
            tags.insert(TagTarget::Vm, MoRef::new("vm-1"), "gold");
            let f = Fixture::new(ScrapeOptions::default()).run(&[running_vm()], &[], &[], &tags);
            assert_eq!(family(&f, names::VM_NUM_CPU).label_names.len(), 5);
        }
    }

    mod datastore {
        use super::*;

        fn ds() -> Datastore {
            let mut d = Datastore::new(MoRef::new("datastore-1"), "ds1");
            d.dc_name = "dc".into();
            d.capacity_bytes = Some(1000);
            d.free_bytes = Some(400);
            d.uncommitted_bytes = Some(50);
            d.host_count = 2;
            d.vm_count = 3;
            d.accessible = Some(true);
            d
        }

        #[test]
        fn derives_provisioned_and_applies_label_defaults() {
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[], &[ds()], &TagIndex::default());
            assert_eq!(
                family(&f, names::DATASTORE_PROVISONED_SIZE).samples[0].value,
                650.0
            );
            assert_eq!(
                family(&f, names::DATASTORE_CAPACITY_SIZE).samples[0].value,
                1000.0
            );
            assert_eq!(
                family(&f, names::DATASTORE_FREESPACE_SIZE).samples[0].value,
                400.0
            );
            assert_eq!(
                family(&f, names::DATASTORE_UNCOMMITED_SIZE).samples[0].value,
                50.0
            );
            assert_eq!(family(&f, names::DATASTORE_HOSTS).samples[0].value, 2.0);
            assert_eq!(family(&f, names::DATASTORE_VMS).samples[0].value, 3.0);
            assert_eq!(
                family(&f, names::DATASTORE_MAINTENANCE_MODE).samples[0]
                    .labels
                    .last()
                    .unwrap(),
                "unknown"
            );
            assert_eq!(
                family(&f, names::DATASTORE_TYPE).samples[0]
                    .labels
                    .last()
                    .unwrap(),
                "normal"
            );
            assert_eq!(
                family(&f, names::DATASTORE_ACCESSIBLE).samples[0].value,
                1.0
            );
        }

        #[test]
        fn accessible_is_omitted_when_unknown_and_zero_when_false() {
            let mut d = ds();
            d.accessible = None;
            let f = Fixture::new(ScrapeOptions::default()).run(
                &[],
                &[],
                &[d.clone()],
                &TagIndex::default(),
            );
            assert!(f.iter().all(|x| x.name != names::DATASTORE_ACCESSIBLE));
            d.accessible = Some(false);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[], &[d], &TagIndex::default());
            assert_eq!(
                family(&f, names::DATASTORE_ACCESSIBLE).samples[0].value,
                0.0
            );
        }

        #[test]
        fn explicit_mode_and_type_are_used_and_alarms_emitted() {
            let o = ScrapeOptions {
                fetch_alarms: true,
                ..ScrapeOptions::default()
            };
            let mut d = ds();
            d.maintenance_mode = Some("normal".into());
            d.ds_type = Some("VMFS".into());
            d.alarms = Some(vec![TriggeredAlarm {
                name: "Low".into(),
                status: AlarmStatus::Yellow,
            }]);
            let f = Fixture::new(o).run(&[], &[], &[d], &TagIndex::default());
            assert_eq!(
                family(&f, names::DATASTORE_TYPE).samples[0]
                    .labels
                    .last()
                    .unwrap(),
                "VMFS"
            );
            assert_eq!(
                family(&f, names::DATASTORE_MAINTENANCE_MODE).samples[0]
                    .labels
                    .last()
                    .unwrap(),
                "normal"
            );
            assert_eq!(
                family(&f, names::DATASTORE_YELLOW_ALARMS).samples[0].value,
                1.0
            );
            assert_eq!(
                family(&f, names::DATASTORE_RED_ALARMS).samples[0].value,
                0.0
            );
        }
    }

    mod host {
        use super::*;

        #[test]
        fn emits_everything_for_powered_on_host() {
            let f = Fixture::new(ScrapeOptions::default()).run(
                &[],
                &[on_host()],
                &[],
                &TagIndex::default(),
            );
            assert_eq!(family(&f, names::HOST_POWER_STATE).samples[0].value, 1.0);
            assert_eq!(family(&f, names::HOST_CPU_MAX).samples[0].value, 24000.0);
            assert_eq!(family(&f, names::HOST_NUM_CPU).samples[0].value, 12.0);
            assert_eq!(family(&f, names::HOST_CPU_USAGE).samples[0].value, 500.0);
            assert_eq!(family(&f, names::HOST_MEMORY_MAX).samples[0].value, 2048.0);
            assert_eq!(
                family(&f, names::HOST_MEMORY_USAGE).samples[0].value,
                2048.0
            );
            assert_eq!(
                family(&f, names::HOST_BOOT_TIMESTAMP_SECONDS).samples[0].value,
                1000.0
            );
            assert_eq!(
                family(&f, names::HOST_MAINTENANCE_MODE).samples[0].value,
                0.0
            );
            let info = family(&f, names::HOST_PRODUCT_INFO);
            assert_eq!(info.samples[0].labels[3..], ["7.0", "123"]);
            let hw = family(&f, names::HOST_HARDWARE_INFO);
            assert_eq!(hw.samples[0].labels[3..], ["Dell", "Xeon"]);
            let conn = family(&f, names::HOST_CONNECTION_STATE);
            assert_eq!(conn.samples[0].labels.last().unwrap(), "connected");
        }

        #[test]
        fn powered_off_host_only_emits_state_series() {
            let mut h = on_host();
            h.power_state = Some(PowerState::PoweredOff);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            let mut got: Vec<_> = f.iter().map(|x| x.name.as_str()).collect();
            got.sort_unstable();
            assert_eq!(
                got,
                [
                    names::HOST_CONNECTION_STATE,
                    names::HOST_MAINTENANCE_MODE,
                    names::HOST_POWER_STATE,
                    names::HOST_STANDBY_MODE,
                ]
            );
            assert_eq!(family(&f, names::HOST_POWER_STATE).samples[0].value, 0.0);
        }

        #[test]
        fn standby_in_is_one_and_missing_state_is_unknown() {
            let mut h = on_host();
            h.standby_mode = Some("in".into());
            let f = Fixture::new(ScrapeOptions::default()).run(
                &[],
                &[h.clone()],
                &[],
                &TagIndex::default(),
            );
            assert_eq!(family(&f, names::HOST_STANDBY_MODE).samples[0].value, 1.0);
            h.standby_mode = None;
            h.connection_state = None;
            h.power_state = None;
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            let s = family(&f, names::HOST_STANDBY_MODE);
            assert_eq!(s.samples[0].labels.last().unwrap(), "unknown");
            assert_eq!(s.samples[0].value, 0.0);
            assert_eq!(
                family(&f, names::HOST_CONNECTION_STATE).samples[0]
                    .labels
                    .last()
                    .unwrap(),
                "unknown"
            );
        }

        #[test]
        fn zero_core_count_suppresses_cpu_series_and_missing_info_is_unknown() {
            let mut h = on_host();
            h.num_cpu_cores = Some(0);
            h.product_version = None;
            h.product_build = None;
            h.cpu_model = None;
            h.hardware_model = None;
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            assert!(
                f.iter()
                    .all(|x| x.name != names::HOST_NUM_CPU && x.name != names::HOST_CPU_MAX)
            );
            assert_eq!(
                family(&f, names::HOST_PRODUCT_INFO).samples[0].labels[3..],
                ["unknown", "unknown"]
            );
            assert_eq!(
                family(&f, names::HOST_HARDWARE_INFO).samples[0].labels[3..],
                ["unknown", "unknown"]
            );
        }

        #[test]
        fn sparse_powered_on_host_emits_only_what_is_known() {
            let mut h = Host::new(MoRef::new("host-9"), "bare");
            h.power_state = Some(PowerState::PoweredOn);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            let mut got: Vec<_> = f.iter().map(|x| x.name.as_str()).collect();
            got.sort_unstable();
            assert_eq!(
                got,
                [
                    names::HOST_CONNECTION_STATE,
                    names::HOST_HARDWARE_INFO,
                    names::HOST_POWER_STATE,
                    names::HOST_PRODUCT_INFO,
                    names::HOST_STANDBY_MODE,
                ]
            );
        }

        #[test]
        fn zero_mhz_suppresses_cpu_max_only() {
            let mut h = on_host();
            h.cpu_mhz = Some(0);
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            assert!(f.iter().all(|x| x.name != names::HOST_CPU_MAX));
            assert!(f.iter().any(|x| x.name == names::HOST_NUM_CPU));
        }

        fn sensor(
            name: &str,
            kind: &str,
            status: SensorStatus,
            r: Option<(i64, i32, SensorUnit)>,
        ) -> SensorReading {
            SensorReading {
                name: name.into(),
                kind: kind.into(),
                status,
                reading: r.map(|(value, unit_modifier, unit)| NumericReading {
                    value,
                    unit_modifier,
                    unit,
                }),
            }
        }

        #[test]
        fn sensors_feed_state_and_unit_specific_gauges() {
            let mut h = on_host();
            h.sensors = vec![
                sensor(
                    "Fan 1",
                    "fan",
                    SensorStatus::Green,
                    Some((8217, 0, SensorUnit::Rpm)),
                ),
                sensor(
                    "Temp",
                    "temperature",
                    SensorStatus::Yellow,
                    Some((29, 0, SensorUnit::DegreesC)),
                ),
                sensor(
                    "V",
                    "voltage",
                    SensorStatus::Green,
                    Some((2, 3, SensorUnit::Volts)),
                ),
                sensor(
                    "I",
                    "power",
                    SensorStatus::Green,
                    Some((2, -1, SensorUnit::Amps)),
                ),
                sensor(
                    "W",
                    "power",
                    SensorStatus::Green,
                    Some((70, 0, SensorUnit::Watts)),
                ),
                sensor(
                    "PSU",
                    "power",
                    SensorStatus::Red,
                    Some((1, 5, SensorUnit::RedundancyDiscrete)),
                ),
                sensor(
                    "Odd",
                    "other",
                    SensorStatus::Unknown,
                    Some((1, 0, SensorUnit::Other)),
                ),
                sensor("CPU1", "n/a", SensorStatus::Green, None),
            ];
            let f =
                Fixture::new(ScrapeOptions::default()).run(&[], &[h], &[], &TagIndex::default());
            let state = family(&f, names::HOST_SENSOR_STATE);
            assert_eq!(state.samples.len(), 8);
            assert_eq!(state.samples[1].labels[3..], ["Temp", "temperature"]);
            assert_eq!(state.samples[1].value, 1.0);
            assert_eq!(state.samples[5].value, 0.0);
            assert_eq!(state.samples[6].value, 3.0);
            assert_eq!(family(&f, names::HOST_SENSOR_FAN).samples[0].value, 8217.0);
            assert_eq!(
                family(&f, names::HOST_SENSOR_TEMPERATURE).samples[0].value,
                29.0
            );
            assert_eq!(
                family(&f, names::HOST_SENSOR_POWER_VOLTAGE).samples[0].value,
                2000.0
            );
            assert_eq!(
                family(&f, names::HOST_SENSOR_POWER_CURRENT).samples[0].value,
                0.2
            );
            assert_eq!(
                family(&f, names::HOST_SENSOR_POWER_WATT).samples[0].value,
                70.0
            );
            assert_eq!(
                family(&f, names::HOST_SENSOR_REDUNDANCY).samples[0].value,
                1.0
            );
        }

        #[test]
        fn alarms_are_emitted_even_when_powered_off() {
            let o = ScrapeOptions {
                fetch_alarms: true,
                ..ScrapeOptions::default()
            };
            let mut h = on_host();
            h.power_state = Some(PowerState::PoweredOff);
            h.alarms = Some(vec![TriggeredAlarm {
                name: "X".into(),
                status: AlarmStatus::Red,
            }]);
            let f = Fixture::new(o).run(&[], &[h], &[], &TagIndex::default());
            assert_eq!(family(&f, names::HOST_RED_ALARMS).samples[0].value, 1.0);
        }
    }

    mod propagation {
        use super::*;

        fn rich_vm() -> Vm {
            let mut vm = running_vm();
            vm.guest_disks = vec![GuestDisk {
                path: "/".into(),
                free_bytes: 1,
                capacity_bytes: 2,
            }];
            vm.tools_status = Some("running".into());
            vm.tools_version = Some("1".into());
            vm.tools_version_status = Some("current".into());
            vm.snapshots = Some(vec![SnapshotNode {
                name: "s".into(),
                created_epoch_secs: 1.0,
                children: vec![],
            }]);
            vm.alarms = Some(vec![]);
            vm
        }

        fn rich_host() -> Host {
            let mut h = on_host();
            h.alarms = Some(vec![]);
            let units = [
                SensorUnit::Rpm,
                SensorUnit::DegreesC,
                SensorUnit::Volts,
                SensorUnit::Amps,
                SensorUnit::Watts,
                SensorUnit::RedundancyDiscrete,
            ];
            h.sensors = units
                .into_iter()
                .map(|unit| SensorReading {
                    name: "s".into(),
                    kind: "k".into(),
                    status: SensorStatus::Green,
                    reading: Some(NumericReading {
                        value: 1,
                        unit_modifier: 0,
                        unit,
                    }),
                })
                .collect();
            h
        }

        fn rich_ds() -> Datastore {
            let mut d = Datastore::new(MoRef::new("datastore-1"), "ds");
            d.accessible = Some(true);
            d.alarms = Some(vec![]);
            d
        }

        #[test]
        fn a_failing_push_is_returned_for_every_emitted_family() {
            let o = ScrapeOptions {
                fetch_alarms: true,
                ..ScrapeOptions::default()
            };
            let (vm, host, ds) = (rich_vm(), rich_host(), rich_ds());
            let schemas = Schemas::new(
                &o,
                std::slice::from_ref(&vm),
                std::slice::from_ref(&host),
                std::slice::from_ref(&ds),
            );
            let tags = TagIndex::default();
            let full = Catalog::standard();

            let emitted: Vec<String> = Fixture::new(o)
                .run(
                    std::slice::from_ref(&vm),
                    std::slice::from_ref(&host),
                    std::slice::from_ref(&ds),
                    &tags,
                )
                .into_iter()
                .map(|f| f.name)
                .collect();
            assert!(emitted.len() > 40, "fixture too poor: {}", emitted.len());

            for name in &emitted {
                let catalog = full.without(name);
                let mut reg = Registry::new(&catalog, &o, &schemas);
                let p = Projector::new(&schemas, &o);
                let results = [
                    p.vm(&mut reg, &vm, &tags),
                    p.host(&mut reg, &host, &tags),
                    p.datastore(&mut reg, &ds, &tags),
                ];
                assert!(
                    results.contains(&Err(SchemaError::UnknownMetric(name.clone()))),
                    "{name} failure was swallowed"
                );
            }
        }
    }

    mod perf {
        use super::*;

        #[test]
        fn maps_samples_to_prefixed_families_with_entity_labels() {
            let o = ScrapeOptions::default();
            let schemas = Schemas::new(&o, &[], &[], &[]);
            let mut reg = Registry::new(&Catalog::standard(), &o, &schemas);
            let labels = HashMap::from([(MoRef::new("vm-1"), vec!["a".to_owned(); 5])]);
            let samples = vec![
                PerfSample {
                    entity: MoRef::new("vm-1"),
                    counter: PerfCounter::parse("cpu.demand.average").unwrap(),
                    value: 618.0,
                },
                PerfSample {
                    entity: MoRef::new("vm-gone"),
                    counter: PerfCounter::parse("cpu.demand.average").unwrap(),
                    value: 1.0,
                },
            ];
            Projector::perf(&mut reg, PerfEntityKind::Vm, &labels, &samples).unwrap();
            let f = reg.into_families();
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].name, "vmware_vm_cpu_demand_average");
            assert_eq!(f[0].samples.len(), 1);
            assert_eq!(f[0].samples[0].value, 618.0);
        }

        #[test]
        fn unknown_counter_is_a_schema_error() {
            let o = ScrapeOptions::default();
            let schemas = Schemas::new(&o, &[], &[], &[]);
            let mut reg = Registry::new(&Catalog::standard(), &o, &schemas);
            let labels = HashMap::from([(MoRef::new("h"), vec!["a".to_owned(); 3])]);
            let samples = vec![PerfSample {
                entity: MoRef::new("h"),
                counter: PerfCounter::parse("x.y.z").unwrap(),
                value: 1.0,
            }];
            let err = Projector::perf(&mut reg, PerfEntityKind::Host, &labels, &samples);
            assert_eq!(
                err,
                Err(SchemaError::UnknownMetric("vmware_host_x_y_z".into()))
            );
        }
    }
}
