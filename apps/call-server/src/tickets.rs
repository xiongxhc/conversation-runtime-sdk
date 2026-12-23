//! One-use call tickets and the count of calls in progress.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::{HeaderName, HeaderValue};
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};

pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(60);
const MAX_WAITING_TICKETS: usize = 64;

/// What the product's backend allowed. Not `Debug`: it holds the user's token.
pub(crate) struct CallGrant {
    pub(crate) call_id: String,
    pub(crate) subject: String,
    pub(crate) agent: AgentGrant,
}

pub(crate) struct AgentGrant {
    /// The whole `Authorization` value.
    pub(crate) authorization: HeaderValue,
    pub(crate) conversation_id: String,
    pub(crate) body: serde_json::Map<String, serde_json::Value>,
    pub(crate) headers: Vec<(HeaderName, HeaderValue)>,
}

type Digest = [u8; 32];

#[derive(Default)]
pub(crate) struct Tickets(Mutex<HashMap<Digest, (Instant, CallGrant)>>);

impl Tickets {
    /// `None` when too many tickets are waiting to be used.
    pub(crate) fn issue(&self, grant: CallGrant) -> Option<String> {
        let ticket = random_hex();
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        waiting.retain(|_, (expires, _)| *expires > now);
        if waiting.len() >= MAX_WAITING_TICKETS {
            return None;
        }
        waiting.insert(sha256(&ticket), (now + TICKET_LIFETIME, grant));
        Some(ticket)
    }

    pub(crate) fn redeem(&self, ticket: &str) -> Option<CallGrant> {
        let (expires, grant) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&sha256(ticket))?;
        (expires > Instant::now()).then_some(grant)
    }

    /// Drops expired grants, so a token that was never used does not stay in memory.
    pub(crate) fn sweep(&self) {
        let now = Instant::now();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, (expires, _)| *expires > now);
    }
}

pub(crate) struct CallSlots {
    max_calls: usize,
    max_per_subject: usize,
    active: Mutex<HashMap<String, usize>>,
}

/// Held for as long as a call holds anything.
pub(crate) struct CallSlot {
    slots: Arc<CallSlots>,
    subject: String,
}

impl CallSlots {
    pub(crate) fn new(max_calls: usize, max_per_subject: usize) -> Self {
        Self {
            max_calls,
            max_per_subject,
            active: Mutex::default(),
        }
    }

    pub(crate) fn take(self: &Arc<Self>, subject: &str) -> Option<CallSlot> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = active.get(subject).copied().unwrap_or(0);
        if mine >= self.max_per_subject || active.values().sum::<usize>() >= self.max_calls {
            return None;
        }
        active.insert(subject.to_owned(), mine + 1);
        Some(CallSlot {
            slots: Arc::clone(self),
            subject: subject.to_owned(),
        })
    }
}

impl Drop for CallSlot {
    fn drop(&mut self) {
        let mut active = self
            .slots
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = active.get_mut(&self.subject) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.subject);
            }
        }
    }
}

pub(crate) fn random_hex() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system random source is available");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn sha256(value: &str) -> Digest {
    let mut output = [0u8; 32];
    output.copy_from_slice(digest::digest(&digest::SHA256, value.as_bytes()).as_ref());
    output
}
