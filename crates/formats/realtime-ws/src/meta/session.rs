//! A Meta Realtime Voice handshake and `session.created` as the kind's
//! [`Session`], both ways.

use respan_gateway_core::Native;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{AudioFormat, Encoding, Session, Turns, Vad};
use serde_json::{Value, json};

use super::{DEFAULT_FORMAT, Key};
use crate::json::{at, merge, number, remove, set, string, take, text};

const MODEL: &[&str] = &["model"];
const SESSION_MODEL: &[&str] = &["session", "model"];
const INSTRUCTIONS: &[&str] = &["session", "instructions"];
const VOICE: &[&str] = &["session", "audio", "output", "voice"];
const INPUT_FORMAT: &[&str] = &["session", "audio", "input", "format"];
const OUTPUT_FORMAT: &[&str] = &["session", "audio", "output", "format"];
const TURN_DETECTION: &[&str] = &["session", "audio", "input", "turn_detection"];

/// Allowed `endpointing_delay_ms` values for Meta's `native_vad`.
const VAD_DELAYS_MS: [u32; 5] = [200, 400, 600, 800, 1_000];
const DEFAULT_VAD_DELAY_MS: u32 = 600;

/// Decodes a Meta handshake (`{"model", "authorization", "session"}`) into a
/// [`Session`], stripping `authorization` so credentials never enter native.
pub(super) fn decode_handshake(mut v: Value) -> Session {
    remove(&mut v, &["authorization"]);
    let model = take(&mut v, MODEL, string, text);
    let mut s = decode_session(v);
    s.model = model.or(s.model);
    s
}

/// Decodes a `session.created` message body (`{"session": {...}}`) into a [`Session`].
pub(super) fn decode_created(mut v: Value) -> Session {
    let model = take(&mut v, SESSION_MODEL, string, text);
    let mut s = decode_session(v);
    s.model = model.or(s.model);
    s
}

fn decode_session(mut v: Value) -> Session {
    let v = &mut v;
    let mut s = Session::default();
    s.instructions = take(v, INSTRUCTIONS, string, text);
    s.voice = take(v, VOICE, string, text);
    s.input_audio = take_format(v, INPUT_FORMAT);
    s.output_audio = take_format(v, OUTPUT_FORMAT);
    s.turns = take_turns(v);
    (s.input_transcription, s.output_transcription) = (Some(true), Some(true));
    s.native = Native::json::<Key>(std::mem::take(v));
    s
}

/// Encodes `s` into a Meta handshake JSON frame (`{"model", "session"}`).
pub(super) fn encode_handshake(s: &Session) -> Value {
    let mut v = json!({});
    if let Some(model) = s.model.as_deref() {
        set(&mut v, MODEL, model.into());
    }
    merge(&mut v, s.native.fields::<Key>());
    remove(&mut v, &["authorization"]);
    merge_session(&mut v, s);
    apply_turn_detection(&mut v, s.turns.as_ref());
    v
}

/// Encodes `s` into a `session.created` message body (`{"session": {...}}`).
pub(super) fn encode_created(s: &Session) -> Value {
    let mut v = json!({});
    merge(&mut v, s.native.fields::<Key>());
    remove(&mut v, &["authorization"]);
    merge_session(&mut v, s);
    if let Some(model) = s.model.as_deref() {
        set(&mut v, SESSION_MODEL, model.into());
    }
    apply_turn_detection(&mut v, s.turns.as_ref());
    v
}

fn merge_session(v: &mut Value, s: &Session) {
    let Some(obj) = v.as_object_mut() else {
        return;
    };
    let slot = obj.entry("session").or_insert_with(|| json!({}));
    merge_value(slot, encode_session(s));
}

fn merge_value(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, val) in s {
                merge_value(d.entry(k).or_insert(Value::Null), val);
            }
        }
        (d, val) => *d = val,
    }
}

fn encode_session(s: &Session) -> Value {
    let mut session = json!({
        "audio": {
            "input": { "format": pcm_json() },
            "output": { "format": pcm_json() },
        }
    });
    if let Some(instructions) = s.instructions.as_deref() {
        set(&mut session, &["instructions"], instructions.into());
    }
    if let Some(voice) = s.voice.as_deref() {
        set(&mut session, &["audio", "output", "voice"], voice.into());
    }
    session
}

