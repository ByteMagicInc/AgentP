//! Shared rate-limit handling for one batch of audio downloads.
//!
//! A batch is one podcast, so its episodes nearly always come from one host and
//! a refusal of any of them applies to all. [`TransferGate`] therefore holds the
//! back-off for the whole batch: the first rate-limited response pauses every
//! episode, and from then on they download one at a time. When responses carry the
//! host's remaining quota ([`Quota`]), the gate also holds new requests before the
//! quota runs out, so the host has nothing to refuse.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;

use super::data::{DownloadEvent, SimultaneousDownloads};
use super::quota::{Quota, parse_wait};

/// Times one episode is requested again after a rate-limited response.
pub const MAX_RATE_LIMIT_RETRIES: u32 = 5;

/// Longest wait the batch sits through. A host asking for more is not retried,
/// because an earlier request would only be refused again.
pub const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(5 * 60);

/// Whether the response is a host asking for fewer requests: a 429, or a 503 that
/// names a wait in `Retry-After`. A bare 503 may be one broken file, which must not slow
/// the rest of the batch.
pub fn is_rate_limit(status: StatusCode, headers: &HeaderMap) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::SERVICE_UNAVAILABLE && retry_after(headers).is_some())
}

/// How long to wait before retry number `attempt` (from 0): the response's
/// `Retry-After`, or else the time until its exhausted quota resets, or else 2
/// seconds doubling each time.
pub fn retry_wait(headers: &HeaderMap, attempt: u32) -> Duration {
    retry_after(headers)
        .or_else(|| {
            Quota::from_headers(headers, Utc::now())
                .filter(|quota| quota.remaining == 0 && !quota.resets_in.is_zero())
                .map(|quota| quota.resets_in)
        })
        .unwrap_or_else(|| Duration::from_secs(2u64.saturating_pow(attempt + 1)))
}

/// The wait `Retry-After` asks for. Zero counts as none: some CDNs send it on every
/// response, and retrying a refusal at once would use up the retries in a moment.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    parse_wait(value, Utc::now()).filter(|wait| !wait.is_zero())
}

/// The requests the host still allows before `resets_at`.
struct Allowance {
    remaining: u64,
    resets_at: Instant,
}

#[derive(Default)]
struct GateState {
    rate_limited: bool,
    resume_at: Option<Instant>,
    refusal: Option<String>,
    allowance: Option<Allowance>,
    /// Requests sent whose response has not arrived, which the host's latest count
    /// may not include yet.
    unanswered: u64,
    /// Whether a task already told the user about the current quota hold.
    hold_reported: bool,
}

impl GateState {
    /// Count one request against the allowance, or return when it resets if none is
    /// left.
    fn take_request(&mut self, now: Instant) -> Result<(), Instant> {
        self.allowance
            .take_if(|allowance| allowance.resets_at <= now);
        if let Some(allowance) = &mut self.allowance {
            if allowance.remaining == 0 {
                return Err(allowance.resets_at);
            }
            allowance.remaining -= 1;
        }
        self.unanswered += 1;
        Ok(())
    }
}

/// Admits a batch's audio transfers, several at a time until the host rate
/// limits and one at a time afterwards.
///
/// A transfer holds its permit from before the request until the audio is on
/// disk. Running alone means holding every permit, so the transfers already
/// under way finish before the first retry is sent.
pub struct TransferGate {
    slots: Arc<Semaphore>,
    capacity: u32,
    state: Mutex<GateState>,
}

