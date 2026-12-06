// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `AA55` data / `55AA` acknowledgement framing, CRC16-XMODEM, and the
//! single-byte sliding-resync stream parser.
//!
//! Wire layout: `magic:BE16 | bodyLen:BE16 | seq:BE16 | flags:u8 | addr?:u8 |
//! slice?:u8[flags>>5] | protocolID:u8 | payload | crc16_xmodem(body):BE16`.
//! Parity targets: `ProtocolCodec.swift`, `BLEReadinessSession.processPairingFrames`
//! and `Tests/Fixtures/protocol-vectors.json`.

use super::protobuf::{first_bytes, first_varint, parse_fields};
use super::MAX_FRAME_PAYLOAD;
use crate::types::{BridgeError, RemoteMessage};

/// `AA55` business data frame magic.
pub const DATA_MAGIC: u16 = 0xAA55;
/// `55AA` transport acknowledgement magic.
pub const ACK_MAGIC: u16 = 0x55AA;
/// Largest buffered partial frame before the parser forces a resync.
pub const MAX_FRAME_BYTES: usize = 65_541;

/// CRC16-XMODEM (poly 0x1021, init 0, no reflection, no xorout).
pub fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Builds a frame with a 4-byte header (no addr/slice bytes are ever emitted).
pub fn build_frame(
    protocol_id: u8,
    sequence: u16,
    payload: &[u8],
    magic: u16,
    flags: u8,
) -> Result<Vec<u8>, BridgeError> {
    if payload.len() > MAX_FRAME_PAYLOAD {
        return Err(BridgeError::payload_too_large(format!(
            "Protocol payload exceeds {MAX_FRAME_PAYLOAD} bytes"
        )));
    }
    let body_len = payload.len() + 4;
    let mut frame = Vec::with_capacity(body_len + 6);
    frame.extend_from_slice(&magic.to_be_bytes());
    frame.extend_from_slice(&(body_len as u16).to_be_bytes());
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.push(flags);
    frame.push(protocol_id);
    frame.extend_from_slice(payload);
    let crc = crc16_xmodem(&frame[4..]);
    frame.extend_from_slice(&crc.to_be_bytes());
    Ok(frame)
}

/// Builds an `AA55` data frame with `flags = 0`.
pub fn build_data_frame(
    protocol_id: u8,
    sequence: u16,
    payload: &[u8],
) -> Result<Vec<u8>, BridgeError> {
    build_frame(protocol_id, sequence, payload, DATA_MAGIC, 0)
}

/// Builds a `55AA` acknowledgement echoing the peer's protocol and sequence.
pub fn build_ack_frame(protocol_id: u8, sequence: u16) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10);
    frame.extend_from_slice(&ACK_MAGIC.to_be_bytes());
    frame.extend_from_slice(&4u16.to_be_bytes());
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.push(0);
    frame.push(protocol_id);
    let crc = crc16_xmodem(&frame[4..]);
    frame.extend_from_slice(&crc.to_be_bytes());
    frame
}

fn header_len(flags: u8) -> usize {
    4 + usize::from(flags & 2 != 0) + usize::from(flags >> 5)
}

