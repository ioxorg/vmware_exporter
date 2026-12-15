//! Result of one scrape: families, per-collector outcomes and the exporter's own metrics.

use std::time::Duration;

use vmware_exporter_domain::metric::MetricFamily;

/// How well a scrape went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrapeStatus {
    /// Every enabled collector succeeded (also when nothing is enabled).
    Complete,
    /// Some collectors failed; the others' metrics are still returned.
    Partial,
    /// Collectors were enabled and none succeeded.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorOutcome {
    pub name: &'static str,
    pub duration: Duration,
    /// `None` on success.
    pub error: Option<String>,
}

impl CollectorOutcome {
    pub fn succeeded(&self) -> bool {
        self.error.is_none()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScrapeReport {
    pub families: Vec<MetricFamily>,
    pub outcomes: Vec<CollectorOutcome>,
    pub duration: Duration,
}

impl ScrapeReport {
    pub fn status(&self) -> ScrapeStatus {
        let ok = self.outcomes.iter().filter(|o| o.succeeded()).count();
        match (self.outcomes.len(), ok) {
            (n, k) if n == k => ScrapeStatus::Complete,
            (_, 0) => ScrapeStatus::Failed,
            _ => ScrapeStatus::Partial,
        }
    }

    /// Scraped families followed by the exporter's own, additive metrics. `cache_age` is how old the served
    /// result is (zero when it was scraped for this request).
    pub fn with_self_metrics(mut self, version: &str, cache_age: Duration) -> Vec<MetricFamily> {
        let gauge = |name: &str, help: &str, labels: &[&str]| {
            MetricFamily::gauge(name, help, labels.iter().map(|s| (*s).to_owned()).collect())
        };
        let mut build = gauge(
            "vmware_exporter_build_info",
            "A metric with a constant '1' value labeled by version of the exporter.",
            &["version"],
        );
        let mut success = gauge(
            "vmware_exporter_scrape_success",
            "1 if every enabled collector succeeded, else 0.",
            &[],
        );
        let mut duration = gauge(
            "vmware_exporter_scrape_duration_seconds",
            "Duration of the scrape in seconds.",
            &[],
        );
        let mut age = gauge(
            "vmware_exporter_cache_age_seconds",
            "Age of the served scrape result in seconds, 0 when it was scraped for this request.",
            &[],
        );
        let mut c_success = gauge(
            "vmware_exporter_collector_success",
            "1 if the collector succeeded, else 0.",
            &["collector"],
        );
        let mut c_duration = gauge(
            "vmware_exporter_collector_duration_seconds",
            "Duration of the collector in seconds.",
            &["collector"],
        );
        // Label counts match the schemas declared just above, so these pushes cannot fail.
        let _ = build.push(vec![version.to_owned()], 1.0);
        let _ = success.push(
            vec![],
            if self.status() == ScrapeStatus::Complete {
                1.0
            } else {
                0.0
            },
        );
        let _ = duration.push(vec![], self.duration.as_secs_f64());
        let _ = age.push(vec![], cache_age.as_secs_f64());
        for o in &self.outcomes {
            let _ = c_success.push(
                vec![o.name.to_owned()],
                if o.succeeded() { 1.0 } else { 0.0 },
            );
            let _ = c_duration.push(vec![o.name.to_owned()], o.duration.as_secs_f64());
        }
        self.families
            .extend([build, success, duration, age, c_success, c_duration]);
        self.families
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(name: &'static str, error: Option<&str>) -> CollectorOutcome {
        CollectorOutcome {
            name,
            duration: Duration::from_millis(1500),
            error: error.map(str::to_owned),
        }
    }

    fn report(outcomes: Vec<CollectorOutcome>) -> ScrapeReport {
        ScrapeReport {
            families: vec![],
            outcomes,
            duration: Duration::from_secs(2),
        }
    }

    #[test]
    fn status_complete_partial_failed() {
        assert_eq!(report(vec![]).status(), ScrapeStatus::Complete);
        assert_eq!(
            report(vec![outcome("a", None), outcome("b", None)]).status(),
            ScrapeStatus::Complete
        );
        assert_eq!(
            report(vec![outcome("a", None), outcome("b", Some("x"))]).status(),
            ScrapeStatus::Partial
        );
        assert_eq!(
            report(vec![outcome("a", Some("x")), outcome("b", Some("y"))]).status(),
            ScrapeStatus::Failed
        );
    }

    #[test]
    fn self_metrics_describe_the_scrape() {
        let f = report(vec![outcome("vms", None), outcome("hosts", Some("boom"))])
            .with_self_metrics("1.2.3", Duration::from_secs(7));
        let by = |n: &str| f.iter().find(|x| x.name == n).unwrap();
        assert_eq!(
            by("vmware_exporter_build_info").samples[0].labels,
            ["1.2.3"]
        );
        assert_eq!(
            by("vmware_exporter_cache_age_seconds").samples[0]
                .value
                .to_bits(),
            7f64.to_bits()
        );
        assert_eq!(
            by("vmware_exporter_cache_age_seconds").samples[0]
                .value
                .to_bits(),
            7f64.to_bits()
        );
        assert_eq!(
            by("vmware_exporter_scrape_success").samples[0]
                .value
                .to_bits(),
            0.0f64.to_bits()
        );
        assert_eq!(
            by("vmware_exporter_scrape_duration_seconds").samples[0]
                .value
                .to_bits(),
            2.0f64.to_bits()
        );
        let cs = by("vmware_exporter_collector_success");
        assert_eq!(cs.samples.len(), 2);
        assert_eq!(
            (
                cs.samples[0].labels[0].as_str(),
                cs.samples[0].value.to_bits()
            ),
            ("vms", 1.0f64.to_bits())
        );
        assert_eq!(
            (
                cs.samples[1].labels[0].as_str(),
                cs.samples[1].value.to_bits()
            ),
            ("hosts", 0.0f64.to_bits())
        );
        assert_eq!(
            by("vmware_exporter_collector_duration_seconds").samples[1]
                .value
                .to_bits(),
            1.5f64.to_bits()
        );
    }

    #[test]
    fn complete_scrape_reports_success_one() {
        let f = report(vec![outcome("vms", None)]).with_self_metrics("v", Duration::ZERO);
        let s = f
            .iter()
            .find(|x| x.name == "vmware_exporter_scrape_success")
            .unwrap();
        assert_eq!(s.samples[0].value.to_bits(), 1.0f64.to_bits());
    }
}
