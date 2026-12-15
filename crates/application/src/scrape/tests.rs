use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use vmware_exporter_domain::{
    alarm::{AlarmStatus, TriggeredAlarm},
    metric::MetricFamily,
    model::Placement,
    options::CollectOnly,
    tags::{TagIndex, TagTarget},
};

use super::*;
use crate::report::ScrapeStatus;

type Res<T> = Result<T, RepositoryError>;

struct FakeInventory {
    vms: Res<Vec<Vm>>,
    hosts: Res<Vec<Host>>,
    datastores: Res<Vec<Datastore>>,
    hang: bool,
    delay: Duration,
    calls: [AtomicUsize; 3],
    last_request: Mutex<Option<InventoryRequest>>,
}

impl FakeInventory {
    fn new(vms: Vec<Vm>, hosts: Vec<Host>, datastores: Vec<Datastore>) -> Self {
        Self {
            vms: Ok(vms),
            hosts: Ok(hosts),
            datastores: Ok(datastores),
            hang: false,
            delay: Duration::ZERO,
            calls: Default::default(),
            last_request: Mutex::new(None),
        }
    }

    async fn enter(&self, i: usize, request: &InventoryRequest) {
        self.calls[i].fetch_add(1, Ordering::SeqCst);
        *self.last_request.lock().unwrap() = Some(*request);
        if self.hang {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(self.delay).await;
    }
}

#[async_trait]
impl InventoryRepository for FakeInventory {
    async fn vms(&self, request: &InventoryRequest) -> Res<Vec<Vm>> {
        self.enter(0, request).await;
        self.vms.clone()
    }
    async fn hosts(&self, request: &InventoryRequest) -> Res<Vec<Host>> {
        self.enter(1, request).await;
        self.hosts.clone()
    }
    async fn datastores(&self, request: &InventoryRequest) -> Res<Vec<Datastore>> {
        self.enter(2, request).await;
        self.datastores.clone()
    }
}

/// `(kind, entities, counter count, chunk size)` of one performance query.
type PerfCall = (PerfEntityKind, Vec<MoRef>, usize, usize);

#[derive(Default)]
struct FakePerf {
    fail: Option<RepositoryError>,
    delay: Duration,
    queries: Mutex<Vec<PerfCall>>,
}

#[async_trait]
impl PerformanceRepository for FakePerf {
    async fn query(
        &self,
        kind: PerfEntityKind,
        entities: &[MoRef],
        counters: &[PerfCounter],
        chunk_size: usize,
    ) -> Res<Vec<PerfSample>> {
        self.queries
            .lock()
            .unwrap()
            .push((kind, entities.to_vec(), counters.len(), chunk_size));
        tokio::time::sleep(self.delay).await;
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        Ok(entities
            .iter()
            .map(|e| PerfSample {
                entity: e.clone(),
                counter: PerfCounter::parse("cpu.usagemhz.average").unwrap(),
                value: 42.0,
            })
            .collect())
    }
}

struct FakeTags(Res<TagIndex>);

#[async_trait]
impl TagRepository for FakeTags {
    async fn tags(&self) -> Res<TagIndex> {
        self.0.clone()
    }
}

fn vm(id: &str, state: PowerState) -> Vm {
    let mut vm = Vm::new(MoRef::new(id), format!("name-{id}"));
    vm.host = Some(MoRef::new("host-1"));
    vm.placement = Some(Placement {
        host_name: "esx1".into(),
        dc_name: "dc".into(),
        cluster_name: "cl".into(),
    });
    vm.power_state = Some(state);
    vm.num_cpu = Some(2);
    vm
}

fn host(id: &str, state: PowerState) -> Host {
    let mut h = Host::new(MoRef::new(id), format!("esx-{id}"));
    h.power_state = Some(state);
    h.num_cpu_cores = Some(4);
    h
}

fn datastore() -> Datastore {
    let mut d = Datastore::new(MoRef::new("datastore-1"), "ds1");
    d.capacity_bytes = Some(100);
    d
}

fn cfg() -> ScrapeConfig {
    let (vm_counters, host_counters) = ScrapeConfig::all_counters();
    ScrapeConfig {
        options: ScrapeOptions::default(),
        specs_size: 7,
        timeout: Duration::from_secs(5),
        fixed_metric_names: false,
        vm_counters,
        host_counters,
    }
}

struct Rig {
    inventory: Arc<FakeInventory>,
    perf: Arc<FakePerf>,
}

impl Rig {
    fn service(
        inventory: FakeInventory,
        perf: FakePerf,
        tags: Res<TagIndex>,
    ) -> (ScrapeService, Self) {
        let (inventory, perf) = (Arc::new(inventory), Arc::new(perf));
        let svc = ScrapeService::new(inventory.clone(), perf.clone(), Arc::new(FakeTags(tags)));
        (svc, Self { inventory, perf })
    }
}

fn standard() -> FakeInventory {
    FakeInventory::new(
        vec![
            vm("vm-1", PowerState::PoweredOn),
            vm("vm-2", PowerState::PoweredOff),
        ],
        vec![
            host("host-1", PowerState::PoweredOn),
            host("host-2", PowerState::PoweredOff),
        ],
        vec![datastore()],
    )
}

fn names(f: &[MetricFamily]) -> Vec<&str> {
    f.iter().map(|x| x.name.as_str()).collect()
}

fn family<'a>(f: &'a [MetricFamily], name: &str) -> &'a MetricFamily {
    f.iter()
        .find(|x| x.name == name)
        .unwrap_or_else(|| panic!("{name} missing in {:?}", names(f)))
}

