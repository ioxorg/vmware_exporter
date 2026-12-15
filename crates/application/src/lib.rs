//! Scrape use case: runs the enabled collectors concurrently and assembles the metric set.

pub mod report;
pub mod scrape;

pub use report::{CollectorOutcome, ScrapeReport, ScrapeStatus};
pub use scrape::{ScrapeConfig, ScrapeService};
