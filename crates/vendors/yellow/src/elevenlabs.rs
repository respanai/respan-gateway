//! ElevenLabs: speech synthesis and recognition on its own API.

use respan_gateway_media_http::elevenlabs::{ElevenLabsSpeech, ElevenLabsTranscriptions};

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.elevenlabs.io/v1";

/// ElevenLabs.
pub const VENDOR: Vendor = Vendor {
    id: "elevenlabs",
    key_env: &["ELEVENLABS_API_KEY"],
    formats: &[
        (&ElevenLabsSpeech, Some(BASE_URL)),
        (&ElevenLabsTranscriptions, Some(BASE_URL)),
    ],
    ..Vendor::DEFAULT
};
