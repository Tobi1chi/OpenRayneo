// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Live `bluer` bring-up around the LE kick: device discovery, polling for
//! `ServicesResolved` with all three `B81D` characteristics, the
//! [`GattLink`] write path (write-without-response chunking) and disconnect
//! watch, and [`establish`], which runs the `0x10` handshake through the
//! I/O-free [`BleProtocolProcessor`].

use super::ble::{BleAuthContext, BleProtocolProcessor, ByteStream, FrameSink, ReasonStream};
use super::le_kick::{kick_le_acl_for_bluez, KickOutcome};
use crate::protocol::tlv::PairInfo;
use crate::protocol::{BLE_PAIR_INFO_UUID, BLE_RECV_UUID, BLE_SEND_UUID, BLE_SERVICE_UUID};
use crate::types::{BleDiagnostics, BleTransportConfig, BridgeError, RemoteMessage};
use async_trait::async_trait;
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::gatt::WriteOp;
use bluer::{AdapterEvent, Address, Device, DeviceEvent, DeviceProperty, Uuid};
use futures::{Stream, StreamExt};
use std::sync::Arc;
use std::time::Duration;

/// RayNeo manufacturer company IDs seen in advertisements.
pub const RAYNEO_COMPANY_IDS: [u16; 2] = [0x5716, 0x1657];
/// ATT MTU assumed when BlueZ does not report one (`240B` chunks).
pub const FALLBACK_MTU: usize = 243;

/// Write-without-response chunk size for a raw ATT MTU: `MTU - 3`, at least 20.
pub fn write_chunk_size(att_mtu: usize) -> usize {
    att_mtu.saturating_sub(3).max(20)
}

/// Chunk size for a `bluer` `Characteristic::mtu()` value. `bluer` 0.17 already
/// applies `mtu_workaround` (`ATT_MTU - 5`), so `ATT_MTU - 3` is `bluer_mtu + 2`.
pub fn bluer_mtu_to_write_command_chunk_size(bluer_mtu: usize) -> usize {
    bluer_mtu.saturating_add(2).max(20)
}

/// Production chunk size from the `Characteristic::mtu()` result.
pub fn chunk_size_from_bluer_mtu(mtu: bluer::Result<usize>) -> usize {
    match mtu {
        Ok(bluer_mtu) => bluer_mtu_to_write_command_chunk_size(bluer_mtu),
        Err(_) => write_chunk_size(FALLBACK_MTU),
    }
}

/// Splits `frame` into ordered GATT write chunks of at most `chunk_size` bytes.
pub fn chunk_frame(frame: &[u8], chunk_size: usize) -> std::slice::Chunks<'_, u8> {
    frame.chunks(chunk_size.max(20))
}

pub(crate) fn bt_err(context: &'static str) -> impl Fn(bluer::Error) -> BridgeError {
    move |err| BridgeError::service_unavailable(format!("{context}: {err}"))
}

pub(crate) struct GattChars {
    pub send: Characteristic,
    pub recv: Characteristic,
    pub pair_info: Characteristic,
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("protocol UUID constant")
}

async fn is_rayneo(device: &Device, mac_filter: Option<&str>) -> bool {
    if let Some(mac) = mac_filter {
        return device.address().to_string().eq_ignore_ascii_case(mac);
    }
    let name = device.name().await.ok().flatten().unwrap_or_default();
    let has_service = device
        .uuids()
        .await
        .ok()
        .flatten()
        .is_some_and(|u| u.contains(&uuid(BLE_SERVICE_UUID)));
    let has_mfg = device
        .manufacturer_data()
        .await
        .ok()
        .flatten()
        .is_some_and(|m| RAYNEO_COMPANY_IDS.iter().any(|id| m.contains_key(id)));
    name.to_ascii_lowercase().contains("rayneo io") || has_service || has_mfg
}

