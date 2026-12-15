//! Typed mapping from property-collector objects to domain read models.

use std::collections::{BTreeMap, HashMap};

use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use vmware_exporter_domain::{
    alarm::{AlarmStatus, TriggeredAlarm},
    model::{Datastore, GuestDisk, Host, Placement, Vm},
    moref::MoRef,
    ports::InventoryRequest,
    power::PowerState,
    sensor::{NumericReading, SensorReading, SensorStatus, SensorUnit},
    snapshot::SnapshotNode,
};

use super::{objects::ObjectContent, xml::Node};

pub const VM_CORE: &[&str] = &[
    "runtime.powerState",
    "runtime.bootTime",
    "summary.config.numCpu",
    "summary.config.memorySizeMB",
    "runtime.maxCpuUsage",
    "summary.config.template",
];
pub const VM_GUEST: &[&str] = &[
    "guest.disk",
    "guest.toolsStatus",
    "guest.toolsVersion",
    "guest.toolsVersionStatus2",
];
pub const HOST_PATHS: &[&str] = &[
    "name",
    "parent",
    "summary.config.name",
    "summary.hardware.numCpuCores",
    "summary.hardware.cpuMhz",
    "summary.hardware.memorySize",
    "summary.config.product.version",
    "summary.config.product.build",
    "runtime.powerState",
    "runtime.standbyMode",
    "runtime.bootTime",
    "runtime.connectionState",
    "runtime.inMaintenanceMode",
    "summary.quickStats.overallCpuUsage",
    "summary.quickStats.overallMemoryUsage",
    "summary.hardware.cpuModel",
    "summary.hardware.model",
    "runtime.healthSystemRuntime.systemHealthInfo.numericSensorInfo",
    "runtime.healthSystemRuntime.hardwareStatusInfo.cpuStatusInfo",
    "runtime.healthSystemRuntime.hardwareStatusInfo.memoryStatusInfo",
];
pub const DATASTORE_PATHS: &[&str] = &[
    "name",
    "parent",
    "summary.capacity",
    "summary.freeSpace",
    "summary.uncommitted",
    "summary.maintenanceMode",
    "summary.type",
    "summary.accessible",
    "host",
    "vm",
];

const ALARM_PATH: &str = "triggeredAlarmState";

/// Property paths to request for VMs.
pub fn vm_paths(request: &InventoryRequest) -> Vec<&'static str> {
    let mut paths = vec![
        "name",
        "runtime.host",
        "parent",
        "summary.config.vmPathName",
    ];
    if request.vm.core {
        paths.extend(VM_CORE);
    }
    if request.vm.guest {
        paths.extend(VM_GUEST);
    }
    if request.vm.snapshots {
        paths.push("snapshot");
    }
    if request.custom_attributes {
        paths.push("summary.customValue");
    }
    if request.alarms {
        paths.push(ALARM_PATH);
    }
    paths
}

pub fn host_paths(request: &InventoryRequest) -> Vec<&'static str> {
    let mut paths = HOST_PATHS.to_vec();
    if request.custom_attributes {
        paths.push("summary.customValue");
    }
    if request.alarms {
        paths.push(ALARM_PATH);
    }
    paths
}

pub fn datastore_paths(request: &InventoryRequest) -> Vec<&'static str> {
    let mut paths = DATASTORE_PATHS.to_vec();
    if request.custom_attributes {
        paths.push("customValue");
    }
    if request.alarms {
        paths.push(ALARM_PATH);
    }
    paths
}

/// ISO-8601 timestamp to seconds since the Unix epoch.
pub fn parse_time(raw: &str) -> Option<f64> {
    let t = OffsetDateTime::parse(raw.trim(), &Rfc3339).ok()?;
    Some(t.unix_timestamp_nanos() as f64 / 1e9)
}

fn time_prop(o: &ObjectContent, name: &str) -> Option<f64> {
    o.val(name).and_then(|v| parse_time(&v.text))
}

/// Datastore name from a `[datastore] folder/vm.vmx` path.
fn datastore_of(path: &str) -> Option<String> {
    let rest = path.strip_prefix('[')?;
    Some(rest[..rest.find(']')?].to_owned())
}

/// Lookup tables resolved before mapping.
#[derive(Debug, Clone, Default)]
pub struct Lookups {
    /// Custom field key to name, for the object kind being mapped.
    pub custom_fields: HashMap<String, String>,
    /// Alarm moid to the label used in metrics.
    pub alarm_names: HashMap<String, String>,
    /// Host moid to the placement names used by VM labels.
    pub placements: HashMap<MoRef, Placement>,
}

