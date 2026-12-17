//! Gemini's Live Interactions API over WebSocket.

mod input;
mod output;
mod session;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::{ClientIo, Connect, KeyIn, ProviderIo, Reach, Upstream};
use respan_gateway_realtime::{AudioFormat, Input, Modality, Output, Session};
use respan_gateway_ws::WsTransport;

use crate::session::{self as spec, Spec};

const NAME: &str = SPEC.name;
pub(crate) type Key = crate::Own<GeminiLiveInteractions>;

/// What a session's writer to its provider and reader of it share.
#[derive(Debug, Default)]
struct State {
    /// The session as its setup started it.
    applied: Option<Session>,
    /// Tool names keyed by `call_id`, for matching `function_result`.
    calls: HashMap<String, String>,
    /// Whether a response is being made.
    open: bool,
    /// Whether the client cancelled the response the model still says, the
    /// rest of which is dropped.
    cancelled: bool,
}

type Shared = Arc<Mutex<State>>;

pub(crate) const SPEC: Spec = Spec {
    name: "gemini-live-interactions",
    path: "/interactions/live",
    protocol: None,
    binary_text: true,
    transcribes: false,
    first_frame_auth: None,
};

/// Gemini Live Interactions API (`gemini-live-duplex-1` and `gemini-live-1`):
/// a `GET` upgrade to a path ending in `/interactions/live`, and a call to it
/// after `wss://generativelanguage.googleapis.com/v1beta`.
///
/// Its server sends JSON events in binary frames, which [`transport`](Self::transport)
/// reads as text. Setup (`interaction.create`), updates (`interaction.update`),
/// audio (`input.audio.append` / `output.audio.append`), transcripts, tool calls
/// and answers, interruptions, token usage, billed duration seconds, and errors
/// are mapped to the realtime kind; video frames (`input.video.append`),
/// reconnection notices, step updates, and session lifecycle events stay
/// native.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiLiveInteractions;

impl GeminiLiveInteractions {
    /// The format's name, `gemini-live-interactions`.
    pub const NAME: &'static str = SPEC.name;
    /// The path it is served at the end of, and sent to.
    pub const PATH: &'static str = SPEC.path;

    /// A transport to its provider at `base_url` ([`WsTransport::new`]),
    /// taking binary frames as text ([`WsTransport::with_binary_text`]).
    pub fn transport(&self, base_url: impl Into<String>) -> Result<WsTransport, Fault> {
        SPEC.transport(base_url)
    }
}

impl Format<ClientIo, Input, Output> for GeminiLiveInteractions {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        SPEC.matches(io)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        let mut client = input::Client::new();
        let read = move |raw: Bytes, out: &mut Vec<Input>| client.read(raw, out);
        let mut client = output::Client::new();
        let write = Box::new(move |event: &Output, out: &mut Vec<Bytes>| client.write(event, out));
        Ok(SPEC.client(io, Box::new(read), write))
    }
}

/// Its spec's: the key in `x-goog-api-key`, as a WebSocket session under the
/// versioned API base URL.
impl Upstream for GeminiLiveInteractions {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-goog-api-key")
    }

    fn reach(&self) -> Reach {
        SPEC.reach()
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for GeminiLiveInteractions {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let model = spec::dialled_model(&io);
        let shared = Shared::default();
        let (say, said) = spec::say();
        // The session is open before its setup, as an OpenAI client waits
        // to hear.
        let mut opened = Session::default();
        opened.output = Some(Modality::Audio);
        opened.output_audio = Some(AudioFormat::pcm16(24_000));
        let _ = say.unbounded_send(Output::Opened(opened));
        let mut provider = input::Provider::new(model, shared.clone(), say);
        let write = Box::new(move |event: &Input, out: &mut Vec<Bytes>| provider.write(event, out));
        let mut provider = output::Provider::new(shared);
        let read = move |raw: Bytes, out: &mut Vec<Output>| provider.read(raw, out);
        Ok(SPEC.provider(io, None, write, Box::new(read), Some(said)))
    }
}