fn outcome<'a>(r: &'a ScrapeReport, name: &str) -> &'a CollectorOutcome {
    r.outcomes
        .iter()
        .find(|o| o.name == name)
        .unwrap_or_else(|| panic!("no outcome {name}"))
}

mod happy_path {
    use super::*;

    #[tokio::test]
    async fn emits_inventory_and_performance_families_with_ok_outcomes() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&cfg()).await;
        assert_eq!(report.status(), ScrapeStatus::Complete);
        assert_eq!(
            report.outcomes.iter().map(|o| o.name).collect::<Vec<_>>(),
            ["vms", "vm_perf", "hosts", "host_perf", "datastores"]
        );
        let n = names(&report.families);
        for expected in [
            "vmware_vm_power_state",
            "vmware_host_power_state",
            "vmware_datastore_capacity_size",
            "vmware_vm_cpu_usagemhz_average",
            "vmware_host_cpu_usagemhz_average",
        ] {
            assert!(n.contains(&expected), "{expected} in {n:?}");
        }
        assert_eq!(
            family(&report.families, "vmware_vm_power_state")
                .samples
                .len(),
            2
        );
        assert_eq!(rig.inventory.calls[0].load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn queries_performance_only_for_powered_on_entities_in_chunks() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        svc.scrape(&cfg()).await;
        let mut q = rig.perf.queries.lock().unwrap().clone();
        q.sort_by_key(|(k, ..)| *k == PerfEntityKind::Host);
        assert_eq!(q[0], (PerfEntityKind::Vm, vec![MoRef::new("vm-1")], 24, 7));
        assert_eq!(
            q[1],
            (PerfEntityKind::Host, vec![MoRef::new("host-1")], 24, 7)
        );
    }

    #[tokio::test]
    async fn perf_series_carry_the_same_labels_as_inventory_series() {
        let mut tags = TagIndex::default();
        tags.insert(TagTarget::Vm, MoRef::new("vm-1"), "gold");
        let mut v = vm("vm-1", PowerState::PoweredOn);
        v.custom.insert("owner".into(), "ops".into());
        let inv = FakeInventory::new(vec![v], vec![], vec![]);
        let (svc, _) = Rig::service(inv, FakePerf::default(), Ok(tags));
        let mut c = cfg();
        c.options.fetch_tags = true;
        c.options.fetch_custom_attributes = true;
        let report = svc.scrape(&c).await;
        let inventory = &family(&report.families, "vmware_vm_num_cpu").samples[0].labels;
        let perf = &family(&report.families, "vmware_vm_cpu_usagemhz_average").samples[0].labels;
        assert_eq!(inventory, perf);
        assert_eq!(&inventory[5..], ["gold", "ops"]);
    }

    #[tokio::test]
    async fn passes_requested_facets_to_the_inventory() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let mut c = cfg();
        c.options.fetch_alarms = true;
        c.options.collect.snapshots = false;
        svc.scrape(&c).await;
        let req = rig.inventory.last_request.lock().unwrap().unwrap();
        assert!(req.alarms && !req.custom_attributes);
        assert!(req.vm.core && req.vm.guest && !req.vm.snapshots);
    }

    #[tokio::test]
    async fn alarms_flow_through_to_alarm_families() {
        let mut h = host("host-1", PowerState::PoweredOn);
        h.alarms = Some(vec![TriggeredAlarm {
            name: "HostCpu".into(),
            status: AlarmStatus::Red,
        }]);
        let (svc, _) = Rig::service(
            FakeInventory::new(vec![], vec![h], vec![]),
            FakePerf::default(),
            Ok(TagIndex::default()),
        );
        let mut c = cfg();
        c.options.fetch_alarms = true;
        let report = svc.scrape(&c).await;
        let red = family(&report.families, "vmware_host_red_alarms");
        assert_eq!(
            (
                red.samples[0].value.to_bits(),
                red.samples[0].labels.last().unwrap().as_str()
            ),
            (1.0f64.to_bits(), "HostCpu")
        );
    }

    #[tokio::test]
    async fn fixed_metric_names_rename_the_typos_only_when_asked() {
        let (svc, _) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let plain = svc.scrape(&cfg()).await;
        assert!(names(&plain.families).contains(&"vmware_datastore_uncommited_size"));
        let mut c = cfg();
        c.fixed_metric_names = true;
        let fixed = svc.scrape(&c).await;
        assert!(names(&fixed.families).contains(&"vmware_datastore_uncommitted_size"));
        assert!(!names(&fixed.families).contains(&"vmware_datastore_uncommited_size"));
    }

    #[tokio::test]
    async fn entities_without_power_on_skip_the_performance_call() {
        let inv = FakeInventory::new(vec![vm("vm-1", PowerState::PoweredOff)], vec![], vec![]);
        let (svc, rig) = Rig::service(inv, FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&cfg()).await;
        assert!(rig.perf.queries.lock().unwrap().is_empty());
        assert!(outcome(&report, "vm_perf").succeeded());
    }
}

