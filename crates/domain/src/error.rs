//! Domain and port error types.

/// Violations of the metric catalog / label schema (programming or data-shape errors).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    #[error("metric `{0}` is not instantiated in the registry")]
    UnknownMetric(String),
    #[error("metric `{name}` expects {expected} label values, got {actual}")]
    LabelCount {
        name: String,
        expected: usize,
        actual: usize,
    },
    #[error("invalid performance counter name `{0}`, expected `group.name.rollup`")]
    InvalidCounter(String),
}

/// Failures reported by repository ports. Adapters map their transport errors into these.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RepositoryError {
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("operation timed out")]
    Timeout,
    #[error("backend unavailable: {0}")]
    Unavailable(String),
    #[error("unexpected backend response: {0}")]
    Protocol(String),
}
