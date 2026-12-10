//! Runway: its image and video models on its own API.

use respan_gateway_media_http::runway::{RunwayImages, RunwayVideos};

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.dev.runwayml.com/v1";

/// Runway.
pub const VENDOR: Vendor = Vendor {
    id: "runway",
    key_env: &["RUNWAYML_API_SECRET"],
    formats: &[
        (&RunwayImages, Some(BASE_URL)),
        (&RunwayVideos, Some(BASE_URL)),
    ],
    ..Vendor::DEFAULT
};
