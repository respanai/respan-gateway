//! Meta's media models as its API serves them, over HTTP: its speech
//! recognition ([`MetaTranscriptions`]), its video generation
//! ([`MetaVideos`]), and its Segment Anything models through `responses`
//! ([`MetaSegmentations`]). A provider's base URL includes the version,
//! `https://api.meta.ai/v1`.

mod segmentations;
mod transcriptions;
pub(crate) mod videos;

pub use segmentations::MetaSegmentations;
pub use transcriptions::MetaTranscriptions;
pub use videos::MetaVideos;
