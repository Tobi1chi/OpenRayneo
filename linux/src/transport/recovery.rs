// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Reconnect policy for the BLE data link, mirroring `RFCOMMTransport.swift`:
//! a burst of 3 attempts (immediate, +1s, +3s) inside a 45s budget, then — only
//! once the link has ever been ready — a fresh burst every 60s. Suspension
//! cancels pending and future retries; an explicit `connect()` re-enables them.

use crate::types::BridgeError;
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Tunable timings (defaults are the frozen product values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPolicy {
    pub attempts: u32,
    /// Delay before attempt `n + 2` (attempt 1 is immediate).
    pub backoff: Vec<Duration>,
    pub budget: Duration,
    pub steady_interval: Duration,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            backoff: vec![Duration::from_secs(1), Duration::from_secs(3)],
            budget: Duration::from_secs(45),
            steady_interval: Duration::from_secs(60),
        }
    }
}

/// What the recovery driver must do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryDecision {
    /// Wait `delay`, then run burst attempt `attempt` (1-based).
    RetryAfter { delay: Duration, attempt: u32 },
    /// Burst exhausted after a previous success: wait, then start a new burst.
    SteadyStateAfter(Duration),
    /// Burst exhausted and the link was never ready: stop.
    GiveUp,
    /// Recovery is suspended: stop.
    Suspended,
    /// Superseded by a newer link loss or an explicit connect: stop.
    Cancelled,
    /// An attempt succeeded.
    Recovered,
}

#[derive(Debug, Clone, Copy)]
struct Burst {
    started: Instant,
    failures: u32,
}

/// Pure recovery state machine; time is injected for deterministic tests.
#[derive(Debug)]
pub struct RecoverySupervisor {
    policy: RecoveryPolicy,
    has_ever_connected: bool,
    suspended: bool,
    token: u64,
    burst: Option<Burst>,
}

impl Default for RecoverySupervisor {
    fn default() -> Self {
        Self::new(RecoveryPolicy::default())
    }
}

impl RecoverySupervisor {
    pub fn new(policy: RecoveryPolicy) -> Self {
        Self {
            policy,
            has_ever_connected: false,
            suspended: false,
            token: 0,
            burst: None,
        }
    }

    pub fn has_ever_connected(&self) -> bool {
        self.has_ever_connected
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Identifies the current recovery epoch; stale drivers compare against it.
    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn is_current(&self, token: u64) -> bool {
        !self.suspended && self.token == token
    }

    /// Link became ready (explicit connect or a recovery attempt).
    pub fn on_connected(&mut self) {
        self.has_ever_connected = true;
        self.burst = None;
    }

    /// Explicit `connect()`: clears suspension and supersedes running drivers.
    pub fn resume_explicit(&mut self) {
        self.suspended = false;
        self.token += 1;
        self.burst = None;
    }

    /// Cancels pending and future retries until the next explicit connect.
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.token += 1;
        self.burst = None;
    }

    /// Link dropped: supersede older drivers and open a new burst.
    pub fn on_link_lost(&mut self, now: Instant) -> RecoveryDecision {
        if self.suspended {
            return RecoveryDecision::Suspended;
        }
        self.token += 1;
        self.start_burst(now)
    }

    /// Starts a burst (also used when a steady-state wait elapses).
    pub fn start_burst(&mut self, now: Instant) -> RecoveryDecision {
        if self.suspended {
            return RecoveryDecision::Suspended;
        }
        self.burst = Some(Burst {
            started: now,
            failures: 0,
        });
        RecoveryDecision::RetryAfter {
            delay: Duration::ZERO,
            attempt: 1,
        }
    }

    /// Records a failed attempt and returns the next step.
    pub fn on_attempt_failed(&mut self, now: Instant) -> RecoveryDecision {
        if self.suspended {
            return RecoveryDecision::Suspended;
        }
        let Some(mut burst) = self.burst else {
            return self.exhausted();
        };
        burst.failures += 1;
        self.burst = Some(burst);
        if burst.failures < self.policy.attempts {
            let index = (burst.failures - 1) as usize;
            let delay = self.policy.backoff.get(index).copied().unwrap_or_default();
            if now.saturating_duration_since(burst.started) + delay < self.policy.budget {
                return RecoveryDecision::RetryAfter {
                    delay,
                    attempt: burst.failures + 1,
                };
            }
        }
        self.exhausted()
    }

