// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! v1 business message builders: `0x06` capability reply, `0x15` notification,
//! `0x17` live prompt (audio capture) and `0x0d` native assistant control.
//!
//! Envelope: protobuf `1=version(1)`, `2=type`, `3=canonical JSON`, and for
//! `0x15` only an empty `4=binary`. `0x06` replies are raw canonical JSON.

use super::codec::build_data_frame;
use super::protobuf::{encode_canonical_json, encode_field_bytes, encode_field_varint};
use super::{PROTO_CAPABILITIES, PROTO_NATIVE_ASSISTANT, PROTO_NOTIFICATION, PROTO_PROMPT};
use crate::types::BridgeError;
use serde_json::{json, Value};

/// `0x15` notification envelope type.
pub const NOTIFICATION_TYPE: u64 = 2;
/// `0x17` host → glasses start capture.
pub const PROMPT_TYPE_START: u64 = 1;
/// `0x17` glasses → host start result (`code=1` accepted).
pub const PROMPT_TYPE_RESULT: u64 = 2;
/// `0x17` host → glasses exit capture.
pub const PROMPT_TYPE_EXIT: u64 = 3;
/// `0x17` glasses → host stereo Opus packet in field 4.
pub const PROMPT_TYPE_AUDIO: u64 = 4;
/// `0x0d` glasses → host Smart Crown wake (`{rc, mode, linkType}`).
pub const NATIVE_TYPE_WAKE: u64 = 1;
/// `0x0d` host → glasses control (`{rc:1}` start, `{rc:2}` stop).
pub const NATIVE_TYPE_CONTROL: u64 = 2;
/// `0x0d` glasses → host mono Opus packet in field 4.
pub const NATIVE_TYPE_AUDIO: u64 = 3;
/// `0x0d` glasses → host assistant exit.
pub const NATIVE_TYPE_EXIT: u64 = 8;
/// `0x0d` glasses → host next round.
pub const NATIVE_TYPE_NEXT_ROUND: u64 = 11;

/// `0x06` reply `{"capabilities":[],"ret":"OK","type":2}` as raw JSON payload.
pub fn build_capabilities_reply_frame(sequence: u16) -> Result<Vec<u8>, BridgeError> {
    let body = json!({"type": 2, "ret": "OK", "capabilities": []});
    build_data_frame(PROTO_CAPABILITIES, sequence, &encode_canonical_json(&body)?)
}

/// `0x15` notification: `type=2`, JSON body in field 3, empty field 4.
pub fn build_notification_frame(sequence: u16, body: &Value) -> Result<Vec<u8>, BridgeError> {
    let mut pb = Vec::new();
    encode_field_varint(1, 1, &mut pb);
    encode_field_varint(2, NOTIFICATION_TYPE, &mut pb);
    encode_field_bytes(3, &encode_canonical_json(body)?, &mut pb);
    encode_field_bytes(4, &[], &mut pb);
    build_data_frame(PROTO_NOTIFICATION, sequence, &pb)
}

/// Generic display envelope (fields 1–3, no field 4).
pub fn build_display_frame(
    protocol_id: u8,
    sequence: u16,
    msg_type: u64,
    body: &Value,
) -> Result<Vec<u8>, BridgeError> {
    let mut pb = Vec::new();
    encode_field_varint(1, 1, &mut pb);
    encode_field_varint(2, msg_type, &mut pb);
    encode_field_bytes(3, &encode_canonical_json(body)?, &mut pb);
    build_data_frame(protocol_id, sequence, &pb)
}

/// `0x17 type=1` conversation-mode capture start for `sid` in `language`.
pub fn build_prompt_start_frame(
    sequence: u16,
    sid: &str,
    language: &str,
) -> Result<Vec<u8>, BridgeError> {
    let body = json!({
        "sid": sid,
        "trigger": 1,
        "force": false,
        "code": 0,
        "settings": {
            "mode": "conversation",
            "source_language": language,
            "target_language": language,
            "save_audio": false,
            "direction": "ahead",
        },
    });
    build_display_frame(PROTO_PROMPT, sequence, PROMPT_TYPE_START, &body)
}

/// `0x17 type=3` capture exit (`reason_code=2`).
pub fn build_prompt_exit_frame(sequence: u16, sid: &str) -> Result<Vec<u8>, BridgeError> {
    let body = json!({"sid": sid, "reason_code": 2, "text": ""});
    build_display_frame(PROTO_PROMPT, sequence, PROMPT_TYPE_EXIT, &body)
}

