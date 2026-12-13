//! Meta's media models as its API serves them, over HTTP: its speech
//! recognition ([`MetaTranscriptions`]) and its Segment Anything models
//! through `responses` ([`MetaSegmentations`]). A provider's base URL
//! includes the version, `https://api.meta.ai/v1`.

mod segmentations;
mod transcriptions;

pub use segmentations::MetaSegmentations;
pub use transcriptions::MetaTranscriptions;