    fn exhausted(&mut self) -> RecoveryDecision {
        self.burst = None;
        if self.has_ever_connected {
            RecoveryDecision::SteadyStateAfter(self.policy.steady_interval)
        } else {
            RecoveryDecision::GiveUp
        }
    }
}

/// Async driver: runs `attempt` according to the supervisor until the link is
/// recovered, recovery gives up, or the epoch is suspended/superseded. `cancel`
/// is notified by `suspend_recovery()`/`connect()` to cut waits short.
pub async fn drive_recovery<F, Fut>(
    supervisor: &Mutex<RecoverySupervisor>,
    cancel: &Notify,
    mut attempt: F,
) -> RecoveryDecision
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), BridgeError>>,
{
    let (mut decision, token) = {
        let mut sup = supervisor.lock().unwrap();
        (sup.on_link_lost(Instant::now()), sup.token())
    };
    loop {
        let (delay, steady) = match decision {
            RecoveryDecision::RetryAfter { delay, .. } => (delay, false),
            RecoveryDecision::SteadyStateAfter(delay) => (delay, true),
            other => return other,
        };
        if !delay.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = cancel.notified() => {}
            }
        }
        {
            let mut sup = supervisor.lock().unwrap();
            if sup.is_suspended() {
                return RecoveryDecision::Suspended;
            }
            if !sup.is_current(token) {
                return RecoveryDecision::Cancelled;
            }
            if steady {
                decision = sup.start_burst(Instant::now());
                continue;
            }
        }
        match attempt().await {
            Ok(()) => {
                let mut sup = supervisor.lock().unwrap();
                if !sup.is_current(token) {
                    return if sup.is_suspended() {
                        RecoveryDecision::Suspended
                    } else {
                        RecoveryDecision::Cancelled
                    };
                }
                sup.on_connected();
                return RecoveryDecision::Recovered;
            }
            Err(err) => {
                tracing::warn!(error = %err, "BLE recovery attempt failed");
                let mut sup = supervisor.lock().unwrap();
                if !sup.is_current(token) {
                    return if sup.is_suspended() {
                        RecoveryDecision::Suspended
                    } else {
                        RecoveryDecision::Cancelled
                    };
                }
                decision = sup.on_attempt_failed(Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn recovery_supervisor_backoff_budget_steady_state_and_suspend() {
        let t0 = Instant::now();
        let mut sup = RecoverySupervisor::default();
        assert!(!sup.has_ever_connected());

        // Never connected: one burst (0s, +1s, +3s), then give up.
        assert_eq!(
            sup.on_link_lost(t0),
            RecoveryDecision::RetryAfter {
                delay: Duration::ZERO,
                attempt: 1
            }
        );
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(2)),
            RecoveryDecision::RetryAfter {
                delay: secs(1),
                attempt: 2
            }
        );
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(5)),
            RecoveryDecision::RetryAfter {
                delay: secs(3),
                attempt: 3
            }
        );
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(10)),
            RecoveryDecision::GiveUp
        );

        // Ever connected: exhausted burst becomes a 60s steady-state retry.
        sup.on_connected();
        assert!(sup.has_ever_connected());
        let token_before = sup.token();
        sup.on_link_lost(t0);
        assert!(!sup.is_current(token_before));
        sup.on_attempt_failed(t0 + secs(1));
        sup.on_attempt_failed(t0 + secs(3));
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(8)),
            RecoveryDecision::SteadyStateAfter(secs(60))
        );
        // Steady retry opens a brand-new burst.
        assert_eq!(
            sup.start_burst(t0 + secs(68)),
            RecoveryDecision::RetryAfter {
                delay: Duration::ZERO,
                attempt: 1
            }
        );

        // 45s budget: a slow first attempt leaves no room for the 3s backoff.
        sup.on_link_lost(t0);
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(30)),
            RecoveryDecision::RetryAfter {
                delay: secs(1),
                attempt: 2
            }
        );
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(42)),
            RecoveryDecision::SteadyStateAfter(secs(60))
        );
        sup.on_link_lost(t0);
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(44)),
            RecoveryDecision::SteadyStateAfter(secs(60))
        );

        // Suspend cancels pending and future retries; explicit connect clears it.
        sup.on_link_lost(t0);
        let token = sup.token();
        sup.suspend();
        assert!(sup.is_suspended() && !sup.is_current(token));
        assert_eq!(
            sup.on_attempt_failed(t0 + secs(1)),
            RecoveryDecision::Suspended
        );
        assert_eq!(sup.on_link_lost(t0), RecoveryDecision::Suspended);
        assert_eq!(sup.start_burst(t0), RecoveryDecision::Suspended);
        assert!(sup.has_ever_connected(), "suspension keeps history");
        sup.resume_explicit();
        assert!(!sup.is_suspended());
        assert!(matches!(
            sup.on_link_lost(t0),
            RecoveryDecision::RetryAfter { attempt: 1, .. }
        ));
    }

    fn fast_policy() -> RecoveryPolicy {
        RecoveryPolicy {
            attempts: 3,
            backoff: vec![Duration::from_millis(5), Duration::from_millis(10)],
            budget: Duration::from_secs(5),
            steady_interval: Duration::from_millis(20),
        }
    }

    #[tokio::test]
    async fn drive_recovery_retries_then_recovers_and_honours_suspend() {
        let sup = Arc::new(Mutex::new(RecoverySupervisor::new(fast_policy())));
        let cancel = Arc::new(Notify::new());
        sup.lock().unwrap().on_connected();

        // Fails 4 times (one full burst + 1 in the steady burst), then succeeds.
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let outcome = drive_recovery(&sup, &cancel, move || {
            let n = c.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 4 {
                    Err(BridgeError::service_unavailable("down"))
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert_eq!(outcome, RecoveryDecision::Recovered);
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        // Suspension during a steady-state wait stops the driver without attempts.
        let calls = Arc::new(AtomicU32::new(0));
        let (s2, n2, c2) = (sup.clone(), cancel.clone(), calls.clone());
        let task = tokio::spawn(async move {
            drive_recovery(&s2, &n2, move || {
                c2.fetch_add(1, Ordering::SeqCst);
                async { Err(BridgeError::service_unavailable("down")) }
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        sup.lock().unwrap().suspend();
        cancel.notify_waiters();
        assert_eq!(task.await.unwrap(), RecoveryDecision::Suspended);
        let after = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            after,
            "no retries after suspend"
        );
    }

    #[tokio::test]
    async fn drive_recovery_does_not_record_success_when_suspended_mid_attempt() {
        let sup = Arc::new(Mutex::new(RecoverySupervisor::new(fast_policy())));
        let cancel = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let gate = Arc::new(Notify::new());
        assert!(!sup.lock().unwrap().has_ever_connected());

        let (s2, n2, e2, g2) = (sup.clone(), cancel.clone(), entered.clone(), gate.clone());
        let task = tokio::spawn(async move {
            drive_recovery(&s2, &n2, move || {
                let (entered, gate) = (e2.clone(), g2.clone());
                async move {
                    entered.notify_one();
                    gate.notified().await;
                    Ok(())
                }
            })
            .await
        });

        entered.notified().await;
        sup.lock().unwrap().suspend();
        cancel.notify_waiters();
        gate.notify_one();

        assert_eq!(task.await.unwrap(), RecoveryDecision::Suspended);
        assert!(
            !sup.lock().unwrap().has_ever_connected(),
            "suspended attempt must not record recovery success"
        );
    }

    #[tokio::test]
    async fn interrupt_data_channel_triggers_recovery_and_keeps_history() {
        use crate::transport::tests::{install_fake_link, next_event, RecordingSink};
        use crate::transport::BleTransport;
        use crate::types::{BleTransportConfig, GlassesTransport, InboundEvent};

        let t = BleTransport::new(BleTransportConfig::default());
        let mut rx = t.subscribe_inbound();
        assert_eq!(t.send_frame(vec![1]).await.unwrap_err().status, 503);
        t.suspend_recovery().await;
        assert!(t.diagnostics().recovery_suspended);
        t.inner.supervisor.lock().unwrap().on_connected();
        let sink = Arc::new(RecordingSink::default());
        let _feed = install_fake_link(&t, sink.clone());
        t.interrupt_data_channel().await;
        assert!(sink.released.load(Ordering::SeqCst));
        assert!(matches!(
            next_event(&mut rx).await,
            InboundEvent::ConnectionLost { .. }
        ));
        assert!(!t.diagnostics().data_channel_ready);
        assert!(t.inner.supervisor.lock().unwrap().has_ever_connected());
        // The aborted reader must not report a second, stale loss.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err());
        let generation = t.diagnostics().connection_generation;
        let _feed = install_fake_link(&t, Arc::new(RecordingSink::default()));
        assert_eq!(t.diagnostics().connection_generation, generation + 1);
    }
}
