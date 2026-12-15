//! Vidu: its videos on its own API.

use respan_gateway_media_http::vidu::ViduVideos;

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.vidu.com/ent/v2";

/// Vidu.
pub const VENDOR: Vendor = Vendor {
    id: "vidu",
    key_env: &["VIDU_API_KEY"],
    formats: &[(&ViduVideos, Some(BASE_URL))],
    ..Vendor::DEFAULT
};
