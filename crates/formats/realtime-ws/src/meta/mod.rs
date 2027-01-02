//! Meta's Muse Realtime Voice speech-to-speech over WebSocket.

mod input;
mod output;
mod session;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{ClientIo, Connect, ProviderIo, Reach, Upstream, raw::Original};
use respan_gateway_realtime::{AudioFormat, Input, Modality, Output, Session};
use respan_gateway_ws::WsTransport;
use serde_json::{Value, json};

use crate::json;
use crate::session::{self as spec, Spec};

const NAME: &str = SPEC.name;
pub(crate) type Key = crate::Own<MetaRealtime>;

pub(crate) const SPEC: Spec = Spec {
    name: "meta-realtime",
    path: "/voice/realtime",
    protocol: None,
    binary_text: false,
    transcribes: false,
    first_frame_auth: Some(inject_auth),
};

/// The audio format Meta's realtime voice takes and sends: 16-bit PCM at 24 kHz.
const DEFAULT_FORMAT: AudioFormat = AudioFormat::pcm16(24_000);

/// The session its handshake started, as the provider's writer applied it
/// and its reader tells of it.
type Applied = Arc<Mutex<Option<Session>>>;

/// The time now, which the session's duration is billed by.
type Clock = Box<dyn FnMut() -> Instant + Send>;

/// Meta's Muse Realtime Voice speech-to-speech (`muse-realtime-voice-1.0`): a
/// `GET` upgrade to a path ending in `/voice/realtime`, and a call to it after
/// `wss://api.meta.ai/v1`, with no query.
///
/// Its handshake frame carries the key (`authorization.access_token`), the
/// model and all session settings, which are fixed for the session. Each
/// subsequent frame wraps its event in an envelope (`event_id`, `type`,
/// `message`). Its sessions are billed by connected wall-clock time, so the
/// seconds since `session.created` are [`Output::Duration`] at each non-audio
/// frame and at its end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetaRealtime;

impl MetaRealtime {
    /// The format's name, `meta-realtime`.
    pub const NAME: &'static str = SPEC.name;
    /// The path it is served at the end of, and sent to.
    pub const PATH: &'static str = SPEC.path;

    /// A transport to its provider at `base_url` ([`WsTransport::new`]).
    pub fn transport(&self, base_url: impl Into<String>) -> Result<WsTransport, Fault> {
        SPEC.transport(base_url)
    }
}

impl Format<ClientIo, Input, Output> for MetaRealtime {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        SPEC.matches(io)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        let model = spec::model_at(io.request().uri());
        let mut client = input::Client::new(model);
        let read = move |raw: Bytes, out: &mut Vec<Input>| client.read(raw, out);
        let mut client = output::Client::new();
        let write = Box::new(move |event: &Output, out: &mut Vec<Bytes>| client.write(event, out));
        Ok(SPEC.client(io, Box::new(read), write))
    }
}

/// Its spec's: the bearer key injected into the first JSON handshake frame,
/// as a WebSocket session.
impl Upstream for MetaRealtime {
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

impl Format<ProviderIo, Output, Input> for MetaRealtime {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let model = spec::dialled_model(&io);
        let voiced = (io.extensions().get::<Original>())
            .and_then(Original::get)
            .is_some_and(|head| path_ends_with(head.uri(), SPEC.path));
        let applied = Applied::default();
        let (say, said) = spec::say();
        if !voiced {
            // The session is open before its handshake, as a client of OpenAI
            // waits to hear.
            let mut opened = Session::default();
            opened.model = model.clone();
            opened.output = Some(Modality::Audio);
            opened.output_audio = Some(DEFAULT_FORMAT);
            let _ = say.unbounded_send(Output::Opened(opened));
        }
        let mut provider = input::Provider::new(model, voiced, applied.clone(), say);
        let write = Box::new(move |event: &Input, out: &mut Vec<Bytes>| provider.write(event, out));
        let read = output::Provider::new(applied, voiced, Box::new(Instant::now));
        Ok(SPEC.provider(io, None, write, Box::new(read), Some(said)))
    }
}

/// Writes `authorization.access_token` into the first handshake JSON frame.
fn inject_auth(frame: Bytes, token: &str) -> Result<Bytes, Fault> {
    let mut v: Value = serde_json::from_slice(&frame).map_err(|e| {
        Fault::internal("a Meta Realtime handshake could not be parsed").with_source(e)
    })?;
    let Some(obj) = v.as_object_mut() else {
        return Err(Fault::internal(
            "a Meta Realtime handshake must be a JSON object",
        ));
    };
    obj.insert("authorization".into(), json!({ "access_token": token }));
    json::frame(&v)
}
