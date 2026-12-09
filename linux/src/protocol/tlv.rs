// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `0x10` connection-pairing commands: PairInfo characteristic parsing, TLV
//! framing, and the SHA-256 application authentication challenge (cmd 24/25).
//!
//! Handshake: cmd 17 DeviceInfo → cmd 24 challenge → verify cmd 25 response →
//! cmd 31 app foreground. TLV-25 ECDH (account-bound) auth is out of scope.

use super::codec::build_data_frame;
use super::{AUTH_CONSTANT, PROTO_PAIRING};
use crate::types::BridgeError;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// cmd 17: device info exchange (TLV body).
pub const CMD_DEVICE_INFO: u8 = 17;
/// cmd 22: connection state notification (raw body).
pub const CMD_CONNECTION_STATE: u8 = 22;
/// cmd 23: pairing state notification (raw body).
pub const CMD_PAIRING_STATE: u8 = 23;
/// cmd 24: host → glasses SHA-256 challenge (TLV body).
pub const CMD_AUTH_CHALLENGE: u8 = 24;
/// cmd 25: glasses → host SHA-256 response (TLV body).
pub const CMD_AUTH_RESPONSE: u8 = 25;
/// cmd 31: app visibility (raw 1-byte body: 2 = foreground, 1 = background).
pub const CMD_APP_VISIBILITY: u8 = 31;
/// TLV tag carrying the ECDH public key; its presence in cmd 17 means the
/// glasses demand account-bound auth, which v1 rejects.
pub const TLV_ECDH_PUBLIC_KEY: u8 = 25;

/// Decoded BLE PairInfo characteristic (`>= 13` bytes; observed 20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairInfo {
    pub classic_mac: [u8; 6],
    pub bond_state: u8,
    pub bound_device_id: [u8; 6],
}

impl PairInfo {
    /// `[0..6]` classic MAC, `[6]` bond state, `[7..13]` bound device ID.
    pub fn parse(data: &[u8]) -> Result<Self, BridgeError> {
        if data.len() < 13 {
            return Err(BridgeError::bad_request(format!(
                "PairInfo too short ({}B < 13B)",
                data.len()
            )));
        }
        let mut classic_mac = [0u8; 6];
        classic_mac.copy_from_slice(&data[0..6]);
        let mut bound_device_id = [0u8; 6];
        bound_device_id.copy_from_slice(&data[7..13]);
        Ok(Self {
            classic_mac,
            bond_state: data[6],
            bound_device_id,
        })
    }

    /// Uppercase colon-separated classic MAC, e.g. `02:11:22:33:44:55`.
    pub fn classic_mac_string(&self) -> String {
        self.classic_mac
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }

    /// False when the bound ID is all zeros; the caller then falls back to
    /// the local adapter (`hci0`) address as `localDeviceID`.
    pub fn has_bound_device_id(&self) -> bool {
        self.bound_device_id.iter().any(|&b| b != 0)
    }
}

/// Parsed `0x10` payload: `command:u8 | bodyLen:BE16 | body`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCommand {
    pub command: u8,
    pub body: Vec<u8>,
    pub tlvs: BTreeMap<u8, Vec<u8>>,
}

/// Builds a `0x10` frame whose body is `tag:u8 | len:BE16 | value` TLVs.
pub fn build_pairing_frame(
    sequence: u16,
    command: u8,
    fields: &[(u8, &[u8])],
) -> Result<Vec<u8>, BridgeError> {
    let mut tlvs = Vec::new();
    for (tag, value) in fields {
        let len = u16::try_from(value.len()).map_err(|_| {
            BridgeError::payload_too_large(format!("Pairing TLV {tag} exceeds 65535 bytes"))
        })?;
        tlvs.push(*tag);
        tlvs.extend_from_slice(&len.to_be_bytes());
        tlvs.extend_from_slice(value);
    }
    let body_len = u16::try_from(tlvs.len())
        .map_err(|_| BridgeError::payload_too_large("Pairing command body exceeds 65535 bytes"))?;
    let mut payload = Vec::with_capacity(tlvs.len() + 3);
    payload.push(command);
    payload.extend_from_slice(&body_len.to_be_bytes());
    payload.extend_from_slice(&tlvs);
    build_data_frame(PROTO_PAIRING, sequence, &payload)
}

