//! Integration tests against the `vmware/vcsim` simulator.
//!
//! Skipped unless `VCSIM_TARGET` is set, e.g.
//! `docker run -d -p 8989:8989 vmware/vcsim -l 0.0.0.0:8989 -vm 3 -host 2 -username user -password pass`
//! then `VCSIM_TARGET=https://127.0.0.1:8989 cargo test -p vmware-exporter-infrastructure --test vcsim`.

use std::{sync::Arc, time::Duration};

use secrecy::SecretString;
use vmware_exporter_domain::{
    perf::{PerfCounter, PerfEntityKind},
    ports::{InventoryRepository, InventoryRequest, PerformanceRepository, VmFacets},
};
use vmware_exporter_infrastructure::vim::{
    client::{ClientConfig, Credentials, VimClient},
    gateway::VsphereGateway,
};

fn gateway() -> Option<VsphereGateway> {
    let target = std::env::var("VCSIM_TARGET").ok()?;
    let client = VimClient::new(
        &ClientConfig {
            target,
            ignore_ssl: true,
            request_timeout: Duration::from_secs(30),
        },
        Credentials {
            user: "user".into(),
            password: SecretString::from("pass".to_owned()),
        },
    )
    .expect("client");
    Some(VsphereGateway::new(
        Arc::new(client),
        Duration::from_secs(300),
    ))
}

const ALL: InventoryRequest = InventoryRequest {
    vm: VmFacets {
        core: true,
        guest: true,
        snapshots: true,
    },
    custom_attributes: true,
    alarms: true,
};

#[tokio::test]
async fn inventory_resolves_placement_and_state() {
    let Some(gw) = gateway() else { return };
    let vms = gw.vms(&ALL).await.unwrap();
    let hosts = gw.hosts(&ALL).await.unwrap();
    let datastores = gw.datastores(&ALL).await.unwrap();
    assert!(!vms.is_empty() && !hosts.is_empty() && !datastores.is_empty());
    for vm in &vms {
        let p = vm.placement.as_ref().expect("placement resolved");
        assert!(!p.host_name.is_empty() && p.dc_name == "DC0", "{vm:?}");
        assert!(vm.datastore.is_some() && vm.power_state.is_some());
    }
    assert!(
        hosts
            .iter()
            .all(|h| h.dc_name == "DC0" && h.num_cpu_cores.is_some())
    );
    assert!(hosts.iter().any(|h| !h.sensors.is_empty()));
    assert!(
        datastores
            .iter()
            .all(|d| d.dc_name == "DC0" && d.capacity_bytes.is_some())
    );
}

#[tokio::test]
async fn performance_samples_cover_powered_on_vms_and_hosts() {
    let Some(gw) = gateway() else { return };
    let vms = gw.vms(&ALL).await.unwrap();
    let hosts = gw.hosts(&ALL).await.unwrap();
    let counters: Vec<_> = [
        "cpu.usagemhz.average",
        "mem.usage.average",
        "no.such.counter",
    ]
    .iter()
    .map(|c| PerfCounter::parse(c).unwrap())
    .collect();

    let vm_ids: Vec<_> = vms.iter().map(|v| v.id.clone()).collect();
    let samples = gw
        .query(PerfEntityKind::Vm, &vm_ids, &counters, 2)
        .await
        .unwrap();
    assert!(
        samples
            .iter()
            .any(|s| s.counter.as_str() == "cpu.usagemhz.average"),
        "{samples:?}"
    );
    assert!(
        samples
            .iter()
            .all(|s| s.counter.as_str() != "no.such.counter")
    );

    let host_ids: Vec<_> = hosts.iter().map(|h| h.id.clone()).collect();
    let samples = gw
        .query(PerfEntityKind::Host, &host_ids, &counters, 100)
        .await
        .unwrap();
    assert!(!samples.is_empty());
}

#[tokio::test]
async fn bad_credentials_are_reported_as_auth_errors() {
    let Ok(target) = std::env::var("VCSIM_TARGET") else {
        return;
    };
    let client = VimClient::new(
        &ClientConfig {
            target,
            ignore_ssl: true,
            request_timeout: Duration::from_secs(30),
        },
        Credentials {
            user: "user".into(),
            password: SecretString::from("wrong".to_owned()),
        },
    )
    .unwrap();
    let err = VsphereGateway::new(Arc::new(client), Duration::from_secs(300))
        .vms(&ALL)
        .await
        .unwrap_err();
    assert!(
        matches!(err, vmware_exporter_domain::error::RepositoryError::Auth(_)),
        "{err}"
    );
}
