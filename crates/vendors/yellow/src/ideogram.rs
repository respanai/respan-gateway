//! Ideogram: its image models on its own API.

use respan_gateway_media_http::ideogram::IdeogramImages;

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.ideogram.ai/v2";

/// Ideogram.
pub const VENDOR: Vendor = Vendor {
    id: "ideogram",
    key_env: &["IDEOGRAM_API_KEY"],
    formats: &[(&IdeogramImages, Some(BASE_URL))],
    ..Vendor::DEFAULT
};
