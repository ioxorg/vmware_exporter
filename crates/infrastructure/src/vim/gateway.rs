//! Implements the domain's inventory and performance ports on top of [`VimClient`].

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use tokio::time::Instant;
use tracing::warn;
use vmware_exporter_domain::{
    error::RepositoryError,
    model::{Datastore, Host, Placement, Vm},
    moref::MoRef,
    perf::{PerfCounter, PerfEntityKind, PerfSample},
    ports::{InventoryRepository, InventoryRequest, PerformanceRepository},
};

use crate::cache::TtlCell;

use super::{
    client::VimClient,
    error::VimError,
    hierarchy::Hierarchy,
    mapping::{self, Lookups},
    objects::ObjectSet,
    requests,
    xml::Node,
};

const PAGE_SIZE: u32 = 500;
const ALARM_CHUNK: usize = 200;
/// Chunks of one performance query that may be in flight at once.
const PERF_CONCURRENCY: usize = 4;

/// A custom field definition: key, name and the object type it applies to (all types when absent).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CustomField {
    key: String,
    name: String,
    kind: Option<String>,
}

/// Alarm moid to label, forgotten as a whole after the metadata TTL.
#[derive(Debug)]
struct AlarmLabels {
    ttl: Duration,
    state: Mutex<(Instant, HashMap<String, String>)>,
}