pub(crate) async fn locate_device(
    adapter: &bluer::Adapter,
    config: &BleTransportConfig,
) -> Result<Device, BridgeError> {
    let mac_filter = config.mac_filter.as_deref().map(str::trim);
    if let Some(mac) = mac_filter {
        let addr: Address = mac
            .parse()
            .map_err(|_| BridgeError::bad_request(format!("Invalid --mac {mac}")))?;
        if adapter
            .device_addresses()
            .await
            .map_err(bt_err("BlueZ device list"))?
            .contains(&addr)
        {
            return adapter.device(addr).map_err(bt_err("BlueZ device"));
        }
    }
    let events = adapter
        .discover_devices_with_changes()
        .await
        .map_err(bt_err("BLE scan failed"))?;
    tokio::pin!(events);
    let scan = async {
        while let Some(event) = events.next().await {
            if let AdapterEvent::DeviceAdded(addr) = event {
                let device = adapter.device(addr).map_err(bt_err("BlueZ device"))?;
                if is_rayneo(&device, mac_filter).await {
                    tracing::info!(%addr, "found RayNeo iO BLE candidate");
                    return Ok(device);
                }
            }
        }
        Err(BridgeError::service_unavailable("BLE scan ended"))
    };
    tokio::time::timeout(Duration::from_secs(8), scan).await.map_err(|_| {
        BridgeError::service_unavailable(
            "No RayNeo iO BLE peripheral found. Check glasses are unfolded and disconnected from phone.",
        )
    })?
}

async fn find_chars(device: &Device) -> Result<Option<GattChars>, bluer::Error> {
    if !device.is_connected().await? || !device.is_services_resolved().await? {
        return Ok(None);
    }
    let (mut send, mut recv, mut pair_info) = (None, None, None);
    for service in device.services().await? {
        for ch in service.characteristics().await? {
            let id = ch.uuid().await?;
            if id == uuid(BLE_SEND_UUID) {
                send = Some(ch);
            } else if id == uuid(BLE_RECV_UUID) {
                recv = Some(ch);
            } else if id == uuid(BLE_PAIR_INFO_UUID) {
                pair_info = Some(ch);
            }
        }
    }
    Ok(match (send, recv, pair_info) {
        (Some(send), Some(recv), Some(pair_info)) => Some(GattChars {
            send,
            recv,
            pair_info,
        }),
        _ => None,
    })
}

