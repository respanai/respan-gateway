//! A Live Interactions session as the kind's [`Session`], both ways.

use respan_gateway_core::Native;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{AudioFormat, Encoding, Session, Tool};
use serde_json::{Map, Value, json};

use super::Key;
use crate::json::{at, merge, remove, string, take, text};

/// Default input audio format for Live Interactions WebSocket sessions.
pub(super) const DEFAULT_INPUT: AudioFormat = AudioFormat::pcm16(16_000);
/// Default output audio format for Live Interactions WebSocket sessions.
pub(super) const DEFAULT_OUTPUT: AudioFormat = AudioFormat::pcm16(24_000);

const MODEL: &[&str] = &["model"];
const INSTRUCTIONS: &[&str] = &["system_instruction"];
const TOOLS: &[&str] = &["tools"];
const INPUT_STREAM: &[&str] = &["generation_config", "audio_config", "input_stream"];
const SPEECH_CONFIG: &[&str] = &["generation_config", "speech_config"];

/// Whether `model` is a full-duplex Live Interactions model (`gemini-live-duplex-*`).
pub(super) fn is_duplex(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.starts_with("gemini-live-duplex-"))
}

/// Strip `models/` if a caller prefixed a Gemini model id.
pub(super) fn bare_model(model: &str) -> &str {
    model.strip_prefix("models/").unwrap_or(model)
}

/// Decode `interaction.create` or `interaction.update` (already stripped of
/// `event_type`) into [`Session`], keeping unmapped fields in `native`.
pub(super) fn decode(mut v: Value, is_update: bool) -> Session {
    let mut s = Session::default();
    if is_update {
        s.instructions = take(&mut v, INSTRUCTIONS, string, text);
        s.tools = extract_tools(&mut v);
        v["event_type"] = "interaction.update".into();
        s.native = Native::json::<Key>(v);
        return s;
    }
    let model = |m: &Value| Some(bare_model(m.as_str()?).to_owned());
    s.model = take(&mut v, MODEL, model, text);
    s.instructions = take(&mut v, INSTRUCTIONS, string, text);
    s.tools = extract_tools(&mut v);
    s.voice = extract_voice(&mut v);
    s.input_audio = take(&mut v, INPUT_STREAM, input_format, format_string).or(Some(DEFAULT_INPUT));
    s.output_audio = Some(DEFAULT_OUTPUT);
    (s.input_transcription, s.output_transcription) = (Some(true), Some(true));
    s.native = Native::json::<Key>(v);
    s
}

/// Encode `s` as an `interaction.create` payload for the provider.
pub(super) fn encode_create(s: &Session, input_audio: AudioFormat) -> Value {
    let mut v = json!({
        "event_type": "interaction.create",
        "store": false,
    });
    if let Some(model) = &s.model {
        v["model"] = bare_model(model).into();
    }
    if let Some(instructions) = &s.instructions {
        v["system_instruction"] = instructions.as_str().into();
    }
    encode_tools(s, &mut v);
    encode_speech_config(s, &mut v);
    // Keep any native fields (e.g., store, thinking_level, audio_config, input)
    // while letting typed session fields take precedence.
    let mut own = s.native.fields::<Key>().clone();
    // Tools were already merged explicitly so non-function entries survive.
    own.remove("tools");
    if s.voice.is_some()
        && matches!(
            own.get("generation_config")
                .and_then(|g| g.get("speech_config")),
            Some(Value::Array(_))
        )
        && let Some(gc) = own
            .get_mut("generation_config")
            .and_then(Value::as_object_mut)
    {
        gc.remove("speech_config");
    }
    merge(&mut v, &own);
    if v["generation_config"]["audio_config"]["input_stream"].is_null() {
        crate::json::set(&mut v, INPUT_STREAM, format_value(input_audio));
    }
    v
}

/// Encode an `interaction.update` payload from `s`.
pub(super) fn encode_update(s: &Session) -> Value {
    let mut v = json!({"event_type": "interaction.update"});
    if let Some(instructions) = &s.instructions {
        v["system_instruction"] = instructions.as_str().into();
    }
    encode_tools(s, &mut v);
    if v.get("tools").is_none() && s.tools.is_some() {
        v["tools"] = json!([]);
    }
    let mut own = s.native.fields::<Key>().clone();
    own.remove("tools");
    own.remove("event_type");
    merge(&mut v, &own);
    v
}

/// Whether `format` is supported as an input audio format for `model`.
pub(super) fn takes_input(format: AudioFormat, model: Option<&str>) -> bool {
    if is_duplex(model) {
        return format == DEFAULT_INPUT;
    }
    matches!(
        (format.encoding, format.rate),
        (Encoding::Pcm16, 16_000 | 24_000)
    )
}

/// Parse an audio stream mime string (`"audio/pcm;rate=16000"` or object with `mime_type`).
pub(super) fn input_format(v: &Value) -> Option<AudioFormat> {
    let mime = v
        .as_str()
        .or_else(|| v.get("mime_type").and_then(Value::as_str))?;
    parse_mime(mime)
}

