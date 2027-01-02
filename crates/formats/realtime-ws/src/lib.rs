#![warn(missing_docs)]
//! The realtime kind over WebSocket: a session of JSON events, the kind's
//! `Input` in and `Output` out, as formats on the HTTP wire, one per spec:
//!
//! - [`OpenAiRealtime`]: OpenAI Realtime, `openai-realtime`.
//! - [`GeminiLive`]: Gemini Live, `gemini-live`.
//! - [`GeminiLiveInteractions`]: Gemini Live Interactions,
//!   `gemini-live-interactions`.
//! - [`MistralRealtime`]: Mistral's realtime transcription, `mistral-realtime`.
//! - [`MetaRealtime`]: Meta's Muse Realtime Voice, `meta-realtime`.
//! - [`OpenAiLive`]: OpenAI's Live API, `openai-live`, full duplex.
//! - [`PhonicSts`]: Phonic's speech-to-speech, `phonic-sts`, full duplex.
//! - [`DashScopeLive`]: DashScope's Live API, `dashscope-live`, as a
//!   provider speaks it.
//!
//! [`OpenAiRealtime`], [`GeminiLive`], [`GeminiLiveInteractions`],
//! [`MetaRealtime`], [`OpenAiLive`] and [`PhonicSts`]
//! decode each frame into the kind's events, keeping what the kind has no
//! place for as their own (an event's `native`, or a native event), and
//! write them back: a relay to the same
//! format keeps what each event says, not its exact bytes. Each writes the
//! others' events too. Audio is converted where a spec cannot carry it, and
//! what one spec has and the other has not is emulated, dropped where it
//! cannot change the answer, or refused: an input `bad_request` coded
//! `unsupported`; an output the gateway's, coded `untranslatable`. A frame
//! that is not JSON fails: the client's, `bad_request`; the provider's,
//! `upstream`. A fault that ends a session is told to its client as the
//! format's error event where it has one (an invalid request's for a 4xx),
//! the session then closed clean, else as the Close's reason, its message;
//! a provider's Close after its own error event, or its `goAway`, is that
//! error, or the session limit it announced. A handshake one refuses is
//! answered text/plain with the fault's message.

mod audio;
mod calls;
mod foreign;
mod gemini;
mod interactions;
mod json;
mod live;
mod meta;
mod mistral;
mod openai;
mod phonic;
mod session;

pub use calls::Calls;
pub use gemini::GeminiLive;
pub use interactions::GeminiLiveInteractions;
pub use live::{DashScopeLive, OpenAiLive};
pub use meta::MetaRealtime;
pub use mistral::MistralRealtime;
pub use openai::{OpenAiRealtime, OpenAiRealtimeBeta};
pub use phonic::PhonicSts;

/// What only format `F` of this crate reads of a value: no other crate can name it.
struct Own<F>(std::marker::PhantomData<fn() -> F>);

/// A format's own natives, which code that names the format reaches.
pub trait Natives: Sized + 'static {
    /// Its own fields in `native`: none if it holds another format's.
    fn fields(native: &Native) -> &Map<String, Value> {
        native.fields::<Own<Self>>()
    }
    /// Its own fields in `native`, edited by `edit`: another format's dropped, and its own
    /// still if no field is left, as its writer tells events.
    fn with_fields(native: &Native, edit: impl FnOnce(&mut Map<String, Value>)) -> Native {
        let edited = native.with_fields::<Own<Self>>(edit);
        if edited.is_empty() {
            Native::own::<Own<Self>>()
        } else {
            edited
        }
    }
}
impl Natives for OpenAiRealtime {}
impl Natives for GeminiLive {}
impl Natives for GeminiLiveInteractions {}
impl Natives for MetaRealtime {}
impl Natives for OpenAiLive {}

use respan_gateway_core::Native;
use respan_gateway_http::{native::Json, raw::Original};
use serde_json::{Map, Value};

/// The model routing chose for a session, in a call's extensions: a format
/// whose provider takes its model at connect, as OpenAI's does at
/// `?model=`, dials it. The session's own [`Input::Session`] asks for it
/// too, by the filter [`set_model`].
///
/// [`Input::Session`]: respan_gateway_realtime::Input::Session
/// [`set_model`]: respan_gateway_realtime::set_model
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionModel(pub String);

/// The model a session's handshake asks for at `?model=`: OpenAI
/// Realtime's, and, by the gateway's convention, any realtime client's, as
/// a Gemini Live client names its model only in its setup, after its
/// session is routed.
pub fn requested_model(wire: &Original) -> Option<String> {
    session::model_at(wire.get()?.uri())
}
