//! One authenticated connection per (target, user), reused across scrapes.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use secrecy::{ExposeSecret, SecretString};
use tracing::debug;
use vmware_exporter_domain::{
    error::RepositoryError,
    ports::{InventoryRepository, PerformanceRepository, TagRepository},
};

use crate::{
    tags::RestTagClient,
    vim::{
        client::{ClientConfig, Credentials, VimClient, sdk_url},
        error::VimError,
        gateway::VsphereGateway,
    },
};

/// Idle connections older than this are logged out and dropped.
pub const IDLE_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    target: String,
    user: String,
    ignore_ssl: bool,
    metadata_ttl: Duration,
}

/// The ports of one vSphere target.
#[derive(Debug)]
pub struct Connection {
    gateway: Arc<VsphereGateway>,
    tags: Arc<RestTagClient>,
}

impl Connection {
    pub fn inventory(&self) -> Arc<dyn InventoryRepository> {
        self.gateway.clone()
    }

    pub fn performance(&self) -> Arc<dyn PerformanceRepository> {
        self.gateway.clone()
    }

    pub fn tags(&self) -> Arc<dyn TagRepository> {
        self.tags.clone()
    }
}

struct Entry {
    connection: Arc<Connection>,
    last_used: Instant,
}

#[derive(Default)]
pub struct Connections {
    entries: Mutex<HashMap<Key, Entry>>,
}

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connections").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Connections {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the cached connection or builds one (no network I/O happens until first use).
    pub fn get(
        &self,
        target: &str,
        user: &str,
        password: &SecretString,
        ignore_ssl: bool,
        request_timeout: Duration,
        metadata_ttl: Duration,
    ) -> Result<Arc<Connection>, RepositoryError> {
        let key = Key {
            target: target.to_owned(),
            user: user.to_owned(),
            ignore_ssl,
            metadata_ttl,
        };
        let mut entries = lock(&self.entries);
        if let Some(e) = entries.get_mut(&key) {
            e.last_used = Instant::now();
            return Ok(Arc::clone(&e.connection));
        }
        let config = ClientConfig {
            target: target.to_owned(),
            ignore_ssl,
            request_timeout,
        };
        let client = VimClient::new(
            &config,
            Credentials {
                user: user.to_owned(),
                password: SecretString::from(password.expose_secret().to_owned()),
            },
        )
        .map_err(|e: VimError| RepositoryError::from(e))?;
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(ignore_ssl)
            .timeout(request_timeout)
            .build()
            .map_err(|e| RepositoryError::Unavailable(e.without_url().to_string()))?;
        let base = sdk_url(target).trim_end_matches("/sdk").to_owned();
        let connection = Arc::new(Connection {
            gateway: Arc::new(VsphereGateway::new(Arc::new(client), metadata_ttl)),
            tags: RestTagClient::new(
                http,
                base,
                user.to_owned(),
                SecretString::from(password.expose_secret().to_owned()),
            ),
        });
        entries.insert(
            key,
            Entry {
                connection: Arc::clone(&connection),
                last_used: Instant::now(),
            },
        );
        Ok(connection)
    }

    /// Removes connections unused for `ttl`; returns how many were dropped.
    pub async fn evict_idle(&self, ttl: Duration) -> usize {
        let stale: Vec<Arc<Connection>> = {
            let mut entries = lock(&self.entries);
            let keys: Vec<Key> = entries
                .iter()
                .filter(|(_, e)| e.last_used.elapsed() > ttl)
                .map(|(k, _)| k.clone())
                .collect();
            keys.iter()
                .filter_map(|k| entries.remove(k))
                .map(|e| e.connection)
                .collect()
        };
        for c in &stale {
            c.gateway.client().logout().await;
        }
        if !stale.is_empty() {
            debug!(count = stale.len(), "evicted idle vSphere connections");
        }
        stale.len()
    }

    /// Logs out of every session (graceful shutdown).
    pub async fn close_all(&self) {
        let all: Vec<Arc<Connection>> = lock(&self.entries)
            .drain()
            .map(|(_, e)| e.connection)
            .collect();
        for c in all {
            c.gateway.client().logout().await;
        }
    }

    pub fn len(&self) -> usize {
        lock(&self.entries).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pw() -> SecretString {
        SecretString::from("p".to_owned())
    }

    #[test]
    fn reuses_connections_per_target_and_user() {
        let c = Connections::new();
        let t = Duration::from_secs(5);
        let a = c.get("vc1", "u", &pw(), true, t, t).unwrap();
        let b = c.get("vc1", "u", &pw(), true, t, t).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let other_target = c.get("vc2", "u", &pw(), true, t, t).unwrap();
        let other_user = c.get("vc1", "v", &pw(), true, t, t).unwrap();
        let other_tls = c.get("vc1", "u", &pw(), false, t, t).unwrap();
        let other_ttl = c.get("vc1", "u", &pw(), true, t, Duration::ZERO).unwrap();
        assert!(!Arc::ptr_eq(&a, &other_ttl));
        assert!(
            !Arc::ptr_eq(&a, &other_target)
                && !Arc::ptr_eq(&a, &other_user)
                && !Arc::ptr_eq(&a, &other_tls)
        );
        assert_eq!(c.len(), 5);
        assert!(!c.is_empty());
        assert!(format!("{c:?}").contains("Connections"));
    }

    #[test]
    fn connection_exposes_all_three_ports() {
        let c = Connections::new();
        let conn = c
            .get(
                "vc",
                "u",
                &pw(),
                true,
                Duration::from_secs(1),
                Duration::from_secs(300),
            )
            .unwrap();
        let _ = (conn.inventory(), conn.performance(), conn.tags());
        assert!(format!("{conn:?}").contains("Connection"));
    }

    #[tokio::test]
    async fn evicts_only_idle_connections() {
        let c = Connections::new();
        c.get(
            "vc",
            "u",
            &pw(),
            true,
            Duration::from_secs(1),
            Duration::from_secs(300),
        )
        .unwrap();
        assert_eq!(c.evict_idle(Duration::from_secs(3600)).await, 0);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(c.evict_idle(Duration::ZERO).await, 1);
        assert!(c.is_empty());
    }

    #[tokio::test]
    async fn close_all_empties_the_registry() {
        let c = Connections::new();
        c.get(
            "vc",
            "u",
            &pw(),
            true,
            Duration::from_secs(1),
            Duration::from_secs(300),
        )
        .unwrap();
        c.close_all().await;
        assert!(c.is_empty());
    }
}