pub(super) fn parse_mime(mime: &str) -> Option<AudioFormat> {
    let mut parts = mime.split(';').map(str::trim);
    if parts.next()? != "audio/pcm" {
        return None;
    }
    let rate = parts
        .find_map(|p| p.strip_prefix("rate="))
        .and_then(|r| r.parse::<u32>().ok())
        .unwrap_or(16_000);
    Some(AudioFormat::pcm16(rate))
}

fn format_string(f: &AudioFormat) -> Option<Value> {
    (f.encoding == Encoding::Pcm16).then(|| format_value(*f))
}

fn format_value(f: AudioFormat) -> Value {
    format!("audio/pcm;rate={}", f.rate).into()
}

/// Extract custom function tools from `v["tools"]`, leaving non-function tools
/// (e.g. `{"type": "google_search"}`) in `v["tools"]`. An empty list, which
/// takes the tools away, is `Some` of none.
fn extract_tools(v: &mut Value) -> Option<Vec<Tool>> {
    let arr = v.get_mut("tools")?.as_array_mut()?;
    let cleared = arr.is_empty();
    let mut decoded = Vec::new();
    let mut kept = Vec::new();
    for item in arr.drain(..) {
        if item.get("type").and_then(Value::as_str) == Some("function")
            && let Some(tool) = decode_tool(&item)
        {
            decoded.push(tool);
        } else {
            kept.push(item);
        }
    }
    if kept.is_empty() {
        remove(v, TOOLS);
    } else {
        *arr = kept;
    }
    (cleared || !decoded.is_empty()).then_some(decoded)
}

fn decode_tool(v: &Value) -> Option<Tool> {
    let name = v.get("name")?.as_str()?.to_owned();
    let params = v.get("parameters").cloned().unwrap_or(Value::Null);
    let mut tool = Tool::new(name, params);
    tool.description = v.get("description").and_then(string);
    // Keep extra fields on the tool declaration if any.
    let mut rest = v.as_object()?.clone();
    for key in ["type", "name", "description", "parameters"] {
        rest.shift_remove(key);
    }
    if !rest.is_empty() {
        tool.native = Native::json::<Key>(Value::Object(rest));
    }
    Some(tool)
}

fn encode_tool(t: &Tool) -> Value {
    let mut v = json!({
        "type": "function",
        "name": t.name,
    });
    if let Some(desc) = &t.description {
        v["description"] = desc.as_str().into();
    }
    if !t.parameters.is_null() {
        v["parameters"] = t.parameters.clone();
    }
    merge(&mut v, t.native.fields::<Key>());
    v
}

/// Merge `s.tools` (custom functions) with any non-function tools kept in
/// `s.native` (like `{"type": "google_search"}`).
fn encode_tools(s: &Session, out: &mut Value) {
    let native_tools = s
        .native
        .fields::<Key>()
        .get("tools")
        .and_then(Value::as_array);
    let mut combined = Vec::new();
    if let Some(tools) = &s.tools {
        combined.extend(tools.iter().map(encode_tool));
    }
    if let Some(native_tools) = native_tools {
        for item in native_tools {
            if item.get("type").and_then(Value::as_str) != Some("function") {
                combined.push(item.clone());
            }
        }
    }
    if !combined.is_empty() {
        out["tools"] = Value::Array(combined);
    }
}

/// Extract `voice` from `generation_config.speech_config`, supporting both
/// `{"voice": "..."}` and `[{"voice": "..."}]` shapes.
fn extract_voice(v: &mut Value) -> Option<String> {
    let speech = at(v, SPEECH_CONFIG)?;
    match speech {
        Value::Object(_) => take(
            v,
            &["generation_config", "speech_config", "voice"],
            string,
            text,
        ),
        Value::Array(items) if items.len() == 1 => {
            let voice = items[0].get("voice").and_then(string)?;
            if items[0].as_object().is_some_and(|o| o.len() == 1) {
                remove(v, SPEECH_CONFIG);
            } else if let Some(arr) = v
                .get_mut("generation_config")
                .and_then(|g| g.get_mut("speech_config"))
                .and_then(Value::as_array_mut)
                && let Some(obj) = arr.first_mut().and_then(Value::as_object_mut)
            {
                obj.shift_remove("voice");
            }
            Some(voice)
        }
        _ => None,
    }
}

/// Write `s.voice` into `generation_config.speech_config`, matching the native
/// shape (array vs object) if one was preserved.
fn encode_speech_config(s: &Session, out: &mut Value) {
    let Some(voice) = &s.voice else {
        return;
    };
    let native_speech = s
        .native
        .fields::<Key>()
        .get("generation_config")
        .and_then(|g| g.get("speech_config"));
    match native_speech {
        Some(Value::Array(items)) => {
            let mut arr = items.clone();
            if arr.is_empty() {
                arr.push(Value::Object(Map::new()));
            }
            if let Some(obj) = arr[0].as_object_mut() {
                obj.insert("voice".into(), voice.as_str().into());
            }
            crate::json::set(out, SPEECH_CONFIG, Value::Array(arr));
        }
        _ => {
            crate::json::set(
                out,
                &["generation_config", "speech_config", "voice"],
                voice.as_str().into(),
            );
        }
    }
}