/// Decodes one complete `AA55` frame (exact length, valid CRC).
///
/// `0x06`/`0x19` payloads that parse as a JSON object are returned raw with
/// `message_type` from JSON `type` (0x06) or `1` (0x19). Everything else is a
/// protobuf envelope: field 1 → `version` (the fixture's `action`), 2 →
/// `message_type`, 3 → `json` (object only), 4 → `audio_data` (non-empty only).
/// `received_at_ms` is always `0`; callers stamp wall-clock time.
pub fn decode_data_frame(frame: &[u8]) -> Option<RemoteMessage> {
    if frame.len() < 10 || frame[0] != 0xAA || frame[1] != 0x55 {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
    if frame.len() != 4 + length + 2 || length < 4 {
        return None;
    }
    let body = &frame[4..4 + length];
    let stored = u16::from_be_bytes([frame[4 + length], frame[5 + length]]);
    if crc16_xmodem(body) != stored {
        return None;
    }
    let sequence = u16::from_be_bytes([body[0], body[1]]);
    let flags = body[2];
    let header = header_len(flags);
    if body.len() < header {
        return None;
    }
    let protocol_id = body[header - 1];
    let payload = &body[header..];
    let mut message = RemoteMessage {
        is_ack: false,
        protocol_id,
        sequence,
        flags,
        received_at_ms: 0,
        raw_payload: payload.to_vec(),
        version: None,
        message_type: None,
        json: None,
        audio_data: None,
    };

    if protocol_id == 0x06 || protocol_id == 0x19 {
        if let Ok(value @ serde_json::Value::Object(_)) =
            serde_json::from_slice::<serde_json::Value>(payload)
        {
            message.message_type = if protocol_id == 0x19 {
                Some(1)
            } else {
                value.get("type").and_then(serde_json::Value::as_u64)
            };
            message.json = Some(value);
            return Some(message);
        }
    }

    let fields = parse_fields(payload);
    message.version = first_varint(&fields, 1);
    message.message_type = first_varint(&fields, 2);
    message.json = first_bytes(&fields, 3)
        .filter(|b| !b.is_empty())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
        .filter(serde_json::Value::is_object);
    message.audio_data = first_bytes(&fields, 4)
        .filter(|b| !b.is_empty())
        .map(<[u8]>::to_vec);
    Some(message)
}

/// Decodes a complete 10-byte `55AA` acknowledgement.
fn decode_ack_frame(frame: &[u8]) -> Option<RemoteMessage> {
    if frame.len() != 10 || frame[0] != 0x55 || frame[1] != 0xAA || frame[2..4] != [0, 4] {
        return None;
    }
    let body = &frame[4..8];
    if crc16_xmodem(body) != u16::from_be_bytes([frame[8], frame[9]]) {
        return None;
    }
    Some(RemoteMessage {
        is_ack: true,
        protocol_id: body[3],
        sequence: u16::from_be_bytes([body[0], body[1]]),
        flags: body[2],
        received_at_ms: 0,
        raw_payload: Vec::new(),
        version: None,
        message_type: None,
        json: None,
        audio_data: None,
    })
}

/// True when a complete, CRC-valid frame starts anywhere at or after `first`.
fn contains_complete_valid_frame(buffer: &[u8], first: usize) -> bool {
    let count = buffer.len();
    let mut offset = first;
    while offset + 10 <= count {
        let is_data = buffer[offset] == 0xAA && buffer[offset + 1] == 0x55;
        let is_ack = buffer[offset] == 0x55 && buffer[offset + 1] == 0xAA;
        if is_data || is_ack {
            let length = usize::from(u16::from_be_bytes([buffer[offset + 2], buffer[offset + 3]]));
            let end = offset + 4 + length + 2;
            if length >= 4 && end <= count {
                let candidate = &buffer[offset..end];
                let valid = if is_ack {
                    decode_ack_frame(candidate).is_some()
                } else {
                    decode_data_frame(candidate).is_some()
                };
                if valid {
                    return true;
                }
            }
        }
        offset += 1;
    }
    false
}

fn find_magic(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(2)
        .position(|w| (w[0] == 0xAA && w[1] == 0x55) || (w[0] == 0x55 && w[1] == 0xAA))
}

/// Incremental parser that survives garbage, truncated frames and CRC errors
/// by sliding one byte at a time, exactly like the macOS BLE/RFCOMM readers.
#[derive(Debug, Default, Clone)]
pub struct StreamParser {
    buffer: Vec<u8>,
}

impl StreamParser {
    pub fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    /// Drops any buffered partial frame (e.g. after a link reset).
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Appends `chunk` and returns every frame completed by it, in order.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<RemoteMessage> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while self.buffer.len() >= 4 {
            let Some(start) = find_magic(&self.buffer) else {
                let keep = self.buffer.len() - 1;
                self.buffer.drain(..keep);
                break;
            };
            self.buffer.drain(..start);
            if self.buffer.len() < 4 {
                break;
            }
            let buf = &self.buffer;
            let is_ack = buf[0] == 0x55;
            let length = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
            let header_known = buf.len() >= 7;
            let header_min = if header_known { header_len(buf[6]) } else { 4 };
            if length < 4 || (header_known && length < header_min) || (is_ack && length != 4) {
                self.buffer.remove(0);
                continue;
            }
            let frame_len = 4 + length + 2;
            if buf.len() < frame_len {
                if buf.len() > MAX_FRAME_BYTES || contains_complete_valid_frame(buf, 1) {
                    self.buffer.remove(0);
                    continue;
                }
                break;
            }
            let candidate = &buf[..frame_len];
            let decoded = if is_ack {
                decode_ack_frame(candidate)
            } else {
                decode_data_frame(candidate)
            };
            match decoded {
                Some(message) => {
                    self.buffer.drain(..frame_len);
                    out.push(message);
                }
                None => {
                    self.buffer.remove(0);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const VECTORS: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../Tests/Fixtures/protocol-vectors.json"
    ));

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    fn unhex(value: &Value) -> Vec<u8> {
        hex::decode(value.as_str().unwrap()).unwrap()
    }

    fn json_bytes(value: &Value) -> Vec<u8> {
        value.as_str().unwrap().as_bytes().to_vec()
    }

    #[test]
    fn protocol_vectors_crc16_xmodem() {
        let v = vectors();
        let cases = v["crc16_xmodem"].as_array().unwrap();
        assert_eq!(cases.len(), 3);
        for case in cases {
            let data = unhex(&case["hex"]);
            assert_eq!(
                u64::from(crc16_xmodem(&data)),
                case["crc16"].as_u64().unwrap(),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn protocol_vectors_frames_and_extended_flags() {
        let v = vectors();
        let frames = &v["frames"];

        let n = &frames["notification"];
        let mut pb = Vec::new();
        super::super::protobuf::encode_field_varint(1, 1, &mut pb);
        super::super::protobuf::encode_field_varint(2, 2, &mut pb);
        super::super::protobuf::encode_field_bytes(3, &json_bytes(&n["json"]), &mut pb);
        super::super::protobuf::encode_field_bytes(4, &[], &mut pb);
        let built = build_data_frame(n["protocol"].as_u64().unwrap() as u8, 7, &pb).unwrap();
        assert_eq!(built, unhex(&n["hex"]));
        let decoded = decode_data_frame(&built).unwrap();
        assert_eq!((decoded.protocol_id, decoded.sequence), (21, 7));
        assert_eq!((decoded.version, decoded.message_type), (Some(1), Some(2)));
        assert_eq!(decoded.json.unwrap()["content"], "Hi");
        assert_eq!(decoded.audio_data, None);

        let d = &frames["display"];
        let mut pb = Vec::new();
        super::super::protobuf::encode_field_varint(1, 1, &mut pb);
        super::super::protobuf::encode_field_varint(2, 5, &mut pb);
        super::super::protobuf::encode_field_bytes(3, &json_bytes(&d["json"]), &mut pb);
        let built = build_data_frame(23, 42, &pb).unwrap();
        assert_eq!(built, unhex(&d["hex"]));
        let decoded = decode_data_frame(&built).unwrap();
        assert_eq!((decoded.sequence, decoded.message_type), (42, Some(5)));
        assert_eq!(decoded.json.unwrap()["sid"], "abc");

        let p = &frames["pairing"];
        let built = build_data_frame(16, 3, &unhex(&p["hex"])[8..unhex(&p["hex"]).len() - 2]);
        assert_eq!(built.unwrap(), unhex(&p["hex"]));

        let a = &frames["acknowledgement"];
        assert_eq!(build_ack_frame(23, 42), unhex(&a["hex"]));
        assert_eq!(
            build_frame(23, 42, &[], ACK_MAGIC, 0).unwrap(),
            unhex(&a["hex"])
        );
        assert!(decode_data_frame(&unhex(&a["hex"])).is_none());

        let e = &frames["extended_flags"];
        let decoded = decode_data_frame(&unhex(&e["hex"])).unwrap();
        assert_eq!(u64::from(decoded.sequence), e["sequence"].as_u64().unwrap());
        assert_eq!(
            u64::from(decoded.protocol_id),
            e["protocol"].as_u64().unwrap()
        );
        assert_eq!(u64::from(decoded.flags), e["flags"].as_u64().unwrap());
        assert_eq!(decoded.needs_ack(), e["needs_ack"].as_bool().unwrap());
        assert_eq!(decoded.version, e["action"].as_u64());
        assert_eq!(decoded.message_type, e["type"].as_u64());
        let expected: Value = serde_json::from_str(e["json"].as_str().unwrap()).unwrap();
        assert_eq!(decoded.json, Some(expected));
        assert_eq!(decoded.received_at_ms, 0);

        let mut corrupt = unhex(&e["hex"]);
        let last = corrupt.len() - 1;
        corrupt[last] ^= 1;
        assert!(decode_data_frame(&corrupt).is_none());
    }

    fn assert_expected(frames: &[RemoteMessage], expected: &[Value]) {
        assert_eq!(frames.len(), expected.len());
        for (frame, want) in frames.iter().zip(expected) {
            assert_eq!(
                u64::from(frame.protocol_id),
                want["protocol"].as_u64().unwrap()
            );
            assert_eq!(
                u64::from(frame.sequence),
                want["sequence"].as_u64().unwrap()
            );
            assert_eq!(u64::from(frame.flags), want["flags"].as_u64().unwrap());
            assert_eq!(frame.is_ack, want["acknowledgement"].as_bool().unwrap());
        }
    }

    #[test]
    fn protocol_vectors_stream_recovery_byte_by_byte() {
        let v = vectors();
        let stream = unhex(&v["stream_recovery"]["hex"]);
        let expected = v["stream_recovery"]["expected_frames"].as_array().unwrap();

        let mut parser = StreamParser::new();
        let mut frames = Vec::new();
        for byte in &stream {
            frames.extend(parser.feed(std::slice::from_ref(byte)));
        }
        assert_expected(&frames, expected);

        let mut parser = StreamParser::new();
        assert_expected(&parser.feed(&stream), expected);

        for chunk_size in [2usize, 3, 7, 13] {
            let mut parser = StreamParser::new();
            let mut frames = Vec::new();
            for chunk in stream.chunks(chunk_size) {
                frames.extend(parser.feed(chunk));
            }
            assert_expected(&frames, expected);
        }
    }

    #[test]
    fn stream_parser_clear_and_garbage_retention() {
        let mut parser = StreamParser::new();
        assert!(parser.feed(&[0x01, 0x02, 0x03, 0x55]).is_empty());
        assert_eq!(parser.buffer, vec![0x55]);
        let ack = build_ack_frame(0x17, 9);
        assert_eq!(parser.feed(&ack[1..]).len(), 1);
        assert!(parser.feed(&ack[..6]).is_empty());
        parser.clear();
        assert!(parser.feed(&ack[6..]).is_empty());
        let frames = parser.feed(&ack);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].is_ack && !frames[0].needs_ack());
        assert_eq!((frames[0].protocol_id, frames[0].sequence), (0x17, 9));
    }

    #[test]
    fn payload_limit_65531_enforced() {
        assert_eq!(MAX_FRAME_PAYLOAD, 65_531);
        let max = vec![0u8; MAX_FRAME_PAYLOAD];
        let frame = build_data_frame(0x15, 1, &max).unwrap();
        assert_eq!(frame.len(), MAX_FRAME_PAYLOAD + 10);
        assert_eq!(&frame[2..4], &[0xFF, 0xFF]);
        assert_eq!(
            decode_data_frame(&frame).unwrap().raw_payload.len(),
            MAX_FRAME_PAYLOAD
        );

        let over = vec![0u8; MAX_FRAME_PAYLOAD + 1];
        let err = build_data_frame(0x15, 1, &over).unwrap_err();
        assert_eq!(err.status, 413);
        assert_eq!(
            build_frame(0x15, 1, &over, ACK_MAGIC, 1)
                .unwrap_err()
                .status,
            413
        );

        let huge_tlv = vec![0u8; 65_536];
        let err = super::super::tlv::build_pairing_frame(0, 24, &[(16, &huge_tlv)]).unwrap_err();
        assert_eq!(err.status, 413);
        let body = serde_json::json!({ "content": "x".repeat(MAX_FRAME_PAYLOAD) });
        let err = super::super::messages::build_notification_frame(0, &body).unwrap_err();
        assert_eq!(err.status, 413);
    }
}
