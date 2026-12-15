//! The scrape use case. Orchestration only: business rules live in the domain.

use std::{collections::HashMap, sync::Arc, time::Duration};

use tokio::time::{Instant, timeout_at};
use tracing::{Instrument, info_span, warn};
use vmware_exporter_domain::{
    catalog::{Catalog, fix_typos},
    error::{RepositoryError, SchemaError},
    model::{Datastore, Host, Vm},
    moref::MoRef,
    options::ScrapeOptions,
    perf::{PerfCounter, PerfEntityKind, PerfSample},
    ports::{
        InventoryRepository, InventoryRequest, PerformanceRepository, TagRepository, VmFacets,
    },
    power::PowerState,
    project::Projector,
    registry::{Registry, Schemas},
    tags::TagIndex,
};

use crate::report::{CollectorOutcome, ScrapeReport};

#[derive(Debug, Clone)]
pub struct ScrapeConfig {
    pub options: ScrapeOptions,
    /// Entities per performance query.
    pub specs_size: usize,
    /// Bound for the whole scrape: every outbound call shares this deadline.
    pub timeout: Duration,
    /// Rename the two upstream typos (`uncommited`, `provisoned`).
    pub fixed_metric_names: bool,
    /// Counters queried for powered-on VMs; empty disables VM performance metrics.
    pub vm_counters: Vec<PerfCounter>,
    /// Counters queried for powered-on hosts; empty disables host performance metrics.
    pub host_counters: Vec<PerfCounter>,
}

impl ScrapeConfig {
    /// Every upstream counter for both VMs and hosts.
    pub fn all_counters() -> (Vec<PerfCounter>, Vec<PerfCounter>) {
        let parse = |kind: PerfEntityKind| {
            kind.counters()
                .iter()
                .filter_map(|c| PerfCounter::parse(c).ok())
                .collect()
        };
        (parse(PerfEntityKind::Vm), parse(PerfEntityKind::Host))
    }
}

pub struct ScrapeService {
    inventory: Arc<dyn InventoryRepository>,
    performance: Arc<dyn PerformanceRepository>,
    tags: Arc<dyn TagRepository>,
    catalog: Catalog,
}

/// Everything the collectors returned.
struct Fetched {
    vms: Option<Run<Vec<Vm>>>,
    hosts: Option<Run<Vec<Host>>>,
    datastores: Option<Run<Vec<Datastore>>>,
    tags: Option<Run<TagIndex>>,
    vm_perf: Option<Run<Vec<PerfSample>>>,
    host_perf: Option<Run<Vec<PerfSample>>>,
}

/// A finished collector call.
struct Run<T> {
    name: &'static str,
    duration: Duration,
    result: Result<T, RepositoryError>,
}

impl<T> Run<T> {
    fn outcome(&self, projection: &Result<(), SchemaError>) -> CollectorOutcome {
        let error = match (&self.result, projection) {
            (Err(e), _) => Some(e.to_string()),
            (Ok(_), Err(e)) => Some(format!("internal error: {e}")),
            (Ok(_), Ok(())) => None,
        };
        CollectorOutcome {
            name: self.name,
            duration: self.duration,
            error,
        }
    }
}

async fn run<T>(
    enabled: bool,
    name: &'static str,
    deadline: Instant,
    fut: impl std::future::Future<Output = Result<T, RepositoryError>>,
) -> Option<Run<T>> {
    if !enabled {
        return None;
    }
    let started = Instant::now();
    let result = timeout_at(deadline, fut)
        .instrument(info_span!("collector", name))
        .await
        .unwrap_or(Err(RepositoryError::Timeout));
    if let Err(e) = &result {
        warn!(collector = name, error = %e, "collector failed");
    }
    Some(Run {
        name,
        duration: started.elapsed(),
        result,
    })
}

fn ok<T>(run: Option<&Run<T>>) -> Option<&T> {
    run.and_then(|r| r.result.as_ref().ok())
}

fn powered_on<'a>(ids: impl Iterator<Item = (&'a MoRef, Option<PowerState>, bool)>) -> Vec<MoRef> {
    ids.filter(|(_, state, eligible)| *eligible && *state == Some(PowerState::PoweredOn))
        .map(|(id, _, _)| id.clone())
        .collect()
}

impl ScrapeService {
    pub fn new(
        inventory: Arc<dyn InventoryRepository>,
        performance: Arc<dyn PerformanceRepository>,
        tags: Arc<dyn TagRepository>,
    ) -> Self {
        Self {
            inventory,
            performance,
            tags,
            catalog: Catalog::standard(),
        }
    }

    async fn perf(
        &self,
        kind: PerfEntityKind,
        ids: Vec<MoRef>,
        cfg: &ScrapeConfig,
        deadline: Instant,
        enabled: bool,
        name: &'static str,
    ) -> Option<Run<Vec<PerfSample>>> {
        let counters = match kind {
            PerfEntityKind::Vm => &cfg.vm_counters,
            PerfEntityKind::Host => &cfg.host_counters,
        };
        if counters.is_empty() {
            return None;
        }
        if ids.is_empty() {
            return enabled.then_some(Run {
                name,
                duration: Duration::ZERO,
                result: Ok(Vec::new()),
            });
        }
        run(
            enabled,
            name,
            deadline,
            self.performance.query(kind, &ids, counters, cfg.specs_size),
        )
        .await
    }

