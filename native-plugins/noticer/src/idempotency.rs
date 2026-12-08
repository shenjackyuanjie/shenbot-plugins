//! 内存幂等键缓存（TTL + 有界 LRU + 请求指纹冲突检测）。

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use crate::{
    IDEMPOTENCY_MAX_ENTRIES, IDEMPOTENCY_TTL_SECONDS,
    queue::{EnqueueError, SendJob, SendQueue},
};

pub fn validate_idempotency_key(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    if raw.is_empty() || raw.len() > 128 {
        return Err("Idempotency-Key must contain 1 to 128 characters".to_owned());
    }
    if !raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err("Idempotency-Key must use printable ASCII without spaces".to_owned());
    }
    Ok(Some(raw.to_owned()))
}

pub fn send_fingerprint(path: &str, job: &SendJob) -> String {
    let mut digest = Sha256::new();
    digest.update(path.as_bytes());
    digest.update([0u8]);
    digest.update(job.room_id.to_string().as_bytes());
    digest.update([0u8]);
    digest.update(job.message.as_bytes());
    digest.update([0u8]);
    digest.update(if job.as_sticker { b"1" } else { b"0" });
    digest.update([0u8]);
    job.for_each_image(|mime, data| {
        digest.update(mime.as_bytes());
        digest.update([0u8]);
        let img_hash = Sha256::digest(data);
        digest.update(img_hash);
        digest.update([0u8]);
    });
    hex::encode(digest.finalize())
}

struct IdempotencyEntry {
    fingerprint: String,
    job: Arc<SendJob>,
    expires_at: Instant,
}

struct StoreInner {
    entries: HashMap<String, IdempotencyEntry>,
    order: VecDeque<String>,
}

pub enum IdempotencyOutcome {
    Selected(Arc<SendJob>),
    Conflict(&'static str),
    QueueError(EnqueueError),
}

pub struct IdempotencyStore {
    ttl: Duration,
    max_entries: usize,
    inner: Mutex<StoreInner>,
}

impl Default for IdempotencyStore {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(IDEMPOTENCY_TTL_SECONDS),
            IDEMPOTENCY_MAX_ENTRIES,
        )
    }
}

impl IdempotencyStore {
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            inner: Mutex::new(StoreInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.clear();
        inner.order.clear();
    }

    pub fn enqueue_or_dedup(
        &self,
        key: &str,
        fingerprint: String,
        job: Arc<SendJob>,
        queue: &SendQueue,
    ) -> IdempotencyOutcome {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.purge_expired_locked(&mut inner, now);

        if let Some(existing) = inner.entries.get_mut(key) {
            if existing.fingerprint != fingerprint {
                return IdempotencyOutcome::Conflict(
                    "idempotency key was already used for another request",
                );
            }
            existing.expires_at = now + self.ttl;
            let existing_job = existing.job.clone();
            move_to_back(&mut inner.order, key);
            return IdempotencyOutcome::Selected(existing_job);
        }

        if let Err(err) = queue.enqueue(job.clone()) {
            return IdempotencyOutcome::QueueError(err);
        }

        while inner.entries.len() >= self.max_entries {
            if let Some(oldest) = inner.order.pop_front() {
                inner.entries.remove(&oldest);
            } else {
                break;
            }
        }

        inner.order.push_back(key.to_owned());
        inner.entries.insert(
            key.to_owned(),
            IdempotencyEntry {
                fingerprint,
                job: job.clone(),
                expires_at: now + self.ttl,
            },
        );
        IdempotencyOutcome::Selected(job)
    }

    fn purge_expired_locked(&self, inner: &mut StoreInner, now: Instant) {
        let expired: Vec<String> = inner
            .entries
            .iter()
            .filter(|(_, entry)| entry.expires_at <= now)
            .map(|(k, _)| k.clone())
            .collect();
        if expired.is_empty() {
            return;
        }
        for key in &expired {
            inner.entries.remove(key);
        }
        inner.order.retain(|k| inner.entries.contains_key(k));
    }
}

fn move_to_back(order: &mut VecDeque<String>, key: &str) {
    if let Some(pos) = order.iter().position(|k| k == key)
        && let Some(item) = order.remove(pos)
    {
        order.push_back(item);
    }
}
