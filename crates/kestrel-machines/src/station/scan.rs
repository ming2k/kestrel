// SPDX-License-Identifier: LGPL-2.1-or-later

//! Scan ownership, the full-list cache and the one-channel resume probe.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kestrel_model::{Bss, FailureReason, ProfileId, SCAN_CACHE_TTL};

use super::{Intent, Station, StationCommand, StationState, StationTimer, policy};

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
enum Pending {
    #[default]
    None,
    Full,
    Probe {
        profile: ProfileId,
        frequency: u32,
        full_requested: bool,
    },
}

#[derive(Debug, Default)]
pub(super) struct Scans {
    pending: Pending,
    pub(super) generation: u64,
    pub(super) visible: Arc<[Bss]>,
    pub(super) last_success: Option<Instant>,
    pub(super) last_failure: Option<FailureReason>,
    resume_channel: Option<(ProfileId, u32)>,
    // A probe may confirm the AP for the current link but is never a
    // substitute for the full network list.
    probe_results: Vec<Bss>,
}

impl Scans {
    pub(super) const fn in_progress(&self) -> bool {
        !matches!(self.pending, Pending::None)
    }

    pub(super) fn fresh(&self, now: Instant) -> bool {
        self.last_failure.is_none()
            && self
                .last_success
                .is_some_and(|at| now.saturating_duration_since(at) < SCAN_CACHE_TTL)
    }

    pub(super) fn association_candidates(&self) -> &[Bss] {
        if self.probe_results.is_empty() {
            &self.visible
        } else {
            &self.probe_results
        }
    }

    pub(super) fn invalidate(&mut self) {
        if matches!(
            self.pending,
            Pending::Full
                | Pending::Probe {
                    full_requested: true,
                    ..
                }
        ) {
            self.generation = self.generation.saturating_add(1);
            self.last_failure = Some(FailureReason::DeviceUnavailable);
        }
        self.pending = Pending::None;
        self.visible = Arc::default();
        self.probe_results.clear();
        self.last_success = None;
    }

    // Unsolicited supplicant updates are not acknowledgements. Refresh
    // only measurements on APs we have seen in a completed request.
    pub(super) fn refresh_measurements(&mut self, updates: &[Bss]) {
        if self.visible.is_empty() && self.probe_results.is_empty() {
            return;
        }
        let by_address: HashMap<_, _> = updates.iter().map(|bss| (bss.bssid, bss)).collect();
        for current in Arc::make_mut(&mut self.visible)
            .iter_mut()
            .chain(&mut self.probe_results)
        {
            if let Some(bss) = by_address.get(&current.bssid)
                && bss.ssid == current.ssid
                && bss.security == current.security
            {
                current.signal = bss.signal;
                current.frequency = bss.frequency;
            }
        }
    }
}

impl Station {
    pub(super) fn remember_channel(&mut self) {
        self.scans.resume_channel = self.state.profile().zip(
            self.connected_bss()
                .map(|bss| bss.frequency)
                .filter(|f| *f > 0),
        );
    }

    fn probe_eligible(&self, now: Instant, id: ProfileId) -> bool {
        self.state == StationState::Idle
            && self.autoconnect_wanted()
            && !self.excluded(now, id)
            && self.profiles.get(&id).is_some_and(|target| {
                target.autoconnect
                    && !target.hidden
                    && !self.profiles.values().any(|p| {
                        p.autoconnect && p.priority > target.priority && !self.excluded(now, p.id)
                    })
            })
    }

    pub(super) fn resume(&mut self, now: Instant) {
        if let Some((profile, frequency)) = self.scans.resume_channel.take()
            && self.probe_eligible(now, profile)
        {
            self.scans.pending = Pending::Probe {
                profile,
                frequency,
                full_requested: false,
            };
            self.out.push(StationCommand::ScanFrequency(frequency));
            self.arm(
                StationTimer::Scan,
                self.config.scan_timeout.min(PROBE_TIMEOUT),
            );
        } else {
            self.tick(now, true);
        }
    }