/// `0x0d` native assistant control envelope (v1 uses `type=2` `{rc:1|2}`).
pub fn build_native_assistant_control_frame(
    sequence: u16,
    msg_type: u64,
    body: &Value,
) -> Result<Vec<u8>, BridgeError> {
    build_display_frame(PROTO_NATIVE_ASSISTANT, sequence, msg_type, body)
}

#[cfg(test)]
mod tests {
    use super::super::codec::decode_data_frame;
    use super::*;

    const CAP_HEX: &str = "aa55002b400000067b226361706162696c6974696573223a5b5d2c22726574223a224f4b222c2274797065223a327dc892";
    const PROMPT_START_HEX: &str = "aa5500c140010017080110011ab6017b22636f6465223a302c22666f726365223a66616c73652c2273657474696e6773223a7b22646972656374696f6e223a226168656164222c226d6f6465223a22636f6e766572736174696f6e222c22736176655f617564696f223a66616c73652c22736f757263655f6c616e6775616765223a22656e2d5553222c227461726765745f6c616e6775616765223a22656e2d5553227d2c22736964223a227369642d746573742d3031222c2274726967676572223a317d2019";
    const PROMPT_EXIT_HEX: &str = "aa55003940020017080110031a2f7b22726561736f6e5f636f6465223a322c22736964223a227369642d746573742d3031222c2274657874223a22227dbc6b";
    const NATIVE_START_HEX: &str = "aa5500124003000d080110021a087b227263223a317dd849";
    const NATIVE_STOP_HEX: &str = "aa5500124004000d080110021a087b227263223a327dffb4";

    #[test]
    fn golden_0x06_0x17_0x0d_business_frames() {
        let cap = build_capabilities_reply_frame(0x4000).unwrap();
        assert_eq!(hex::encode(&cap), CAP_HEX);
        let decoded = decode_data_frame(&cap).unwrap();
        assert_eq!(
            (decoded.protocol_id, decoded.message_type),
            (PROTO_CAPABILITIES, Some(2))
        );
        assert_eq!(decoded.json.unwrap()["ret"], "OK");

        let start = build_prompt_start_frame(0x4001, "sid-test-01", "en-US").unwrap();
        assert_eq!(hex::encode(&start), PROMPT_START_HEX);
        let decoded = decode_data_frame(&start).unwrap();
        assert_eq!(
            (decoded.version, decoded.message_type),
            (Some(1), Some(PROMPT_TYPE_START))
        );
        assert_eq!(
            decoded.json.unwrap()["settings"]["source_language"],
            "en-US"
        );

        let exit = build_prompt_exit_frame(0x4002, "sid-test-01").unwrap();
        assert_eq!(hex::encode(&exit), PROMPT_EXIT_HEX);

        let native_start =
            build_native_assistant_control_frame(0x4003, NATIVE_TYPE_CONTROL, &json!({"rc": 1}));
        assert_eq!(hex::encode(native_start.unwrap()), NATIVE_START_HEX);
        let native_stop =
            build_native_assistant_control_frame(0x4004, NATIVE_TYPE_CONTROL, &json!({"rc": 2}));
        let native_stop = native_stop.unwrap();
        assert_eq!(hex::encode(&native_stop), NATIVE_STOP_HEX);
        let decoded = decode_data_frame(&native_stop).unwrap();
        assert_eq!(decoded.protocol_id, PROTO_NATIVE_ASSISTANT);
        assert_eq!(decoded.json, Some(json!({"rc": 2})));
    }

    #[test]
    fn notification_and_display_match_upstream_fixture() {
        let notif = build_notification_frame(7, &json!({"content": "Hi", "appId": "com.test"}));
        assert_eq!(
            hex::encode(notif.unwrap()),
            "aa55002f00070015080110021a237b226170704964223a22636f6d2e74657374222c22636f6e74656e74223a224869227d2200124d"
        );
        let display = build_display_frame(PROTO_PROMPT, 42, 5, &json!({"status": 1, "sid": "abc"}));
        assert_eq!(
            hex::encode(display.unwrap()),
            "aa550022002a0017080110051a187b22736964223a22616263222c22737461747573223a317db22c"
        );
    }
}