/// Alarm morefs referenced by an object's `triggeredAlarmState`.
pub fn alarm_ids(o: &ObjectContent) -> Vec<String> {
    o.items(ALARM_PATH)
        .iter()
        .filter_map(|s| s.child_text("alarm").map(str::to_owned))
        .collect()
}

/// Label for an alarm: the second segment of `systemName` (`alarm.HostConnectionStateAlarm`), else the
/// display name, else the moid.
pub fn alarm_label(system_name: Option<&str>, name: Option<&str>, id: &str) -> String {
    system_name
        .and_then(|s| s.split('.').nth(1))
        .filter(|s| !s.is_empty())
        .or(name.filter(|n| !n.is_empty()))
        .unwrap_or(id)
        .to_owned()
}

fn alarms(o: &ObjectContent, lookups: &Lookups) -> Option<Vec<TriggeredAlarm>> {
    o.val(ALARM_PATH)?;
    Some(
        o.items(ALARM_PATH)
            .iter()
            .filter_map(|state| {
                let id = state.child_text("alarm")?;
                Some(TriggeredAlarm {
                    name: lookups
                        .alarm_names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| id.to_owned()),
                    status: AlarmStatus::from_vim(
                        state.child_text("overallStatus").unwrap_or_default(),
                    ),
                })
            })
            .collect(),
    )
}