impl TransferGate {
    pub fn new(simultaneous: SimultaneousDownloads) -> Self {
        let capacity = simultaneous.get();
        Self {
            slots: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn acquire(&self, permits: u32) -> OwnedSemaphorePermit {
        Arc::clone(&self.slots)
            .acquire_many_owned(permits)
            .await
            .expect("the transfer semaphore is never closed")
    }

    /// Wait for a turn to download. The limit is checked again once a permit
    /// arrives, because the batch may have been rate limited in the meantime.
    pub async fn admit(&self) -> OwnedSemaphorePermit {
        if !self.state().rate_limited {
            let permit = self.acquire(1).await;
            if !self.state().rate_limited {
                return permit;
            }
        }
        self.admit_alone().await
    }

    async fn admit_alone(&self) -> OwnedSemaphorePermit {
        let permit = self.acquire(self.capacity).await;
        self.wait_out_pause().await;
        permit
    }

    async fn wait_out_pause(&self) {
        let resume_at = self.state().resume_at;
        if let Some(resume_at) = resume_at {
            tokio::time::sleep_until(resume_at).await;
        }
    }

    /// Wait until the host's quota allows another request and count it. Fails with
    /// the reason once the batch has stopped sending requests.
    pub async fn begin_request(
        &self,
        tx: &mpsc::UnboundedSender<DownloadEvent>,
    ) -> Result<(), String> {
        let mut reporting = false;
        loop {
            let now = Instant::now();
            let resets_at = {
                let mut state = self.state();
                let turn = match &state.refusal {
                    Some(reason) => Err(reason.clone()),
                    None => Ok(state.take_request(now)),
                };
                match turn {
                    Ok(Err(resets_at)) => {
                        if !state.hold_reported {
                            state.hold_reported = true;
                            reporting = true;
                            let _ = tx.send(DownloadEvent::QuotaReached {
                                wait: resets_at - now,
                            });
                        }
                        resets_at
                    }
                    ended => {
                        if reporting {
                            state.hold_reported = false;
                            let _ = tx.send(DownloadEvent::QuotaReset);
                        }
                        return ended.map(|_| ());
                    }
                }
            };
            tokio::time::sleep_until(resets_at).await;
        }
    }

    /// Record that a request was answered, with its headers, or failed. A quota that
    /// resets later than [`MAX_RATE_LIMIT_WAIT`] is not acted on: it is only a hint,
    /// and the host's own refusal decides whether the batch stops.
    pub fn end_request(&self, headers: Option<&HeaderMap>) {
        let mut state = self.state();
        state.unanswered -= 1;
        if let Some(quota) = headers.and_then(|headers| Quota::from_headers(headers, Utc::now())) {
            state.allowance = (quota.resets_in <= MAX_RATE_LIMIT_WAIT).then(|| Allowance {
                remaining: quota.remaining.saturating_sub(state.unanswered),
                resets_at: Instant::now() + quota.resets_in,
            });
        }
    }

    /// Pause the whole batch for `wait` after a rate-limited response. The pause
    /// replaces any allowance, because it already waits for the quota. Returns
    /// whether to tell the user: the rest of the burst that was refused together
    /// adds nothing to the first refusal.
    pub fn pause(&self, permit: &OwnedSemaphorePermit, wait: Duration) -> bool {
        let resume_at = Instant::now() + wait;
        let mut state = self.state();
        let first = !std::mem::replace(&mut state.rate_limited, true);
        state.allowance = None;
        state.resume_at = state.resume_at.max(Some(resume_at));
        first || self.is_alone(permit)
    }

    /// Trade `permit` for a turn alone once the pause is over. An episode already
    /// alone keeps its turn, so its retries are not interleaved with others.
    pub async fn readmit(&self, permit: OwnedSemaphorePermit) -> OwnedSemaphorePermit {
        if self.is_alone(&permit) {
            self.wait_out_pause().await;
            return permit;
        }
        drop(permit);
        self.admit_alone().await
    }

    fn is_alone(&self, permit: &OwnedSemaphorePermit) -> bool {
        permit.num_permits() == self.capacity as usize
    }

    /// Stop sending requests for this batch; `reason` is what every remaining
    /// episode reports.
    pub fn refuse(&self, reason: String) {
        self.state().refusal.get_or_insert(reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect()
    }

    fn gate() -> TransferGate {
        TransferGate::new(SimultaneousDownloads::default())
    }

    #[test]
    fn retry_wait_prefers_retry_after_then_the_quota_reset() {
        let wait = |pairs| retry_wait(&headers(pairs), 0).as_secs();

        assert_eq!(
            wait(&[("retry-after", "7"), ("ratelimit", r#""default";r=0;t=50"#)]),
            7
        );
        assert_eq!(wait(&[("ratelimit", r#""default";r=0;t=50"#)]), 50);
        assert_eq!(wait(&[("ratelimit", r#""default";r=9;t=50"#)]), 2);
        assert_eq!(wait(&[("retry-after", "0")]), 2, "zero names no wait");
    }

    #[test]
    fn only_a_503_that_names_a_wait_is_a_rate_limit() {
        let limited = |status, pairs| is_rate_limit(status, &headers(pairs));

        assert!(limited(StatusCode::TOO_MANY_REQUESTS, &[]));
        assert!(limited(
            StatusCode::SERVICE_UNAVAILABLE,
            &[("retry-after", "5")]
        ));
        assert!(!limited(
            StatusCode::SERVICE_UNAVAILABLE,
            &[("retry-after", "0")]
        ));
        assert!(!limited(StatusCode::SERVICE_UNAVAILABLE, &[]));
    }

    #[tokio::test]
    async fn the_allowance_leaves_room_for_unanswered_requests() {
        let gate = gate();
        let (tx, _rx) = mpsc::unbounded_channel();
        for _ in 0..3 {
            gate.begin_request(&tx).await.unwrap();
        }
        gate.end_request(Some(&headers(&[("ratelimit", r#""default";r=3;t=60"#)])));

        let mut state = gate.state();
        let now = Instant::now();
        assert!(state.take_request(now).is_ok());
        assert!(
            state.take_request(now).is_err(),
            "two of the three left belong to requests still unanswered"
        );
        assert!(state.take_request(now + Duration::from_secs(61)).is_ok());
    }

    #[tokio::test]
    async fn a_far_off_quota_reset_does_not_hold_the_batch() {
        let gate = gate();
        let (tx, mut rx) = mpsc::unbounded_channel();
        gate.begin_request(&tx).await.unwrap();
        gate.end_request(Some(&headers(&[("ratelimit", r#""daily";r=0;t=36000"#)])));

        gate.begin_request(&tx).await.unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn wait_doubles_when_the_host_names_none() {
        let waits: Vec<u64> = (0..MAX_RATE_LIMIT_RETRIES)
            .map(|attempt| retry_wait(&HeaderMap::new(), attempt).as_secs())
            .collect();
        assert_eq!(waits, [2, 4, 8, 16, 32]);
    }

    #[tokio::test]
    async fn a_pause_holds_back_every_later_transfer() {
        let gate = gate();
        let started = Instant::now();
        let permit = gate.admit().await;
        assert!(gate.pause(&permit, Duration::from_millis(50)));
        drop(permit);

        let permit = gate.admit().await;
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(gate.is_alone(&permit));
    }
}
