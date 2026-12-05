//! Black Forest Labs: FLUX images on its own API, each a task run to its end.

use respan_gateway_media_http::bfl::BflImages;

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.bfl.ai/v1";

/// Black Forest Labs.
pub const VENDOR: Vendor = Vendor {
    id: "bfl",
    key_env: &["BFL_API_KEY"],
    formats: &[(&BflImages, Some(BASE_URL))],
    ..Vendor::DEFAULT
};
