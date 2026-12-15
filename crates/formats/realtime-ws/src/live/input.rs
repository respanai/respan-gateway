//! What the client says: the Live API's client events as the kind's
//! [`Input`], read at the client's edge and written at the provider's.

use respan_gateway_core::{Fault, Native};
use respan_gateway_http::{bytes::Bytes, native::Json};
use respan_gateway_realtime::{
    Audio, AudioFormat, Input, Modality, Output, Purpose, Session, Turns,
};
use serde_json::{Value, json};

use super::{Key, NAME, session};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, merge, string, take, text, untranslatable_input};
use crate::session::Say;

/// A session's audio format until it says another.
pub(super) const DEFAULT_FORMAT: AudioFormat = AudioFormat::pcm16(24_000);

/// A client's frames as events: its session's start and updates, and its
/// audio; any other is native.
#[derive(Debug)]
pub(super) struct Client {
    /// The format of the client's audio, as its session says.
    input: AudioFormat,
}

impl Client {
    pub(super) fn new() -> Self {
        Self {
            input: DEFAULT_FORMAT,
        }
    }

    pub(super) fn read(&mut self, raw: Bytes, out: &mut Vec<Input>) -> Result<(), Fault> {
        let v = json::client_event(&raw)?;
        let mut rest = v.clone();
        let event = match take(&mut rest, &["type"], string, text).as_deref() {
            Some("session.start" | "session.update") => {
                let s = session::decode(rest);
                self.input = s.input_audio.unwrap_or(self.input);
                Some(Input::Session(s))
            }
            Some("session.input_audio.append") => {
                json::take_audio(&mut rest, &["audio"]).map(|data| Input::Audio {
                    audio: Audio {
                        data,
                        format: self.input,
                    },
                    native: Native::json::<Key>(rest),
                })
            }
            _ => None,
        };
        out.push(event.unwrap_or_else(|| Input::Native(Native::json::<Key>(v))));
        Ok(())
    }
}

/// The client's events written to the provider: its first session as
/// `session.start`, which fixes the session, and its audio.
#[derive(Debug)]
pub(super) struct Provider {
    /// The model routing chose, else the one at the client's `?model=`.
    model: Option<String>,
    say: Say,
    /// The session as it was started, once it was.
    started: Option<Session>,
    /// The format of the audio it takes, as its start said.
    input: AudioFormat,
    /// The one format its provider hears, if it takes no other.
    heard: Option<AudioFormat>,
    convert: Convert,
}

impl Provider {
    pub(super) fn new(model: Option<String>, say: Say) -> Self {
        Self {
            model,
            say,
            started: None,
            input: DEFAULT_FORMAT,
            heard: None,
            convert: Convert::default(),
        }
    }

    /// For a provider that hears audio in `format` alone: a session names
    /// it no format.
    pub(super) fn hearing(mut self, format: AudioFormat) -> Self {
        self.heard = Some(format);
        self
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
            Input::Session(s) if self.started.is_none() => self.start(s).map(Some),
            Input::Session(s) => self.update(s),
            _ if self.started.is_none() => Err(Fault::internal(
                "an OpenAI Live session begins with its start",
            )),
            Input::Audio { audio, native } => {
                let Some(data) = self.convert.to(audio, self.input) else {
                    return refuse("audio of this format");
                };
                let mut v =
                    json!({"type": "session.input_audio.append", "audio": json::base64(&data)});
                merge(&mut v, native.fields::<Key>());
                Ok(Some(v))
            }
            Input::Native(native) => match native.value::<Key>() {
                Some(value) => Ok(Some(value.clone())),
                None => refuse("this event"),
            },
            // Commits, messages, tools' answers and responses: it has none.
            _ => refuse("this event"),
        }
    }

    /// The session's start: the model routing chose, else the handshake's,
    /// which routing judged, else its own; the client's audio format if the
    /// Live API takes it, else its own, which the audio is converted to.
    /// The provider's voice detection and transcription, which it always
    /// does, are dropped.
    fn start(&mut self, s: &Session) -> Result<Value, Fault> {
        let mut s = s.clone();
        s.model = self.model.take().or(s.model);
        let unsupported = [
            (s.model.is_none(), "a session naming no model"),
            (s.purpose == Some(Purpose::Transcription), "a transcription"),
            (s.output == Some(Modality::Text), "text output"),
            (s.turns == Some(Turns::Manual), "turns the client ends"),
            (s.tools.as_ref().is_some_and(|t| !t.is_empty()), "tools"),
        ];
        if let Some((_, what)) = unsupported.iter().find(|(refused, _)| *refused) {
            return Err(untranslatable_input(NAME, what));
        }
        let format = [s.input_audio, s.output_audio]
            .into_iter()
            .flatten()
            .find(|f| self.heard.is_none() && session::takes(*f));
        self.input = self.heard.or(format).unwrap_or(DEFAULT_FORMAT);
        let mut v = json!({"type": "session.start", "session": session::encode(&s, format)});
        merge(&mut v, s.native.fields::<Key>());
        self.started = Some(s);
        Ok(v)
    }

    /// A later session: the Live client's own update, as it came; else
    /// acknowledged with the session as it was started.
    fn update(&mut self, s: &Session) -> Result<Option<Value>, Fault> {
        if s.native.value::<Key>().is_some() {
            let mut v = json!({"type": "session.update"});
            merge(&mut v, s.native.fields::<Key>());
            return Ok(Some(v));
        }
        // WARN: OpenAI Live fixes a session at its start, so what a later
        // one changes is dropped.
        let started = self.started.get_or_insert_default();
        let _ = self.say.unbounded_send(Output::Updated(started.clone()));
        Ok(None)
    }
}