/// cmd 17 DeviceInfo: `16=[1]`, `17=localDeviceID`, `18=hostname`,
/// `19=[platform_tag]`, `22=vendor`, `23=hostname`, `27=[pair_value]`.
pub fn build_device_info_frame(
    sequence: u16,
    local_device_id: &[u8; 6],
    hostname: &str,
    platform_tag: u8,
    vendor: &str,
    pair_value: u8,
) -> Result<Vec<u8>, BridgeError> {
    build_pairing_frame(
        sequence,
        CMD_DEVICE_INFO,
        &[
            (16, &[1]),
            (17, local_device_id),
            (18, hostname.as_bytes()),
            (19, &[platform_tag]),
            (22, vendor.as_bytes()),
            (23, hostname.as_bytes()),
            (27, &[pair_value]),
        ],
    )
}

/// `SHA256(rand4 || localDeviceID || classicMAC || AUTH_CONSTANT)`.
pub fn compute_auth_digest(
    rand4: &[u8; 4],
    local_device_id: &[u8; 6],
    classic_mac: &[u8; 6],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(rand4);
    hasher.update(local_device_id);
    hasher.update(classic_mac);
    hasher.update(AUTH_CONSTANT);
    hasher.finalize().into()
}

/// cmd 24 challenge: `16=rand4`, `17=compute_auth_digest(..)`.
pub fn build_auth_challenge_frame(
    sequence: u16,
    rand4: &[u8; 4],
    local_device_id: &[u8; 6],
    classic_mac: &[u8; 6],
) -> Result<Vec<u8>, BridgeError> {
    let digest = compute_auth_digest(rand4, local_device_id, classic_mac);
    build_pairing_frame(sequence, CMD_AUTH_CHALLENGE, &[(16, rand4), (17, &digest)])
}

/// cmd 31 app visibility: body `[2]` foreground, `[1]` background.
pub fn build_app_visibility_frame(sequence: u16, foreground: bool) -> Result<Vec<u8>, BridgeError> {
    let state = if foreground { 2 } else { 1 };
    build_data_frame(PROTO_PAIRING, sequence, &[CMD_APP_VISIBILITY, 0, 1, state])
}

/// Verifies cmd 25 TLVs: `16` must be 4 bytes, `17` must equal the digest
/// recomputed over that random value. `400` on malformed TLVs, `401` on mismatch.
pub fn verify_auth_response(
    tlvs: &BTreeMap<u8, Vec<u8>>,
    local_device_id: &[u8; 6],
    classic_mac: &[u8; 6],
) -> Result<(), BridgeError> {
    let rand4: [u8; 4] = tlvs
        .get(&16)
        .and_then(|v| v.as_slice().try_into().ok())
        .ok_or_else(|| BridgeError::bad_request("cmd=25 TLV 16 must be 4 bytes"))?;
    let received = tlvs
        .get(&17)
        .filter(|v| v.len() == 32)
        .ok_or_else(|| BridgeError::bad_request("cmd=25 TLV 17 must be 32 bytes"))?;
    let expected = compute_auth_digest(&rand4, local_device_id, classic_mac);
    let diff = expected
        .iter()
        .zip(received.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(BridgeError::unauthorized(
            "RayNeo iO application authentication was rejected",
        ));
    }
    Ok(())
}