async fn wait_cancelled(abort: Option<(&tokio::sync::Notify, &(dyn Fn() -> bool + Sync))>) {
    let Some((cancel, is_cancelled)) = abort else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        let notified = cancel.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// Returns the `B81D` characteristics, LE-kicking from the `local` adapter
/// address first when BlueZ has not resolved them.
pub(crate) async fn ensure_gatt(
    device: &Device,
    local: Address,
    config: &BleTransportConfig,
    phase: &(dyn Fn(&str) + Sync),
    abort: Option<(&tokio::sync::Notify, &(dyn Fn() -> bool + Sync))>,
) -> Result<GattChars, BridgeError> {
    if let Ok(Some(chars)) = find_chars(device).await {
        return Ok(chars);
    }
    if abort.is_some_and(|(_, f)| f()) {
        return Err(BridgeError::service_unavailable("Recovery suspended"));
    }
    phase("leKick");
    let remote = device.address();
    let timeout = Duration::from_secs(config.le_kick_timeout_secs);
    let outcome: KickOutcome =
        tokio::task::spawn_blocking(move || kick_le_acl_for_bluez(remote, Some(local), timeout))
            .await
            .map_err(|err| BridgeError::internal(format!("LE kick task failed: {err}")))??;
    tracing::info!(
        ?outcome,
        %local,
        "LE L2CAP ATT kick done; waiting for ServicesResolved"
    );
    phase("resolvingServices");
    for _ in 0..50 {
        if abort.is_some_and(|(_, f)| f()) {
            let _ = device.disconnect().await;
            return Err(BridgeError::service_unavailable("Recovery suspended"));
        }
        if let Ok(Some(chars)) = find_chars(device).await {
            return Ok(chars);
        }
        tokio::select! {
            biased;
            _ = wait_cancelled(abort) => {
                let _ = device.disconnect().await;
                return Err(BridgeError::service_unavailable("Recovery suspended"));
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
    Err(BridgeError::service_unavailable(format!(
        "Missing RayNeo GATT characteristics after LE L2CAP kick ({outcome:?})"
    )))
}

/// Live GATT write path (write-without-response, `ATT_MTU - 3` chunks).
pub struct GattLink {
    device: Device,
    send: Characteristic,
    chunk_size: usize,
    write_lock: tokio::sync::Mutex<()>,
}

impl GattLink {
    pub fn new(device: Device, send: Characteristic, chunk_size: usize) -> Self {
        let write_lock = tokio::sync::Mutex::new(());
        Self {
            device,
            send,
            chunk_size,
            write_lock,
        }
    }
}

#[async_trait]
impl FrameSink for GattLink {
    async fn write_frame(&self, frame: &[u8]) -> Result<(), BridgeError> {
        let _guard = self.write_lock.lock().await;
        let req = CharacteristicWriteRequest {
            op_type: WriteOp::Command,
            ..Default::default()
        };
        for chunk in chunk_frame(frame, self.chunk_size) {
            self.send
                .write_ext(chunk, &req)
                .await
                .map_err(bt_err("BLE write failed"))?;
        }
        Ok(())
    }

    async fn release(&self) {
        if let Err(err) = self.device.disconnect().await {
            tracing::debug!(error = %err, "BLE disconnect ignored");
        }
    }
}

/// Yields a reason when BlueZ reports the device disconnected.
pub fn device_down_stream(
    events: impl Stream<Item = DeviceEvent> + Send + 'static,
) -> ReasonStream {
    Box::pin(events.filter_map(|event| async move {
        match event {
            DeviceEvent::PropertyChanged(DeviceProperty::Connected(false)) => {
                Some("BLE device disconnected".to_string())
            }
            _ => None,
        }
    }))
}

/// An authenticated link ready for `cmd=31` and the notify loop.
pub struct Established {
    pub link: Arc<dyn FrameSink>,
    pub processor: BleProtocolProcessor,
    pub notify: ByteStream,
    pub link_down: ReasonStream,
    pub early_inbound: Vec<RemoteMessage>,
    pub ble: BleDiagnostics,
}

fn local_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".to_string())
}

/// Discover → LE kick → PairInfo → notify → `cmd=17/24/25` SHA-256 auth.
pub async fn establish(
    session: &bluer::Session,
    config: &BleTransportConfig,
    pair_value: u8,
    phase: &(dyn Fn(&str) + Sync),
    abort: Option<(&tokio::sync::Notify, &(dyn Fn() -> bool + Sync))>,
) -> Result<Established, BridgeError> {
    let adapter = match &config.adapter_name {
        Some(name) => session.adapter(name).map_err(bt_err("BlueZ adapter"))?,
        None => session
            .default_adapter()
            .await
            .map_err(bt_err("BlueZ default adapter"))?,
    };
    let local_addr = adapter.address().await.map_err(bt_err("Adapter address"))?;
    phase("discovering");
    let device = tokio::select! {
        biased;
        _ = wait_cancelled(abort) => {
            return Err(BridgeError::service_unavailable("Recovery suspended"));
        }
        res = locate_device(&adapter, config) => res?,
    };
    if abort.is_some_and(|(_, f)| f()) {
        return Err(BridgeError::service_unavailable("Recovery suspended"));
    }
    let chars = ensure_gatt(&device, local_addr, config, phase, abort).await?;

    phase("readingPairInfo");
    let info = PairInfo::parse(
        &chars
            .pair_info
            .read()
            .await
            .map_err(bt_err("PairInfo read failed"))?,
    )?;
    let (local_device_id, identity_source) = if info.has_bound_device_id() {
        (info.bound_device_id, "deviceBoundIdentity".to_string())
    } else {
        (
            local_addr.0,
            format!("hostBluetoothAddress({})", adapter.name()),
        )
    };
    let chunk_size = chunk_size_from_bluer_mtu(chars.send.mtu().await);
    let link = Arc::new(GattLink::new(device.clone(), chars.send, chunk_size));
    let ble = BleDiagnostics {
        phase: "authenticating".into(),
        ready: false,
        ble_address: Some(device.address().to_string()),
        classic_address: Some(info.classic_mac_string()),
        identity_source: Some(identity_source),
        reported_bond_state: Some(info.bond_state),
        last_sent_pair_value: Some(pair_value),
        write_chunk_size: chunk_size,
        last_received_pairing_command: None,
        last_error: None,
    };
    let mut processor = BleProtocolProcessor::new(BleAuthContext {
        local_device_id,
        classic_mac: info.classic_mac,
        hostname: local_hostname(),
        platform_tag: config.platform_tag,
        vendor: config.vendor.clone(),
        pair_value,
    });

    phase("authenticating");
    let link_down = device_down_stream(
        device
            .events()
            .await
            .map_err(bt_err("BlueZ device events"))?,
    );
    let mut notify: ByteStream = Box::pin(
        chars
            .recv
            .notify()
            .await
            .map_err(bt_err("StartNotify failed"))?,
    );
    let mut early_inbound = Vec::new();
    let handshake = async {
        link.write_frame(&processor.start_auth(rand::random())?)
            .await?;
        while let Some(chunk) = notify.next().await {
            let out = processor.feed(&chunk);
            for frame in &out.writes {
                link.write_frame(frame).await?;
            }
            early_inbound.extend(out.inbound);
            if let Some(verdict) = out.auth {
                return verdict;
            }
        }
        Err(BridgeError::service_unavailable(
            "BLE notify stream closed during authentication",
        ))
    };
    let timeout = Duration::from_secs(config.connect_timeout_secs);
    let result = tokio::select! {
        biased;
        _ = wait_cancelled(abort) => Err(BridgeError::service_unavailable("Recovery suspended")),
        res = tokio::time::timeout(timeout, handshake) => match res {
            Ok(result) => result,
            Err(_) => Err(BridgeError::gateway_timeout(format!(
                "Timed out after {}s waiting for cmd=17/cmd=25 auth response",
                config.connect_timeout_secs
            ))),
        },
    };
    if let Err(err) = result {
        link.release().await;
        return Err(err);
    }
    let mut ble = ble;
    ble.last_received_pairing_command = processor.last_pairing_command();
    ble.phase = "authenticated".into();
    Ok(Established {
        link,
        processor,
        notify,
        link_down,
        early_inbound,
        ble,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::ble::run_notify_loop;

    #[test]
    fn ble_chunking_splits_at_514b_mtu_minus_3() {
        assert_eq!(write_chunk_size(517), 514);
        assert_eq!(write_chunk_size(FALLBACK_MTU), 240);
        assert_eq!(write_chunk_size(23), 20);
        assert_eq!(write_chunk_size(0), 20);
        let frame: Vec<u8> = (0..1200u32).map(|i| i as u8).collect();
        let chunks: Vec<&[u8]> = chunk_frame(&frame, 514).collect();
        assert_eq!(
            chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
            vec![514, 514, 172]
        );
        assert_eq!(chunks.concat(), frame);
        assert_eq!(chunk_frame(&frame[..514], 514).count(), 1);
        assert_eq!(chunk_frame(&frame[..60], 0).count(), 3);
    }

    #[test]
    fn bluer_mtu_to_write_command_chunk_size() {
        // bluer 0.17.4 reports ATT MTU 517 as 512 and ATT MTU 23 as 18.
        assert_eq!(super::bluer_mtu_to_write_command_chunk_size(512), 514);
        assert_eq!(super::bluer_mtu_to_write_command_chunk_size(18), 20);
        assert_eq!(super::bluer_mtu_to_write_command_chunk_size(0), 20);
        // The production getter path (`chunk_size_from_bluer_mtu(send.mtu().await)`).
        assert_eq!(chunk_size_from_bluer_mtu(Ok(512)), 514);
        assert_eq!(chunk_size_from_bluer_mtu(Ok(18)), 20);
        let missing = bluer::Error {
            kind: bluer::ErrorKind::NotFound,
            message: "MTU".into(),
        };
        assert_eq!(chunk_size_from_bluer_mtu(Err(missing)), 240);
        // A 514-byte frame at live MTU 517 is a single write.
        let frame = vec![0u8; 514];
        assert_eq!(
            chunk_frame(&frame, chunk_size_from_bluer_mtu(Ok(512))).count(),
            1
        );
    }

    #[tokio::test]
    async fn notify_loop_stops_on_device_disconnect_watch() {
        use crate::transport::tests::{test_processor, RecordingSink};

        let notify: ByteStream = Box::pin(futures::stream::pending());
        let down: ReasonStream = Box::pin(futures::stream::iter([
            "BLE device disconnected".to_string()
        ]));
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let sink = Arc::new(RecordingSink::default());
        let reason = run_notify_loop(notify, down, test_processor(), sink.clone(), tx).await;
        assert_eq!(reason, "BLE device disconnected");
        assert!(sink.frames.lock().unwrap().is_empty());
    }
}
