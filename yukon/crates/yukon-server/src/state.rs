use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use rand::rngs::OsRng;
use rand::RngCore;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use yukon_proto::RelayToken;

/// Default TTL before an unpaired relay entry is evicted from memory.
pub const PENDING_RELAY_TTL: Duration = Duration::from_secs(30);

/// Metadata for an online registered remote host.
#[derive(Debug)]
pub struct HostRecord {
    pub endpoints: Vec<String>,
    pub control_tx: mpsc::Sender<RelayToken>,
    pub last_seen: Instant,
    pub connection_id: u64,
}

/// Pending zero-copy relay state waiting for both peer sockets to bind.
#[derive(Debug)]
pub struct PendingRelay {
    pub host_id: String,
    pub parked_stream: Option<TcpStream>,
    pub relay_requested: bool,
    pub created_at: Instant,
}

/// Shared in-memory registry and relay coordination state (`DashMap`, zero external DB).
pub struct ServerState {
    pub hosts: DashMap<String, HostRecord>,
    pub pending_relays: DashMap<[u8; 16], PendingRelay>,
    pub authorized_hosts: Option<HashSet<[u8; 32]>>,
    next_conn_id: AtomicU64,
}

impl ServerState {
    /// Creates a new shared `ServerState`.
    #[must_use]
    pub fn new(authorized_hosts: Option<HashSet<[u8; 32]>>) -> Arc<Self> {
        Arc::new(Self {
            hosts: DashMap::new(),
            pending_relays: DashMap::new(),
            authorized_hosts,
            next_conn_id: AtomicU64::new(1),
        })
    }

    /// Allocates a monotonically increasing connection identifier.
    #[must_use]
    pub fn next_connection_id(&self) -> u64 {
        self.next_conn_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Registers or refreshes a host record in the in-memory registry.
    pub fn register_host(
        &self,
        host_id: String,
        endpoints: Vec<String>,
        control_tx: mpsc::Sender<RelayToken>,
        connection_id: u64,
    ) {
        self.hosts.insert(
            host_id,
            HostRecord {
                endpoints,
                control_tx,
                last_seen: Instant::now(),
                connection_id,
            },
        );
    }

    /// Updates `last_seen` for an active host connection.
    pub fn touch_host(&self, host_id: &str, connection_id: u64) {
        if let Some(mut entry) = self.hosts.get_mut(host_id) {
            if entry.connection_id == connection_id {
                entry.last_seen = Instant::now();
            }
        }
    }

    /// Evicts `host_id` only if the stored record belongs to `connection_id`.
    pub fn remove_host_if_match(&self, host_id: &str, connection_id: u64) -> bool {
        self.hosts
            .remove_if(host_id, |_, record| record.connection_id == connection_id)
            .is_some()
    }

    /// Returns a sorted list of all currently registered online host IDs.
    #[must_use]
    pub fn list_host_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.hosts.iter().map(|e| e.key().clone()).collect();
        ids.sort();
        ids
    }

    /// Allocates a fresh 16-byte relay session token associated with `host_id`.
    #[must_use]
    pub fn allocate_relay_token(&self, host_id: &str) -> [u8; 16] {
        let mut token = [0u8; 16];
        loop {
            OsRng.fill_bytes(&mut token);
            if !self.pending_relays.contains_key(&token) {
                self.pending_relays.insert(
                    token,
                    PendingRelay {
                        host_id: host_id.to_owned(),
                        parked_stream: None,
                        relay_requested: false,
                        created_at: Instant::now(),
                    },
                );
                return token;
            }
        }
    }

    /// Removes pending relay entries older than [`PENDING_RELAY_TTL`].
    pub fn evict_expired_relays(&self, now: Instant) -> usize {
        let mut evicted = 0usize;
        self.pending_relays.retain(|_, pending| {
            let expired = now.saturating_duration_since(pending.created_at) >= PENDING_RELAY_TTL;
            if expired {
                evicted += 1;
            }
            !expired
        });
        evicted
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use super::{ServerState, PENDING_RELAY_TTL};

    #[test]
    fn test_host_registry_register_list_and_guarded_remove() {
        let state = ServerState::new(None);
        let (tx1, _rx1) = mpsc::channel(4);
        let (tx2, _rx2) = mpsc::channel(4);
        let (tx3, _rx3) = mpsc::channel(4);

        let c1 = state.next_connection_id();
        let c2 = state.next_connection_id();
        let c3 = state.next_connection_id();

        state.register_host("zeta".into(), vec!["10.0.0.2:21118".into()], tx1, c1);
        state.register_host("alpha".into(), vec!["10.0.0.1:21118".into()], tx2, c2);

        assert_eq!(state.list_host_ids(), vec!["alpha", "zeta"]);

        // Re-registration with newer connection_id replaces record; old connection_id must not evict it.
        state.register_host("alpha".into(), vec!["10.0.0.9:21118".into()], tx3, c3);
        assert!(!state.remove_host_if_match("alpha", c2));
        assert!(state.hosts.contains_key("alpha"));

        assert!(state.remove_host_if_match("alpha", c3));
        assert_eq!(state.list_host_ids(), vec!["zeta"]);
    }

    #[test]
    fn test_pending_relay_token_allocation_and_ttl_eviction() {
        let state = ServerState::new(None);
        let t1 = state.allocate_relay_token("work-pc");
        let t2 = state.allocate_relay_token("work-pc");
        assert_ne!(t1, t2);
        assert_eq!(state.pending_relays.len(), 2);

        // Fresh tokens are kept.
        assert_eq!(state.evict_expired_relays(Instant::now()), 0);
        assert_eq!(state.pending_relays.len(), 2);

        // Tokens older than PENDING_RELAY_TTL are evicted.
        let future = Instant::now() + PENDING_RELAY_TTL + Duration::from_secs(1);
        assert_eq!(state.evict_expired_relays(future), 2);
        assert!(state.pending_relays.is_empty());
    }
}