impl AlarmLabels {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Mutex::new((Instant::now(), HashMap::new())),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Instant, HashMap<String, String>)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Known labels for `ids`, and the ids that still have to be loaded.
    fn lookup(&self, ids: &HashSet<String>) -> (HashMap<String, String>, Vec<String>) {
        let mut state = self.lock();
        if state.0.elapsed() >= self.ttl {
            *state = (Instant::now(), HashMap::new());
        }
        let mut known = HashMap::new();
        let mut missing = Vec::new();
        for id in ids {
            match state.1.get(id) {
                Some(l) => {
                    known.insert(id.clone(), l.clone());
                }
                None => missing.push(id.clone()),
            }
        }
        missing.sort();
        (known, missing)
    }

    fn remember(&self, labels: &HashMap<String, String>) {
        if !self.ttl.is_zero() {
            self.lock()
                .1
                .extend(labels.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
}

/// Inventory metadata that rarely changes is kept for `metadata_ttl` (300 s by default in the config), so
/// most scrapes only read the properties that actually move.
#[derive(Debug)]
pub struct VsphereGateway {
    client: Arc<VimClient>,
    hierarchy: TtlCell<Hierarchy>,
    placements: TtlCell<HashMap<MoRef, Placement>>,
    custom_fields: TtlCell<Vec<CustomField>>,
    alarm_labels: AlarmLabels,
}

impl VsphereGateway {
    pub fn new(client: Arc<VimClient>, metadata_ttl: Duration) -> Self {
        Self {
            client,
            hierarchy: TtlCell::new(metadata_ttl),
            placements: TtlCell::new(metadata_ttl),
            custom_fields: TtlCell::new(metadata_ttl),
            alarm_labels: AlarmLabels::new(metadata_ttl),
        }
    }

    pub fn client(&self) -> &Arc<VimClient> {
        &self.client
    }

    async fn objects(&self, kind: &str, paths: &[&str]) -> Result<ObjectSet, VimError> {
        self.client
            .retrieve_view(&[kind], &[(kind, paths)], PAGE_SIZE)
            .await
    }

    async fn fetch_hierarchy(&self) -> Result<Hierarchy, VimError> {
        const KINDS: [&str; 5] = [
            "Folder",
            "Datacenter",
            "ComputeResource",
            "ClusterComputeResource",
            "StoragePod",
        ];
        let specs: Vec<(&str, &[&str])> = KINDS
            .iter()
            .map(|k| (*k, &["name", "parent"][..]))
            .collect();
        let set = self.client.retrieve_view(&KINDS, &specs, PAGE_SIZE).await?;
        Ok(Hierarchy::from_objects(&set))
    }

    async fn hierarchy(&self) -> Result<Arc<Hierarchy>, VimError> {
        Ok(self
            .hierarchy
            .get_or_try_init(|| self.fetch_hierarchy())
            .await?
            .0)
    }

    /// Host moid to the names VM labels need; the flag tells whether it came from the cache.
    async fn placements(&self) -> Result<(Arc<HashMap<MoRef, Placement>>, bool), VimError> {
        self.placements
            .get_or_try_init(|| self.fetch_placements())
            .await
    }

    async fn fetch_placements(&self) -> Result<HashMap<MoRef, Placement>, VimError> {
        let (hosts, hierarchy) = tokio::try_join!(
            self.objects("HostSystem", &["name", "summary.config.name", "parent"]),
            self.hierarchy()
        )?;
        Ok(hosts
            .iter()
            .map(|(id, o)| {
                let name = o
                    .string("summary.config.name")
                    .or_else(|| o.string("name"))
                    .unwrap_or_default();
                let loc = o
                    .moref("parent")
                    .map(|(_, p)| hierarchy.locate(&p, "ClusterComputeResource"))
                    .unwrap_or_default();
                (
                    id.clone(),
                    Placement {
                        host_name: name.trim_end_matches('.').to_owned(),
                        dc_name: loc.datacenter,
                        cluster_name: loc.cluster,
                    },
                )
            })
            .collect())
    }

    /// Custom field key to name for fields that apply to `kind`.
    async fn custom_fields(&self, kind: &str) -> Result<HashMap<String, String>, VimError> {
        let (fields, _) = self
            .custom_fields
            .get_or_try_init(|| self.fetch_custom_fields())
            .await?;
        Ok(fields
            .iter()
            .filter(|f| f.kind.as_deref().is_none_or(|t| t == kind))
            .map(|f| (f.key.clone(), f.name.clone()))
            .collect())
    }

    async fn fetch_custom_fields(&self) -> Result<Vec<CustomField>, VimError> {
        let set = self
            .client
            .with_session(|c| async move {
                self.client
                    .retrieve_objects(
                        "CustomFieldsManager",
                        &[c.custom_fields_manager.as_str()],
                        &["field"],
                    )
                    .await
            })
            .await?;
        Ok(set
            .iter()
            .flat_map(|(_, o)| o.items("field"))
            .filter_map(|f| {
                Some(CustomField {
                    key: f.child_text("key")?.to_owned(),
                    name: f.child_text("name")?.to_owned(),
                    kind: f.child_text("managedObjectType").map(str::to_owned),
                })
            })
            .collect())
    }

    /// Display labels of the referenced alarms. Failures degrade to moid labels.
    async fn alarm_names(&self, ids: HashSet<String>) -> HashMap<String, String> {
        let (mut names, missing) = self.alarm_labels.lookup(&ids);
        let mut loaded = HashMap::new();
        for chunk in missing.chunks(ALARM_CHUNK) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            match self
                .client
                .retrieve_objects("Alarm", &refs, &["info.name", "info.systemName"])
                .await
            {
                Ok(set) => {
                    for (id, o) in set.iter() {
                        let label = mapping::alarm_label(
                            o.string("info.systemName").as_deref(),
                            o.string("info.name").as_deref(),
                            id.as_str(),
                        );
                        loaded.insert(id.as_str().to_owned(), label);
                    }
                }
                Err(e) => warn!(error = %e, "could not resolve alarm names, using ids"),
            }
        }
        self.alarm_labels.remember(&loaded);
        names.extend(loaded);
        names
    }

    async fn lookups(
        &self,
        set: &ObjectSet,
        kind: &str,
        request: &InventoryRequest,
    ) -> Result<Lookups, VimError> {
        let (custom_fields, alarm_names) = tokio::join!(
            async {
                if request.custom_attributes {
                    self.custom_fields(kind).await
                } else {
                    Ok(HashMap::new())
                }
            },
            async {
                if request.alarms {
                    self.alarm_names(
                        set.iter()
                            .flat_map(|(_, o)| mapping::alarm_ids(o))
                            .collect(),
                    )
                    .await
                } else {
                    HashMap::new()
                }
            }
        );
        Ok(Lookups {
            custom_fields: custom_fields?,
            alarm_names,
            placements: HashMap::new(),
        })
    }
}

#[async_trait]
impl InventoryRepository for VsphereGateway {
    async fn vms(&self, request: &InventoryRequest) -> Result<Vec<Vm>, RepositoryError> {
        let paths = mapping::vm_paths(request);
        let (set, (mut placements, cached)) =
            tokio::try_join!(self.objects("VirtualMachine", &paths), self.placements())?;
        let unknown_host = |known: &HashMap<MoRef, Placement>| {
            set.iter().any(|(_, o)| {
                o.moref("runtime.host")
                    .is_some_and(|(_, h)| !known.contains_key(&h))
            })
        };
        if cached && unknown_host(&placements) {
            // A host was added since the metadata was loaded.
            self.placements.invalidate().await;
            self.hierarchy.invalidate().await;
            placements = self.placements().await?.0;
        }
        let mut lookups = self.lookups(&set, "VirtualMachine", request).await?;
        lookups.placements.clone_from(placements.as_ref());
        Ok(set
            .iter()
            .map(|(id, o)| mapping::vm(id, o, request, &lookups))
            .collect())
    }

    async fn hosts(&self, request: &InventoryRequest) -> Result<Vec<Host>, RepositoryError> {
        let paths = mapping::host_paths(request);
        let (set, hierarchy) =
            tokio::try_join!(self.objects("HostSystem", &paths), self.hierarchy())?;
        let lookups = self.lookups(&set, "HostSystem", request).await?;
        Ok(set
            .iter()
            .map(|(id, o)| {
                let loc = o
                    .moref("parent")
                    .map(|(_, p)| hierarchy.locate(&p, "ClusterComputeResource"))
                    .unwrap_or_default();
                mapping::host(id, o, request, &lookups, loc.datacenter, loc.cluster)
            })
            .collect())
    }

    async fn datastores(
        &self,
        request: &InventoryRequest,
    ) -> Result<Vec<Datastore>, RepositoryError> {
        let paths = mapping::datastore_paths(request);
        let (set, hierarchy) =
            tokio::try_join!(self.objects("Datastore", &paths), self.hierarchy())?;
        let lookups = self.lookups(&set, "Datastore", request).await?;
        Ok(set
            .iter()
            .map(|(id, o)| {
                let loc = o
                    .moref("parent")
                    .map(|(_, p)| hierarchy.locate(&p, "StoragePod"))
                    .unwrap_or_default();
                mapping::datastore(id, o, request, &lookups, loc.datacenter, loc.cluster)
            })
            .collect())
    }
}

#[async_trait]
impl PerformanceRepository for VsphereGateway {
    async fn query(
        &self,
        kind: PerfEntityKind,
        entities: &[MoRef],
        counters: &[PerfCounter],
        chunk_size: usize,
    ) -> Result<Vec<PerfSample>, RepositoryError> {
        if entities.is_empty() || counters.is_empty() {
            return Ok(Vec::new());
        }
        let known = self.client.perf_counters().await?;
        let by_id: HashMap<i32, &PerfCounter> = counters
            .iter()
            .filter_map(|c| known.get(c.as_str()).map(|id| (*id, c)))
            .collect();
        let ids: Vec<i32> = by_id.keys().copied().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let entity_kind = match kind {
            PerfEntityKind::Vm => "VirtualMachine",
            PerfEntityKind::Host => "HostSystem",
        };
        let chunks: Vec<Vec<String>> = entities
            .chunks(chunk_size.max(1))
            .map(|c| c.iter().map(|e| e.as_str().to_owned()).collect())
            .collect();
        let responses: Vec<_> = stream::iter(chunks)
            .map(|chunk| {
                let ids = &ids;
                async move {
                    let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
                    self.client
                        .call(|c| requests::query_perf(&c.perf_manager, entity_kind, &refs, ids))
                        .await
                }
            })
            .buffer_unordered(PERF_CONCURRENCY)
            .try_collect()
            .await?;
        let samples = responses
            .iter()
            .flat_map(|r| samples_from(r, &by_id))
            .collect();
        Ok(samples)
    }
}

/// Sums the instance values of every requested counter series in a `QueryPerf` response.
///
/// A series without values yields `0`, like upstream (`sum([])`): dashboards keep their zero line.
fn samples_from(response: &Node, by_id: &HashMap<i32, &PerfCounter>) -> Vec<PerfSample> {
    let mut samples = Vec::new();
    for entity in response.children_named("returnval") {
        let Some(id) = entity.child_text("entity") else {
            continue;
        };
        for series in entity.children_named("value") {
            let Some(counter) = series
                .path(&["id", "counterId"])
                .and_then(|n| n.trimmed().parse::<i32>().ok())
                .and_then(|k| by_id.get(&k))
            else {
                continue;
            };
            // `Iterator::sum` of no floats is -0.0, which would be exposed as "-0".
            let value = series
                .children_named("value")
                .filter_map(|v| v.trimmed().parse::<f64>().ok())
                .fold(0.0, |acc, v| acc + v);
            samples.push(PerfSample {
                entity: MoRef::new(id),
                counter: (*counter).clone(),
                value,
            });
        }
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vim::soap::parse_response;

    fn counter(name: &str) -> PerfCounter {
        PerfCounter::parse(name).unwrap()
    }

    #[test]
    fn sums_values_and_reports_empty_series_as_zero() {
        let response = parse_response(include_str!("../../tests/fixtures/query_perf.xml")).unwrap();
        let (usagemhz, usage) = (
            counter("cpu.usagemhz.average"),
            counter("cpu.usage.average"),
        );
        let by_id = HashMap::from([(6, &usagemhz), (1, &usage)]);
        let samples = samples_from(&response, &by_id);
        assert_eq!(samples.len(), 2);
        assert_eq!(
            (
                samples[0].entity.as_str(),
                samples[0].counter.as_str(),
                samples[0].value.to_bits()
            ),
            ("vm-54", "cpu.usagemhz.average", 222f64.to_bits())
        );
        assert_eq!(
            (samples[1].counter.as_str(), samples[1].value.to_bits()),
            ("cpu.usage.average", 0f64.to_bits())
        );
    }

    mod caches {
        use secrecy::SecretString;
        use vmware_exporter_domain::ports::VmFacets;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_string_contains, method, path},
        };

        use super::*;
        use crate::vim::client::{ClientConfig, Credentials};

        fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        }

        fn ids(list: &[&str]) -> HashSet<String> {
            list.iter().map(|s| (*s).to_owned()).collect()
        }

        #[tokio::test(start_paused = true)]
        async fn alarm_labels_are_remembered_until_the_ttl_expires() {
            let cache = AlarmLabels::new(Duration::from_secs(60));
            let (known, missing) = cache.lookup(&ids(&["alarm-2", "alarm-1"]));
            assert!(known.is_empty());
            assert_eq!(
                missing,
                ["alarm-1", "alarm-2"],
                "missing ids come back sorted"
            );
            cache.remember(&labels(&[("alarm-1", "HostCpu")]));
            let (known, missing) = cache.lookup(&ids(&["alarm-1", "alarm-3"]));
            assert_eq!(
                (known, missing),
                (
                    labels(&[("alarm-1", "HostCpu")]),
                    vec!["alarm-3".to_owned()]
                )
            );
            tokio::time::advance(Duration::from_secs(61)).await;
            let (known, missing) = cache.lookup(&ids(&["alarm-1"]));
            assert!(
                known.is_empty() && missing == ["alarm-1"],
                "forgotten after the TTL"
            );
        }

        #[tokio::test]
        async fn zero_ttl_alarm_cache_remembers_nothing() {
            let cache = AlarmLabels::new(Duration::ZERO);
            cache.remember(&labels(&[("alarm-1", "X")]));
            assert!(cache.lookup(&ids(&["alarm-1"])).0.is_empty());
        }

        const REQUEST: InventoryRequest = InventoryRequest {
            vm: VmFacets {
                core: true,
                guest: false,
                snapshots: false,
            },
            custom_attributes: false,
            alarms: false,
        };

        fn xml(body: &str) -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_string(body.to_owned())
        }

        async fn on(
            server: &MockServer,
            needles: &[&str],
            response: ResponseTemplate,
            priority: u8,
        ) {
            let mut mock = Mock::given(method("POST")).and(path("/sdk"));
            for n in needles {
                mock = mock.and(body_string_contains(*n));
            }
            mock.respond_with(response)
                .with_priority(priority)
                .mount(server)
                .await;
        }

        #[tokio::test]
        async fn a_vm_on_an_unknown_host_refreshes_the_cached_placements_once() {
            const PLACEMENT: &str =
                "<pathSet>summary.config.name</pathSet><pathSet>parent</pathSet>";
            const ONLY_OTHER_HOST: &str = r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><RetrievePropertiesExResponse xmlns="urn:vim25"><returnval><objects><obj type="HostSystem">host-99</obj><propSet><name>summary.config.name</name><val>other</val></propSet></objects></returnval></RetrievePropertiesExResponse></soapenv:Body></soapenv:Envelope>"#;
            let server = MockServer::start().await;
            on(
                &server,
                &["<RetrieveServiceContent"],
                xml(include_str!("../../tests/fixtures/service_content.xml")),
                5,
            )
            .await;
            on(
                &server,
                &["<Login "],
                xml(include_str!("../../tests/fixtures/login.xml")),
                5,
            )
            .await;
            on(
                &server,
                &["<CreateContainerView"],
                xml(include_str!("../../tests/fixtures/create_view.xml")),
                5,
            )
            .await;
            on(&server, &["<DestroyView"], xml(r#"<e:Envelope xmlns:e="x"><e:Body><DestroyViewResponse/></e:Body></e:Envelope>"#), 5).await;
            on(
                &server,
                &[
                    "<RetrievePropertiesEx",
                    "<type>ClusterComputeResource</type><all>",
                ],
                xml(include_str!("../../tests/fixtures/hierarchy.xml")),
                5,
            )
            .await;
            on(
                &server,
                &["<RetrievePropertiesEx", "<type>VirtualMachine</type>"],
                xml(include_str!("../../tests/fixtures/vms_page2.xml")),
                5,
            )
            .await;
            on(&server, &["<ContinueRetrievePropertiesEx"], xml(r#"<e:Envelope xmlns:e="x"><e:Body><R xmlns="urn:vim25"/></e:Body></e:Envelope>"#), 5).await;
            // The first placement query misses the VM's host; later ones see every host.
            Mock::given(method("POST"))
                .and(path("/sdk"))
                .and(body_string_contains(PLACEMENT))
                .respond_with(xml(ONLY_OTHER_HOST))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&server)
                .await;
            on(
                &server,
                &["<RetrievePropertiesEx", PLACEMENT],
                xml(include_str!("../../tests/fixtures/hosts.xml")),
                2,
            )
            .await;

            let client = VimClient::new(
                &ClientConfig {
                    target: server.uri(),
                    ignore_ssl: true,
                    request_timeout: Duration::from_secs(5),
                },
                Credentials {
                    user: "u".into(),
                    password: SecretString::from("p".to_owned()),
                },
            )
            .unwrap();
            let gateway = VsphereGateway::new(Arc::new(client), Duration::from_secs(300));
            let placement_calls = || async {
                server
                    .received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .filter(|r| String::from_utf8_lossy(&r.body).contains(PLACEMENT))
                    .count()
            };

            // vms_page2 lists vm-60/vm-63; their hosts are not host-99, so they are unknown to the first answer
            // (fresh load, nothing to refresh) ...
            let first = gateway.vms(&REQUEST).await.unwrap();
            assert!(first.iter().all(|v| v.placement.is_none()));
            assert_eq!(placement_calls().await, 1);
            // ... and once cached, the unknown host triggers exactly one refresh.
            let second = gateway.vms(&REQUEST).await.unwrap();
            assert_eq!(
                placement_calls().await,
                2,
                "the cached copy is invalidated and loaded once more"
            );
            assert!(second.iter().any(|v| v.placement.is_some()));
            let third = gateway.vms(&REQUEST).await.unwrap();
            assert!(third.iter().any(|v| v.placement.is_some()));
            assert_eq!(placement_calls().await, 2, "now served from the cache");
        }
    }

    #[test]
    fn ignores_unrequested_counters_and_malformed_entries() {
        let xml = r#"<R>
            <returnval><entity type="VirtualMachine">vm-1</entity>
              <value><id><counterId>7</counterId></id><value>5</value></value>
              <value><id><counterId>x</counterId></id><value>5</value></value>
              <value><value>5</value></value>
              <value><id><counterId>6</counterId></id><value>1</value><value>2.5</value><value>n/a</value></value></returnval>
            <returnval><value><id><counterId>6</counterId></id><value>9</value></value></returnval></R>"#;
        let response = Node::parse(xml).unwrap();
        let c = counter("cpu.usagemhz.average");
        let samples = samples_from(&response, &HashMap::from([(6, &c)]));
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].value.to_bits(), 3.5f64.to_bits());
    }
}
