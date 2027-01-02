//! DashScope's Live API, which Qwen-Audio-Live speaks: OpenAI Live's
//! events, its session spelled its own way.

use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::{Connect, Encoder, ProviderIo, Reach, Upstream};
use respan_gateway_realtime::{AudioFormat, Input, Output};
use respan_gateway_ws::WsTransport;
use serde_json::{Map, Value, json};

use super::{input, output};
use crate::json;
use crate::session::{self as spec, Spec};

const SPEC: Spec = Spec {
    name: "dashscope-live",
    path: "/live",
    protocol: None,
    binary_text: false,
    transcribes: false,
    first_frame_auth: None,
};

/// The PCM it hears, and no other.
const HEARD: AudioFormat = AudioFormat::pcm16(16_000);

/// The service that takes no speech model by name: it answers with its own.
const OWN_VOICED: &str = "qwen-audio-4-live";

/// Where OpenAI Live's session says its voice.
const VOICE: &[&str] = &["audio", "output", "voice"];

/// DashScope's Live API, as a provider speaks it: a call to `/live` after
/// its base URL, with the service at `?model=` and a bearer key. Its
/// events are OpenAI Live's but for its session: there is no start, so the
/// first is an update; its `model` is the speech model that talks, not the
/// service routing chose, and is left out for `qwen-audio-4-live`, which
/// has its own; its voice is at its top; and it names a
/// `delegation`, the client's own unless the session says another. Each
/// frame is respelled at the wire, so it reads and writes as
/// [`OpenAiLive`](super::OpenAiLive) does, and its natives are OpenAI
/// Live's. It is no client's format.
///
/// It hears PCM at 16 kHz, which the user's audio is converted to, and
/// speaks it at 24 kHz; a session names neither format to it. Its usage,
/// the session's seconds so far, is [`Output::Duration`] beyond the last;
/// the last of it comes with its `session.closed`, so a session whose
/// inputs end is asked to close, and its usage is read if it answers in
/// time.
/// The defaults it says at connect, before the session is started, are
/// not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DashScopeLive {
    /// The speech model that talks in its sessions.
    voiced: &'static str,
}

impl Default for DashScopeLive {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl DashScopeLive {
    /// Its sessions voiced by `qwen-audio-3.1-realtime-flash`.
    pub const DEFAULT: Self = Self::voiced_by("qwen-audio-3.1-realtime-flash");

    /// Its sessions voiced by the speech model `model`.
    pub const fn voiced_by(model: &'static str) -> Self {
        Self { voiced: model }
    }

    /// The format's name, `dashscope-live`.
    pub const NAME: &'static str = SPEC.name;
    /// The path it is sent to.
    pub const PATH: &'static str = SPEC.path;

    /// A transport to its provider at `base_url` ([`WsTransport::new`]).
    pub fn transport(&self, base_url: impl Into<String>) -> Result<WsTransport, Fault> {
        SPEC.transport(base_url)
    }
}

/// Its spec's: a bearer key, as a WebSocket session.
impl Upstream for DashScopeLive {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn reach(&self) -> Reach {
        SPEC.reach()
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for DashScopeLive {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let service = spec::dialled_model(&io).ok_or_else(|| {
            Fault::bad_request(
                "DashScope's Live API takes its service at connect: name it with ?model= on the session's URL",
            )
        })?;
        let query = spec::model_query(&service);
        let session = Spelling::new(&service, self.voiced);
        let (say, said) = spec::say();
        let provider = input::Provider::new(Some(service), say).hearing(HEARD);
        let write = Box::new(Writer { provider, session });
        let mut reader = output::Provider::new();
        let read = move |raw: Bytes, out: &mut Vec<Output>| match heard(&raw)? {
            Some(frame) => reader.read(frame, out),
            None => Ok(()),
        };
        Ok(SPEC.provider(io, Some(query), write, Box::new(read), Some(said)))
    }
}

/// The client's events as DashScope's frames, and at their end, the
/// session's close.
struct Writer {
    provider: input::Provider,
    session: Spelling,
}

impl Encoder<Input> for Writer {
    fn encode(&mut self, event: &Input, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        let start = out.len();
        self.provider.write(event, out)?;
        for frame in out.iter_mut().skip(start) {
            *frame = sent(frame, &mut self.session)?;
        }
        Ok(())
    }