fn apply_turn_detection(v: &mut Value, turns: Option<&Turns>) {
    let Some(turns) = turns else {
        if at(v, TURN_DETECTION).is_none() {
            set(
                v,
                TURN_DETECTION,
                json!({
                    "create_response": true,
                    "vad_settings": {
                        "type": "native_vad",
                        "endpointing_delay_ms": DEFAULT_VAD_DELAY_MS,
                    }
                }),
            );
        }
        return;
    };
    let mut td = at(v, TURN_DETECTION)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match turns {
        Turns::Manual => {
            td.entry("create_response")
                .or_insert_with(|| Value::Bool(false));
            let mut vad_settings = td
                .get("vad_settings")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            vad_settings.insert("type".into(), "manual_endpointing".into());
            td.insert("vad_settings".into(), Value::Object(vad_settings));
        }
        Turns::Server(vad) => {
            td.entry("create_response")
                .or_insert_with(|| Value::Bool(true));
            let mut vad_settings = td
                .get("vad_settings")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            vad_settings.insert("type".into(), "native_vad".into());
            if let Some(delay) = vad.silence_ms {
                vad_settings.insert("endpointing_delay_ms".into(), snap_delay(delay).into());
            } else {
                vad_settings
                    .entry("endpointing_delay_ms")
                    .or_insert_with(|| DEFAULT_VAD_DELAY_MS.into());
            }
            let mut vad_val = Value::Object(vad_settings);
            merge(&mut vad_val, vad.native.fields::<Key>());
            td.insert("vad_settings".into(), vad_val);
        }
        _ => {}
    }
    set(v, TURN_DETECTION, Value::Object(td));
}

fn pcm_json() -> Value {
    json!({"type": "audio/pcm", "rate": DEFAULT_FORMAT.rate})
}

fn take_format(v: &mut Value, path: &[&str]) -> Option<AudioFormat> {
    let f = at(v, path)?;
    if f.get("type").and_then(Value::as_str) != Some("audio/pcm") {
        return None;
    }
    let rate: u32 = f.get("rate")?.as_u64()?.try_into().ok()?;
    let format = AudioFormat::pcm16(rate);
    if format.encoding != Encoding::Pcm16 {
        return None;
    }
    take(v, &[path, &["type"]].concat(), string, text);
    take(v, &[path, &["rate"]].concat(), |r| r.as_u64(), number);
    Some(format)
}

fn take_turns(v: &mut Value) -> Option<Turns> {
    let td = at(v, TURN_DETECTION)?.as_object()?;
    let vad_type = td.get("vad_settings")?.get("type")?.as_str()?;
    match vad_type {
        "manual_endpointing" => {
            take(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "vad_settings",
                    "type",
                ],
                string,
                text,
            );
            if at(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "create_response",
                ],
            ) == Some(&Value::Bool(false))
            {
                remove(
                    v,
                    &[
                        "session",
                        "audio",
                        "input",
                        "turn_detection",
                        "create_response",
                    ],
                );
            }
            Some(Turns::Manual)
        }
        "native_vad" => {
            take(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "vad_settings",
                    "type",
                ],
                string,
                text,
            );
            if at(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "create_response",
                ],
            ) == Some(&Value::Bool(true))
            {
                remove(
                    v,
                    &[
                        "session",
                        "audio",
                        "input",
                        "turn_detection",
                        "create_response",
                    ],
                );
            }
            let delay = take(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "vad_settings",
                    "endpointing_delay_ms",
                ],
                |n| n.as_u64().and_then(|v| u32::try_from(v).ok()),
                |n| Some((*n).into()),
            );
            let native_map = remove(
                v,
                &[
                    "session",
                    "audio",
                    "input",
                    "turn_detection",
                    "vad_settings",
                ],
            )
            .and_then(|val| val.as_object().cloned())
            .unwrap_or_default();
            let mut vad = Vad::default();
            vad.silence_ms = delay;
            vad.native = if native_map.is_empty() {
                Native::default()
            } else {
                Native::json::<Key>(Value::Object(native_map))
            };
            Some(Turns::Server(vad))
        }
        _ => None,
    }
}

/// Snaps `ms` to the nearest allowed Meta `endpointing_delay_ms` value.
pub(super) fn snap_delay(ms: u32) -> u32 {
    VAD_DELAYS_MS
        .into_iter()
        .min_by_key(|d| d.abs_diff(ms))
        .unwrap_or(DEFAULT_VAD_DELAY_MS)
}
