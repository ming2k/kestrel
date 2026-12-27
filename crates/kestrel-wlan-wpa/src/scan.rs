// SPDX-License-Identifier: LGPL-2.1-or-later

//! Keep a single-channel probe separate from a full scan. The supplicant
//! emits an untagged `ScanDone` and exposes a cache shared by all scans.

use std::collections::HashMap;
use std::time::Instant;

use kestrel_model::{Bss, InterfaceName};
use kestrel_ports::wlan::{ScanId, WlanEvent};
use kestrel_ports::{PortError, PortResult};
use zbus::message::Sequence;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

use super::{INTERFACE, WpaSupplicant, dbus_error};

#[derive(Debug, Clone, Copy)]
pub(super) struct ScanRequest {
    frequency: Option<u32>,
    started: Instant,
    id: ScanId,
}

impl ScanRequest {
    pub(super) fn accepts(self, frequency: u32, age: Option<u32>) -> bool {
        // Age is in whole seconds. A backend without Age can still
        // supply normal scans, but cannot confirm a probe hit.
        self.frequency.is_none_or(|mhz| mhz == frequency)
            && age.map_or(self.frequency.is_none(), |seconds| {
                u64::from(seconds) <= self.started.elapsed().as_secs()
            })
    }
}

#[derive(Debug, Clone, Copy)]
enum Pending {
    Requested(ScanRequest),
    FullAfterDone(ScanId),
}

/// Property replies and signals share wire order, but the monitor may
/// handle a queued signal before or after the RPC task processes its reply.
#[derive(Debug, Default)]
pub(super) struct ScanOrder<T> {
    owner: Option<ScanId>,
    last_done: Option<T>,
    pending: Option<(T, Pending)>,
}

impl<T: Copy + Ord> ScanOrder<T> {
    fn reserve(&mut self, id: ScanId) {
        self.owner = Some(id);
    }

    fn begin(
        &mut self,
        after: T,
        busy: bool,
        id: ScanId,
        frequency: Option<u32>,
    ) -> PortResult<bool> {
        // A deferred full scan may have lost ownership while it was
        // reading Scanning. Never replace a newer request in that case.
        if self.owner != Some(id) {
            return Ok(false);
        }
        if busy && self.last_done.is_none_or(|done| done <= after) {
            if frequency.is_some() {
                return Err(PortError::Busy("scan already in progress".into()));
            }
            self.pending = Some((after, Pending::FullAfterDone(id)));
            return Ok(false);
        }
        let request = ScanRequest {
            id,
            frequency,
            started: Instant::now(),
        };
        self.pending = Some((after, Pending::Requested(request)));
        Ok(true)
    }

    fn rejected(&mut self, id: ScanId) {
        if matches!(self.pending, Some((_, Pending::Requested(request))) if request.id == id) {
            self.pending = None;
        }
    }

    fn completed(&mut self, position: T) -> Option<Pending> {
        self.last_done = self.last_done.max(Some(position));
        if self.pending.is_some_and(|(after, _)| position > after) {
            return self.pending.take().map(|(_, pending)| pending);
        }
        None
    }
}

impl WpaSupplicant {
    pub(super) async fn request_scan(
        &self,
        device: &InterfaceName,
        id: ScanId,
        frequency: Option<u32>,
    ) -> PortResult<()> {
        let path = self.station_path(device)?;
        self.lock()
            .scans
            .entry(path.clone())
            .or_default()
            .reserve(id);
        self.dispatch_scan(&path, id, frequency).await
    }

