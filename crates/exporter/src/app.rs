//! HTTP application: `/`, `/metrics` and `/healthz`.

use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::{
    Router,
    extract::{Query, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use tokio::time::Instant;
use tracing::{Instrument, info, info_span, warn};
use vmware_exporter_application::{ScrapeConfig, ScrapeReport, ScrapeService, ScrapeStatus};
use vmware_exporter_domain::error::RepositoryError;
use vmware_exporter_infrastructure::{
    config::{Config, Section, TargetError},
    connections::Connections,
    encode::encode,
};

const EXPOSITION: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Debug, thiserror::Error)]
pub enum ScrapeError {
    #[error("no vsphere_user/vsphere_password configured for this section")]
    NoCredentials,
    #[error(transparent)]
    Setup(#[from] RepositoryError),
}

/// What to scrape.
pub struct ScrapeJob<'a> {
    pub section_name: &'a str,
    pub section: &'a Section,
    pub target: &'a str,
    pub fixed_metric_names: bool,
}

/// A scrape result and how old it is.
#[derive(Debug, Clone)]
pub struct Served {
    pub report: Arc<ScrapeReport>,
    /// Zero when the scrape ran for this request.
    pub age: Duration,
}

#[async_trait]
pub trait Scraper: Send + Sync {
    async fn scrape(&self, job: ScrapeJob<'_>) -> Result<Served, ScrapeError>;
}

/// Scrapes real vSphere targets over reusable connections.
pub struct VsphereScraper {
    connections: Arc<Connections>,
}

impl VsphereScraper {
    pub fn new(connections: Arc<Connections>) -> Self {
        Self { connections }
    }
}

#[async_trait]
impl Scraper for VsphereScraper {
    async fn scrape(&self, job: ScrapeJob<'_>) -> Result<Served, ScrapeError> {
        let s = job.section;
        let (Some(user), Some(password)) = (&s.user, &s.password) else {
            return Err(ScrapeError::NoCredentials);
        };
        let connection = self.connections.get(
            job.target,
            user,
            password,
            s.ignore_ssl,
            s.scrape_timeout,
            s.metadata_ttl,
        )?;
        let service = ScrapeService::new(
            connection.inventory(),
            connection.performance(),
            connection.tags(),
        );
        let report = service
            .scrape(&ScrapeConfig {
                options: s.options,
                specs_size: s.specs_size,
                timeout: s.scrape_timeout,
                fixed_metric_names: job.fixed_metric_names,
                vm_counters: s.vm_perf_counters.clone(),
                host_counters: s.host_perf_counters.clone(),
            })
            .await;
        Ok(Served {
            report: Arc::new(report),
            age: Duration::ZERO,
        })
    }
}

/// Slots idle for longer than this are dropped.
const SLOT_IDLE: Duration = Duration::from_secs(15 * 60);
/// Upper bound on distinct (section, target) results kept.
const MAX_SLOTS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SlotKey {
    section: String,
    target: String,
}

#[derive(Default)]
struct Slot {
    last_used: std::sync::Mutex<Option<Instant>>,
    result: tokio::sync::Mutex<Option<(Instant, Arc<ScrapeReport>)>>,
}

impl Slot {
    fn last_used(&self) -> Option<Instant> {
        *self
            .last_used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Protects vSphere from repeated scrapes of the same target.
///
/// Requests for the same (section, target) are serialized: one that arrives while another is running reuses
/// its result instead of scraping again. With `cache_ttl > 0` a finished scrape is also served again for that
/// long; failed scrapes are only shared with requests that were already waiting, never replayed later.
pub struct CachedScraper {
    inner: Arc<dyn Scraper>,
    slots: std::sync::Mutex<HashMap<SlotKey, Arc<Slot>>>,
}

impl CachedScraper {
    pub fn new(inner: Arc<dyn Scraper>) -> Self {
        Self {
            inner,
            slots: std::sync::Mutex::default(),
        }
    }

    fn slot(&self, key: SlotKey, now: Instant) -> Arc<Slot> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.retain(|_, s| {
            s.last_used()
                .is_none_or(|t| now.saturating_duration_since(t) < SLOT_IDLE)
        });
        while slots.len() >= MAX_SLOTS && !slots.contains_key(&key) {
            let oldest = slots
                .iter()
                .min_by_key(|(_, s)| s.last_used())
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => slots.remove(&k),
                None => break,
            };
        }
        let slot = Arc::clone(slots.entry(key).or_default());
        *slot
            .last_used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
        slot
    }
}

#[async_trait]
impl Scraper for CachedScraper {
    async fn scrape(&self, job: ScrapeJob<'_>) -> Result<Served, ScrapeError> {
        let arrived = Instant::now();
        let ttl = job.section.cache_ttl;
        let slot = self.slot(
            SlotKey {
                section: job.section_name.to_owned(),
                target: job.target.to_owned(),
            },
            arrived,
        );
        let mut result = slot.result.lock().await;
        if let Some((at, report)) = result.as_ref() {
            let fresh_enough = report.status() != ScrapeStatus::Failed && at.elapsed() < ttl;
            if *at >= arrived || fresh_enough {
                return Ok(Served {
                    report: Arc::clone(report),
                    age: at.elapsed(),
                });
            }
        }
        let served = self.inner.scrape(job).await?;
        *result = Some((Instant::now(), Arc::clone(&served.report)));
        Ok(served)
    }
}

struct Inner {
    config: Config,
    scraper: Arc<dyn Scraper>,
    fixed_metric_names: bool,
}

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl AppState {
    pub fn new(config: Config, scraper: Arc<dyn Scraper>, fixed_metric_names: bool) -> Self {
        Self(Arc::new(Inner {
            config,
            scraper,
            fixed_metric_names,
        }))
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct MetricsQuery {
    section: Option<String>,
    target: Option<String>,
    vsphere_host: Option<String>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/metrics", get(metrics))
        .route("/healthz", get(healthz))
        .with_state(state)
}

async fn index() -> Response {
    let body = "<html>\n<head><title>VMware Exporter</title></head>\n<body>\n<h1>VMware Exporter</h1>\n<p><a href=\"/metrics\">Metrics</a></p>\n</body>\n</html>";
    ([(CONTENT_TYPE, "text/html; charset=UTF-8")], body).into_response()
}

async fn healthz() -> Response {
    (
        [(CONTENT_TYPE, "text/plain; charset=UTF-8")],
        "Server is UP",
    )
        .into_response()
}

fn text(status: StatusCode, body: impl Into<String>) -> Response {
    (
        status,
        [(CONTENT_TYPE, "text/plain; charset=UTF-8")],
        body.into(),
    )
        .into_response()
}

/// Slack on top of the section's scrape timeout before the request itself is abandoned.
const REQUEST_GRACE: Duration = Duration::from_secs(5);

async fn metrics(State(app): State<AppState>, Query(q): Query<MetricsQuery>) -> Response {
    let inner = &app.0;
    let (name, section) = inner
        .config
        .section(q.section.as_deref().unwrap_or("default"));
    let requested = q
        .target
        .as_deref()
        .filter(|t| !t.is_empty())
        .or(q.vsphere_host.as_deref());
    let target = match section.resolve_target(requested) {
        Ok(t) => t,
        Err(e @ TargetError::NoTarget) => {
            info!("no vsphere_host or target defined");
            return text(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}\n"));
        }
        Err(e @ TargetError::NotAllowed(_)) => {
            warn!(section = name, "rejected scrape target");
            return text(StatusCode::FORBIDDEN, format!("{e}\n"));
        }
    };
    let span = info_span!("scrape", section = name, target = %target);
    let job = ScrapeJob {
        section_name: name,
        section,
        target: &target,
        fixed_metric_names: inner.fixed_metric_names,
    };
    // Waiting for a scrape that is already running counts against the same limit.
    let outcome = tokio::time::timeout(
        section.scrape_timeout * 2 + REQUEST_GRACE,
        inner.scraper.scrape(job).instrument(span.clone()),
    )
    .instrument(span.clone())
    .await;
    let _guard = span.enter();
    let served = match outcome {
        Ok(Ok(served)) => served,
        Ok(Err(e)) => {
            warn!(error = %e, "scrape could not start");
            return text(StatusCode::INTERNAL_SERVER_ERROR, "# Collection failed\n");
        }
        Err(_) => {
            warn!("scrape exceeded its deadline");
            return text(StatusCode::GATEWAY_TIMEOUT, "# Collection timed out\n");
        }
    };
    let report = &served.report;
    let status = report.status();
    for o in report.outcomes.iter().filter(|o| !o.succeeded()) {
        warn!(
            collector = o.name,
            error = o.error.as_deref().unwrap_or_default(),
            "collector failed"
        );
    }
    info!(
        ?status,
        cached_for_ms = u64::try_from(served.age.as_millis()).unwrap_or(u64::MAX),
        duration_ms = u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX),
        "scrape finished"
    );
    if status == ScrapeStatus::Failed {
        return text(StatusCode::BAD_GATEWAY, "# Collection failed\n");
    }
    let body = encode(
        &report
            .as_ref()
            .clone()
            .with_self_metrics(env!("CARGO_PKG_VERSION"), served.age),
    );
    (StatusCode::OK, [(CONTENT_TYPE, EXPOSITION)], body).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use vmware_exporter_application::CollectorOutcome;

    use super::*;

    /// Inner scraper that counts calls, takes `delay` and returns a report with `failed` outcomes.
    struct Counting {
        calls: AtomicUsize,
        delay: Duration,
        fail: bool,
    }

    impl Counting {
        fn new(delay: Duration, fail: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                delay,
                fail,
            })
        }
    }