/// Parses a `0x10` payload. TLVs are decoded only for cmds 17/24/25 (status
/// commands carry raw bytes). `None` on length mismatch or truncated TLV.
pub fn parse_pairing_command(payload: &[u8]) -> Option<PairingCommand> {
    if payload.len() < 3 {
        return None;
    }
    let command = payload[0];
    let length = usize::from(u16::from_be_bytes([payload[1], payload[2]]));
    if length != payload.len() - 3 {
        return None;
    }
    let body = &payload[3..];
    let mut tlvs = BTreeMap::new();
    if matches!(
        command,
        CMD_DEVICE_INFO | CMD_AUTH_CHALLENGE | CMD_AUTH_RESPONSE
    ) {
        let mut offset = 0usize;
        while offset < body.len() {
            if offset + 3 > body.len() {
                return None;
            }
            let tag = body[offset];
            let size = usize::from(u16::from_be_bytes([body[offset + 1], body[offset + 2]]));
            offset += 3;
            if offset + size > body.len() {
                return None;
            }
            tlvs.insert(tag, body[offset..offset + size].to_vec());
            offset += size;
        }
    }
    Some(PairingCommand {
        command,
        body: body.to_vec(),
        tlvs,
    })
}

#[cfg(test)]
mod tests {
    use super::super::codec::decode_data_frame;
    use super::*;

