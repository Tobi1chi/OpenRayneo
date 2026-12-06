// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Unprivileged LE ACL kick for BlueZ 5.85 dual-mode peripherals.
//!
//! Once BR/EDR UUIDs (HFP `111e`) are cached for the glasses' public MAC,
//! `Device1.Connect()` tries the classic profile path and aborts. Opening a
//! short-lived kernel `AF_BLUETOOTH / SOCK_SEQPACKET / BTPROTO_L2CAP` socket on
//! the ATT fixed channel (`CID=4`, `BDADDR_LE_PUBLIC`, `BT_SECURITY_LOW`)
//! brings the pure LE ACL up without root; closing it hands `ATT_CID` to
//! `bluetoothd`, which then resolves the `B81D` GATT service. The socket is
//! bound to the selected adapter's own address so the ACL comes up on the
//! same controller BlueZ is polling (see [`super::gatt`]).

use crate::types::BridgeError;
use bluer::Address;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

pub const AF_BLUETOOTH: libc::c_int = 31;
pub const BTPROTO_L2CAP: libc::c_int = 0;
/// L2CAP fixed channel of the Attribute Protocol.
pub const ATT_CID: u16 = 4;
pub const BDADDR_LE_PUBLIC: u8 = 1;
pub const SOL_BLUETOOTH: libc::c_int = 274;
pub const BT_SECURITY: libc::c_int = 4;
/// `struct bt_security { level: BT_SECURITY_LOW (1), key_size: 0 }`.
pub const BT_SECURITY_LOW: [u8; 2] = [1u8, 0u8];
/// Pause after a fresh connect so the kernel LE ACL settles before `close`.
pub const HANDOFF_PAUSE: Duration = Duration::from_millis(150);

/// Kernel `struct sockaddr_l2` (14 bytes, little-endian `psm`/`cid`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SockAddrL2 {
    pub l2_family: u16,
    pub l2_psm: u16,
    pub l2_bdaddr: [u8; 6],
    pub l2_cid: u16,
    pub l2_bdaddr_type: u8,
}

impl SockAddrL2 {
    /// ATT fixed-channel LE public address (`bdaddr_le` already reversed).
    pub fn att_le_public(bdaddr_le: [u8; 6]) -> Self {
        Self {
            l2_family: AF_BLUETOOTH as u16,
            l2_psm: 0u16.to_le(),
            l2_bdaddr: bdaddr_le,
            l2_cid: ATT_CID.to_le(),
            l2_bdaddr_type: BDADDR_LE_PUBLIC,
        }
    }

    /// ATT fixed-channel LE public address for a `bluer` (display-order) address.
    pub fn new_le_public(addr: Address) -> Self {
        Self::att_le_public(bdaddr_le(addr))
    }

    fn as_sockaddr(&self) -> (*const libc::sockaddr, libc::socklen_t) {
        (
            (self as *const Self).cast::<libc::sockaddr>(),
            std::mem::size_of::<Self>() as libc::socklen_t,
        )
    }
}

/// Converts a display-order `bluer::Address` into kernel `bdaddr_t` order.
pub fn bdaddr_le(addr: Address) -> [u8; 6] {
    let mut bytes = addr.0;
    bytes.reverse();
    bytes
}

/// Parses `AA:BB:CC:DD:EE:FF` into kernel `bdaddr_t` order (byte-reversed).
pub fn parse_bdaddr_le(mac: &str) -> Result<[u8; 6], BridgeError> {
    let parts: Vec<&str> = mac.trim().split(':').collect();
    if parts.len() != 6 {
        return Err(BridgeError::bad_request(format!(
            "Invalid Bluetooth address: {mac}"
        )));
    }
    let mut out = [0u8; 6];
    for (index, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(BridgeError::bad_request(format!(
                "Invalid Bluetooth address: {mac}"
            )));
        }
        out[5 - index] = u8::from_str_radix(part, 16)
            .map_err(|_| BridgeError::bad_request(format!("Invalid Bluetooth address: {mac}")))?;
    }
    Ok(out)
}