    pub(super) fn probe_finished(&mut self, now: Instant, result: Result<Vec<Bss>, FailureReason>) {
        let Pending::Probe {
            profile,
            frequency,
            full_requested,
        } = self.scans.pending
        else {
            return;
        };
        self.scans.pending = Pending::None;
        self.timers.cancel(StationTimer::Scan);
        if full_requested {
            self.start_scan();
            return;
        }
        if self.probe_eligible(now, profile)
            && let Ok(mut seen) = result
        {
            seen.retain(|bss| {
                bss.frequency == frequency && policy::matches(&self.profiles[&profile], bss)
            });
            if !seen.is_empty() {
                self.scans.probe_results = seen;
                self.intent = Intent::Automatic;
                self.begin(profile);
            }
        }
        if self.state == StationState::Idle && self.autoconnect_wanted() {
            self.start_scan();
        }
    }

    pub(super) fn reset_rescan(&mut self) {
        self.rescan_delay = self.config.rescan_min;
        self.timers.cancel(StationTimer::Rescan);
    }

    pub(super) fn user_scan(&mut self) {
        if self.active() {
            self.reset_rescan();
            self.start_scan();
        }
    }

    pub(super) fn start_scan(&mut self) {
        match &mut self.scans.pending {
            Pending::None => {
                self.scans.pending = Pending::Full;
                self.out.push(StationCommand::Scan);
                self.arm(StationTimer::Scan, self.config.scan_timeout);
            }
            Pending::Probe { full_requested, .. } => *full_requested = true,
            Pending::Full => {}
        }
    }

    pub(super) fn scan_timeout(&mut self, now: Instant) {
        let reason = FailureReason::Timeout("scan".to_owned());
        if matches!(self.scans.pending, Pending::Probe { .. }) {
            self.probe_finished(now, Err(reason));
        } else {
            self.scan_finished(now, Err(reason));
        }
    }

    pub(super) fn scan_finished(&mut self, now: Instant, result: Result<Vec<Bss>, FailureReason>) {
        if !matches!(self.scans.pending, Pending::Full) {
            return;
        }
        self.scans.pending = Pending::None;
        self.timers.cancel(StationTimer::Scan);
        self.scans.generation = self.scans.generation.saturating_add(1);
        match result {
            Ok(visible) => {
                self.scans.visible = visible.into();
                self.scans.last_success = Some(now);
                self.scans.last_failure = None;
                self.scans.probe_results.clear();
            }
            Err(reason) => self.scans.last_failure = Some(reason),
        }
        if matches!(self.state, StationState::Waiting { .. }) && self.intent == Intent::Automatic {
            if self.retry_at.is_some_and(|at| now >= at) {
                self.retry(now);
            } else {
                self.try_alternative(now);
            }
        } else {
            self.tick(now, false);
        }
    }

    /// On cold start give ordinary networks a chance to appear before
    /// trying hidden profiles. A hidden-only setup can associate directly.
    pub(super) fn tick(&mut self, now: Instant, allow_scan: bool) {
        if self.state != StationState::Idle
            || !self.autoconnect_wanted()
            || self.scans.in_progress()
        {
            return;
        }
        self.cooldown.retain(|_, until| *until > now);
        if !policy::has_eligible(self.profiles.values(), |id| self.excluded(now, id)) {
            // No amount of scanning can make a cooling-down profile eligible.
            if let Some(&until) = self.cooldown.values().min() {
                self.arm(StationTimer::Rescan, until.saturating_duration_since(now));
            }
            return;
        }
        let fresh = self.scans.fresh(now);
        let ordinary = policy::has_eligible(self.profiles.values().filter(|p| !p.hidden), |id| {
            self.excluded(now, id)
        });
        if fresh || !ordinary || !allow_scan {
            let visible = if fresh {
                self.scans.visible.as_ref()
            } else {
                &[]
            };
            if let Some(id) =
                policy::select(self.profiles.values(), visible, |id| self.excluded(now, id))
            {
                self.intent = Intent::Automatic;
                self.begin(id);
                return;
            }
        }
        if allow_scan {
            self.start_scan();
        } else {
            let delay = self.rescan_delay;
            self.rescan_delay = self
                .rescan_delay
                .saturating_mul(2)
                .min(self.config.rescan_max);
            self.arm(StationTimer::Rescan, delay);
        }
    }
}
