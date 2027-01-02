//! What the model says: Live Interactions server events as the kind's
//! [`Output`], read at the provider's edge and written at the client's.

use std::collections::HashMap;

use respan_gateway_core::{Fault, Native};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{Audio, AudioFormat, Cause, Output, SessionDuration, Status, Usage};
use serde_json::{Value, json};

use super::session::{DEFAULT_OUTPUT, parse_mime};
use super::{Key, NAME, Shared};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, at, merge, string, take, text, untranslatable_output};

/// A provider's frames as events.
#[derive(Debug)]
pub(super) struct Provider {
    shared: Shared,
    /// Output audio format per active `stream_id`.
    streams: HashMap<String, AudioFormat>,
    /// Transcript speaker source (`"user"` | `"model"`) per `transcript_id`.
    transcripts: HashMap<String, String>,
    /// Cumulative duration seconds already emitted via `Output::Duration`.
    billed_duration: Option<(u64, u64, u64)>,
    /// Cumulative token usage already emitted via `Output::Usage`.
    seen_tokens: Usage,
}

impl Provider {
    pub(super) fn new(shared: Shared) -> Self {
        Self {
            shared,
            streams: HashMap::new(),
            transcripts: HashMap::new(),
            billed_duration: None,
            seen_tokens: Usage::default(),
        }
    }

    pub(super) fn read(&mut self, raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
        let v = json::provider_event(&raw)?;
        for event in unpack(v) {
            self.decode_one(event, out);
        }
        Ok(())
    }