    #[async_trait]
    impl Scraper for Counting {
        async fn scrape(&self, _: ScrapeJob<'_>) -> Result<Served, ScrapeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(Served {
                report: Arc::new(ScrapeReport {
                    families: vec![],
                    outcomes: vec![CollectorOutcome {
                        name: "vms",
                        duration: Duration::ZERO,
                        error: self.fail.then(|| "boom".to_owned()),
                    }],
                    duration: Duration::ZERO,
                }),
                age: Duration::ZERO,
            })
        }
    }

    fn section(ttl: u64) -> Section {
        let yaml = format!("default:\n  cache_ttl: {ttl}\n");
        Config::from_yaml(&yaml)
            .unwrap()
            .section("default")
            .1
            .clone()
    }

    async fn scrape(cache: &CachedScraper, s: &Section, name: &str, target: &str) -> Served {
        cache
            .scrape(ScrapeJob {
                section_name: name,
                section: s,
                target,
                fixed_metric_names: false,
            })
            .await
            .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn serves_a_finished_scrape_again_within_the_ttl() {
        let inner = Counting::new(Duration::from_millis(10), false);
        let cache = CachedScraper::new(inner.clone());
        let s = section(30);
        assert_eq!(
            scrape(&cache, &s, "default", "vc").await.age,
            Duration::ZERO.max(Duration::from_millis(0))
        );
        tokio::time::advance(Duration::from_secs(20)).await;
        let again = scrape(&cache, &s, "default", "vc").await;
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert!(
            again.age >= Duration::from_secs(20) && again.age < Duration::from_secs(21),
            "{:?}",
            again.age
        );
        tokio::time::advance(Duration::from_secs(11)).await;
        scrape(&cache, &s, "default", "vc").await;
        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_ttl_every_request_scrapes_but_concurrent_ones_share() {
        let inner = Counting::new(Duration::from_secs(2), false);
        let cache = Arc::new(CachedScraper::new(inner.clone()));
        let s = Arc::new(section(0));
        let run = |cache: Arc<CachedScraper>, s: Arc<Section>| async move {
            scrape(&cache, &s, "default", "vc").await
        };
        let (a, b, c) = tokio::join!(
            run(cache.clone(), s.clone()),
            run(cache.clone(), s.clone()),
            run(cache.clone(), s.clone())
        );
        assert_eq!(
            inner.calls.load(Ordering::SeqCst),
            1,
            "three simultaneous requests, one scrape"
        );
        assert!(Arc::ptr_eq(&a.report, &b.report) && Arc::ptr_eq(&b.report, &c.report));
        tokio::time::advance(Duration::from_secs(1)).await;
        scrape(&cache, &s, "default", "vc").await;
        assert_eq!(
            inner.calls.load(Ordering::SeqCst),
            2,
            "ttl 0: a later request scrapes again"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failed_scrapes_are_shared_with_waiters_but_not_replayed() {
        let inner = Counting::new(Duration::from_secs(1), true);
        let cache = Arc::new(CachedScraper::new(inner.clone()));
        let s = Arc::new(section(60));
        let one = |cache: Arc<CachedScraper>, s: Arc<Section>| async move {
            scrape(&cache, &s, "default", "vc").await
        };
        tokio::join!(one(cache.clone(), s.clone()), one(cache.clone(), s.clone()));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(5)).await;
        scrape(&cache, &s, "default", "vc").await;
        assert_eq!(
            inner.calls.load(Ordering::SeqCst),
            2,
            "a failure is not served from the cache"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sections_and_targets_have_separate_results() {
        let inner = Counting::new(Duration::ZERO, false);
        let cache = CachedScraper::new(inner.clone());
        let s = section(60);
        scrape(&cache, &s, "default", "vc1").await;
        scrape(&cache, &s, "default", "vc2").await;
        scrape(&cache, &s, "other", "vc1").await;
        scrape(&cache, &s, "default", "vc1").await;
        assert_eq!(inner.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_and_excess_slots_are_dropped() {
        let inner = Counting::new(Duration::ZERO, false);
        let cache = CachedScraper::new(inner);
        let s = section(60);
        scrape(&cache, &s, "default", "first").await;
        tokio::time::advance(SLOT_IDLE + Duration::from_secs(1)).await;
        scrape(&cache, &s, "default", "second").await;
        assert_eq!(
            cache.slots.lock().unwrap().len(),
            1,
            "the idle slot was pruned"
        );
        for i in 0..MAX_SLOTS + 10 {
            scrape(&cache, &s, "default", &format!("t{i}")).await;
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert_eq!(cache.slots.lock().unwrap().len(), MAX_SLOTS);
    }

    #[tokio::test]
    async fn errors_from_the_inner_scraper_pass_through() {
        struct Broken;
        #[async_trait]
        impl Scraper for Broken {
            async fn scrape(&self, _: ScrapeJob<'_>) -> Result<Served, ScrapeError> {
                Err(ScrapeError::NoCredentials)
            }
        }
        let cache = CachedScraper::new(Arc::new(Broken));
        let s = section(0);
        let err = cache
            .scrape(ScrapeJob {
                section_name: "d",
                section: &s,
                target: "t",
                fixed_metric_names: false,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ScrapeError::NoCredentials));
    }
}
