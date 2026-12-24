//! Single-use Host-bound consent token registry and RAII audio-mute counter.
//!
//! Tokens are generated via OS CSPRNG (`getrandom`), stored by SHA-256 digest,
//! bound to `(plugin_id, request_hash, epoch, expires_at)`, compared in
//! constant time via `subtle::ConstantTimeEq`, and atomically consumed on the
//! first valid verification.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const MAX_ACTIVE_TOKENS: usize = 4096;

#[derive(Debug, Clone)]
struct ConsentTokenEntry {
    plugin_digest: [u8; 32],
    plugin_id: String,
    request_hash_digest: [u8; 32],
    epoch: u64,
    expires_at: Instant,
}

/// RAII counter guard keeping desktop audio muted while any consent prompt is active.
///
/// Safe to hold across `.await` points because it only owns atomic counters.
pub struct AudioMuteGuard {
    counter: Arc<AtomicUsize>,
    mute_epoch: Arc<AtomicU64>,
}

impl Drop for AudioMuteGuard {
    fn drop(&mut self) {
        // Bump mute epoch BEFORE decrementing the active mute counter so any reader
        // observing `audio_muted() == false` is guaranteed to see the new epoch and
        // discard any PCM frame queued prior to the Approval Window opening.
        self.mute_epoch.fetch_add(1, Ordering::SeqCst);
        let prev = self.counter.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(prev > 0, "AudioMuteGuard counter underflow");
    }
}

/// Host-side registry of single-use consent approval tokens and concurrent audio mute state.
pub struct ConsentTokenRegistry {
    tokens: StdMutex<HashMap<[u8; 32], ConsentTokenEntry>>,
    audio_mute_count: Arc<AtomicUsize>,
    audio_mute_epoch: Arc<AtomicU64>,
}

impl Default for ConsentTokenRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsentTokenRegistry {
    pub fn new() -> Self {
        Self {
            tokens: StdMutex::new(HashMap::new()),
            audio_mute_count: Arc::new(AtomicUsize::new(0)),
            audio_mute_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Mints a single-use consent token bound to `(plugin_id, request_hash, epoch)`
    /// with the supplied time-to-live.
    pub fn mint(&self, plugin_id: &str, request_hash: &str, epoch: u64, ttl: Duration) -> String {
        let token = generate_token_hex();
        let token_digest = sha256_bytes(token.as_bytes());
        let now = Instant::now();
        let expires_at = now.checked_add(ttl).unwrap_or(now);

        let entry = ConsentTokenEntry {
            plugin_digest: sha256_bytes(plugin_id.as_bytes()),
            plugin_id: plugin_id.to_string(),
            request_hash_digest: sha256_bytes(request_hash.as_bytes()),
            epoch,
            expires_at,
        };

        let mut guard = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, existing| existing.expires_at > now);
        if guard.len() >= MAX_ACTIVE_TOKENS {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, e)| e.expires_at)
                .map(|(k, _)| *k)
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(token_digest, entry);
        token
    }

    /// Verifies and atomically consumes a single-use consent token.
    ///
    /// Fails closed on unknown/replayed token, expired TTL, wrong `plugin_id`,
    /// wrong `request_hash`, or epoch mismatch.
    pub fn verify_and_consume(
        &self,
        plugin_id: &str,
        request_hash: &str,
        current_epoch: u64,
        token: &str,
    ) -> Result<(), String> {
        if plugin_id.trim().is_empty() || request_hash.trim().is_empty() || token.trim().is_empty()
        {
            return Err("consent token verification requires non-empty parameters".into());
        }

        let token_digest = sha256_bytes(token.as_bytes());
        let plugin_digest = sha256_bytes(plugin_id.as_bytes());
        let request_hash_digest = sha256_bytes(request_hash.as_bytes());
        let now = Instant::now();

        let mut guard = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, existing| existing.expires_at > now);

        let Some(entry) = guard.get(&token_digest) else {
            return Err("consent token is unknown, expired, or already consumed".into());
        };

