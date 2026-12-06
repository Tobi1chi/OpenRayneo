// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Minimal protobuf wire-format encoder/decoder and canonical JSON encoding.
//!
//! Mirrors `ProtocolCodec.varint/field/fields` (Swift) and the hardware-verified
//! `rayneo_smoke.py` helpers. Only varint (wire 0) and length-delimited (wire 2)
//! fields are surfaced; fixed64 (wire 1) and fixed32 (wire 5) are skipped.

use crate::types::BridgeError;
use serde_json::Value;

/// One decoded protobuf field. Exactly one of `varint` / `bytes` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbField {
    pub number: u64,
    pub wire_type: u8,
    pub varint: Option<u64>,
    pub bytes: Option<Vec<u8>>,
}

/// Appends `value` as a base-128 varint.
pub fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Decodes a varint at `*offset`, advancing it. Returns `None` on truncation
/// or when more than 64 bits of continuation are present.
pub fn decode_varint(data: &[u8], offset: &mut usize) -> Option<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    while *offset < data.len() && shift < 64 {
        let byte = data[*offset];
        *offset += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

/// Appends a varint field (wire type 0).
pub fn encode_field_varint(number: u64, value: u64, out: &mut Vec<u8>) {
    encode_varint(number << 3, out);
    encode_varint(value, out);
}

/// Appends a length-delimited field (wire type 2).
pub fn encode_field_bytes(number: u64, value: &[u8], out: &mut Vec<u8>) {
    encode_varint((number << 3) | 2, out);
    encode_varint(value.len() as u64, out);
    out.extend_from_slice(value);
}

/// Parses top-level fields, stopping silently at the first malformed field.
pub fn parse_fields(data: &[u8]) -> Vec<PbField> {
    let mut fields = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let Some(tag) = decode_varint(data, &mut offset) else {
            break;
        };
        let number = tag >> 3;
        let wire_type = (tag & 7) as u8;
        match wire_type {
            0 => {
                let Some(value) = decode_varint(data, &mut offset) else {
                    break;
                };
                fields.push(PbField {
                    number,
                    wire_type,
                    varint: Some(value),
                    bytes: None,
                });
            }
            2 => {
                let Some(length) = decode_varint(data, &mut offset) else {
                    break;
                };
                let remaining = (data.len() - offset) as u64;
                if length > remaining {
                    break;
                }
                let end = offset + length as usize;
                fields.push(PbField {
                    number,
                    wire_type,
                    varint: None,
                    bytes: Some(data[offset..end].to_vec()),
                });
                offset = end;
            }
            1 => {
                if offset + 8 > data.len() {
                    break;
                }
                offset += 8;
            }
            5 => {
                if offset + 4 > data.len() {
                    break;
                }
                offset += 4;
            }
            _ => break,
        }
    }
    fields
}

/// First varint value for field `number`.
pub fn first_varint(fields: &[PbField], number: u64) -> Option<u64> {
    fields
        .iter()
        .find(|f| f.number == number && f.wire_type == 0)
        .and_then(|f| f.varint)
}

/// First length-delimited value for field `number`.
pub fn first_bytes(fields: &[PbField], number: u64) -> Option<&[u8]> {
    fields
        .iter()
        .find(|f| f.number == number && f.wire_type == 2)
        .and_then(|f| f.bytes.as_deref())
}

/// Compact JSON with recursively sorted object keys and raw (unescaped) UTF-8,
/// byte-identical to Python `json.dumps(sort_keys=True, separators=(",", ":"),
/// ensure_ascii=False)` used by the hardware-verified smoke reference.
pub fn encode_canonical_json(value: &Value) -> Result<Vec<u8>, BridgeError> {
    let mut out = Vec::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &Value, out: &mut Vec<u8>) -> Result<(), BridgeError> {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_scalar(&Value::String(key.clone()), out)?;
                out.push(b':');
                write_canonical(&map[key], out)?;
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical(item, out)?;
            }
            out.push(b']');
        }
        scalar => write_scalar(scalar, out)?,
    }
    Ok(())
}

fn write_scalar(value: &Value, out: &mut Vec<u8>) -> Result<(), BridgeError> {
    let encoded = serde_json::to_vec(value)
        .map_err(|e| BridgeError::internal(format!("JSON encoding failed: {e}")))?;
    out.extend_from_slice(&encoded);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn varint_roundtrip_and_overflow_guard() {
        for value in [0u64, 1, 127, 128, 300, 16_384, u32::MAX as u64, u64::MAX] {
            let mut buf = Vec::new();
            encode_varint(value, &mut buf);
            let mut offset = 0;
            assert_eq!(decode_varint(&buf, &mut offset), Some(value));
            assert_eq!(offset, buf.len());
        }
        let mut buf = Vec::new();
        encode_varint(300, &mut buf);
        assert_eq!(buf, vec![0xac, 0x02]);
        let mut offset = 0;
        assert_eq!(decode_varint(&[0x80, 0x80], &mut offset), None);
        let mut offset = 0;
        assert_eq!(decode_varint(&[0xff; 11], &mut offset), None);
    }

    #[test]
    fn parse_fields_skips_fixed_and_stops_on_truncation() {
        let mut pb = Vec::new();
        encode_field_varint(1, 1, &mut pb);
        pb.extend_from_slice(&[(2 << 3) | 1, 1, 2, 3, 4, 5, 6, 7, 8]); // fixed64
        pb.extend_from_slice(&[(3 << 3) | 5, 1, 2, 3, 4]); // fixed32
        encode_field_bytes(4, b"xy", &mut pb);
        pb.extend_from_slice(&[(5 << 3) | 2, 9, b'z']); // truncated length
        let fields = parse_fields(&pb);
        assert_eq!(fields.len(), 2);
        assert_eq!(first_varint(&fields, 1), Some(1));
        assert_eq!(first_bytes(&fields, 4), Some(&b"xy"[..]));
        assert_eq!(first_bytes(&fields, 5), None);
    }

    #[test]
    fn canonical_json_sorts_recursively_and_keeps_utf8() {
        let value = json!({"b": 1, "a": {"z": [true, null], "c": "é\"\n/"}, "A": 1.5});
        let encoded = encode_canonical_json(&value).unwrap();
        assert_eq!(
            String::from_utf8(encoded).unwrap(),
            r#"{"A":1.5,"a":{"c":"é\"\n/","z":[true,null]},"b":1}"#
        );
    }
}
