//! A Meta Realtime Voice handshake and `session.created` as the kind's
//! [`Session`], both ways.

use respan_gateway_core::Native;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{AudioFormat, Session, Turns, Vad};
use serde_json::{Value, json};

use super::{DEFAULT_FORMAT, Key};
use crate::json::{at, merge, number, put, remove, set, string, take, text};

const MODEL: &[&str] = &["model"];
const SESSION_MODEL: &[&str] = &["session", "model"];
const INSTRUCTIONS: &[&str] = &["session", "instructions"];
const VOICE: &[&str] = &["session", "audio", "output", "voice"];
const INPUT_FORMAT: &[&str] = &["session", "audio", "input", "format"];
const OUTPUT_FORMAT: &[&str] = &["session", "audio", "output", "format"];
/// Whether Meta answers each turn itself, or waits for `response.create`.
pub(super) const CREATE_RESPONSE: &[&str] = &[
    "session",
    "audio",
    "input",
    "turn_detection",
    "create_response",
];
const VAD: &[&str] = &[
    "session",
    "audio",
    "input",
    "turn_detection",
    "vad_settings",
];

/// The `endpointing_delay_ms` values Meta's `native_vad` takes.
const VAD_DELAYS_MS: [u32; 5] = [200, 400, 600, 800, 1_000];

/// A handshake (`{"model", "authorization", "session"}`), without its
/// `authorization`: a client's key never enters the session's native.
pub(super) fn decode_handshake(mut v: Value) -> Session {
    remove(&mut v, &["authorization"]);
    decode(v, MODEL)
}

/// A `session.created` event's body (`{"session": {..}}`).
pub(super) fn decode_created(v: Value) -> Session {
    decode(v, SESSION_MODEL)
}

fn decode(mut v: Value, model: &[&str]) -> Session {
    let v = &mut v;
    let mut s = Session::default();
    s.model = take(v, model, string, text);
    s.instructions = take(v, INSTRUCTIONS, string, text);
    s.voice = take(v, VOICE, string, text);
    s.input_audio = take_format(v, INPUT_FORMAT);
    s.output_audio = take_format(v, OUTPUT_FORMAT);
    s.turns = take_turns(v);
    (s.input_transcription, s.output_transcription) = (Some(true), Some(true));
    s.native = Native::json::<Key>(std::mem::take(v));
    s
}

/// `s` as a handshake (`{"model", "session"}`).
pub(super) fn encode_handshake(s: &Session) -> Value {
    encode(s, MODEL)
}

/// `s` as a `session.created` event's body (`{"session": {..}}`).
pub(super) fn encode_created(s: &Session) -> Value {
    encode(s, SESSION_MODEL)
}

fn encode(s: &Session, model: &[&str]) -> Value {
    let mut v = json!({});
    put(&mut v, model, s.model.as_ref().and_then(text));
    put(&mut v, INSTRUCTIONS, s.instructions.as_ref().and_then(text));
    put(&mut v, VOICE, s.voice.as_ref().and_then(text));
    for format in [INPUT_FORMAT, OUTPUT_FORMAT] {
        let pcm = json!({"type": "audio/pcm", "rate": DEFAULT_FORMAT.rate});
        set(&mut v, format, pcm);
    }
    match &s.turns {
        Some(Turns::Manual) => set(&mut v, VAD, json!({"type": "manual_endpointing"})),
        Some(Turns::Server(vad)) => {
            let mut settings = json!({"type": "native_vad"});
            let delay = vad.silence_ms.map(Value::from);
            put(&mut settings, &["endpointing_delay_ms"], delay);
            merge(&mut settings, vad.native.fields::<Key>());
            set(&mut v, VAD, settings);
        }
        _ => {}
    }
    merge(&mut v, s.native.fields::<Key>());
    v
}

fn take_format(v: &mut Value, path: &[&str]) -> Option<AudioFormat> {
    let read = |f: &Value| {
        let rate = f.get("rate")?.as_u64()?.try_into().ok()?;
        (f.get("type")? == "audio/pcm").then(|| AudioFormat::pcm16(rate))
    };
    take(v, path, read, |f| {
        Some(json!({"type": "audio/pcm", "rate": f.rate}))
    })
}

/// Who ends the user's turns, if `v` says; `create_response` stays native.
fn take_turns(v: &mut Value) -> Option<Turns> {
    let kind = string(at(v, VAD)?.get("type")?)?;
    let path = |field| [VAD, &[field]].concat();
    match kind.as_str() {
        "manual_endpointing" => {
            remove(v, &path("type"));
            Some(Turns::Manual)
        }
        "native_vad" => {
            remove(v, &path("type"));
            let mut vad = Vad::default();
            vad.silence_ms = take(
                v,
                &path("endpointing_delay_ms"),
                |ms| ms.as_u64()?.try_into().ok(),
                |ms: &u32| number(&u64::from(*ms)),
            );
            vad.native = Native::json::<Key>(remove(v, VAD).unwrap_or_default());
            Some(Turns::Server(vad))
        }
        _ => None,
    }
}

/// The `endpointing_delay_ms` Meta takes that is nearest to `ms`.
pub(super) fn snap_delay(ms: u32) -> u32 {
    VAD_DELAYS_MS
        .into_iter()
        .min_by_key(|delay| delay.abs_diff(ms))
        .unwrap_or(ms)
}
