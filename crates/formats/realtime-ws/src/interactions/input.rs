//! What the client says: Live Interactions client events as the kind's
//! [`Input`], read at the client's edge and written at the provider's.

use respan_gateway_conversation::{Content, Message, Role};
use respan_gateway_core::{Fault, Native};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::native::Json;
use respan_gateway_realtime::{
    Audio, AudioFormat, Input, Modality, Output, Purpose, Session, Status, ToolResult, Turns,
};
use serde_json::{Value, json};

use super::session::{self, DEFAULT_INPUT};
use super::{Key, NAME, Shared};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, merge, string, take, text, untranslatable_input};
use crate::session::Say;

/// A client's frames as events: `interaction.create`, `interaction.update`,
/// `input.audio.append`, `function_result`, and native events such as
/// `input.video.append` or `interaction.complete`.
#[derive(Debug)]
pub(super) struct Client {
    input: AudioFormat,
}

impl Client {
    pub(super) fn new() -> Self {
        Self {
            input: DEFAULT_INPUT,
        }
    }

    pub(super) fn read(&mut self, raw: Bytes, out: &mut Vec<Input>) -> Result<(), Fault> {
        let v = json::client_event(&raw)?;
        for event in unpack(v) {
            out.push(self.decode(event));
        }
        Ok(())
    }

    fn decode(&mut self, v: Value) -> Input {
        let mut rest = v.clone();
        match take(&mut rest, &["event_type"], string, text).as_deref() {
            Some("interaction.create") => {
                let s = session::decode(rest, false);
                self.input = s.input_audio.unwrap_or(self.input);
                Input::Session(s)
            }
            Some("interaction.update") => Input::Session(session::decode(rest, true)),
            Some("input.audio.append") => match json::take_audio(&mut rest, &["data"]) {
                Some(data) => Input::Audio {
                    audio: Audio {
                        data,
                        format: self.input,
                    },
                    native: Native::json::<Key>(rest),
                },
                None => Input::Native(Native::json::<Key>(v)),
            },
            Some("function_result") => decode_tool_result(&mut rest)
                .unwrap_or_else(|| Input::Native(Native::json::<Key>(v))),
            _ => Input::Native(Native::json::<Key>(v)),
        }
    }
}

/// Unpack a top-level `{"events": [...]}` batch or a single event object.
fn unpack(v: Value) -> Vec<Value> {
    if let Some(events) = v.get("events").and_then(Value::as_array) {
        return events.clone();
    }
    vec![v]
}

fn decode_tool_result(rest: &mut Value) -> Option<Input> {
    let call_id = take(rest, &["call_id"], string, text)?;
    let obj = rest.as_object_mut()?;
    let result_val = obj.shift_remove("result")?;
    let output = match result_val {
        Value::String(s) => s,
        other => other.to_string(),
    };
    let mut tr = ToolResult::new(call_id, output);
    tr.native = Native::json::<Key>(std::mem::take(rest));
    Some(Input::ToolResult(tr))
}

/// The client's events written to the provider: `interaction.create` first,
/// followed by audio chunks, tool results, updates, and own native events.
#[derive(Debug)]
pub(super) struct Provider {
    model: Option<String>,
    shared: Shared,
    say: Say,
    started: bool,
    input: AudioFormat,
    convert: Convert,
}