/// Result of an LE ACL kick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KickOutcome {
    /// Fresh LE ACL established and handed over to `bluetoothd`.
    Connected { elapsed: Duration },
    /// `EBUSY`/`EISCONN`: BlueZ already holds the LE ATT link.
    AlreadyActive { errno: i32 },
}

impl KickOutcome {
    /// Maps a failed `connect(2)` errno: `EBUSY`/`EISCONN` mean "already active".
    pub fn from_connect_errno(errno: i32) -> Option<Self> {
        matches!(errno, libc::EBUSY | libc::EISCONN).then_some(Self::AlreadyActive { errno })
    }
}

fn os_error(context: &str, err: io::Error) -> BridgeError {
    BridgeError::service_unavailable(format!("{context}: {err}"))
}

fn set_option(fd: &OwnedFd, level: libc::c_int, name: libc::c_int, value: &[u8]) {
    // Best effort, like the hardware spike: a rejected option must not abort the kick.
    // SAFETY: `value` is a valid buffer of the given length for the duration of the call.
    let rc = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            level,
            name,
            value.as_ptr().cast(),
            value.len() as libc::socklen_t,
        )
    };
    if rc != 0 {
        tracing::debug!(level, name, err = %io::Error::last_os_error(), "L2CAP setsockopt ignored");
    }
}

/// Builds `(local, remote)` ATT L2CAP socket addresses for an LE ACL kick.
/// Passing `None` for `local` binds the kernel wildcard address (`[0; 6]`).
pub fn kick_sockaddrs(remote: Address, local: Option<Address>) -> (SockAddrL2, SockAddrL2) {
    (
        SockAddrL2::new_le_public(local.unwrap_or_else(Address::any)),
        SockAddrL2::new_le_public(remote),
    )
}

