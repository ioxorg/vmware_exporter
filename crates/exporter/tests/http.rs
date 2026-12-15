//! End-to-end HTTP tests. The vSphere side is a mock server replaying SOAP responses recorded from the
//! vcsim simulator, so the real adapters, application and encoder all run.

use std::sync::Arc;

use vmware_exporter::app::{AppState, CachedScraper, VsphereScraper, router};
use vmware_exporter_infrastructure::{config::Config, connections::Connections};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("../../infrastructure/tests/fixtures/", $name))
    };
}

const EMPTY_CONTINUE: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><ContinueRetrievePropertiesExResponse xmlns="urn:vim25"/></soapenv:Body></soapenv:Envelope>"#;
const DESTROY_VIEW: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><DestroyViewResponse xmlns="urn:vim25"/></soapenv:Body></soapenv:Envelope>"#;
const HOST_PERF: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soapenv:Body><QueryPerfResponse xmlns="urn:vim25"><returnval xsi:type="PerfEntityMetric"><entity type="HostSystem">host-37</entity><value xsi:type="PerfMetricIntSeries"><id><counterId>6</counterId><instance></instance></id><value>1234</value></value></returnval></QueryPerfResponse></soapenv:Body></soapenv:Envelope>"#;
const RUNTIME_FAULT: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soapenv:Body><soapenv:Fault><faultcode>ServerFaultCode</faultcode><faultstring>boom</faultstring><detail><RuntimeFaultFault xsi:type="RuntimeFault"/></detail></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#;
const INVALID_LOGIN: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soapenv:Body><soapenv:Fault><faultcode>ServerFaultCode</faultcode><faultstring>Cannot complete login due to an incorrect user name or password.</faultstring><detail><InvalidLoginFault xsi:type="InvalidLogin"/></detail></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#;

fn xml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string(body.to_owned())
}

fn fault(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(500).set_body_string(body.to_owned())
}

async fn on(server: &MockServer, needles: &[&str], response: ResponseTemplate) {
    let mut mock = Mock::given(method("POST")).and(path("/sdk"));
    for n in needles {
        mock = mock.and(body_string_contains(*n));
    }
    mock.respond_with(response).mount(server).await;
}

/// A vCenter that replays the recorded simulator responses; optionally the host query fails.
async fn vcenter_with(hosts_fail: bool) -> MockServer {
    let s = MockServer::start().await;
    on(
        &s,
        &["<RetrieveServiceContent"],
        xml(fixture!("service_content.xml")),
    )
    .await;
    on(&s, &["<Login "], xml(fixture!("login.xml"))).await;
    on(
        &s,
        &["<CreateContainerView"],
        xml(fixture!("create_view.xml")),
    )
    .await;
    on(&s, &["<DestroyView"], xml(DESTROY_VIEW)).await;
    on(
        &s,
        &[
            "<RetrievePropertiesEx",
            "<type>VirtualMachine</type><all>false</all>",
        ],
        xml(fixture!("vms_page1.xml")),
    )
    .await;
    let hosts = if hosts_fail {
        fault(RUNTIME_FAULT)
    } else {
        xml(fixture!("hosts.xml"))
    };
    on(
        &s,
        &[
            "<RetrievePropertiesEx",
            "<pathSet>summary.hardware.numCpuCores</pathSet>",
        ],
        hosts,
    )
    .await;
    on(
        &s,
        &[
            "<RetrievePropertiesEx",
            "<pathSet>summary.config.name</pathSet><pathSet>parent</pathSet>",
        ],
        xml(fixture!("hosts.xml")),
    )
    .await;
    on(
        &s,
        &["<RetrievePropertiesEx", "<type>Datastore</type>"],
        xml(fixture!("datastores.xml")),
    )
    .await;
    on(
        &s,
        &[
            "<RetrievePropertiesEx",
            "<type>ClusterComputeResource</type><all>",
        ],
        xml(fixture!("hierarchy.xml")),
    )
    .await;
    on(
        &s,
        &["<RetrievePropertiesEx", "perfCounter"],
        xml(fixture!("perf_counters.xml")),
    )
    .await;
    on(
        &s,
        &[
            "<ContinueRetrievePropertiesEx",
            "d83b9998-31d5-4c13-a41d-2e935d136af1",
        ],
        xml(fixture!("vms_page2.xml")),
    )
    .await;
    on(&s, &["<ContinueRetrievePropertiesEx"], xml(EMPTY_CONTINUE)).await;
    on(
        &s,
        &["<QueryPerf", "type=\"VirtualMachine\""],
        xml(fixture!("query_perf.xml")),
    )
    .await;
    on(&s, &["<QueryPerf", "type=\"HostSystem\""], xml(HOST_PERF)).await;
    s
}

