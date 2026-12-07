//! ElevenLabs' audio models on its own API, over HTTP: speech synthesis
//! ([`ElevenLabsSpeech`]) and recognition ([`ElevenLabsTranscriptions`]),
//! provider formats only. A provider's base URL is the API's, with the
//! version, `https://api.elevenlabs.io/v1`, or a residency host's; its key
//! goes in `xi-api-key`.

mod speech;
mod transcriptions;

pub use speech::ElevenLabsSpeech;
pub use transcriptions::ElevenLabsTranscriptions;

use respan_gateway_conversation_http::read_provider_error;
use respan_gateway_core::Fault;
use respan_gateway_http::KeyIn;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http;
use serde_json::{Value, json};

/// Where its key goes.
const KEY: KeyIn = KeyIn::Header("xi-api-key");

/// The fault of a refused answer: ElevenLabs says an error as a `detail` of
/// its `status`, the code, and `message`.
fn refusal(answer: http::Response<Bytes>) -> Fault {
    let (head, body) = answer.into_parts();
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let detail = &v["detail"];
    let body = match detail["message"].is_string() {
        true => {
            let error = json!({ "message": detail["message"], "code": detail["status"] });
            Bytes::from(json!({ "error": error }).to_string())
        }
        false => body,
    };
    read_provider_error(http::Response::from_parts(head, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::ErrorCode;
    use respan_gateway_http::http::StatusCode;

    #[test]
    fn a_refusal_is_its_details_message_and_status() {
        let detail = json!({"status": "voice_not_found", "message": "No such voice."});
        let mut answer = http::Response::new(Bytes::from(json!({ "detail": detail }).to_string()));
        *answer.status_mut() = StatusCode::NOT_FOUND;
        let fault = refusal(answer);
        assert_eq!(fault.message(), "No such voice.");
        let code = fault.get::<ErrorCode>().map(|c| c.0.to_string());
        assert_eq!(code.as_deref(), Some("voice_not_found"));
    }
}
