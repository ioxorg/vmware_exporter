//! Read models of the vSphere inventory. Adapters resolve placement (host, datacenter, cluster) so the
//! domain only composes labels and metrics.

use std::collections::BTreeMap;

use crate::{
    alarm::TriggeredAlarm, label::NOT_AVAILABLE, moref::MoRef, power::PowerState,
    sensor::SensorReading, snapshot::SnapshotNode,
};

/// Where a VM runs, already resolved to names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placement {
    pub host_name: String,
    pub dc_name: String,
    pub cluster_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestDisk {
    pub path: String,
    pub free_bytes: i64,
    pub capacity_bytes: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vm {
    pub id: MoRef,
    pub name: String,
    /// `runtime.host`; VMs without it (cloning) are not exported.
    pub host: Option<MoRef>,
    /// Datastore name taken from the `[ds]` prefix of `summary.config.vmPathName`.
    pub datastore: Option<String>,
    pub placement: Option<Placement>,
    pub power_state: Option<PowerState>,
    pub boot_time: Option<f64>,
    pub num_cpu: Option<u32>,
    pub memory_mb: Option<u64>,
    pub max_cpu_mhz: Option<u64>,
    pub template: Option<bool>,
    pub guest_disks: Vec<GuestDisk>,
    pub tools_status: Option<String>,
    pub tools_version: Option<String>,
    pub tools_version_status: Option<String>,
    /// `None` when the VM has no snapshot property at all.
    pub snapshots: Option<Vec<SnapshotNode>>,
    /// `None` when alarms were not requested.
    pub alarms: Option<Vec<TriggeredAlarm>>,
    pub custom: BTreeMap<String, String>,
}

impl Vm {
    pub fn new(id: MoRef, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            host: None,
            datastore: None,
            placement: None,
            power_state: None,
            boot_time: None,
            num_cpu: None,
            memory_mb: None,
            max_cpu_mhz: None,
            template: None,
            guest_disks: Vec::new(),
            tools_status: None,
            tools_version: None,
            tools_version_status: None,
            snapshots: None,
            alarms: None,
            custom: BTreeMap::new(),
        }
    }

    /// `vm_name, ds_name, host_name, dc_name, cluster_name`; unknown parts are `n/a`.
    pub fn base_labels(&self) -> Vec<String> {
        let na = || NOT_AVAILABLE.to_owned();
        let (host, dc, cluster) = self.placement.as_ref().map_or_else(
            || (na(), na(), na()),
            |p| {
                (
                    p.host_name.clone(),
                    p.dc_name.clone(),
                    p.cluster_name.clone(),
                )
            },
        );
        vec![
            self.name.clone(),
            self.datastore.clone().unwrap_or_else(na),
            host,
            dc,
            cluster,
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub id: MoRef,
    /// `summary.config.name` without a trailing dot.
    pub name: String,
    pub dc_name: String,
    /// Empty for standalone compute resources.
    pub cluster_name: String,
    pub power_state: Option<PowerState>,
    pub standby_mode: Option<String>,
    pub connection_state: Option<String>,
    pub in_maintenance: Option<bool>,
    pub boot_time: Option<f64>,
    pub cpu_usage_mhz: Option<u64>,
    pub num_cpu_cores: Option<u32>,
    pub cpu_mhz: Option<u32>,
    pub memory_size_bytes: Option<u64>,
    pub memory_usage_mb: Option<u64>,
    pub product_version: Option<String>,
    pub product_build: Option<String>,
    pub cpu_model: Option<String>,
    pub hardware_model: Option<String>,
    pub sensors: Vec<SensorReading>,
    pub alarms: Option<Vec<TriggeredAlarm>>,
    pub custom: BTreeMap<String, String>,
}

impl Host {
    pub fn new(id: MoRef, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            dc_name: String::new(),
            cluster_name: String::new(),
            power_state: None,
            standby_mode: None,
            connection_state: None,
            in_maintenance: None,
            boot_time: None,
            cpu_usage_mhz: None,
            num_cpu_cores: None,
            cpu_mhz: None,
            memory_size_bytes: None,
            memory_usage_mb: None,
            product_version: None,
            product_build: None,
            cpu_model: None,
            hardware_model: None,
            sensors: Vec::new(),
            alarms: None,
            custom: BTreeMap::new(),
        }
    }

    /// `host_name, dc_name, cluster_name`.
    pub fn base_labels(&self) -> Vec<String> {
        vec![
            self.name.clone(),
            self.dc_name.clone(),
            self.cluster_name.clone(),
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Datastore {
    pub id: MoRef,
    pub name: String,
    pub dc_name: String,
    /// Enclosing datastore cluster (`StoragePod`), empty when none.
    pub ds_cluster: String,
    pub capacity_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub uncommitted_bytes: Option<u64>,
    pub maintenance_mode: Option<String>,
    pub ds_type: Option<String>,
    pub accessible: Option<bool>,
    pub host_count: usize,
    pub vm_count: usize,
    pub alarms: Option<Vec<TriggeredAlarm>>,
    pub custom: BTreeMap<String, String>,
}

impl Datastore {
    pub fn new(id: MoRef, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            dc_name: String::new(),
            ds_cluster: String::new(),
            capacity_bytes: None,
            free_bytes: None,
            uncommitted_bytes: None,
            maintenance_mode: None,
            ds_type: None,
            accessible: None,
            host_count: 0,
            vm_count: 0,
            alarms: None,
            custom: BTreeMap::new(),
        }
    }

    /// `ds_name, dc_name, ds_cluster`.
    pub fn base_labels(&self) -> Vec<String> {
        vec![
            self.name.clone(),
            self.dc_name.clone(),
            self.ds_cluster.clone(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_without_placement_or_datastore_is_all_na() {
        let vm = Vm::new(MoRef::new("vm-1"), "web");
        assert_eq!(vm.base_labels(), ["web", "n/a", "n/a", "n/a", "n/a"]);
    }

    #[test]
    fn vm_labels_use_placement_and_datastore() {
        let mut vm = Vm::new(MoRef::new("vm-1"), "web");
        vm.datastore = Some("ds1".into());
        vm.placement = Some(Placement {
            host_name: "esx1".into(),
            dc_name: "dc".into(),
            cluster_name: String::new(),
        });
        assert_eq!(vm.base_labels(), ["web", "ds1", "esx1", "dc", ""]);
    }

    #[test]
    fn host_labels_are_name_dc_cluster() {
        let mut h = Host::new(MoRef::new("host-1"), "esx1");
        h.dc_name = "dc".into();
        h.cluster_name = "cl".into();
        assert_eq!(h.base_labels(), ["esx1", "dc", "cl"]);
    }

    #[test]
    fn datastore_labels_are_name_dc_cluster() {
        let mut d = Datastore::new(MoRef::new("datastore-1"), "ds");
        d.dc_name = "dc".into();
        assert_eq!(d.base_labels(), ["ds", "dc", ""]);
    }
}
