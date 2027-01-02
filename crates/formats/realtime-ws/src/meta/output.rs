//! What the model says: Meta Realtime server events as the kind's
//! [`Output`], read at the provider's edge and written at the client's.

use std::time::Instant;

use respan_gateway_core::{Fault, Native};
use respan_gateway_http::Decoder;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{Audio, AudioFormat, Cause, Output, SessionDuration, Status};
use serde_json::{Value, json};

use super::input::{unwrap_envelope, wrap_envelope};
use super::{Applied, Clock, DEFAULT_FORMAT, Key, NAME, session};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, at, number, string, take, text, untranslatable_output};

/// Where an event names its item.
const ITEM: &[&str] = &["item_id"];

/// Reads Meta Realtime server frames into [`Output`] events and meters
/// connected wall-clock duration as [`Output::Duration`].
pub(super) struct Provider {
    /// The session as its handshake started it.
    applied: Applied,
    /// Whether the connected client itself speaks Meta Realtime.
    voiced: bool,
    clock: Clock,
    /// When the seconds so far were billed until, from `session.created`.
    billed: Option<Instant>,
    /// The format of the model's audio, as `session.created` says.
    output: AudioFormat,
    /// The item of the user's turn heard last, until a response answers it.
    heard: Option<Value>,
    /// The item of the user's turn the last response answered.
    answered: Option<Value>,
}

impl Provider {
    pub(super) fn new(applied: Applied, voiced: bool, clock: Clock) -> Self {
        Self {
            applied,
            voiced,
            clock,
            billed: None,
            output: DEFAULT_FORMAT,
            heard: None,
            answered: None,
        }
    }

    /// Emits [`Output::Duration`] elapsed since the last measurement.
    fn bill(&mut self, out: &mut Vec<Output>) {
        let Some(since) = self.billed else {
            return;
        };
        let now = (self.clock)();
        let seconds = now.saturating_duration_since(since).as_secs_f64();
        if seconds > 0.0 {
            out.push(Output::Duration(SessionDuration::audio(seconds)));
            self.billed = Some(now);
        }
    }

    fn decode_event(&mut self, kind: &str, mut rest: Value) -> Option<Output> {
        let v = &mut rest;
        let delta = |v: &mut Value| take(v, &["delta"], string, text);
        Some(match kind {
            "session.created" => {
                let mut s = session::decode_created(rest);
                if s.model.is_none() {
                    s.model = self.applied.lock().as_ref().and_then(|a| a.model.clone());
                }
                self.output = s.output_audio.unwrap_or(self.output);
                if self.voiced {
                    Output::Opened(s)
                } else {
                    Output::Updated(s)
                }
            }
            "input_audio_buffer.speech_started" => Output::SpeechStarted {
                at_ms: take(v, &["audio_start_ms"], |n| n.as_u64(), number),
                native: Native::json::<Key>(rest),
            },
            "input_audio_buffer.speech_stopped" => Output::SpeechStopped {
                at_ms: take(v, &["audio_end_ms"], |n| n.as_u64(), number),
                native: Native::json::<Key>(rest),
            },
            "conversation.item.input_audio_transcription.delta" => {
                self.heard = at(v, ITEM).cloned();
                Output::InputTranscript {
                    text: delta(v)?,
                    complete: false,
                    native: Native::json::<Key>(rest),
                }
            }
            // Meta says a turn's whole transcript once its answer began,
            // where another format's client was told what was heard of it.
            "conversation.item.input_audio_transcription.completed"
                if !self.voiced
                    && self.answered.is_some()
                    && self.answered.as_ref() == at(v, ITEM) =>
            {
                return None;
            }
            "conversation.item.input_audio_transcription.completed" => Output::InputTranscript {
                text: take(v, &["transcript"], string, text)?,
                complete: true,
                native: Native::json::<Key>(rest),
            },
            "response.created" => {
                self.answered = self.heard.take().or(self.answered.take());
                Output::ResponseStart {
                    native: Native::json::<Key>(rest),
                }
            }
            "response.output_audio.delta" => Output::Audio {
                audio: Audio {
                    data: json::take_audio(v, &["delta"])?,
                    format: self.output,
                },
                native: Native::json::<Key>(rest),
            },
            "response.output_audio_transcript.delta" => Output::Transcript {
                text: delta(v)?,
                native: Native::json::<Key>(rest),
            },
            "response.done" => {
                let status = decode_status(v)?;
                Output::ResponseDone {
                    status,
                    native: Native::json::<Key>(rest),
                }
            }
            "error" => {
                let said = |field| at(v, &["error", field]).and_then(Value::as_str);
                let cause = match (said("type"), said("param")) {
                    // The key in the handshake is the gateway's, not the
                    // client's.
                    (_, Some("authorization.access_token")) => Cause::Provider,
                    (Some("invalid_request_error"), _) => Cause::Invalid,
                    _ => Cause::Provider,
                };
                Output::Error {
                    cause,
                    message: take(v, &["error", "message"], string, text)?,
                    native: Native::json::<Key>(rest),
                }
            }
            _ => return None,
        })
    }
}

impl Decoder<Output> for Provider {
    fn decode(&mut self, raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
        let v = json::provider_event(&raw)?;
        let Some((kind, rest)) = unwrap_envelope(&v) else {
            self.bill(out);
            out.push(Output::Native(Native::json::<Key>(v)));
            return Ok(());
        };
        if kind == "session.created" {
            self.billed = Some((self.clock)());
        } else if kind != "response.output_audio.delta" {
            self.bill(out);
        }
        if let Some(event) = self.decode_event(&kind, rest) {
            out.push(event);
        } else {
            out.push(Output::Native(Native::json::<Key>(v)));
        }
        Ok(())
    }

