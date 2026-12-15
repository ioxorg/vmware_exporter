//! Measurements produced by a scrape. Rendering to any exposition format lives in the outer layers.

use crate::error::SchemaError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Gauge,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub labels: Vec<String>,
    pub value: f64,
}

/// A named set of samples sharing one label schema.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricFamily {
    pub name: String,
    pub help: String,
    pub kind: MetricKind,
    pub label_names: Vec<String>,
    pub samples: Vec<Sample>,
}

impl MetricFamily {
    pub fn gauge(
        name: impl Into<String>,
        help: impl Into<String>,
        label_names: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            help: help.into(),
            kind: MetricKind::Gauge,
            label_names,
            samples: Vec::new(),
        }
    }

    /// Adds a sample; the number of label values must match the schema.
    pub fn push(&mut self, labels: Vec<String>, value: f64) -> Result<(), SchemaError> {
        if labels.len() != self.label_names.len() {
            return Err(SchemaError::LabelCount {
                name: self.name.clone(),
                expected: self.label_names.len(),
                actual: labels.len(),
            });
        }
        self.samples.push(Sample { labels, value });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family() -> MetricFamily {
        MetricFamily::gauge("m", "help", vec!["a".into(), "b".into()])
    }

    #[test]
    fn push_accepts_matching_label_count() {
        let mut f = family();
        f.push(vec!["1".into(), "2".into()], 3.0).unwrap();
        assert_eq!(f.samples.len(), 1);
        assert_eq!(f.kind, MetricKind::Gauge);
    }

    #[test]
    fn push_rejects_wrong_label_count() {
        let mut f = family();
        assert_eq!(
            f.push(vec!["1".into()], 3.0),
            Err(SchemaError::LabelCount {
                name: "m".into(),
                expected: 2,
                actual: 1
            })
        );
        assert_eq!(f.samples.len(), 0);
    }
}