    async fn dispatch_scan(
        &self,
        path: &OwnedObjectPath,
        id: ScanId,
        frequency: Option<u32>,
    ) -> PortResult<()> {
        let proxy = self.proxy(path.as_str(), INTERFACE).await?;
        // The Scanning reply establishes a lower bound for ScanDone.
        // Register the request before Scan since a fast scan can finish
        // before the method returns.
        let properties = self
            .proxy(path.as_str(), "org.freedesktop.DBus.Properties")
            .await?;
        let reply = properties
            .call_method("Get", &(INTERFACE, "Scanning"))
            .await
            .map_err(dbus_error)?;
        let value = reply
            .body()
            .deserialize::<OwnedVariant>()
            .map_err(dbus_error)?;
        let busy = bool::try_from(value).map_err(dbus_error)?;
        if !self.lock().scans.entry(path.clone()).or_default().begin(
            reply.recv_position(),
            busy,
            id,
            frequency,
        )? {
            return Ok(());
        }

        let mut args = HashMap::from([("Type", Variant::from("active"))]);
        if let Some(mhz) = frequency {
            // wpas_dbus_get_scan_channels reads only the center frequency
            // from the (center MHz, width MHz) pair.
            args.insert("Channels", Variant::from(vec![(mhz, 0u32)]));
        }
        if let Err(error) = proxy.call_method("Scan", &(args,)).await {
            if let Some(order) = self.lock().scans.get_mut(path) {
                order.rejected(id);
            }
            return Err(dbus_error(error));
        }
        Ok(())
    }

    pub(super) async fn scan_done(
        &self,
        path: &OwnedObjectPath,
        device: InterfaceName,
        position: Sequence,
        success: bool,
    ) {
        // Capture the token before reading BSS properties. A new request
        // may be submitted while these RPCs are in flight.
        let pending = self
            .lock()
            .scans
            .entry(path.clone())
            .or_default()
            .completed(position);
        let scan = match pending {
            Some(Pending::FullAfterDone(id)) => {
                if let Err(error) = self.dispatch_scan(path, id, None).await {
                    self.inner.events.publish(&WlanEvent::ScanFinished {
                        device,
                        id: Some(id),
                        result: Err(error),
                    });
                }
                return;
            }
            Some(Pending::Requested(scan)) => Some(scan),
            None => None,
        };
        let result = if success {
            self.scan_results(path, scan).await
        } else {
            Err(PortError::Backend("scan failed".to_owned()))
        };
        self.inner.events.publish(&WlanEvent::ScanFinished {
            device,
            id: scan.map(|s| s.id),
            result,
        });
    }

    /// Reads the current scan results of a station.
    async fn scan_results(
        &self,
        path: &OwnedObjectPath,
        scan: Option<ScanRequest>,
    ) -> PortResult<Vec<Bss>> {
        use futures_util::StreamExt;

        let proxy = self.proxy(path.as_str(), INTERFACE).await?;
        let paths: Vec<OwnedObjectPath> = proxy.get_property("BSSs").await.map_err(dbus_error)?;
        let mut results: Vec<Bss> = futures_util::stream::iter(paths)
            .map(|bss| async move { self.read_bss(&bss, scan).await })
            .buffer_unordered(16)
            .filter_map(|item| async move { item })
            .collect()
            .await;
        results.sort_by(|a, b| b.signal.cmp(&a.signal).then_with(|| a.ssid.cmp(&b.ssid)));
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_signals_and_rejections_cannot_complete_later_requests() {
        let mut order = ScanOrder::default();
        order.reserve(ScanId(1));
        assert!(order.begin(1, false, ScanId(1), None).unwrap());
        order.reserve(ScanId(2));
        assert!(order.begin(3, false, ScanId(2), None).unwrap());
        assert!(order.completed(2).is_none());
        order.rejected(ScanId(1));
        assert!(matches!(
            order.completed(4),
            Some(Pending::Requested(ScanRequest { id: ScanId(2), .. }))
        ));
        assert!(order.completed(5).is_none());
    }

    #[test]
    fn deferred_scan_cannot_overwrite_its_replacement() {
        let mut order = ScanOrder::default();
        order.reserve(ScanId(1));
        assert!(!order.begin(1, true, ScanId(1), None).unwrap());
        assert!(matches!(
            order.completed(2),
            Some(Pending::FullAfterDone(ScanId(1)))
        ));
        order.reserve(ScanId(2));
        assert!(order.begin(4, false, ScanId(2), None).unwrap());
        assert!(!order.begin(3, false, ScanId(1), None).unwrap());
        assert!(matches!(
            order.completed(5),
            Some(Pending::Requested(ScanRequest { id: ScanId(2), .. }))
        ));
    }

    #[test]
    fn completion_before_processing_busy_reply_does_not_stall_next_scan() {
        let mut order = ScanOrder::default();
        order.reserve(ScanId(1));
        assert!(order.completed(2).is_none());
        assert!(order.begin(1, true, ScanId(1), None).unwrap());
    }
}