fn custom_values(o: &ObjectContent, path: &str, lookups: &Lookups) -> BTreeMap<String, String> {
    o.items(path)
        .iter()
        .filter_map(|v| {
            let name = lookups.custom_fields.get(v.child_text("key")?)?;
            Some((
                name.clone(),
                v.child_text("value").unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

fn snapshot_tree(nodes: &Node) -> Vec<SnapshotNode> {
    nodes
        .children
        .iter()
        .map(|n| SnapshotNode {
            name: n.child_text("name").unwrap_or_default().to_owned(),
            created_epoch_secs: n
                .child_text("createTime")
                .and_then(parse_time)
                .unwrap_or(0.0),
            children: snapshot_tree_children(n),
        })
        .collect()
}

fn snapshot_tree_children(n: &Node) -> Vec<SnapshotNode> {
    let list = Node {
        children: n.children_named("childSnapshotList").cloned().collect(),
        ..Node::default()
    };
    snapshot_tree(&list)
}

fn power(o: &ObjectContent) -> Option<PowerState> {
    o.string("runtime.powerState")
        .map(|s| PowerState::from_vim(&s))
}

/// Maps a VM object. `request` decides which optional groups are populated.
pub fn vm(id: &MoRef, o: &ObjectContent, request: &InventoryRequest, lookups: &Lookups) -> Vm {
    let mut vm = Vm::new(id.clone(), o.string("name").unwrap_or_default());
    vm.host = o.moref("runtime.host").map(|(_, h)| h);
    vm.placement = vm
        .host
        .as_ref()
        .and_then(|h| lookups.placements.get(h))
        .cloned();
    vm.datastore = o
        .string("summary.config.vmPathName")
        .and_then(|p| datastore_of(&p));
    if request.vm.core {
        vm.power_state = power(o);
        vm.boot_time = time_prop(o, "runtime.bootTime");
        vm.num_cpu = o
            .uint("summary.config.numCpu")
            .and_then(|n| u32::try_from(n).ok());
        vm.memory_mb = o.uint("summary.config.memorySizeMB");
        vm.max_cpu_mhz = o.uint("runtime.maxCpuUsage");
        vm.template = o.boolean("summary.config.template");
    }
    if request.vm.guest {
        vm.guest_disks = o
            .items("guest.disk")
            .iter()
            .map(|d| GuestDisk {
                path: d.child_text("diskPath").unwrap_or_default().to_owned(),
                free_bytes: d
                    .child_text("freeSpace")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                capacity_bytes: d
                    .child_text("capacity")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            })
            .collect();
        vm.tools_status = o.string("guest.toolsStatus");
        vm.tools_version = o.string("guest.toolsVersion");
        vm.tools_version_status = o.string("guest.toolsVersionStatus2");
    }
    if request.vm.snapshots {
        vm.snapshots = o.val("snapshot").map(|s| {
            let roots = Node {
                children: s.children_named("rootSnapshotList").cloned().collect(),
                ..Node::default()
            };
            snapshot_tree(&roots)
        });
    }
    if request.custom_attributes {
        vm.custom = custom_values(o, "summary.customValue", lookups);
    }
    if request.alarms {
        vm.alarms = alarms(o, lookups);
    }
    vm
}

fn sensors(o: &ObjectContent) -> Vec<SensorReading> {
    let numeric = o
        .items("runtime.healthSystemRuntime.systemHealthInfo.numericSensorInfo")
        .iter()
        .map(|s| SensorReading {
            name: s.child_text("name").unwrap_or_default().to_owned(),
            kind: s.child_text("sensorType").unwrap_or_default().to_owned(),
            status: SensorStatus::from_key(
                s.path(&["healthState", "key"]).map_or("", Node::trimmed),
            ),
            reading: s
                .child_text("currentReading")
                .and_then(|v| v.parse().ok())
                .map(|value| NumericReading {
                    value,
                    unit_modifier: s
                        .child_text("unitModifier")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                    unit: SensorUnit::from_base_units(
                        s.child_text("baseUnits").unwrap_or_default(),
                    ),
                }),
        });
    let hardware = [
        "runtime.healthSystemRuntime.hardwareStatusInfo.cpuStatusInfo",
        "runtime.healthSystemRuntime.hardwareStatusInfo.memoryStatusInfo",
    ]
    .into_iter()
    .flat_map(|p| o.items(p))
    .map(|s| SensorReading {
        name: s.child_text("name").unwrap_or_default().to_owned(),
        kind: "n/a".to_owned(),
        status: SensorStatus::from_key(s.path(&["status", "key"]).map_or("", Node::trimmed)),
        reading: None,
    });
    numeric.chain(hardware).collect()
}

/// Maps a host. `location` gives datacenter and cluster names.
pub fn host(
    id: &MoRef,
    o: &ObjectContent,
    request: &InventoryRequest,
    lookups: &Lookups,
    datacenter: String,
    cluster: String,
) -> Host {
    let name = o
        .string("summary.config.name")
        .or_else(|| o.string("name"))
        .unwrap_or_default();
    let mut h = Host::new(id.clone(), name.trim_end_matches('.'));
    h.dc_name = datacenter;
    h.cluster_name = cluster;
    h.power_state = power(o);
    h.standby_mode = o.string("runtime.standbyMode");
    h.connection_state = o.string("runtime.connectionState");
    h.in_maintenance = o.boolean("runtime.inMaintenanceMode");
    h.boot_time = time_prop(o, "runtime.bootTime");
    h.cpu_usage_mhz = o.uint("summary.quickStats.overallCpuUsage");
    h.num_cpu_cores = o
        .uint("summary.hardware.numCpuCores")
        .and_then(|n| u32::try_from(n).ok());
    h.cpu_mhz = o
        .uint("summary.hardware.cpuMhz")
        .and_then(|n| u32::try_from(n).ok());
    h.memory_size_bytes = o.uint("summary.hardware.memorySize");
    h.memory_usage_mb = o.uint("summary.quickStats.overallMemoryUsage");
    h.product_version = o.string("summary.config.product.version");
    h.product_build = o.string("summary.config.product.build");
    h.cpu_model = o.string("summary.hardware.cpuModel");
    h.hardware_model = o.string("summary.hardware.model");
    h.sensors = sensors(o);
    if request.custom_attributes {
        h.custom = custom_values(o, "summary.customValue", lookups);
    }
    if request.alarms {
        h.alarms = alarms(o, lookups);
    }
    h
}

pub fn datastore(
    id: &MoRef,
    o: &ObjectContent,
    request: &InventoryRequest,
    lookups: &Lookups,
    datacenter: String,
    ds_cluster: String,
) -> Datastore {
    let mut d = Datastore::new(id.clone(), o.string("name").unwrap_or_default());
    d.dc_name = datacenter;
    d.ds_cluster = ds_cluster;
    d.capacity_bytes = o.uint("summary.capacity");
    d.free_bytes = o.uint("summary.freeSpace");
    d.uncommitted_bytes = o.uint("summary.uncommitted");
    d.maintenance_mode = o.string("summary.maintenanceMode");
    d.ds_type = o.string("summary.type");
    d.accessible = o.boolean("summary.accessible");
    d.host_count = o.items("host").len();
    d.vm_count = o.items("vm").len();
    if request.custom_attributes {
        d.custom = custom_values(o, "customValue", lookups);
    }
    if request.alarms {
        d.alarms = alarms(o, lookups);
    }
    d
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use vmware_exporter_domain::ports::VmFacets;

    use super::*;
    use crate::vim::{objects::ObjectSet, soap::parse_response};

    const ALL: InventoryRequest = InventoryRequest {
        vm: VmFacets {
            core: true,
            guest: true,
            snapshots: true,
        },
        custom_attributes: true,
        alarms: true,
    };

    fn set_from(xml: &str) -> ObjectSet {
        let mut set = ObjectSet::default();
        set.absorb(&parse_response(xml).unwrap());
        set
    }

    /// Builds a `RetrievePropertiesEx` response for one object from raw `val` markup.
    fn one(kind: &str, id: &str, props: &[(&str, &str)]) -> (MoRef, ObjectSet) {
        let sets = props.iter().fold(String::new(), |mut acc, (n, v)| {
            let _ = write!(acc, "<propSet><name>{n}</name>{v}</propSet>");
            acc
        });
        let xml = format!(
            r#"<R><returnval><objects><obj type="{kind}">{id}</obj>{sets}</objects></returnval></R>"#
        );
        let mut set = ObjectSet::default();
        set.absorb(&Node::parse(&xml).unwrap());
        (MoRef::new(id), set)
    }

    #[test]
    fn requests_only_needed_vm_paths() {
        let core_only = InventoryRequest {
            vm: VmFacets {
                core: true,
                guest: false,
                snapshots: false,
            },
            custom_attributes: false,
            alarms: false,
        };
        let p = vm_paths(&core_only);
        assert!(p.contains(&"runtime.powerState") && !p.contains(&"guest.disk"));
        assert!(!p.contains(&"snapshot") && !p.contains(&"triggeredAlarmState"));
        let all = vm_paths(&ALL);
        assert!(all.contains(&"guest.toolsVersionStatus2") && all.contains(&"snapshot"));
        assert!(all.contains(&"summary.customValue") && all.contains(&"triggeredAlarmState"));
        assert!(host_paths(&ALL).contains(&"summary.customValue"));
        assert!(!host_paths(&core_only).contains(&"triggeredAlarmState"));
        assert!(datastore_paths(&ALL).contains(&"customValue"));
        assert!(!datastore_paths(&core_only).contains(&"customValue"));
    }

    #[test]
    fn parses_rfc3339_with_fraction_and_offset() {
        assert_eq!(parse_time("1970-01-01T00:01:00Z"), Some(60.0));
        assert_eq!(parse_time("1970-01-01T01:00:00+01:00"), Some(0.0));
        assert_eq!(parse_time("1970-01-01T00:00:01.5Z"), Some(1.5));
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn extracts_datastore_name_from_vm_path() {
        assert_eq!(
            datastore_of("[LocalDS_0] a/b.vmx").as_deref(),
            Some("LocalDS_0")
        );
        assert_eq!(datastore_of("a/b.vmx"), None);
        assert_eq!(datastore_of("[broken a/b.vmx"), None);
    }

    #[test]
    fn labels_alarms_by_system_name_then_name_then_id() {
        assert_eq!(
            alarm_label(
                Some("alarm.HostConnectionStateAlarm"),
                Some("Host connection"),
                "alarm-1"
            ),
            "HostConnectionStateAlarm"
        );
        assert_eq!(
            alarm_label(Some("custom"), Some("My alarm"), "alarm-1"),
            "My alarm"
        );
        assert_eq!(alarm_label(None, Some("My alarm"), "alarm-1"), "My alarm");
        assert_eq!(alarm_label(Some("alarm."), Some(""), "alarm-9"), "alarm-9");
    }

    #[test]
    fn maps_recorded_vm_with_placement() {
        let set = set_from(include_str!("../../tests/fixtures/vms_page1.xml"));
        let (id, o) = set.iter().next().unwrap();
        let mut lookups = Lookups::default();
        lookups.placements.insert(
            MoRef::new("host-21"),
            Placement {
                host_name: "esx".into(),
                dc_name: "DC0".into(),
                cluster_name: String::new(),
            },
        );
        let v = vm(id, o, &ALL, &lookups);
        assert_eq!(v.name, "DC0_H0_VM0");
        assert_eq!(v.datastore.as_deref(), Some("LocalDS_0"));
        assert_eq!(v.host, Some(MoRef::new("host-21")));
        assert_eq!(
            v.placement.as_ref().map(|p| p.host_name.as_str()),
            Some("esx")
        );
        assert_eq!(v.power_state, Some(PowerState::PoweredOn));
        assert_eq!(
            (v.num_cpu, v.memory_mb, v.template),
            (Some(1), Some(32), Some(false))
        );
        assert!(v.guest_disks.is_empty());
        assert_eq!(v.tools_status.as_deref(), Some("toolsNotInstalled"));
        assert_eq!(v.snapshots, None);
        assert_eq!(v.alarms, Some(vec![]));
        assert!(v.custom.is_empty());
    }

    #[test]
    fn vm_core_off_leaves_core_fields_unset() {
        let set = set_from(include_str!("../../tests/fixtures/vms_page1.xml"));
        let (id, o) = set.iter().next().unwrap();
        let req = InventoryRequest {
            vm: VmFacets {
                core: false,
                guest: false,
                snapshots: false,
            },
            custom_attributes: false,
            alarms: false,
        };
        let v = vm(id, o, &req, &Lookups::default());
        assert_eq!((v.power_state, v.num_cpu, v.memory_mb), (None, None, None));
        assert!(v.tools_status.is_none() && v.alarms.is_none() && v.placement.is_none());
    }

    #[test]
    fn maps_guest_disks_snapshots_custom_values_and_alarms() {
        let (id, set) = one(
            "VirtualMachine",
            "vm-1",
            &[
                ("name", "<val>web</val>"),
                ("runtime.host", r#"<val type="HostSystem">host-1</val>"#),
                ("runtime.bootTime", "<val>1970-01-01T00:02:00Z</val>"),
                (
                    "guest.disk",
                    "<val><GuestDiskInfo><diskPath>/</diskPath><capacity>100</capacity><freeSpace>40</freeSpace></GuestDiskInfo></val>",
                ),
                (
                    "snapshot",
                    concat!(
                        "<val><currentSnapshot type=\"VirtualMachineSnapshot\">snapshot-2</currentSnapshot>",
                        "<rootSnapshotList><snapshot type=\"VirtualMachineSnapshot\">snapshot-1</snapshot><name>base</name>",
                        "<createTime>1970-01-01T00:02:00Z</createTime>",
                        "<childSnapshotList><snapshot type=\"VirtualMachineSnapshot\">snapshot-2</snapshot><name>child</name>",
                        "<createTime>1970-01-01T00:01:00Z</createTime></childSnapshotList></rootSnapshotList></val>"
                    ),
                ),
                (
                    "summary.customValue",
                    "<val><CustomFieldStringValue><key>101</key><value>ops</value></CustomFieldStringValue><CustomFieldStringValue><key>999</key><value>x</value></CustomFieldStringValue></val>",
                ),
                (
                    "triggeredAlarmState",
                    "<val><AlarmState><alarm type=\"Alarm\">alarm-7</alarm><overallStatus>red</overallStatus></AlarmState><AlarmState><overallStatus>red</overallStatus></AlarmState></val>",
                ),
            ],
        );
        let o = set.get(&id).unwrap();
        assert_eq!(alarm_ids(o), ["alarm-7"]);
        let mut lookups = Lookups::default();
        lookups.custom_fields.insert("101".into(), "owner".into());
        lookups
            .alarm_names
            .insert("alarm-7".into(), "VmCpuUsage".into());
        let v = vm(&id, o, &ALL, &lookups);
        assert_eq!(v.boot_time, Some(120.0));
        assert_eq!(
            v.guest_disks,
            [GuestDisk {
                path: "/".into(),
                free_bytes: 40,
                capacity_bytes: 100
            }]
        );
        let snaps = v.snapshots.unwrap();
        assert_eq!(
            (snaps[0].name.as_str(), snaps[0].created_epoch_secs),
            ("base", 120.0)
        );
        assert_eq!(snaps[0].children[0].name, "child");
        assert_eq!(v.custom.get("owner").map(String::as_str), Some("ops"));
        assert_eq!(v.custom.len(), 1);
        let alarms = v.alarms.unwrap();
        assert_eq!(
            alarms,
            [TriggeredAlarm {
                name: "VmCpuUsage".into(),
                status: AlarmStatus::Red
            }]
        );
    }

    #[test]
    fn unresolved_alarm_falls_back_to_moid() {
        let (id, set) = one(
            "Datastore",
            "datastore-1",
            &[
                ("name", "<val>ds</val>"),
                (
                    "triggeredAlarmState",
                    "<val><AlarmState><alarm type=\"Alarm\">alarm-3</alarm><overallStatus>yellow</overallStatus></AlarmState></val>",
                ),
            ],
        );
        let d = datastore(
            &id,
            set.get(&id).unwrap(),
            &ALL,
            &Lookups::default(),
            "dc".into(),
            String::new(),
        );
        assert_eq!(d.alarms.unwrap()[0].name, "alarm-3");
    }

    #[test]
    fn maps_recorded_host_with_hardware_sensors() {
        let set = set_from(include_str!("../../tests/fixtures/hosts.xml"));
        let (id, o) = set.iter().next().unwrap();
        let h = host(
            id,
            o,
            &ALL,
            &Lookups::default(),
            "DC0".into(),
            "DC0_C0".into(),
        );
        assert_eq!(
            (h.dc_name.as_str(), h.cluster_name.as_str()),
            ("DC0", "DC0_C0")
        );
        assert_eq!(h.power_state, Some(PowerState::PoweredOn));
        assert!(h.num_cpu_cores.is_some() && h.memory_size_bytes.is_some());
        assert!(!h.sensors.is_empty());
        let hw: Vec<_> = h.sensors.iter().filter(|s| s.kind == "n/a").collect();
        assert!(
            hw.iter()
                .all(|s| s.reading.is_none() && s.status == SensorStatus::Green)
        );
        let numeric = h.sensors.iter().find(|s| s.kind == "Processors").unwrap();
        assert_eq!(numeric.reading.map(|r| r.unit), Some(SensorUnit::Other));
        assert_eq!(h.alarms, Some(vec![]));
    }

    #[test]
    fn maps_numeric_sensor_units_and_strips_trailing_dot() {
        let (id, set) = one(
            "HostSystem",
            "host-1",
            &[
                ("name", "<val>fallback</val>"),
                ("summary.config.name", "<val>esx1.example.com.</val>"),
                (
                    "runtime.healthSystemRuntime.systemHealthInfo.numericSensorInfo",
                    concat!(
                        "<val><HostNumericSensorInfo><name>Fan 1</name><healthState><key>green</key></healthState>",
                        "<currentReading>8217</currentReading><unitModifier>0</unitModifier><baseUnits>RPM</baseUnits>",
                        "<sensorType>fan</sensorType></HostNumericSensorInfo>",
                        "<HostNumericSensorInfo><name>Amps</name><healthState><key>yellow</key></healthState>",
                        "<currentReading>2</currentReading><unitModifier>-1</unitModifier><baseUnits>Amps</baseUnits>",
                        "<sensorType>power</sensorType></HostNumericSensorInfo>",
                        "<HostNumericSensorInfo><name>Broken</name><healthState><key>red</key></healthState>",
                        "<currentReading>x</currentReading></HostNumericSensorInfo></val>"
                    ),
                ),
            ],
        );
        let h = host(
            &id,
            set.get(&id).unwrap(),
            &ALL,
            &Lookups::default(),
            String::new(),
            String::new(),
        );
        assert_eq!(h.name, "esx1.example.com");
        assert_eq!(h.sensors.len(), 3);
        assert_eq!(
            h.sensors[0].reading.unwrap().gauge_value().to_bits(),
            8217f64.to_bits()
        );
        assert_eq!(
            h.sensors[1].reading.unwrap().gauge_value().to_bits(),
            0.2f64.to_bits()
        );
        assert_eq!(h.sensors[1].status, SensorStatus::Yellow);
        assert!(h.sensors[2].reading.is_none());
        assert_eq!(h.sensors[2].status, SensorStatus::Red);
    }

    #[test]
    fn host_name_falls_back_to_name_property() {
        let (id, set) = one("HostSystem", "host-2", &[("name", "<val>esx2</val>")]);
        let h = host(
            &id,
            set.get(&id).unwrap(),
            &ALL,
            &Lookups::default(),
            String::new(),
            String::new(),
        );
        assert_eq!(h.name, "esx2");
        assert_eq!(h.alarms, None);
    }

    #[test]
    fn maps_recorded_datastore() {
        let set = set_from(include_str!("../../tests/fixtures/datastores.xml"));
        let (id, o) = set.iter().next().unwrap();
        let d = datastore(id, o, &ALL, &Lookups::default(), "DC0".into(), "pod".into());
        assert_eq!(d.name, "LocalDS_0");
        assert_eq!((d.dc_name.as_str(), d.ds_cluster.as_str()), ("DC0", "pod"));
        assert!(d.capacity_bytes.is_some() && d.free_bytes.is_some());
        assert_eq!(d.ds_type.as_deref(), Some("OTHER"));
        assert_eq!(d.accessible, Some(true));
        assert!(d.host_count >= 1);
    }
}