async fn vcenter() -> MockServer {
    vcenter_with(false).await
}

fn yaml(target: &str, extra: &str) -> String {
    format!(
        "default:\n  vsphere_host: \"{target}\"\n  vsphere_user: u\n  vsphere_password: p\n  ignore_ssl: true\n  scrape_timeout: 10\n{extra}\nopen:\n  vsphere_user: u\n  vsphere_password: p\n  allowed_targets: [\"{target}\"]\n  scrape_timeout: 10\n"
    )
}

async fn spawn(config: &str, fixed_names: bool) -> String {
    let state = AppState::new(
        Config::from_yaml(config).unwrap(),
        Arc::new(CachedScraper::new(Arc::new(VsphereScraper::new(Arc::new(
            Connections::new(),
        ))))),
        fixed_names,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(state)).await });
    format!("http://{addr}")
}

async fn get(url: &str) -> (u16, String, String) {
    let r = reqwest::get(url).await.unwrap();
    let status = r.status().as_u16();
    let ct = r
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    (status, ct, r.text().await.unwrap())
}

fn redact_durations() -> Vec<(&'static str, &'static str)> {
    vec![(
        r"(?m)^(vmware_exporter_(?:scrape|collector)_duration_seconds(?:\{[^}]*\})?) \S+$",
        "$1 [duration]",
    )]
}

#[tokio::test]
async fn metrics_snapshot_from_recorded_simulator_responses() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    let (status, content_type, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 200);
    assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
    insta::with_settings!({ filters => redact_durations() }, {
        insta::assert_snapshot!("metrics_default", body);
    });
}

#[tokio::test]
async fn sessions_are_reused_across_scrapes() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    for _ in 0..3 {
        assert_eq!(get(&format!("{base}/metrics")).await.0, 200);
    }
    let logins = vc
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| String::from_utf8_lossy(&r.body).contains("<Login "))
        .count();
    assert_eq!(logins, 1);
}

#[tokio::test]
async fn collect_only_limits_backend_calls_and_families() {
    let vc = vcenter().await;
    let cfg = yaml(
        &vc.uri(),
        "  collect_only: {vms: false, vmguests: false, snapshots: false, hosts: false, datastores: true}",
    );
    let base = spawn(&cfg, false).await;
    let (status, _, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 200);
    assert!(body.contains("vmware_datastore_capacity_size"));
    assert!(!body.contains("vmware_vm_") && !body.contains("vmware_host_"));
    let bodies: Vec<String> = vc
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert!(
        !bodies
            .iter()
            .any(|b| b.contains("<QueryPerf") || b.contains("VirtualMachine"))
    );
}

#[tokio::test]
async fn fixed_metric_names_flag_renames_the_typos() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), ""), true).await;
    let (_, _, body) = get(&format!("{base}/metrics")).await;
    assert!(
        body.contains("vmware_datastore_uncommitted_size")
            && body.contains("vmware_datastore_provisioned_size")
    );
    assert!(!body.contains("uncommited") && !body.contains("provisoned"));
}