        if !bool::from(entry.plugin_digest.ct_eq(&plugin_digest)) {
            return Err("consent token plugin mismatch".into());
        }
        if !bool::from(entry.request_hash_digest.ct_eq(&request_hash_digest)) {
            return Err("consent token request hash mismatch".into());
        }
        if entry.epoch != current_epoch {
            return Err("consent token invalidated by desktop epoch change".into());
        }
        if now >= entry.expires_at {
            guard.remove(&token_digest);
            return Err("consent token expired".into());
        }

        guard.remove(&token_digest);
        Ok(())
    }

    /// Returns `true` while one or more [`AudioMuteGuard`] instances are held.
    pub fn audio_muted(&self) -> bool {
        self.audio_mute_count.load(Ordering::SeqCst) > 0
    }

    /// Monotonic counter incremented whenever an Approval Window mute guard is
    /// acquired or released, enabling audio streams to purge pre-buffered frames.
    pub fn audio_mute_epoch(&self) -> u64 {
        self.audio_mute_epoch.load(Ordering::SeqCst)
    }

    /// Acquires an RAII mute guard; audio stays muted until the last guard drops.
    pub fn acquire_audio_mute(&self) -> AudioMuteGuard {
        self.audio_mute_count.fetch_add(1, Ordering::SeqCst);
        self.audio_mute_epoch.fetch_add(1, Ordering::SeqCst);
        AudioMuteGuard {
            counter: Arc::clone(&self.audio_mute_count),
            mute_epoch: Arc::clone(&self.audio_mute_epoch),
        }
    }

    /// Revokes all live consent tokens minted for `plugin_id`.
    pub fn revoke_plugin(&self, plugin_id: &str) {
        let mut guard = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, entry| entry.plugin_id != plugin_id);
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn generate_token_hex() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        let fallback = uuid::Uuid::new_v4();
        let digest = sha256_bytes(fallback.as_bytes());
        bytes.copy_from_slice(&digest);
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_token_single_use_and_invalidated_by_epoch_bump_or_hash_mismatch() {
        let registry = ConsentTokenRegistry::new();
        let token = registry.mint(
            "agistack.opensky",
            "sha256:action-hash-1",
            1,
            Duration::from_secs(30),
        );
        assert_eq!(token.len(), 64);

        // Wrong request hash fails.
        assert!(registry
            .verify_and_consume("agistack.opensky", "sha256:wrong-hash", 1, &token)
            .is_err());

        // Wrong plugin ID fails.
        assert!(registry
            .verify_and_consume("agistack.other", "sha256:action-hash-1", 1, &token)
            .is_err());

        // Epoch bump from 1 -> 2 fails.
        assert!(registry
            .verify_and_consume("agistack.opensky", "sha256:action-hash-1", 2, &token)
            .is_err());

        // Valid verification succeeds exactly once.
        assert!(registry
            .verify_and_consume("agistack.opensky", "sha256:action-hash-1", 1, &token)
            .is_ok());

        // Immediate replay fails.
        assert!(registry
            .verify_and_consume("agistack.opensky", "sha256:action-hash-1", 1, &token)
            .is_err());

        // AudioMuteGuard toggles audio_muted() and stays muted across overlapping guards.
        assert!(!registry.audio_muted());
        let guard1 = registry.acquire_audio_mute();
        assert!(registry.audio_muted());
        let guard2 = registry.acquire_audio_mute();
        assert!(registry.audio_muted());
        drop(guard1);
        assert!(registry.audio_muted());
        drop(guard2);
        assert!(!registry.audio_muted());
    }

    #[test]
    fn consent_token_zero_ttl_and_plugin_revoke_fail_closed() {
        let registry = ConsentTokenRegistry::new();
        let expired = registry.mint("agistack.opensky", "hash-exp", 1, Duration::ZERO);
        assert!(registry
            .verify_and_consume("agistack.opensky", "hash-exp", 1, &expired)
            .is_err());

        let active = registry.mint("agistack.opensky", "hash-rev", 1, Duration::from_secs(30));
        registry.revoke_plugin("agistack.opensky");
        assert!(registry
            .verify_and_consume("agistack.opensky", "hash-rev", 1, &active)
            .is_err());
    }
}