mod counters {
    use super::*;

    fn counter(name: &str) -> PerfCounter {
        PerfCounter::parse(name).unwrap()
    }

    #[tokio::test]
    async fn only_the_configured_counters_are_queried() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let mut c = cfg();
        c.vm_counters = vec![
            counter("cpu.usagemhz.average"),
            counter("mem.usage.average"),
        ];
        svc.scrape(&c).await;
        let q = rig.perf.queries.lock().unwrap().clone();
        let vm = q.iter().find(|(k, ..)| *k == PerfEntityKind::Vm).unwrap();
        let host = q.iter().find(|(k, ..)| *k == PerfEntityKind::Host).unwrap();
        assert_eq!((vm.2, host.2), (2, 24));
    }

    #[tokio::test]
    async fn an_empty_vm_counter_list_disables_vm_performance_only() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let mut c = cfg();
        c.vm_counters = vec![];
        let report = svc.scrape(&c).await;
        assert!(report.outcomes.iter().all(|o| o.name != "vm_perf"));
        assert!(outcome(&report, "host_perf").succeeded());
        let q = rig.perf.queries.lock().unwrap().clone();
        assert!(q.iter().all(|(k, ..)| *k == PerfEntityKind::Host));
        assert!(names(&report.families).contains(&"vmware_vm_power_state"));
        assert!(
            !names(&report.families)
                .iter()
                .any(|n| n.starts_with("vmware_vm_cpu_"))
        );
    }

    #[tokio::test]
    async fn an_empty_host_counter_list_disables_host_performance_only() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let mut c = cfg();
        c.host_counters = vec![];
        let report = svc.scrape(&c).await;
        assert!(report.outcomes.iter().all(|o| o.name != "host_perf"));
        assert!(
            rig.perf
                .queries
                .lock()
                .unwrap()
                .iter()
                .all(|(k, ..)| *k == PerfEntityKind::Vm)
        );
    }

    #[test]
    fn all_counters_cover_both_kinds() {
        let (vm, host) = ScrapeConfig::all_counters();
        assert_eq!((vm.len(), host.len()), (24, 24));
    }
}

mod collect_only {
    use super::*;

    fn only(f: impl FnOnce(&mut CollectOnly)) -> ScrapeConfig {
        let mut c = cfg();
        c.options.collect = CollectOnly {
            vms: false,
            vmguests: false,
            datastores: false,
            hosts: false,
            snapshots: false,
        };
        f(&mut c.options.collect);
        c
    }