#[tokio::test]
async fn a_failing_collector_still_returns_the_others() {
    let vc = vcenter_with(true).await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    let (status, _, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("vmware_vm_power_state") && body.contains("vmware_datastore_capacity_size")
    );
    assert!(!body.contains("vmware_host_power_state"));
    assert!(body.contains("vmware_exporter_scrape_success 0"));
    assert!(body.contains("vmware_exporter_collector_success{collector=\"hosts\"} 0"));
    assert!(body.contains("vmware_exporter_collector_success{collector=\"vms\"} 1"));
}

#[tokio::test]
async fn bad_credentials_give_a_short_502_without_internals() {
    let vc = MockServer::start().await;
    on(
        &vc,
        &["<RetrieveServiceContent"],
        xml(fixture!("service_content.xml")),
    )
    .await;
    on(&vc, &["<Login "], fault(INVALID_LOGIN)).await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    let (status, ct, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 502);
    assert!(ct.starts_with("text/plain"));
    assert_eq!(body, "# Collection failed\n");
}

#[tokio::test]
async fn unreachable_vcenter_is_a_502() {
    let base = spawn(&yaml("http://127.0.0.1:1", ""), false).await;
    assert_eq!(get(&format!("{base}/metrics")).await.0, 502);
}

#[tokio::test]
async fn target_parameters_and_allow_list() {
    let vc = vcenter().await;
    let cfg = format!(
        "default:\n  vsphere_user: u\n  vsphere_password: p\n  scrape_timeout: 10\nopen:\n  vsphere_user: u\n  vsphere_password: p\n  ignore_ssl: true\n  scrape_timeout: 10\n  allowed_targets: [\"{}\"]\n",
        vc.uri()
    );
    let base = spawn(&cfg, false).await;
    let (status, _, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(
        (status, body.as_str()),
        (500, "No vsphere_host or target defined!\n")
    );
    let (status, _, _) = get(&format!("{base}/metrics?target={}", vc.uri())).await;
    assert_eq!(
        status, 200,
        "sections without allowed_targets accept any target (upstream behavior)"
    );
    let ok = get(&format!("{base}/metrics?section=open&target={}", vc.uri())).await;
    assert_eq!(ok.0, 200);
    let ok2 = get(&format!(
        "{base}/metrics?section=open&vsphere_host={}",
        vc.uri()
    ))
    .await;
    assert_eq!(ok2.0, 200);
    let denied = get(&format!(
        "{base}/metrics?section=open&target=evil.example.com"
    ))
    .await;
    assert_eq!(denied.0, 403);
    assert!(denied.2.contains("not allowed"));
    let unknown = get(&format!("{base}/metrics?section=nope&target={}", vc.uri())).await;
    assert_eq!(unknown.0, 200, "unknown sections fall back to default");
}

#[tokio::test]
async fn index_and_healthz() {
    let base = spawn("default: {}", false).await;
    let (status, ct, body) = get(&format!("{base}/healthz")).await;
    assert_eq!(
        (status, ct.as_str(), body.as_str()),
        (200, "text/plain; charset=UTF-8", "Server is UP")
    );
    let (status, ct, body) = get(&format!("{base}/")).await;
    assert_eq!(status, 200);
    assert!(ct.starts_with("text/html") && body.contains("<a href=\"/metrics\">Metrics</a>"));
    assert_eq!(get(&format!("{base}/nope")).await.0, 404);
}

async fn count(vc: &MockServer, needle: &str) -> usize {
    vc.received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| String::from_utf8_lossy(&r.body).contains(needle))
        .count()
}

const HIERARCHY: &str = "<type>ClusterComputeResource</type><all>";

#[tokio::test]
async fn metadata_is_cached_across_scrapes_by_default() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    for _ in 0..3 {
        assert_eq!(get(&format!("{base}/metrics")).await.0, 200);
    }
    assert_eq!(
        count(&vc, HIERARCHY).await,
        1,
        "one hierarchy read for three scrapes and three collectors"
    );
    assert_eq!(
        count(&vc, "summary.config.name</pathSet><pathSet>parent").await,
        1,
        "host placements too"
    );
    assert_eq!(count(&vc, "perfCounter").await, 1);
}