    fn end(&mut self, end: Result<(), Fault>, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.bill(out);
        end
    }
}

fn decode_status(v: &mut Value) -> Option<Status> {
    let said = string(at(v, &["response", "status"])?)?;
    let status = match said.as_str() {
        "completed" => Status::Completed,
        "cancelled" => Status::Cancelled,
        "failed" => Status::Failed,
        _ => Status::Native {
            native: Native::json::<Key>(said.as_str()),
            fallback: Box::new(Status::Completed),
        },
    };
    take(v, &["response", "status"], string, text);
    Some(status)
}

fn encode_status(status: &Status) -> &str {
    match status {
        Status::Completed => "completed",
        Status::Cancelled | Status::Interrupted => "cancelled",
        Status::Filtered => "incomplete",
        Status::Native { native, fallback } => {
            let said = native.value::<Key>().and_then(Value::as_str);
            said.unwrap_or_else(|| encode_status(fallback))
        }
        _ => "failed",
    }
}

/// Writes [`Output`] events in Meta Realtime's envelope for a client.
#[derive(Debug)]
pub(super) struct Client {
    convert: Convert,
    /// Whether `session.created` has been written.
    opened: bool,
    /// Model transcript accumulated during the active response, used when
    /// translating from a provider that does not emit `response.output_audio_transcript.done`.
    said: String,
    /// Sequence counter for generated `event_id`s.
    next_id: u64,
}

impl Client {
    pub(super) fn new() -> Self {
        Self {
            convert: Convert::default(),
            opened: false,
            said: String::new(),
            next_id: 0,
        }
    }

    pub(super) fn write(&mut self, event: &Output, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        let Some(event) = foreign::strip::<Key>(event) else {
            return Ok(());
        };
        if let Output::ResponseStart { .. } = event {
            self.convert = Convert::default();
            self.said.clear();
        }
        let frames = self.encode(&event)?;
        json::frames(frames, out)
    }

    fn encode(&mut self, event: &Output) -> Result<Vec<Value>, Fault> {
        let refuse = |what: &str| Err(untranslatable_output(NAME, what));
        match event {
            Output::Opened(s) | Output::Updated(s) => {
                if std::mem::replace(&mut self.opened, true) {
                    return Ok(Vec::new());
                }
                let body = session::encode_created(s);
                Ok(vec![wrap_envelope(
                    "session.created",
                    body,
                    s.native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::SpeechStarted { at_ms, native } => {
                let mut body = json!({});
                if let Some(ms) = at_ms {
                    body["audio_start_ms"] = (*ms).into();
                }
                Ok(vec![wrap_envelope(
                    "input_audio_buffer.speech_started",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::SpeechStopped { at_ms, native } => {
                let mut body = json!({});
                if let Some(ms) = at_ms {
                    body["audio_end_ms"] = (*ms).into();
                }
                Ok(vec![wrap_envelope(
                    "input_audio_buffer.speech_stopped",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::InputTranscript {
                text,
                complete,
                native,
            } => {
                let (kind, body) = match complete {
                    false => (
                        "conversation.item.input_audio_transcription.delta",
                        json!({ "delta": text }),
                    ),
                    true => (
                        "conversation.item.input_audio_transcription.completed",
                        json!({ "transcript": text }),
                    ),
                };
                Ok(vec![wrap_envelope(
                    kind,
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::ResponseStart { native } => Ok(vec![wrap_envelope(
                "response.created",
                json!({}),
                native.fields::<Key>(),
                &mut self.next_id,
            )]),
            Output::Audio { audio, native } => {
                let Some(data) = self.convert.to(audio, DEFAULT_FORMAT) else {
                    return refuse("audio of this format");
                };
                let body = json!({ "delta": json::base64(&data) });
                Ok(vec![wrap_envelope(
                    "response.output_audio.delta",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::Transcript { text, native } => {
                if native.fields::<Key>().is_empty() {
                    self.said.push_str(text);
                }
                Ok(vec![wrap_envelope(
                    "response.output_audio_transcript.delta",
                    json!({ "delta": text }),
                    native.fields::<Key>(),
                    &mut self.next_id,
                )])
            }
            Output::ResponseDone { status, native } => {
                let mut out = Vec::new();
                if !self.said.is_empty() {
                    let transcript = std::mem::take(&mut self.said);
                    out.push(wrap_envelope(
                        "response.output_audio_transcript.done",
                        json!({ "transcript": transcript }),
                        &serde_json::Map::new(),
                        &mut self.next_id,
                    ));
                }
                let body = json!({ "response": { "status": encode_status(status) } });
                out.push(wrap_envelope(
                    "response.done",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                ));
                Ok(out)
            }
            Output::Error {
                cause,
                message,
                native,
            } => {
                let mut body = json!({ "error": { "message": message } });
                let fields = native.fields::<Key>();
                // Its own error keeps its fields; another's cause is its type.
                if fields.is_empty() {
                    body["error"]["type"] = match cause {
                        Cause::Invalid | Cause::NothingToCancel => "invalid_request_error",
                        _ => "server_error",
                    }
                    .into();
                }
                Ok(vec![wrap_envelope(
                    "error",
                    body,
                    fields,
                    &mut self.next_id,
                )])
            }
            Output::Native(native) => match native.value::<Key>() {
                Some(v) => {
                    if v.get("type").and_then(Value::as_str)
                        == Some("response.output_audio_transcript.done")
                    {
                        self.said.clear();
                    }
                    Ok(vec![v.clone()])
                }
                None => Ok(Vec::new()),
            },
            Output::Usage(_) | Output::Duration(_) => Ok(Vec::new()),
            Output::Text { .. } => refuse("text"),
            Output::ToolCall { .. } => refuse("a tool's call"),
            _ => Ok(Vec::new()),
        }
    }
}