    #[tokio::test]
    async fn nothing_enabled_is_an_empty_complete_scrape_without_backend_calls() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&only(|_| {})).await;
        assert_eq!(report.status(), ScrapeStatus::Complete);
        assert!(report.families.is_empty() && report.outcomes.is_empty());
        assert!(
            rig.inventory
                .calls
                .iter()
                .all(|c| c.load(Ordering::SeqCst) == 0)
        );
    }

    #[tokio::test]
    async fn datastores_only_does_not_touch_vms_hosts_or_performance() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&only(|c| c.datastores = true)).await;
        assert_eq!(
            report.outcomes.iter().map(|o| o.name).collect::<Vec<_>>(),
            ["datastores"]
        );
        assert_eq!(
            [0, 1, 2].map(|i| rig.inventory.calls[i].load(Ordering::SeqCst)),
            [0, 0, 1]
        );
        assert!(rig.perf.queries.lock().unwrap().is_empty());
        assert!(
            names(&report.families)
                .iter()
                .all(|n| n.starts_with("vmware_datastore_"))
        );
    }

    #[tokio::test]
    async fn snapshots_only_fetches_vms_but_no_vm_perf() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&only(|c| c.snapshots = true)).await;
        assert_eq!(
            report.outcomes.iter().map(|o| o.name).collect::<Vec<_>>(),
            ["vms"]
        );
        assert_eq!(rig.inventory.calls[0].load(Ordering::SeqCst), 1);
        assert!(rig.perf.queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn hosts_only_runs_host_inventory_and_host_perf() {
        let (svc, rig) = Rig::service(standard(), FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&only(|c| c.hosts = true)).await;
        assert_eq!(
            report.outcomes.iter().map(|o| o.name).collect::<Vec<_>>(),
            ["hosts", "host_perf"]
        );
        assert_eq!(rig.perf.queries.lock().unwrap().len(), 1);
    }
}

mod partial_failure {
    use super::*;

    #[tokio::test]
    async fn failing_hosts_do_not_blank_the_other_collectors() {
        let mut inv = standard();
        inv.hosts = Err(RepositoryError::Unavailable("esx down".into()));
        let (svc, _) = Rig::service(inv, FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&cfg()).await;
        assert_eq!(report.status(), ScrapeStatus::Partial);
        let n = names(&report.families);
        assert!(
            n.contains(&"vmware_vm_power_state") && n.contains(&"vmware_datastore_capacity_size")
        );
        assert!(!n.iter().any(|x| x.starts_with("vmware_host_")));
        assert_eq!(
            outcome(&report, "hosts").error.as_deref(),
            Some("backend unavailable: esx down")
        );
        assert!(outcome(&report, "vms").succeeded());
        assert!(
            report.outcomes.iter().all(|o| o.name != "host_perf"),
            "no perf without host inventory"
        );
    }

    #[tokio::test]
    async fn failing_vm_perf_keeps_vm_inventory_series() {
        let perf = FakePerf {
            fail: Some(RepositoryError::Protocol("bad xml".into())),
            ..FakePerf::default()
        };
        let (svc, _) = Rig::service(standard(), perf, Ok(TagIndex::default()));
        let report = svc.scrape(&cfg()).await;
        assert_eq!(report.status(), ScrapeStatus::Partial);
        assert!(
            !outcome(&report, "vm_perf").succeeded() && !outcome(&report, "host_perf").succeeded()
        );
        assert!(names(&report.families).contains(&"vmware_vm_power_state"));
        assert!(!names(&report.families).contains(&"vmware_vm_cpu_usagemhz_average"));
    }

    #[tokio::test]
    async fn every_collector_failing_is_a_failed_scrape() {
        let mut inv = standard();
        inv.vms = Err(RepositoryError::Auth("nope".into()));
        inv.hosts = Err(RepositoryError::Auth("nope".into()));
        inv.datastores = Err(RepositoryError::Auth("nope".into()));
        let (svc, _) = Rig::service(inv, FakePerf::default(), Ok(TagIndex::default()));
        let report = svc.scrape(&cfg()).await;
        assert_eq!(report.status(), ScrapeStatus::Failed);
        assert!(report.families.is_empty());
        let f = report.with_self_metrics("v", Duration::ZERO);
        let success = f
            .iter()
            .find(|x| x.name == "vmware_exporter_scrape_success")
            .unwrap();
        assert_eq!(success.samples[0].value.to_bits(), 0.0f64.to_bits());
    }