#[tokio::test]
async fn metadata_ttl_zero_reads_the_hierarchy_for_every_collector() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), "  metadata_ttl: 0"), false).await;
    for _ in 0..2 {
        assert_eq!(get(&format!("{base}/metrics")).await.0, 200);
    }
    assert!(
        count(&vc, HIERARCHY).await >= 2 * 3 - 1,
        "{}",
        count(&vc, HIERARCHY).await
    );
}

#[tokio::test]
async fn cache_ttl_serves_repeated_scrapes_without_asking_vcenter() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), "  cache_ttl: 60"), false).await;
    let (_, _, first) = get(&format!("{base}/metrics")).await;
    let calls = vc.received_requests().await.unwrap().len();
    let (status, _, second) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 200);
    assert_eq!(
        vc.received_requests().await.unwrap().len(),
        calls,
        "no vCenter traffic for the second scrape"
    );
    assert!(first.contains("vmware_exporter_cache_age_seconds 0\n"));
    let age: f64 = second
        .lines()
        .find_map(|l| l.strip_prefix("vmware_exporter_cache_age_seconds "))
        .unwrap()
        .parse()
        .unwrap();
    assert!((0.0..60.0).contains(&age) && second.contains("vmware_vm_power_state"));
}

#[tokio::test]
async fn simultaneous_scrapes_share_one_vcenter_round_trip() {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), ""), false).await;
    let url = format!("{base}/metrics");
    let results = futures_join(&url, 5).await;
    assert!(results.iter().all(|s| *s == 200));
    assert_eq!(count(&vc, "<Login ").await, 1);
    assert!(
        count(&vc, "<CreateContainerView").await <= 8,
        "one scrape worth of views"
    );
}

async fn futures_join(url: &str, n: usize) -> Vec<u16> {
    let tasks: Vec<_> = (0..n)
        .map(|_| {
            let url = url.to_owned();
            tokio::spawn(async move { get(&url).await.0 })
        })
        .collect();
    let mut out = Vec::new();
    for t in tasks {
        out.push(t.await.unwrap());
    }
    out
}

#[tokio::test]
async fn performance_counters_are_configurable_per_kind() {
    let vc = vcenter().await;
    let extra = "  vm_perf_counters: [cpu.usagemhz.average]\n  host_perf_counters: []";
    let base = spawn(&yaml(&vc.uri(), extra), false).await;
    let (status, _, body) = get(&format!("{base}/metrics")).await;
    assert_eq!(status, 200);
    assert!(body.contains("vmware_vm_cpu_usagemhz_average"));
    assert!(
        !body.contains("vmware_vm_mem_usage_average")
            && !body.contains("vmware_host_cpu_usagemhz_average")
    );
    assert!(!body.contains("collector=\"host_perf\""));
    assert_eq!(count(&vc, "<QueryPerf").await, 1, "only the VM query");
    assert_eq!(
        count(&vc, "<counterId>").await,
        1,
        "a single counter id was requested"
    );
}

/// SOAP calls of the second scrape (the first logs in and loads the metadata).
async fn steady_state_calls(extra: &str) -> usize {
    let vc = vcenter().await;
    let base = spawn(&yaml(&vc.uri(), extra), false).await;
    get(&format!("{base}/metrics")).await;
    let first = vc.received_requests().await.unwrap().len();
    get(&format!("{base}/metrics")).await;
    vc.received_requests().await.unwrap().len() - first
}

#[tokio::test]
async fn metadata_cache_removes_about_four_in_ten_backend_calls() {
    let cached = steady_state_calls("").await;
    let uncached = steady_state_calls("  metadata_ttl: 0").await;
    eprintln!("steady-state SOAP calls per scrape: cached {cached}, uncached {uncached}");
    assert!(
        cached * 10 <= uncached * 7,
        "cached {cached}, uncached {uncached}"
    );
}
