//! Performance counters and samples.

use crate::{error::SchemaError, moref::MoRef};

/// Counter id in `group.name.rollup` form, e.g. `cpu.usagemhz.average`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PerfCounter(String);

impl PerfCounter {
    pub fn parse(raw: &str) -> Result<Self, SchemaError> {
        let mut parts = raw.split('.');
        let valid = matches!(
            (parts.next(), parts.next(), parts.next(), parts.next()),
            (Some(a), Some(b), Some(c), None) if !a.is_empty() && !b.is_empty() && !c.is_empty()
        );
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(SchemaError::InvalidCounter(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `vmware_vm_` + counter with `.` replaced by `_`, case preserved.
    pub fn metric_name(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.0.replace('.', "_"))
    }
}

/// Which entity type a performance query targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerfEntityKind {
    Vm,
    Host,
}

impl PerfEntityKind {
    /// Prefix of the metric names produced for this kind.
    pub const fn metric_prefix(self) -> &'static str {
        match self {
            Self::Vm => "vmware_vm_",
            Self::Host => "vmware_host_",
        }
    }

    /// Counters collected for this kind.
    pub const fn counters(self) -> &'static [&'static str] {
        match self {
            Self::Vm => VM_COUNTERS,
            Self::Host => HOST_COUNTERS,
        }
    }
}

pub const VM_COUNTERS: &[&str] = &[
    "cpu.ready.summation",
    "cpu.maxlimited.summation",
    "cpu.usage.average",
    "cpu.usagemhz.average",
    "cpu.costop.summation",
    "cpu.idle.summation",
    "cpu.demand.average",
    "mem.usage.average",
    "mem.consumed.average",
    "mem.active.average",
    "mem.swapped.average",
    "mem.vmmemctl.average",
    "disk.maxTotalLatency.latest",
    "disk.usage.average",
    "disk.read.average",
    "disk.write.average",
    "net.received.average",
    "net.transmitted.average",
    "net.multicastRx.summation",
    "net.multicastTx.summation",
    "net.broadcastTx.summation",
    "net.broadcastRx.summation",
    "net.droppedRx.summation",
    "net.droppedTx.summation",
];

pub const HOST_COUNTERS: &[&str] = &[
    "cpu.costop.summation",
    "cpu.demand.average",
    "cpu.idle.summation",
    "cpu.ready.summation",
    "cpu.swapwait.summation",
    "cpu.usage.average",
    "cpu.usagemhz.average",
    "cpu.used.summation",
    "disk.read.average",
    "disk.write.average",
    "mem.active.average",
    "mem.latency.average",
    "mem.swapin.average",
    "mem.swapinRate.average",
    "mem.swapout.average",
    "mem.swapoutRate.average",
    "mem.vmmemctl.average",
    "net.bytesRx.average",
    "net.bytesTx.average",
    "net.droppedRx.summation",
    "net.droppedTx.summation",
    "net.errorsRx.summation",
    "net.errorsTx.summation",
    "net.usage.average",
];

/// One real-time sample of one counter of one entity (sum of the returned instance values).
#[derive(Debug, Clone, PartialEq)]
pub struct PerfSample {
    pub entity: MoRef,
    pub counter: PerfCounter,
    pub value: f64,
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn parses_three_part_counter() {
        let c = PerfCounter::parse("cpu.usagemhz.average").unwrap();
        assert_eq!(c.as_str(), "cpu.usagemhz.average");
    }

    #[rstest]
    #[case("")]
    #[case("cpu")]
    #[case("cpu.usage")]
    #[case("cpu..average")]
    #[case("a.b.c.d")]
    fn rejects_malformed_counters(#[case] raw: &str) {
        assert_eq!(
            PerfCounter::parse(raw),
            Err(SchemaError::InvalidCounter(raw.to_owned()))
        );
    }

    #[test]
    fn metric_name_replaces_dots_and_keeps_case() {
        let c = PerfCounter::parse("disk.maxTotalLatency.latest").unwrap();
        assert_eq!(
            c.metric_name("vmware_vm_"),
            "vmware_vm_disk_maxTotalLatency_latest"
        );
    }

    #[test]
    fn counter_lists_have_24_valid_unique_entries() {
        for kind in [PerfEntityKind::Vm, PerfEntityKind::Host] {
            let list = kind.counters();
            assert_eq!(list.len(), 24);
            assert!(list.iter().all(|c| PerfCounter::parse(c).is_ok()));
            let unique: std::collections::BTreeSet<_> = list.iter().collect();
            assert_eq!(unique.len(), 24);
        }
    }

    #[test]
    fn prefixes_match_kind() {
        assert_eq!(PerfEntityKind::Vm.metric_prefix(), "vmware_vm_");
        assert_eq!(PerfEntityKind::Host.metric_prefix(), "vmware_host_");
    }
}
