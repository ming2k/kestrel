// SPDX-License-Identifier: LGPL-2.1-or-later

//! Project monotonic station transitions into stable presentation times and
//! per-stage latency measurements. Wall-clock changes never affect timers.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kestrel_machines::station::StationSnapshot;
use kestrel_model::InterfaceName;

#[derive(Default)]
pub(super) struct StationProgress {
    pub(super) last_scan_time: u64,
    pub(super) retry_at_ms: u64,
    scan_started: Option<Instant>,
    stage_started: Option<Instant>,
}

impl StationProgress {
    pub(super) fn observe(
        &mut self,
        device: &InterfaceName,
        now: Instant,
        before: &StationSnapshot,
        after: &StationSnapshot,
    ) {
        if after.last_scan_success != before.last_scan_success {
            self.last_scan_time = after.last_scan_success.map_or(0, |_| unix_time().as_secs());
        }
        if after.retry_at != before.retry_at {
            self.retry_at_ms = after.retry_at.map_or(0, |deadline| {
                let when = unix_time().saturating_add(deadline.saturating_duration_since(now));
                u64::try_from(when.as_millis()).unwrap_or(u64::MAX)
            });
        }
        if before.scanning != after.scanning {
            if after.scanning {
                self.scan_started = Some(now);
            } else if let Some(start) = self.scan_started.take() {
                tracing::debug!(
                    %device,
                    elapsed_ms = now.duration_since(start).as_millis(),
                    generation = after.scan_generation,
                    results = after.visible.len(),
                    failure = after.last_scan_failure.as_ref().map(kestrel_model::FailureReason::code),
                    "station scan finished"
                );
            }
        }
        if before.state != after.state {
            if let Some(start) = self.stage_started.take() {
                tracing::debug!(
                    %device,
                    stage = before.state.as_str(),
                    attempt = before.attempt,
                    elapsed_ms = now.duration_since(start).as_millis(),
                    next = after.state.as_str(),
                    "station stage finished"
                );
            }
            self.stage_started = Some(now);
        }
    }
}

fn unix_time() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}