    fn end(&mut self, end: Result<(), Fault>, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        if end.is_ok() && self.session.is_open {
            let close = json!({"type": "session.close", "event_id": "close"});
            out.push(json::frame(&close)?);
        }
        end
    }
}

/// A client's frame, as OpenAI Live's writer wrote it, as DashScope takes
/// it; one that is not a JSON object as it was.
fn sent(frame: &Bytes, session: &mut Spelling) -> Result<Bytes, Fault> {
    match serde_json::from_slice::<Value>(frame) {
        Ok(Value::Object(mut event)) => {
            session.respell(&mut event);
            json::frame(&Value::Object(event))
        }
        _ => Ok(frame.clone()),
    }
}

/// A provider's frame as OpenAI Live's reader reads it; `None` for its
/// `session.created`, and one that is not a JSON object as it was.
fn heard(frame: &Bytes) -> Result<Option<Bytes>, Fault> {
    match serde_json::from_slice::<Value>(frame) {
        Ok(Value::Object(event)) if event.get("type") == Some(&"session.created".into()) => {
            Ok(None)
        }
        Ok(Value::Object(mut event)) => {
            to_live(&mut event);
            json::frame(&Value::Object(event)).map(Some)
        }
        _ => Ok(Some(frame.clone())),
    }
}

/// How a session is spelled to DashScope.
#[derive(Debug)]
struct Spelling {
    /// The speech model that talks; `None` for the service's own.
    voiced: Option<&'static str>,
    /// The delegation the session last named, the client's own until it
    /// names one: every update says it again.
    delegation: Value,
    /// Whether it was started, and not yet asked to close.
    is_open: bool,
}

impl Spelling {
    /// A session of `service`, which `voiced` talks in unless it has its own.
    fn new(service: &str, voiced: &'static str) -> Self {
        Self {
            voiced: (service != OWN_VOICED).then_some(voiced),
            delegation: json!({"type": "client"}),
            is_open: false,
        }
    }