    const LOCAL_ID: [u8; 6] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    const CLASSIC_MAC: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    const RAND4: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];
    const AUTH_DIGEST_HEX: &str =
        "6adaddd37c2370635361e6abc4e810387a972da96759378e6808383188c6a25d";
    const CMD17_HEX: &str = "aa55003a000000101100331000010111000611223344556612000874657374686f7374130001021600054c696e757817000874657374686f73741b000102ce47";
    const CMD24_HEX: &str = "aa5500310001001018002a100004deadbeef1100206adaddd37c2370635361e6abc4e810387a972da96759378e6808383188c6a25d8dbc";
    const CMD25_HEX: &str = "aa5500310002001019002a100004deadbeef1100206adaddd37c2370635361e6abc4e810387a972da96759378e6808383188c6a25d769d";
    const CMD31_FG_HEX: &str = "aa550008780000101f00010276b6";
    const CMD31_BG_HEX: &str = "aa550008780100101f000101feb4";

    #[test]
    fn golden_auth_digest_and_cmd24_cmd25_verify() {
        let digest = compute_auth_digest(&RAND4, &LOCAL_ID, &CLASSIC_MAC);
        assert_eq!(hex::encode(digest), AUTH_DIGEST_HEX);

        let cmd24 = build_auth_challenge_frame(1, &RAND4, &LOCAL_ID, &CLASSIC_MAC).unwrap();
        assert_eq!(hex::encode(&cmd24), CMD24_HEX);

        let cmd25 = hex::decode(CMD25_HEX).unwrap();
        let built25 = build_pairing_frame(2, CMD_AUTH_RESPONSE, &[(16, &RAND4), (17, &digest)]);
        assert_eq!(built25.unwrap(), cmd25);

        let message = decode_data_frame(&cmd25).unwrap();
        assert_eq!((message.protocol_id, message.sequence), (PROTO_PAIRING, 2));
        let parsed = parse_pairing_command(&message.raw_payload).unwrap();
        assert_eq!(parsed.command, CMD_AUTH_RESPONSE);
        assert_eq!(parsed.tlvs.get(&16).unwrap(), &RAND4.to_vec());
        verify_auth_response(&parsed.tlvs, &LOCAL_ID, &CLASSIC_MAC).unwrap();

        let mut bad_digest = parsed.tlvs.clone();
        bad_digest.get_mut(&17).unwrap()[0] ^= 0xff;
        let err = verify_auth_response(&bad_digest, &LOCAL_ID, &CLASSIC_MAC).unwrap_err();
        assert_eq!(err.status, 401);
        let wrong_mac = [0u8; 6];
        assert_eq!(
            verify_auth_response(&parsed.tlvs, &LOCAL_ID, &wrong_mac)
                .unwrap_err()
                .status,
            401
        );
        let mut short_rand = parsed.tlvs.clone();
        short_rand.insert(16, vec![1, 2, 3]);
        assert_eq!(
            verify_auth_response(&short_rand, &LOCAL_ID, &CLASSIC_MAC)
                .unwrap_err()
                .status,
            400
        );
        let mut missing_digest = parsed.tlvs;
        missing_digest.remove(&17);
        assert_eq!(
            verify_auth_response(&missing_digest, &LOCAL_ID, &CLASSIC_MAC)
                .unwrap_err()
                .status,
            400
        );
    }

    #[test]
    fn golden_cmd17_device_info_and_cmd31_visibility() {
        let cmd17 = build_device_info_frame(0, &LOCAL_ID, "testhost", 2, "Linux", 2).unwrap();
        assert_eq!(hex::encode(&cmd17), CMD17_HEX);
        let message = decode_data_frame(&cmd17).unwrap();
        let parsed = parse_pairing_command(&message.raw_payload).unwrap();
        assert_eq!(parsed.command, CMD_DEVICE_INFO);
        assert_eq!(parsed.tlvs.get(&17).unwrap(), &LOCAL_ID.to_vec());
        assert_eq!(parsed.tlvs.get(&22).unwrap(), b"Linux");
        assert!(!parsed.tlvs.contains_key(&TLV_ECDH_PUBLIC_KEY));

        let fg = build_app_visibility_frame(0x7800, true).unwrap();
        assert_eq!(hex::encode(&fg), CMD31_FG_HEX);
        let bg = build_app_visibility_frame(0x7801, false).unwrap();
        assert_eq!(hex::encode(&bg), CMD31_BG_HEX);
        let parsed = parse_pairing_command(&decode_data_frame(&fg).unwrap().raw_payload).unwrap();
        assert_eq!(
            (parsed.command, parsed.body.clone()),
            (CMD_APP_VISIBILITY, vec![2])
        );
        assert!(parsed.tlvs.is_empty());
    }

    #[test]
    fn pair_info_parse_bound_and_zero_fallback() {
        let mut observed = vec![0x02, 0x11, 0x22, 0x33, 0x44, 0x55, 0x01];
        observed.extend_from_slice(&LOCAL_ID);
        observed.extend_from_slice(&[0xee; 7]); // observed 20B characteristic
        let info = PairInfo::parse(&observed).unwrap();
        assert_eq!(info.classic_mac, CLASSIC_MAC);
        assert_eq!(info.bond_state, 1);
        assert_eq!(info.bound_device_id, LOCAL_ID);
        assert_eq!(info.classic_mac_string(), "02:11:22:33:44:55");
        assert!(info.has_bound_device_id());

        let mut zero = observed[..13].to_vec();
        zero[7..13].fill(0);
        let info = PairInfo::parse(&zero).unwrap();
        assert_eq!(info.bound_device_id, [0u8; 6]);
        assert!(!info.has_bound_device_id());

        let err = PairInfo::parse(&observed[..12]).unwrap_err();
        assert_eq!(err.status, 400);
    }

    #[test]
    fn parse_pairing_command_rejects_malformed() {
        assert!(parse_pairing_command(&[17, 0]).is_none());
        assert!(parse_pairing_command(&[17, 0, 2, 0x10]).is_none());
        assert!(parse_pairing_command(&[17, 0, 2, 0x10, 0x00]).is_none());
        assert!(parse_pairing_command(&[25, 0, 4, 0x10, 0x00, 0x02, 0xaa]).is_none());
        let status = parse_pairing_command(&[23, 0, 1, 3]).unwrap();
        assert_eq!(
            (status.command, status.body, status.tlvs.len()),
            (23, vec![3], 0)
        );
        let ecdh = parse_pairing_command(&[17, 0, 4, 25, 0, 1, 9]).unwrap();
        assert_eq!(ecdh.tlvs.get(&TLV_ECDH_PUBLIC_KEY), Some(&vec![9]));
    }
}
