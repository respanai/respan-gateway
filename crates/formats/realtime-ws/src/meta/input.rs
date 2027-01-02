//! What the client says: Meta Realtime client frames as the kind's
//! [`Input`], read at the client's edge and written at the provider's.

use respan_gateway_conversation::{Content, Message, Role};
use respan_gateway_core::{Fault, Native};
use respan_gateway_http::{bytes::Bytes, native::Json};
use respan_gateway_realtime::{
    Audio, AudioFormat, Input, Modality, Output, Purpose, Session, Turns,
};
use serde_json::{Map, Value, json};

use super::{Applied, DEFAULT_FORMAT, Key, NAME, session};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, merge, untranslatable_input};
use crate::session::Say;

/// Unwraps a Meta envelope (`{"event_id", "type", "message": {"type", ...}}`)
/// into `(event_type, body)` with `event_id` preserved inside `body` when present.
pub(super) fn unwrap_envelope(v: &Value) -> Option<(String, Value)> {
    let msg = v.get("message")?.as_object()?;
    let kind = msg
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| v.get("type").and_then(Value::as_str))?
        .to_owned();
    let mut body = msg.clone();
    body.shift_remove("type");
    if let Some(event_id) = v.get("event_id").and_then(Value::as_str) {
        body.entry("event_id")
            .or_insert_with(|| Value::String(event_id.to_owned()));
    }
    Some((kind, Value::Object(body)))
}

/// Wraps `body` in a Meta envelope (`{"event_id", "type", "message": {"type", ...}}`),
/// its `event_id` the one `native` kept, else one made up.
pub(super) fn wrap_envelope(
    kind: &str,
    mut body: Value,
    native: &Map<String, Value>,
    next_id: &mut u64,
) -> Value {
    merge(&mut body, native);
    let event_id = json::remove(&mut body, &["event_id"]).unwrap_or_else(|| {
        *next_id += 1;
        format!("evt_gw{next_id}").into()
    });
    json::set(&mut body, &["type"], kind.into());
    json!({"event_id": event_id, "type": kind, "message": body})
}

/// A client's frames as events: its first frame is the handshake, and
/// subsequent frames are enveloped events.
#[derive(Debug)]
pub(super) struct Client {
    /// The model at `?model=` on the handshake URL, until the first frame.
    opening: Option<String>,
    /// Whether the handshake frame has been read.
    started: bool,
    /// The format of the client's audio, as its handshake says.
    input: AudioFormat,
}

impl Client {
    pub(super) fn new(model: Option<String>) -> Self {
        Self {
            opening: model,
            started: false,
            input: DEFAULT_FORMAT,
        }
    }

    pub(super) fn read(&mut self, raw: Bytes, out: &mut Vec<Input>) -> Result<(), Fault> {
        let v = json::client_event(&raw)?;
        if !self.started {
            self.started = true;
            let mut s = session::decode_handshake(v);
            if let Some(model) = self.opening.take() {
                s.model = s.model.or(Some(model));
            }
            self.input = s.input_audio.unwrap_or(self.input);
            out.push(Input::Session(s));
            return Ok(());
        }
        let Some((kind, mut rest)) = unwrap_envelope(&v) else {
            out.push(Input::Native(Native::json::<Key>(v)));
            return Ok(());
        };
        let event = match kind.as_str() {
            "input_audio_buffer.append" => {
                json::take_audio(&mut rest, &["audio"]).map(|data| Input::Audio {
                    audio: Audio {
                        data,
                        format: self.input,
                    },
                    native: Native::json::<Key>(rest),
                })
            }
            "input_audio_buffer.commit" => Some(Input::Commit {
                native: Native::json::<Key>(rest),
            }),
            "response.create" => Some(Input::Respond {
                native: Native::json::<Key>(rest),
            }),
            "response.cancel" => Some(Input::Cancel {
                native: Native::json::<Key>(rest),
            }),
            "conversation.item.create" => decode_instruction(rest),
            _ => None,
        };
        out.push(event.unwrap_or_else(|| Input::Native(Native::json::<Key>(v))));
        Ok(())
    }
}

/// Decodes `conversation.item.create` when it is a developer instruction of
/// plain `input_text` parts, leaving `delegation_output` and other items native.
fn decode_instruction(mut rest: Value) -> Option<Input> {
    let item = rest.get("item")?.as_object()?;
    if item.get("type").and_then(Value::as_str) != Some("instruction")
        || item.get("role").and_then(Value::as_str) != Some("developer")
    {
        return None;
    }
    let content = item.get("content")?.as_array()?;
    let mut parts = Vec::with_capacity(content.len());
    for part in content {
        let obj = part.as_object()?;
        if obj.len() != 2 || obj.get("type").and_then(Value::as_str) != Some("input_text") {
            return None;
        }
        let text = obj.get("text")?.as_str()?;
        parts.push(Content::from(text));
    }
    let mut message = Message::new(Role::System, "");
    message.content = parts;
    let mut item_rest = item.clone();
    item_rest.shift_remove("type");
    item_rest.shift_remove("role");
    item_rest.shift_remove("content");
    if !item_rest.is_empty() {
        return None;
    }
    rest.as_object_mut()?.shift_remove("item");
    Some(Input::Message {
        message,
        native: Native::json::<Key>(rest),
    })
}

