//! Small async TTL cell with single-flight initialization.

use std::{future::Future, sync::Arc, time::Duration};

use tokio::{sync::Mutex, time::Instant};

/// Holds one value for `ttl`. Concurrent callers wait for the one that is loading instead of loading again.
/// A zero `ttl` disables caching (every call loads).
pub struct TtlCell<T> {
    ttl: Duration,
    slot: Mutex<Option<(Instant, Arc<T>)>>,
}

impl<T> std::fmt::Debug for TtlCell<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtlCell")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl<T> TtlCell<T> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            slot: Mutex::new(None),
        }
    }

    /// Returns the value and whether it came from the cache. Errors are never cached.
    pub async fn get_or_try_init<E, Fut>(
        &self,
        init: impl FnOnce() -> Fut,
    ) -> Result<(Arc<T>, bool), E>
    where
        Fut: Future<Output = Result<T, E>>,
    {
        let mut slot = self.slot.lock().await;
        if let Some((at, value)) = slot.as_ref() {
            if at.elapsed() < self.ttl {
                return Ok((Arc::clone(value), true));
            }
        }
        let value = Arc::new(init().await?);
        if !self.ttl.is_zero() {
            *slot = Some((Instant::now(), Arc::clone(&value)));
        }
        Ok((value, false))
    }

    /// Forgets the value so the next call loads again.
    pub async fn invalidate(&self) {
        *self.slot.lock().await = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn load(counter: &AtomicUsize) -> std::future::Ready<Result<usize, String>> {
        std::future::ready(Ok(counter.fetch_add(1, Ordering::SeqCst) + 1))
    }

    #[tokio::test(start_paused = true)]
    async fn serves_from_cache_until_the_ttl_expires() {
        let (cell, n) = (TtlCell::new(Duration::from_secs(10)), AtomicUsize::new(0));
        assert_eq!(*cell.get_or_try_init(|| load(&n)).await.unwrap().0, 1);
        let (v, cached) = cell.get_or_try_init(|| load(&n)).await.unwrap();
        assert_eq!((*v, cached), (1, true));
        tokio::time::advance(Duration::from_secs(11)).await;
        let (v, cached) = cell.get_or_try_init(|| load(&n)).await.unwrap();
        assert_eq!((*v, cached), (2, false));
    }

    #[tokio::test]
    async fn zero_ttl_never_caches() {
        let (cell, n) = (TtlCell::new(Duration::ZERO), AtomicUsize::new(0));
        cell.get_or_try_init(|| load(&n)).await.unwrap();
        cell.get_or_try_init(|| load(&n)).await.unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn errors_are_not_cached() {
        let cell: TtlCell<u8> = TtlCell::new(Duration::from_secs(60));
        assert_eq!(
            cell.get_or_try_init(|| async { Err::<u8, _>("boom") })
                .await
                .unwrap_err(),
            "boom"
        );
        assert_eq!(
            *cell
                .get_or_try_init(|| async { Ok::<_, &str>(7) })
                .await
                .unwrap()
                .0,
            7
        );
    }

    #[tokio::test]
    async fn invalidate_forces_a_reload() {
        let (cell, n) = (TtlCell::new(Duration::from_secs(60)), AtomicUsize::new(0));
        cell.get_or_try_init(|| load(&n)).await.unwrap();
        cell.invalidate().await;
        assert_eq!(*cell.get_or_try_init(|| load(&n)).await.unwrap().0, 2);
        assert!(format!("{cell:?}").contains("TtlCell"));
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_callers_share_one_load() {
        let (cell, n) = (
            Arc::new(TtlCell::new(Duration::from_secs(60))),
            Arc::new(AtomicUsize::new(0)),
        );
        let tasks: Vec<_> = (0..5)
            .map(|_| {
                let (cell, n) = (Arc::clone(&cell), Arc::clone(&n));
                tokio::spawn(async move {
                    cell.get_or_try_init(|| async {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        load(&n).await
                    })
                    .await
                    .map(|(v, _)| *v)
                })
            })
            .collect();
        for t in tasks {
            assert_eq!(t.await.unwrap().unwrap(), 1);
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }
}