    /// A session's start or update, spelled as DashScope does: an update
    /// that names the speech model and a delegation, its voice at its top
    /// and no audio format.
    fn respell(&mut self, event: &mut Map<String, Value>) {
        let kind = event.get("type").and_then(Value::as_str);
        if kind == Some("session.close") {
            self.is_open = false;
        }
        if !matches!(kind, Some("session.start" | "session.update")) {
            return;
        }
        self.is_open = true;
        event.insert("type".into(), "session.update".into());
        // It refuses an update with no id.
        event.entry("event_id").or_insert_with(|| "session".into());
        let session = event.entry("session").or_insert_with(|| json!({}));
        json::remove(session, &["model"]);
        json::put(session, &["model"], self.voiced.map(Value::from));
        let voice = json::remove(session, VOICE);
        json::remove(session, &["audio"]);
        json::put(session, &["voice"], voice);
        match json::at(session, &["delegation"]) {
            Some(named) => self.delegation = named.clone(),
            None => json::set(session, &["delegation"], self.delegation.clone()),
        }
    }
}

/// A session DashScope says is in effect, spelled as OpenAI Live does: its
/// voice where a Live session says it.
fn to_live(event: &mut Map<String, Value>) {
    if event.get("type") != Some(&"session.updated".into()) {
        return;
    }
    let Some(session) = event.get_mut("session") else {
        return;
    };
    if let Some(voice) = json::remove(session, &["voice"]) {
        json::set(session, VOICE, voice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_realtime::{Audio, Session};

    fn writer() -> Writer {
        let service = "qwen-audio-3.1-live";
        Writer {
            provider: input::Provider::new(Some(service.into()), spec::say().0).hearing(HEARD),
            session: Spelling::new(service, "voiced"),
        }
    }

    fn json_of(frames: &[Bytes]) -> Vec<Value> {
        let json = |f: &Bytes| serde_json::from_slice(f).expect("JSON");
        frames.iter().map(json).collect()
    }

    fn written(events: &[Input]) -> Vec<Value> {
        let mut writer = writer();
        let mut frames = Vec::new();
        for event in events {
            writer.encode(event, &mut frames).expect("write");
        }
        json_of(&frames)
    }

    /// The types of all that is sent of the inputs, `events`, which end `end`.
    fn sent_until(events: &[Input], end: Result<(), Fault>) -> Vec<Value> {
        let mut writer = writer();
        let mut frames = Vec::new();
        for event in events {
            writer.encode(event, &mut frames).expect("write");
        }
        let _ = writer.end(end, &mut frames);
        let types = json_of(&frames);
        types.iter().map(|f| f["type"].clone()).collect()
    }

    fn read(frames: &[Value]) -> Vec<Output> {
        let mut reader = output::Provider::new();
        let mut events = Vec::new();
        for frame in frames {
            if let Some(frame) = heard(&Bytes::from(frame.to_string())).expect("respell") {
                reader.read(frame, &mut events).expect("read");
            }
        }
        events
    }

    fn session() -> Session {
        let mut s = Session::default();
        s.model = Some("another".into());
        s.instructions = Some("Be brief.".into());
        s.voice = Some("longanqian".into());
        s.input_audio = Some(AudioFormat::pcm16(24_000));
        s
    }

    #[test]
    fn a_session_starts_as_an_update_naming_the_speech_model() {
        let frames = written(&[Input::Session(session())]);
        assert_eq!(
            frames,
            [
                json!({"type": "session.update", "event_id": "session", "session": {
                    "model": "voiced", "instructions": "Be brief.", "voice": "longanqian",
                    "delegation": {"type": "client"}
                }})
            ]
        );
    }

    #[test]
    fn a_session_whose_inputs_end_is_asked_to_close_once() {
        let started = Input::Session(session());
        let mut asked = vec![started.clone()];
        let close = Bytes::from_static(br#"{"type": "session.close"}"#);
        input::Client::new().read(close, &mut asked).expect("read");
        let closed = ["session.update", "session.close"];
        let started = [started];
        assert_eq!(sent_until(&started, Ok(())), closed);
        assert_eq!(sent_until(&asked, Ok(())), closed);
        assert_eq!(sent_until(&[], Ok(())), [Value::Null; 0]);
        let failed = sent_until(&started, Err(Fault::abandoned()));
        assert_eq!(failed, ["session.update"]);
    }

    #[test]
    fn a_later_update_names_the_delegation_the_session_named() {
        let mut session = Spelling::new("qwen-audio-3.1-live", "voiced");
        let mut sent = |event: Value| {
            let frame = sent(&Bytes::from(event.to_string()), &mut session).expect("respell");
            serde_json::from_slice::<Value>(&frame).expect("JSON")
        };
        let responses = json!({"type": "responses", "responses": {"model": "qwen4-max"}});
        let start = sent(json!({"type": "session.start", "session": {"delegation": responses}}));
        assert_eq!(start["session"]["delegation"], responses);
        let update = sent(json!({"type": "session.update", "session": {"instructions": "Hi."}}));
        assert_eq!(update["session"]["delegation"], responses);
        assert_eq!(update["session"]["model"], "voiced");
    }

    #[test]
    fn a_service_with_its_own_speech_model_is_named_none() {
        let mut session = Spelling::new("qwen-audio-4-live", "voiced");
        let start = json!({"type": "session.start", "session": {"model": OWN_VOICED}});
        let frame = sent(&Bytes::from(start.to_string()), &mut session).expect("respell");
        let update: Value = serde_json::from_slice(&frame).expect("JSON");
        assert_eq!(update["session"], json!({"delegation": {"type": "client"}}));
    }

    #[test]
    fn the_users_audio_is_converted_to_the_rate_it_hears() {
        let audio = Input::Audio {
            audio: Audio {
                data: Bytes::from(vec![0; 4_800]),
                format: AudioFormat::pcm16(24_000),
            },
            native: Default::default(),
        };
        let frames = written(&[Input::Session(session()), audio]);
        let [_, frame] = &frames[..] else {
            panic!("two frames: {frames:?}");
        };
        assert_eq!(frame["type"], "session.input_audio.append");
        // 100 ms at 24 kHz is 3,200 bytes at 16 kHz, less what the
        // conversion holds back.
        let sent = json::unbase64(&frame["audio"]).expect("base64");
        assert!((3_000..=3_200).contains(&sent.len()), "{}", sent.len());
    }

    #[test]
    fn its_session_in_effect_is_the_sessions_and_its_defaults_are_not_read() {
        let events = read(&[
            json!({"type": "session.created", "session": {"model": "qwen-audio-3.1-live"}}),
            json!({"type": "session.updated", "session": {
                "model": "voiced", "voice": "longanqian", "input_audio_format": "pcm"
            }}),
        ]);
        let [Output::Updated(s)] = &events[..] else {
            panic!("one session: {events:?}");
        };
        assert_eq!(s.voice.as_deref(), Some("longanqian"));
        assert_eq!(s.model.as_deref(), Some("voiced"));
    }

    #[test]
    fn its_seconds_so_far_are_billed_beyond_the_last_to_its_close() {
        let events = read(&[
            json!({"type": "session.usage.updated", "usage": {"seconds": 3.0}}),
            json!({"type": "session.usage.updated", "usage": {"seconds": 3.0}}),
            json!({"type": "session.closed", "reason": "close_requested",
                "usage": {"seconds": 8.5}}),
        ]);
        let seconds: Vec<f64> = events
            .iter()
            .filter_map(|e| match e {
                Output::Duration(d) => Some(d.audio),
                _ => None,
            })
            .collect();
        assert_eq!(seconds, [3.0, 5.5]);
    }

    #[test]
    fn its_standby_seconds_are_told_apart_from_its_active_ones() {
        let usage = |seconds, active, paused| json!({"seconds": seconds, "active_seconds": active, "paused_seconds": paused});
        let events = read(&[
            json!({"type": "session.usage.updated", "usage": usage(4.0, 4.0, 0.0)}),
            json!({"type": "session.usage.updated", "usage": usage(10.0, 4.0, 6.0)}),
            json!({"type": "session.closed", "usage": usage(12.5, 5.5, 7.0)}),
        ]);
        let told: Vec<(f64, f64)> = events
            .iter()
            .filter_map(|e| match e {
                Output::Duration(d) => Some((d.audio, d.standby)),
                _ => None,
            })
            .collect();
        assert_eq!(told, [(4.0, 0.0), (0.0, 6.0), (1.5, 1.0)]);
        let unsplit = json!({"type": "session.closed",
            "usage": {"seconds": 4.0, "paused_seconds": 1.0}});
        let [Output::Duration(d), _] = &read(&[unsplit])[..] else {
            panic!("a duration and its event");
        };
        assert_eq!((d.audio, d.standby), (4.0, 0.0));
    }
}