/// The client's events written to Meta: its first session as the handshake
/// frame, then enveloped events.
#[derive(Debug)]
pub(super) struct Provider {
    /// The model routing chose, else the one at the client's `?model=`.
    model: Option<String>,
    /// Whether the client spoke `meta-realtime`, whose voices are Meta's own.
    voiced: bool,
    /// The session as its handshake started it.
    applied: Applied,
    /// Whether the handshake has been written.
    started: bool,
    say: Say,
    convert: Convert,
    /// Whether the client ends the user's turns (`manual_endpointing`).
    manual: bool,
    /// Whether the event before was another format's commit, which Meta
    /// answers itself.
    answered: bool,
    /// Sequence counter for generated `event_id`s.
    next_id: u64,
}

impl Provider {
    pub(super) fn new(model: Option<String>, voiced: bool, applied: Applied, say: Say) -> Self {
        Self {
            model,
            voiced,
            applied,
            started: false,
            say,
            convert: Convert::default(),
            manual: false,
            answered: false,
            next_id: 0,
        }
    }

    pub(super) fn write(&mut self, event: &Input, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        let Some(event) = foreign::admit::<Key>(NAME, event) else {
            return Ok(());
        };
        json::frames(self.encode(&event)?, out)
    }

    fn encode(&mut self, event: &Input) -> Result<Option<Value>, Fault> {
        let refuse = |what: &str| Err(untranslatable_input(NAME, what));
        let started = self.started;
        let answered = std::mem::take(&mut self.answered);
        match event {
            Input::Session(s) if !started => self.start(s).map(Some),
            Input::Session(_) => {
                self.update();
                Ok(None)
            }
            _ if !started => Err(Fault::bad_request(
                "a Meta Realtime session begins with its handshake",
            )),
            Input::Audio { audio, native } => {
                let Some(data) = self.convert.to(audio, DEFAULT_FORMAT) else {
                    return refuse("audio of this format");
                };
                let body = json!({ "audio": json::base64(&data) });
                Ok(Some(wrap_envelope(
                    "input_audio_buffer.append",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )))
            }
            // Meta refuses its own client's commit under its voice detection
            // with an error the session outlives.
            Input::Commit { native } if self.manual || self.voiced => {
                self.answered = !self.voiced;
                Ok(Some(wrap_envelope(
                    "input_audio_buffer.commit",
                    json!({}),
                    native.fields::<Key>(),
                    &mut self.next_id,
                )))
            }
            // WARN: Meta's voice detection ends the user's turns, so another
            // format's commit under it is dropped.
            Input::Commit { .. } => Ok(None),
            // Meta ignores a response asked for before it says the commit is
            // done, as another format's client asks: the commit is answered.
            Input::Respond { .. } if answered => Ok(None),
            Input::Respond { native } => Ok(Some(wrap_envelope(
                "response.create",
                json!({}),
                native.fields::<Key>(),
                &mut self.next_id,
            ))),
            Input::Cancel { native } => Ok(Some(wrap_envelope(
                "response.cancel",
                json!({}),
                native.fields::<Key>(),
                &mut self.next_id,
            ))),
            Input::Message { message, native } => {
                if message.role != Role::System {
                    return refuse("a message of this role");
                }
                let mut content = Vec::with_capacity(message.content.len());
                for part in &message.content {
                    match part {
                        Content::Text { text, native, .. } if native.fields::<Key>().is_empty() => {
                            content.push(json!({ "type": "input_text", "text": text }));
                        }
                        Content::Native(native) => {
                            let Some(val) = native.value::<Key>() else {
                                return refuse("a message part of this kind");
                            };
                            content.push(val.clone());
                        }
                        _ => return refuse("a message part of this kind"),
                    }
                }
                if content.is_empty() {
                    return refuse("an empty message");
                }
                let body = json!({
                    "item": {
                        "type": "instruction",
                        "role": "developer",
                        "content": content,
                    }
                });
                Ok(Some(wrap_envelope(
                    "conversation.item.create",
                    body,
                    native.fields::<Key>(),
                    &mut self.next_id,
                )))
            }
            Input::ToolResult(_) => refuse("a tool's answer"),
            Input::Native(native) => match native.value::<Key>() {
                Some(value) => Ok(Some(value.clone())),
                None => refuse("this event"),
            },
            _ => refuse("this event"),
        }
    }

    fn start(&mut self, s: &Session) -> Result<Value, Fault> {
        let mut s = s.clone();
        s.model = self.model.take().or(s.model);
        s.voice = s.voice.filter(|_| self.voiced);
        let unsupported = [
            (s.model.is_none(), "a session naming no model"),
            (s.purpose == Some(Purpose::Transcription), "a transcription"),
            (s.output == Some(Modality::Text), "text output"),
            (s.tools.as_ref().is_some_and(|t| !t.is_empty()), "tools"),
        ];
        if let Some((_, what)) = unsupported.iter().find(|(refused, _)| *refused) {
            return Err(untranslatable_input(NAME, what));
        }
        self.manual = s.turns == Some(Turns::Manual);
        s.input_audio = Some(DEFAULT_FORMAT);
        s.output_audio = Some(DEFAULT_FORMAT);
        if let Some(Turns::Server(vad)) = &mut s.turns {
            vad.silence_ms = vad.silence_ms.map(session::snap_delay);
        }
        let mut v = session::encode_handshake(&s);
        // The response another format's client asks for after its commit is
        // dropped, so Meta must answer the commit.
        if self.manual && !self.voiced {
            json::set(&mut v, session::CREATE_RESPONSE, true.into());
        }
        self.started = true;
        *self.applied.lock() = Some(s);
        Ok(v)
    }

    /// A later session, which another format's client may send:
    /// acknowledged with the session as its handshake started it.
    fn update(&mut self) {
        // WARN: Meta fixes a session at its handshake, so what a later one
        // changes is dropped.
        let applied = self.applied.lock().clone().unwrap_or_default();
        let _ = self.say.unbounded_send(Output::Updated(applied));
    }
}