impl Provider {
    pub(super) fn new(model: Option<String>, shared: Shared, say: Say) -> Self {
        Self {
            model,
            shared,
            say,
            started: false,
            input: DEFAULT_INPUT,
            convert: Convert::default(),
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
        match event {
            Input::Session(s) if !self.started => self.start(s).map(Some),
            Input::Session(s) => self.update(s),
            _ if !self.started => Err(Fault::bad_request(
                "a Live Interactions session begins with its interaction.create",
            )),
            Input::Audio { audio, native } => {
                let Some(data) = self.convert.to(audio, self.input) else {
                    return refuse("audio of this format");
                };
                let mut v = json!({
                    "event_type": "input.audio.append",
                    "data": json::base64(&data),
                });
                merge(&mut v, native.fields::<Key>());
                Ok(Some(v))
            }
            Input::ToolResult(result) => {
                let stored_name = self.shared.lock().calls.remove(&result.id);
                // Told bare text, the model calls the tool again and again, so
                // another format's is an object's `output`.
                let own = result.native.value::<Key>().is_some();
                let result_json = match serde_json::from_str::<Value>(&result.output) {
                    Ok(object @ Value::Object(_)) => object,
                    Ok(parts @ Value::Array(_)) if own => parts,
                    _ if own => Value::String(result.output.clone()),
                    _ => json!({"output": result.output}),
                };
                let mut v = json!({
                    "event_type": "function_result",
                    "call_id": result.id,
                    "result": result_json,
                });
                if let Some(name) = stored_name
                    && !result.native.fields::<Key>().contains_key("name")
                {
                    v["name"] = name.into();
                }
                if !result.native.fields::<Key>().contains_key("is_error") {
                    v["is_error"] = false.into();
                }
                merge(&mut v, result.native.fields::<Key>());
                Ok(Some(v))
            }
            Input::Message { message, native } => self.encode_message(message, native),
            // WARN: it answers by its own voice detection, so another
            // format's commit, or response asked for, is dropped.
            Input::Commit { .. } | Input::Respond { .. } => Ok(None),
            Input::Cancel { .. } => {
                self.cancel();
                Ok(None)
            }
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
        let duplex = session::is_duplex(s.model.as_deref());
        let unsupported = [
            (s.model.is_none(), "a session naming no model"),
            (s.purpose == Some(Purpose::Transcription), "a transcription"),
            (s.output == Some(Modality::Text), "text output"),
            (
                duplex && s.turns == Some(Turns::Manual),
                "manual turn detection on a duplex model",
            ),
        ];
        if let Some((_, what)) = unsupported.iter().find(|(refused, _)| *refused) {
            return Err(untranslatable_input(NAME, what));
        }
        // Foreign voices belong to other vendors (e.g., OpenAI's "marin"); let
        // Google pick its default voice when translating from another format.
        if s.native.value::<Key>().is_none() {
            s.voice = None;
        }
        let format = [s.input_audio, s.output_audio]
            .into_iter()
            .flatten()
            .find(|f| session::takes_input(*f, s.model.as_deref()));
        self.input = format.unwrap_or(DEFAULT_INPUT);
        let v = session::encode_create(&s, self.input);
        self.started = true;
        self.shared.lock().applied = Some(s);
        Ok(v)
    }

    fn update(&mut self, s: &Session) -> Result<Option<Value>, Fault> {
        let is_own_update = s
            .native
            .fields::<Key>()
            .get("event_type")
            .and_then(Value::as_str)
            == Some("interaction.update");
        if is_own_update {
            let mut state = self.shared.lock();
            if let Some(applied) = &mut state.applied {
                if let Some(instructions) = &s.instructions {
                    applied.instructions = Some(instructions.clone());
                }
                if let Some(tools) = &s.tools {
                    applied.tools = Some(tools.clone());
                }
            }
            return Ok(Some(session::encode_update(s)));
        }
        // WARN: of what another format's later session changes, only its
        // tools are sent, as a duplex model takes no other change.
        let mut state = self.shared.lock();
        let applied = state.applied.get_or_insert_default();
        let mut change = Session::default();
        if s.tools.is_some() && s.tools != applied.tools {
            applied.tools = s.tools.clone();
            change.tools = s.tools.clone();
        }
        let _ = self.say.unbounded_send(Output::Updated(applied.clone()));
        Ok(change
            .tools
            .is_some()
            .then(|| session::encode_update(&change)))
    }

    /// Another format's cancel. The API's own ends the whole interaction,
    /// so the response ends here, and the rest of it is dropped.
    fn cancel(&self) {
        let mut state = self.shared.lock();
        if std::mem::take(&mut state.open) {
            state.cancelled = true;
            let _ = self.say.unbounded_send(Output::ResponseDone {
                status: Status::Cancelled,
                native: Native::default(),
            });
        }
    }

    fn encode_message(&self, message: &Message, native: &Native) -> Result<Option<Value>, Fault> {
        let duplex = self
            .shared
            .lock()
            .applied
            .as_ref()
            .and_then(|s| s.model.as_deref())
            .is_some_and(|m| session::is_duplex(Some(m)));
        if duplex {
            return Err(untranslatable_input(
                NAME,
                "mid-session discrete messages on a duplex model",
            ));
        }
        if message.role != Role::User {
            return Ok(None);
        }
        let parts: Vec<Value> = message
            .content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text, .. } if !text.is_empty() => {
                    Some(json!({"type": "text", "text": text}))
                }
                Content::Native(n) => n.value::<Key>().cloned(),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return Ok(None);
        }
        let mut v = json!({
            "event_type": "input",
            "content": parts,
        });
        merge(&mut v, native.fields::<Key>());
        Ok(Some(v))
    }
}