    fn decode_one(&mut self, v: Value, out: &mut Vec<Output>) {
        let mut rest = v.clone();
        let kind = take(&mut rest, &["event_type"], string, text).unwrap_or_default();
        match kind.as_str() {
            "interaction.created" | "interaction.connected" => {
                let mut session = self.shared.lock().applied.clone().unwrap_or_default();
                session.output_audio = Some(DEFAULT_OUTPUT);
                session.native = Native::json::<Key>(v);
                out.push(Output::Updated(session));
            }
            "output.audio.start" => {
                if let Some(stream_id) = v.get("stream_id").and_then(Value::as_str) {
                    let format = v
                        .get("mime_type")
                        .and_then(Value::as_str)
                        .and_then(parse_mime)
                        .unwrap_or(DEFAULT_OUTPUT);
                    self.streams.insert(stream_id.to_owned(), format);
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "output.audio.append" => {
                let Some(data) = json::take_audio(&mut rest, &["data"]) else {
                    out.push(Output::Native(Native::json::<Key>(v)));
                    return;
                };
                let format = rest
                    .get("stream_id")
                    .and_then(Value::as_str)
                    .and_then(|id| self.streams.get(id).copied())
                    .unwrap_or(DEFAULT_OUTPUT);
                // Its audio never pauses: quiet between responses is part of
                // none, so it stays the Live Interactions API's.
                let (open, cancelled) = {
                    let state = self.shared.lock();
                    (state.open, state.cancelled)
                };
                if cancelled || (!open && !audible(&data)) {
                    out.push(Output::Native(Native::json::<Key>(v)));
                    return;
                }
                self.respond(out);
                out.push(Output::Audio {
                    audio: Audio { data, format },
                    native: Native::json::<Key>(rest),
                });
            }
            "output.audio.stop" => {
                if let Some(stream_id) = v.get("stream_id").and_then(Value::as_str) {
                    self.streams.remove(stream_id);
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "output.transcript.start" => {
                if let Some(tid) = v.get("transcript_id").and_then(Value::as_str) {
                    let source = v
                        .get("source")
                        .and_then(Value::as_str)
                        .unwrap_or("model")
                        .to_owned();
                    self.transcripts.insert(tid.to_owned(), source);
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "output.transcript.delta" => {
                let is_interim =
                    v.get("transcription_type").and_then(Value::as_str) == Some("interim");
                let text_val = take(&mut rest, &["text"], string, text);
                let cancelled = self.shared.lock().cancelled;
                let source = rest
                    .get("transcript_id")
                    .and_then(Value::as_str)
                    .and_then(|id| self.transcripts.get(id))
                    .map(String::as_str)
                    .or_else(|| rest.get("source").and_then(Value::as_str))
                    .unwrap_or("model");
                match (is_interim, text_val) {
                    (false, Some(text_str)) if source == "user" => {
                        // The user's next turn, whose answer is another.
                        self.shared.lock().cancelled = false;
                        out.push(Output::InputTranscript {
                            text: text_str,
                            complete: false,
                            native: Native::json::<Key>(rest),
                        });
                    }
                    (false, Some(text_str)) if !cancelled => {
                        self.respond(out);
                        out.push(Output::Transcript {
                            text: text_str,
                            native: Native::json::<Key>(rest),
                        });
                    }
                    _ => out.push(Output::Native(Native::json::<Key>(v))),
                }
            }
            "output.transcript.stop" => {
                if let Some(tid) = v.get("transcript_id").and_then(Value::as_str) {
                    self.transcripts.remove(tid);
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "output.interrupted" => {
                self.done(Status::Interrupted, out);
                out.push(Output::SpeechStarted {
                    at_ms: None,
                    native: Native::json::<Key>(rest),
                });
            }
            "function_call" => {
                let id = take(&mut rest, &["call_id"], string, text);
                let name = take(&mut rest, &["name"], string, text);
                let args = take(
                    &mut rest,
                    &["arguments"],
                    |a| Some(a.to_string()),
                    |s| serde_json::from_str(s).ok(),
                );
                let (Some(id), Some(name), Some(arguments)) = (id, name, args) else {
                    out.push(Output::Native(Native::json::<Key>(v)));
                    return;
                };
                {
                    // A call is told even after a cancel: the model waits
                    // for its answer.
                    let mut state = self.shared.lock();
                    state.calls.insert(id.clone(), name.clone());
                    state.cancelled = false;
                }
                self.respond(out);
                out.push(Output::ToolCall {
                    id,
                    name,
                    arguments,
                    native: Native::json::<Key>(rest),
                });
            }
            "usage_update" => {
                if let Some(delta) = parse_usage(&v) {
                    self.seen_tokens += &delta;
                    out.push(Output::Usage(delta));
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "interaction.status_update" => {
                // Before the response's end, which its client writes it in.
                if let Some(u) = v.get("usage") {
                    self.emit_cumulative_usage(u, out);
                }
                match v.get("status").and_then(Value::as_str) {
                    Some("in_progress") if !self.shared.lock().cancelled => self.respond(out),
                    Some("idle" | "requires_action") => self.done(Status::Completed, out),
                    _ => {}
                }
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "interaction.completed" | "interaction.cancelled" => {
                if let Some(u) = v.get("usage") {
                    self.emit_cumulative_usage(u, out);
                }
                let status = match kind.as_str() {
                    "interaction.cancelled" => Status::Cancelled,
                    _ => Status::Completed,
                };
                self.done(status, out);
                out.push(Output::Native(Native::json::<Key>(v)));
            }
            "error" => {
                let Some(message) = take(&mut rest, &["error", "message"], string, text) else {
                    out.push(Output::Native(Native::json::<Key>(v)));
                    return;
                };
                let cause = match rest.pointer("/error/code").and_then(Value::as_str) {
                    Some(
                        "invalid_request" | "INVALID_ARGUMENT" | "PERMISSION_DENIED" | "NOT_FOUND",
                    ) => Cause::Invalid,
                    _ => Cause::Provider,
                };
                out.push(Output::Error {
                    cause,
                    message,
                    native: Native::json::<Key>(rest),
                });
            }
            _ => out.push(Output::Native(Native::json::<Key>(v))),
        }
    }

    /// Begin a response, unless one is being made.
    fn respond(&self, out: &mut Vec<Output>) {
        if !std::mem::replace(&mut self.shared.lock().open, true) {
            out.push(Output::ResponseStart {
                native: Native::own::<Key>(),
            });
        }
    }

    /// End the response being made, if any, and with it what a cancel drops.
    fn done(&self, status: Status, out: &mut Vec<Output>) {
        let mut state = self.shared.lock();
        state.cancelled = false;
        if std::mem::take(&mut state.open) {
            out.push(Output::ResponseDone {
                status,
                native: Native::own::<Key>(),
            });
        }
    }

    fn emit_cumulative_usage(&mut self, u: &Value, out: &mut Vec<Output>) {
        let audio = u.get("total_audio_seconds").and_then(Value::as_u64);
        let audio_video = u.get("total_audio_video_seconds").and_then(Value::as_u64);
        let standby = u.get("total_standby_seconds").and_then(Value::as_u64);
        if audio.is_some() || audio_video.is_some() || standby.is_some() {
            let next = (
                audio.unwrap_or(0),
                audio_video.unwrap_or(0),
                standby.unwrap_or(0),
            );
            let prev = self.billed_duration.unwrap_or((0, 0, 0));
            let delta = SessionDuration::new(
                next.0.saturating_sub(prev.0) as f64,
                next.1.saturating_sub(prev.1) as f64,
                next.2.saturating_sub(prev.2) as f64,
            );
            if self.billed_duration.is_none() || !delta.is_zero() {
                out.push(Output::Duration(delta));
            }
            self.billed_duration =
                Some((prev.0.max(next.0), prev.1.max(next.1), prev.2.max(next.2)));
        }
        if let Some(total) = parse_usage(u) {
            let delta = usage_delta(&total, &self.seen_tokens);
            advance_usage(&mut self.seen_tokens, &total);
            if !is_zero_usage(&delta) {
                out.push(Output::Usage(delta));
            }
        }
    }
}

/// The peak from which a sample is speech. A duplex model's quiet is noise,
/// not zeros: peaks up to 194 were measured, and of thousands in speech.
const AUDIBLE: u16 = 512;

/// Whether 16-bit PCM `data` has speech in it.
fn audible(data: &[u8]) -> bool {
    let (samples, _) = data.as_chunks::<2>();
    (samples.iter()).any(|s| i16::from_le_bytes(*s).unsigned_abs() >= AUDIBLE)
}

fn unpack(v: Value) -> Vec<Value> {
    if let Some(events) = v.get("events").and_then(Value::as_array) {
        return events.clone();
    }
    vec![v]
}

fn parse_usage(u: &Value) -> Option<Usage> {
    let count = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
    let input = count("total_input_tokens").saturating_add(count("total_tool_use_tokens"));
    let cached = count("total_cached_tokens");
    let thought = count("total_thought_tokens");
    let output = count("total_output_tokens").saturating_add(thought);
    let in_audio = modality_tokens(u.get("input_tokens_by_modality"), "audio");
    let out_audio = modality_tokens(u.get("output_tokens_by_modality"), "audio");
    let mut used = Usage::default();
    used.tokens.input_tokens = input;
    used.tokens.cached_input_tokens = cached;
    used.tokens.output_tokens = output;
    used.tokens.reasoning_tokens = thought;
    used.input_audio_tokens = in_audio;
    used.output_audio_tokens = out_audio;
    (!is_zero_usage(&used)).then_some(used)
}

fn modality_tokens(list: Option<&Value>, target: &str) -> u64 {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|e| e.get("modality").and_then(Value::as_str) == Some(target))
        .filter_map(|e| e.get("tokens").and_then(Value::as_u64))
        .sum()
}

fn is_zero_usage(u: &Usage) -> bool {
    u.tokens.input_tokens == 0
        && u.tokens.output_tokens == 0
        && u.tokens.cached_input_tokens == 0
        && u.tokens.reasoning_tokens == 0
        && u.input_audio_tokens == 0
        && u.output_audio_tokens == 0
}

fn usage_delta(total: &Usage, seen: &Usage) -> Usage {
    let mut delta = Usage::default();
    delta.tokens.input_tokens = total
        .tokens
        .input_tokens
        .saturating_sub(seen.tokens.input_tokens);
    delta.tokens.output_tokens = total
        .tokens
        .output_tokens
        .saturating_sub(seen.tokens.output_tokens);
    delta.tokens.cached_input_tokens = total
        .tokens
        .cached_input_tokens
        .saturating_sub(seen.tokens.cached_input_tokens);
    delta.tokens.reasoning_tokens = total
        .tokens
        .reasoning_tokens
        .saturating_sub(seen.tokens.reasoning_tokens);
    delta.input_audio_tokens = total
        .input_audio_tokens
        .saturating_sub(seen.input_audio_tokens);
    delta.output_audio_tokens = total
        .output_audio_tokens
        .saturating_sub(seen.output_audio_tokens);
    delta
}

fn advance_usage(seen: &mut Usage, total: &Usage) {
    seen.tokens.input_tokens = seen.tokens.input_tokens.max(total.tokens.input_tokens);
    seen.tokens.output_tokens = seen.tokens.output_tokens.max(total.tokens.output_tokens);
    seen.tokens.cached_input_tokens = seen
        .tokens
        .cached_input_tokens
        .max(total.tokens.cached_input_tokens);
    seen.tokens.reasoning_tokens = seen
        .tokens
        .reasoning_tokens
        .max(total.tokens.reasoning_tokens);
    seen.input_audio_tokens = seen.input_audio_tokens.max(total.input_audio_tokens);
    seen.output_audio_tokens = seen.output_audio_tokens.max(total.output_audio_tokens);
}

/// The events written to a Live Interactions client.
#[derive(Debug)]
pub(super) struct Client {
    output: AudioFormat,
    convert: Convert,
    created: bool,
    audio_started: bool,
    transcript_seq: u64,
    user_transcript_id: Option<String>,
    model_transcript_id: Option<String>,
}

impl Client {
    pub(super) fn new() -> Self {
        Self {
            output: DEFAULT_OUTPUT,
            convert: Convert::default(),
            created: false,
            audio_started: false,
            transcript_seq: 0,
            user_transcript_id: None,
            model_transcript_id: None,
        }
    }

    pub(super) fn write(&mut self, event: &Output, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        let Some(event) = foreign::strip::<Key>(event) else {
            return Ok(());
        };
        let mut frames = Vec::new();
        self.encode(&event, &mut frames)?;
        json::frames(frames, out)
    }

    fn encode(&mut self, event: &Output, out: &mut Vec<Value>) -> Result<(), Fault> {
        let refuse = |what: &str| Err(untranslatable_output(NAME, what));
        match event {
            Output::Opened(_) => {}
            Output::Updated(s) => {
                self.output = s.output_audio.unwrap_or(self.output);
                // The client's own session, which another format's provider
                // acknowledges an update with, is no event.
                let event = s.native.value::<Key>();
                if let Some(native) = event.filter(|v| v.get("event_type").is_some()) {
                    self.created = true;
                    out.push(native.clone());
                } else if !std::mem::replace(&mut self.created, true) {
                    out.push(json!({"event_type": "interaction.created"}));
                }
            }
            Output::Audio { audio, native } => {
                let Some(data) = self.convert.to(audio, self.output) else {
                    return refuse("audio of this format");
                };
                if native.fields::<Key>().is_empty()
                    && !std::mem::replace(&mut self.audio_started, true)
                {
                    out.push(json!({
                        "event_type": "output.audio.start",
                        "stream_id": "out_0",
                        "mime_type": format!("audio/pcm;rate={}", self.output.rate),
                    }));
                }
                let mut v = json!({
                    "event_type": "output.audio.append",
                    "data": json::base64(&data),
                });
                if native.fields::<Key>().is_empty() {
                    v["stream_id"] = "out_0".into();
                }
                merge(&mut v, native.fields::<Key>());
                out.push(v);
            }
            Output::InputTranscript {
                text,
                complete: false,
                native,
            } => {
                let mut v = json!({
                    "event_type": "output.transcript.delta",
                    "text": text,
                });
                if native.fields::<Key>().is_empty() {
                    let tid = match &self.user_transcript_id {
                        Some(id) => id.clone(),
                        None => {
                            let id = format!("tr_{}", self.transcript_seq);
                            self.transcript_seq += 1;
                            out.push(json!({
                                "event_type": "output.transcript.start",
                                "transcript_id": id,
                                "source": "user",
                            }));
                            self.user_transcript_id = Some(id.clone());
                            id
                        }
                    };
                    v["transcript_id"] = tid.into();
                    v["transcription_type"] = "final".into();
                }
                merge(&mut v, native.fields::<Key>());
                out.push(v);
            }
            Output::Transcript { text, native } => {
                let mut v = json!({
                    "event_type": "output.transcript.delta",
                    "text": text,
                });
                if native.fields::<Key>().is_empty() {
                    let tid = match &self.model_transcript_id {
                        Some(id) => id.clone(),
                        None => {
                            let id = format!("tr_{}", self.transcript_seq);
                            self.transcript_seq += 1;
                            out.push(json!({
                                "event_type": "output.transcript.start",
                                "transcript_id": id,
                                "source": "model",
                            }));
                            self.model_transcript_id = Some(id.clone());
                            id
                        }
                    };
                    v["transcript_id"] = tid.into();
                    v["transcription_type"] = "final".into();
                }
                merge(&mut v, native.fields::<Key>());
                out.push(v);
            }
            Output::SpeechStarted { native, .. } => {
                if let Some(tid) = self.model_transcript_id.take() {
                    out.push(json!({
                        "event_type": "output.transcript.stop",
                        "transcript_id": tid,
                    }));
                }
                if native.value::<Key>().is_some() {
                    let mut v = json!({"event_type": "output.interrupted"});
                    merge(&mut v, native.fields::<Key>());
                    out.push(v);
                }
            }
            Output::ResponseDone { status, native } => {
                if native.value::<Key>().is_none() {
                    // Another format's interruption, at which the client
                    // drops the audio it has yet to play.
                    if *status == Status::Interrupted {
                        out.push(json!({"event_type": "output.interrupted"}));
                    }
                    if let Some(tid) = self.user_transcript_id.take() {
                        out.push(json!({
                            "event_type": "output.transcript.stop",
                            "transcript_id": tid,
                        }));
                    }
                    if let Some(tid) = self.model_transcript_id.take() {
                        out.push(json!({
                            "event_type": "output.transcript.stop",
                            "transcript_id": tid,
                        }));
                    }
                }
            }
            Output::ToolCall {
                id,
                name,
                arguments,
                native,
            } => {
                let args: Value = serde_json::from_str(arguments)
                    .unwrap_or_else(|_| Value::String(arguments.clone()));
                let mut v = json!({
                    "event_type": "function_call",
                    "call_id": id,
                    "name": name,
                    "arguments": args,
                });
                merge(&mut v, native.fields::<Key>());
                out.push(v);
            }
            Output::Error {
                cause,
                message,
                native,
            } => {
                let mut v = json!({
                    "event_type": "error",
                    "error": {
                        "message": message,
                    }
                });
                if at(
                    &Value::Object(native.fields::<Key>().clone()),
                    &["error", "code"],
                )
                .is_none()
                {
                    let code = match cause {
                        Cause::Invalid | Cause::NothingToCancel => "invalid_request",
                        _ => "internal_error",
                    };
                    v["error"]["code"] = code.into();
                }
                merge(&mut v, native.fields::<Key>());
                out.push(v);
            }
            Output::Native(native) => {
                if let Some(v) = native.value::<Key>() {
                    out.push(v.clone());
                }
            }
            Output::Text { .. } => return refuse("text"),
            Output::Duration(_)
            | Output::Usage(_)
            | Output::ResponseStart { .. }
            | Output::SpeechStopped { .. }
            | Output::InputTranscript { complete: true, .. } => {}
            _ => {}
        }
        Ok(())
    }
}
