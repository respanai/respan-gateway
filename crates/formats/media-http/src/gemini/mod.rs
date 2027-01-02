//! Google's media models as the Gemini API serves them, over HTTP: Gemini Omni's videos
//! ([`GeminiOmni`]), its image models through `generateContent`
//! ([`GeminiImages`]), its Imagen models through `predict` ([`GeminiImagen`]), its speech models through `interactions`
//! ([`GeminiSpeech`]), its transcription models through `generateContent`
//! ([`GeminiTranscriptions`]), and its embedding models ([`GeminiEmbeddings`]). A provider's base URL includes the version,
//! `https://generativelanguage.googleapis.com/v1beta`, and its transport the
//! key, `x-goog-api-key`.

mod embeddings;
mod imagen;
mod images;
pub(crate) mod omni;
mod speech;
mod transcriptions;

pub use embeddings::GeminiEmbeddings;
pub use imagen::GeminiImagen;
pub use images::GeminiImages;
pub use omni::GeminiOmni;
pub use speech::GeminiSpeech;
pub use transcriptions::GeminiTranscriptions;

use respan_gateway_conversation_http::Schema;
use respan_gateway_conversation_http::gemini::GeminiGenerate;
use respan_gateway_core::Fault;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, response::Parts as ResponseHead};
use serde_json::Value;

/// A field of `v` by its name in JSON, `camel`, or in the API's own, `snake`:
/// Gemini reads both.
fn field<'a>(v: &'a Value, camel: &str, snake: &str) -> &'a Value {
    match &v[camel] {
        Value::Null => &v[snake],
        said => said,
    }
}

/// Whether `s` is a path segment that every reader reads as it is.
fn is_segment(s: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !s.is_empty() && s != "." && s != ".." && s.chars().all(plain)
}

/// A client's refusal, as Gemini's `generateContent` writes it:
/// `{"error": {code, message, status}}`.
fn refusal(fault: &Fault, request: &http::Request<Bytes>, head: &mut ResponseHead) -> Bytes {
    GeminiGenerate.refusal(fault, request, head)
}
