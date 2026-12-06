//! Black Forest Labs: FLUX images and videos on its own API.

use respan_gateway_media_http::bfl::{BflImages, BflVideos};

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.bfl.ai/v1";

/// Black Forest Labs.
pub const VENDOR: Vendor = Vendor {
    id: "bfl",
    key_env: &["BFL_API_KEY"],
    formats: &[(&BflImages, Some(BASE_URL)), (&BflVideos, Some(BASE_URL))],
    ..Vendor::DEFAULT
};