/// Blocking: open an L2CAP ATT socket bound to `local` (or wildcard if `None`),
/// connect to `remote`, pause and close. Run it from `spawn_blocking`.
pub fn kick_le_acl_for_bluez(
    remote: Address,
    local: Option<Address>,
    timeout: Duration,
) -> Result<KickOutcome, BridgeError> {
    let bind_addr = local.unwrap_or_else(Address::any);
    let (local_addr, remote_addr) = kick_sockaddrs(remote, local);
    // SAFETY: plain socket(2) call; ownership of a valid fd moves into OwnedFd.
    let raw = unsafe {
        libc::socket(
            AF_BLUETOOTH,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            BTPROTO_L2CAP,
        )
    };
    if raw < 0 {
        return Err(os_error("L2CAP socket failed", io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a freshly created, owned descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let (local_ptr, local_len) = local_addr.as_sockaddr();
    // SAFETY: `local_addr` is a valid repr(C) sockaddr_l2 living across the call.
    if unsafe { libc::bind(fd.as_raw_fd(), local_ptr, local_len) } != 0 {
        return Err(os_error(
            &format!("L2CAP bind(ATT_CID, {bind_addr}) failed"),
            io::Error::last_os_error(),
        ));
    }
    set_option(&fd, SOL_BLUETOOTH, BT_SECURITY, &BT_SECURITY_LOW);
    let tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: libc::suseconds_t::from(timeout.subsec_micros() as i32),
    };
    // SAFETY: timeval is plain old data; viewing it as bytes is sound.
    let tv_bytes = unsafe {
        std::slice::from_raw_parts(
            (&tv as *const libc::timeval).cast::<u8>(),
            std::mem::size_of::<libc::timeval>(),
        )
    };
    set_option(&fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, tv_bytes);
    set_option(&fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, tv_bytes);

    let started = Instant::now();
    let (remote_ptr, remote_len) = remote_addr.as_sockaddr();
    // SAFETY: `remote_addr` is a valid repr(C) sockaddr_l2 living across the call.
    let rc = unsafe { libc::connect(fd.as_raw_fd(), remote_ptr, remote_len) };
    let elapsed = started.elapsed();
    if rc != 0 {
        let err = io::Error::last_os_error();
        let errno = err.raw_os_error().unwrap_or(0);
        return KickOutcome::from_connect_errno(errno).ok_or_else(|| {
            os_error(
                &format!(
                    "L2CAP LE connect({bind_addr} -> {remote}) failed after {:.2}s",
                    elapsed.as_secs_f64()
                ),
                err,
            )
        });
    }
    std::thread::sleep(HANDOFF_PAUSE);
    drop(fd);
    Ok(KickOutcome::Connected { elapsed })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First 13 bytes of a `sockaddr_l2` (the trailing pad byte is excluded).
    fn sockaddr_bytes(addr: &SockAddrL2) -> [u8; 13] {
        // SAFETY: SockAddrL2 is repr(C) POD of 14 bytes; we read the first 13.
        let bytes =
            unsafe { std::slice::from_raw_parts((addr as *const SockAddrL2).cast::<u8>(), 13) };
        bytes.try_into().unwrap()
    }

    #[test]
    fn le_kick_sockaddr_l2_layout_and_mac_byte_order() {
        assert_eq!(std::mem::size_of::<SockAddrL2>(), 14);
        assert_eq!(std::mem::align_of::<SockAddrL2>(), 2);

        let bdaddr = parse_bdaddr_le("02:11:22:33:44:55").unwrap();
        assert_eq!(bdaddr, [0x55, 0x44, 0x33, 0x22, 0x11, 0x02]);
        assert_eq!(parse_bdaddr_le("aa:bb:cc:dd:ee:ff").unwrap()[0], 0xff);

        // Matches struct.pack("<HH6sHBx", 31, 0, bdaddr, 4, 1)[:13].
        let expected: [u8; 13] = [
            31,
            0,
            0,
            0,
            0x55,
            0x44,
            0x33,
            0x22,
            0x11,
            0x02,
            4,
            0,
            BDADDR_LE_PUBLIC,
        ];
        assert_eq!(sockaddr_bytes(&SockAddrL2::att_le_public(bdaddr)), expected);
        assert_eq!(
            (SOL_BLUETOOTH, BT_SECURITY, BT_SECURITY_LOW),
            (274, 4, [1, 0])
        );

        for bad in [
            "",
            "02:11:22:33:44",
            "02:11:22:33:44:55:00",
            "02:11:22:33:44:G5",
            "2:11:22:33:44:55",
        ] {
            assert_eq!(parse_bdaddr_le(bad).unwrap_err().status, 400, "{bad}");
        }

        assert_eq!(
            KickOutcome::from_connect_errno(16),
            Some(KickOutcome::AlreadyActive { errno: 16 })
        );
        assert_eq!(
            KickOutcome::from_connect_errno(106),
            Some(KickOutcome::AlreadyActive { errno: 106 })
        );
        assert_eq!(KickOutcome::from_connect_errno(libc::EHOSTDOWN), None);
        assert_eq!(HANDOFF_PAUSE, Duration::from_millis(150));
    }

    #[test]
    fn le_kick_binds_selected_adapter_and_remote_in_little_endian() {
        // hci1's own address (local) and the glasses (remote), display order.
        let local: Address = "02:AA:BB:CC:DD:EE".parse().unwrap();
        let remote: Address = "02:11:22:33:44:55".parse().unwrap();
        assert_eq!(bdaddr_le(local), [0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x02]);
        assert_eq!(
            bdaddr_le(remote),
            parse_bdaddr_le(&remote.to_string()).unwrap()
        );

        let (local_addr, remote_addr) = kick_sockaddrs(remote, Some(local));
        assert_eq!(local_addr, SockAddrL2::new_le_public(local));
        assert_eq!(remote_addr, SockAddrL2::new_le_public(remote));
        assert_eq!(
            sockaddr_bytes(&local_addr),
            [31, 0, 0, 0, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x02, 4, 0, 1]
        );
        assert_eq!(
            sockaddr_bytes(&remote_addr),
            [31, 0, 0, 0, 0x55, 0x44, 0x33, 0x22, 0x11, 0x02, 4, 0, 1]
        );
        // The wildcard default only applies when no adapter address is passed.
        let (wildcard_local, wildcard_remote) = kick_sockaddrs(remote, None);
        assert_eq!(wildcard_local.l2_bdaddr, [0u8; 6]);
        assert_eq!(wildcard_remote, remote_addr);
    }
}