    #[tokio::test]
    async fn failing_tags_degrade_labels_but_keep_all_series() {
        let (svc, _) = Rig::service(
            standard(),
            FakePerf::default(),
            Err(RepositoryError::Timeout),
        );
        let mut c = cfg();
        c.options.fetch_tags = true;
        let report = svc.scrape(&c).await;
        assert_eq!(report.status(), ScrapeStatus::Partial);
        assert!(!outcome(&report, "tags").succeeded());
        let power = family(&report.families, "vmware_vm_power_state");
        assert_eq!(power.samples[0].labels[5], "n/a");
    }

    #[tokio::test]
    async fn tags_are_joined_into_labels_when_available() {
        let mut tags = TagIndex::default();
        tags.insert(TagTarget::Vm, MoRef::new("vm-1"), "b");
        tags.insert(TagTarget::Vm, MoRef::new("vm-1"), "a");
        let (svc, _) = Rig::service(standard(), FakePerf::default(), Ok(tags));
        let mut c = cfg();
        c.options.fetch_tags = true;
        let report = svc.scrape(&c).await;
        assert_eq!(report.status(), ScrapeStatus::Complete);
        let power = family(&report.families, "vmware_vm_power_state");
        assert_eq!(power.samples[0].labels[5], "a,b");
        assert_eq!(power.samples[1].labels[5], "n/a");
    }

    #[tokio::test]
    async fn schema_violations_are_reported_as_collector_errors() {
        // A custom attribute named like a base label would corrupt a schema; here a VM host mismatch
        // cannot occur, so force the error with perf samples for a counter missing from the catalog.
        struct OddPerf;
        #[async_trait]
        impl PerformanceRepository for OddPerf {
            async fn query(
                &self,
                _: PerfEntityKind,
                e: &[MoRef],
                _: &[PerfCounter],
                _: usize,
            ) -> Res<Vec<PerfSample>> {
                Ok(vec![PerfSample {
                    entity: e[0].clone(),
                    counter: PerfCounter::parse("x.y.z").unwrap(),
                    value: 1.0,
                }])
            }
        }
        let svc = ScrapeService::new(
            Arc::new(standard()),
            Arc::new(OddPerf),
            Arc::new(FakeTags(Ok(TagIndex::default()))),
        );
        let report = svc.scrape(&cfg()).await;
        assert!(
            outcome(&report, "vm_perf")
                .error
                .as_deref()
                .unwrap()
                .starts_with("internal error")
        );
        assert!(outcome(&report, "vms").succeeded());
    }
}

mod timeouts {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_hanging_backend_is_cut_off_by_the_scrape_timeout() {
        let mut inv = standard();
        inv.hang = true;
        let (svc, _) = Rig::service(inv, FakePerf::default(), Ok(TagIndex::default()));
        let mut c = cfg();
        c.timeout = Duration::from_secs(3);
        let started = Instant::now();
        let report = svc.scrape(&c).await;
        assert_eq!(report.status(), ScrapeStatus::Failed);
        assert_eq!(
            outcome(&report, "vms").error.as_deref(),
            Some("operation timed out")
        );
        assert!(
            started.elapsed() <= Duration::from_secs(4),
            "collectors run concurrently, not one after another"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_timeout_bounds_the_whole_scrape_not_each_call() {
        let mut inv = standard();
        inv.delay = Duration::from_secs(2);
        let perf = FakePerf {
            delay: Duration::from_secs(2),
            ..FakePerf::default()
        };
        let (svc, _) = Rig::service(inv, perf, Ok(TagIndex::default()));
        let mut c = cfg();
        c.timeout = Duration::from_secs(3);
        let started = Instant::now();
        let report = svc.scrape(&c).await;
        assert!(
            started.elapsed() <= Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(outcome(&report, "vms").succeeded());
        assert_eq!(
            outcome(&report, "vm_perf").error.as_deref(),
            Some("operation timed out")
        );
        assert!(names(&report.families).contains(&"vmware_vm_power_state"));
        assert_eq!(report.status(), ScrapeStatus::Partial);
    }
}
