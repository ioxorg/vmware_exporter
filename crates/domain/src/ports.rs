//! Ports implemented by infrastructure adapters.

use async_trait::async_trait;

use crate::{
    error::RepositoryError,
    model::{Datastore, Host, Vm},
    moref::MoRef,
    perf::{PerfCounter, PerfEntityKind, PerfSample},
    tags::TagIndex,
};

/// Which VM property groups to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmFacets {
    pub core: bool,
    pub guest: bool,
    pub snapshots: bool,
}

/// What the adapter has to load. Hosts and datastores ignore `vm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryRequest {
    pub vm: VmFacets,
    pub custom_attributes: bool,
    pub alarms: bool,
}

#[async_trait]
pub trait InventoryRepository: Send + Sync {
    async fn vms(&self, request: &InventoryRequest) -> Result<Vec<Vm>, RepositoryError>;
    async fn hosts(&self, request: &InventoryRequest) -> Result<Vec<Host>, RepositoryError>;
    async fn datastores(
        &self,
        request: &InventoryRequest,
    ) -> Result<Vec<Datastore>, RepositoryError>;
}

#[async_trait]
pub trait PerformanceRepository: Send + Sync {
    /// Latest real-time sample of each counter per entity, queried in chunks of `chunk_size` entities.
    /// Counters the backend does not know are skipped.
    async fn query(
        &self,
        kind: PerfEntityKind,
        entities: &[MoRef],
        counters: &[PerfCounter],
        chunk_size: usize,
    ) -> Result<Vec<PerfSample>, RepositoryError>;
}

#[async_trait]
pub trait TagRepository: Send + Sync {
    async fn tags(&self) -> Result<TagIndex, RepositoryError>;
}