    /// Collects everything enabled in `cfg`; failures of single collectors never fail the whole scrape.
    #[tracing::instrument(skip_all)]
    pub async fn scrape(&self, cfg: &ScrapeConfig) -> ScrapeReport {
        let started = Instant::now();
        let deadline = started + cfg.timeout;
        let o = &cfg.options;
        let c = &o.collect;
        let request = InventoryRequest {
            vm: VmFacets {
                core: c.vms,
                guest: c.vmguests,
                snapshots: c.snapshots,
            },
            custom_attributes: o.fetch_custom_attributes,
            alarms: o.fetch_alarms,
        };

        let (vms, hosts, datastores, tags) = tokio::join!(
            run(
                c.any_vm_data(),
                "vms",
                deadline,
                self.inventory.vms(&request)
            ),
            run(c.hosts, "hosts", deadline, self.inventory.hosts(&request)),
            run(
                c.datastores,
                "datastores",
                deadline,
                self.inventory.datastores(&request)
            ),
            run(o.fetch_tags, "tags", deadline, self.tags.tags()),
        );

        let vm_ids = powered_on(
            ok(vms.as_ref())
                .into_iter()
                .flatten()
                .map(|v: &Vm| (&v.id, v.power_state, v.host.is_some())),
        );
        let host_ids = powered_on(
            ok(hosts.as_ref())
                .into_iter()
                .flatten()
                .map(|h: &Host| (&h.id, h.power_state, true)),
        );
        let (vm_perf, host_perf) = tokio::join!(
            self.perf(
                PerfEntityKind::Vm,
                vm_ids,
                cfg,
                deadline,
                c.vms && vms.as_ref().is_some_and(|r| r.result.is_ok()),
                "vm_perf"
            ),
            self.perf(
                PerfEntityKind::Host,
                host_ids,
                cfg,
                deadline,
                c.hosts && hosts.as_ref().is_some_and(|r| r.result.is_ok()),
                "host_perf"
            ),
        );

        self.assemble(
            cfg,
            &Fetched {
                vms,
                hosts,
                datastores,
                tags,
                vm_perf,
                host_perf,
            },
            started,
        )
    }

    /// Projects what was fetched into families and per-collector outcomes.
    fn assemble(&self, cfg: &ScrapeConfig, f: &Fetched, started: Instant) -> ScrapeReport {
        let o = &cfg.options;
        let (vms, hosts, datastores, tags) = (&f.vms, &f.hosts, &f.datastores, &f.tags);
        let (vm_perf, host_perf) = (&f.vm_perf, &f.host_perf);
        let empty_vms: Vec<Vm> = Vec::new();
        let empty_hosts: Vec<Host> = Vec::new();
        let empty_ds: Vec<Datastore> = Vec::new();
        let (vm_list, host_list, ds_list) = (
            ok(vms.as_ref()).unwrap_or(&empty_vms),
            ok(hosts.as_ref()).unwrap_or(&empty_hosts),
            ok(datastores.as_ref()).unwrap_or(&empty_ds),
        );
        let tag_index = ok(tags.as_ref()).cloned().unwrap_or_default();

        let schemas = Schemas::new(o, vm_list, host_list, ds_list);
        let projector = Projector::new(&schemas, o);
        let mut registry = Registry::new(&self.catalog, o, &schemas);

        let vm_projection = (|| -> Result<(), SchemaError> {
            for vm in vm_list {
                projector.vm(&mut registry, vm, &tag_index)?;
            }
            Ok(())
        })();
        let host_projection = host_list
            .iter()
            .try_for_each(|h| projector.host(&mut registry, h, &tag_index));
        let ds_projection = ds_list
            .iter()
            .try_for_each(|d| projector.datastore(&mut registry, d, &tag_index));
        let vm_perf_projection = project_perf(
            &mut registry,
            PerfEntityKind::Vm,
            &vm_list
                .iter()
                .map(|v| (v.id.clone(), projector.vm_labels(v, &tag_index)))
                .collect(),
            ok(vm_perf.as_ref()),
        );
        let host_perf_projection = project_perf(
            &mut registry,
            PerfEntityKind::Host,
            &host_list
                .iter()
                .map(|h| (h.id.clone(), projector.host_labels(h, &tag_index)))
                .collect(),
            ok(host_perf.as_ref()),
        );

        let ok_unit: Result<(), SchemaError> = Ok(());
        let mut outcomes = Vec::new();
        outcomes.extend(vms.as_ref().map(|r| r.outcome(&vm_projection)));
        outcomes.extend(vm_perf.as_ref().map(|r| r.outcome(&vm_perf_projection)));
        outcomes.extend(hosts.as_ref().map(|r| r.outcome(&host_projection)));
        outcomes.extend(host_perf.as_ref().map(|r| r.outcome(&host_perf_projection)));
        outcomes.extend(datastores.as_ref().map(|r| r.outcome(&ds_projection)));
        outcomes.extend(tags.as_ref().map(|r| r.outcome(&ok_unit)));

        let mut families = registry.into_families();
        if cfg.fixed_metric_names {
            fix_typos(&mut families);
        }
        ScrapeReport {
            families,
            outcomes,
            duration: started.elapsed(),
        }
    }
}

fn project_perf(
    registry: &mut Registry,
    kind: PerfEntityKind,
    labels: &HashMap<MoRef, Vec<String>>,
    samples: Option<&Vec<PerfSample>>,
) -> Result<(), SchemaError> {
    samples.map_or(Ok(()), |s| Projector::perf(registry, kind, labels, s))
}

#[cfg(test)]
mod tests;
