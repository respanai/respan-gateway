#![warn(missing_docs)]
//! The media kinds over HTTP:
//!
//! - [`openai`]: OpenAI's media endpoints, as OpenAI and compatible vendors
//!   serve them, one format per kind.
//! - [`gemini`]: Gemini Omni's videos, image and embedding models, as the Gemini
//!   API serves them, of the video, image and embedding kinds.
//! - [`cohere`]: rerank, as Cohere's API has it and Jina's, vLLM's and
//!   other servers' after it.
//! - [`bedrock`]: Amazon Bedrock's embedding and Stability AI image models,
//!   on InvokeModel.
//! - [`minimax`]: MiniMax's video generation and speech synthesis, on its
//!   own API.
//! - [`openrouter`]: OpenRouter's video generation.
//! - [`bfl`]: Black Forest Labs' FLUX image generation, each a task run to
//!   its end, and its video generation as jobs.
//! - [`runway`]: Runway's image generation, each a task run to its end, and
//!   its video generation as jobs.
//! - [`ideogram`]: Ideogram's image generation, each a generation run to
//!   its end.
//! - [`dashscope`]: Alibaba Cloud Model Studio's speech synthesis,
//!   recognition, image generation and video generation, on DashScope's own
//!   API.
//! - [`elevenlabs`]: ElevenLabs' speech synthesis and recognition, on its
//!   own API.
//! - [`together`]: Together's video generation.
//! - [`empiriolabs`]: EmpirioLabs AI's video generation, and its images'
//!   jobs.
//! - [`zai`]: Z.ai's video generation.
//! - [`vidu`]: Vidu's video generation.
//! - [`meta`]: Meta's speech recognition, video generation, and Segment
//!   Anything models through `responses`.
//!
//! A vendor's departures from one of them are its dialect of it, laid over
//! it ([`respan_gateway_http::dialect`]).

use respan_gateway_core::Native;
use respan_gateway_http::native::Json;
use serde_json::{Map, Value};

pub mod bedrock;
pub mod bfl;
pub mod cohere;
pub mod dashscope;
mod edge;
pub mod elevenlabs;
pub mod empiriolabs;
pub mod gemini;
pub mod ideogram;
pub mod meta;
pub mod minimax;
mod multipart;
pub mod openai;
pub mod openrouter;
mod options;
pub mod runway;
pub mod together;
pub mod vidu;
pub mod zai;

pub use edge::named_aspect;

/// What each video format of this crate starts its jobs' ids with, by the
/// format's name: its provider's own spelling, or, where its provider's ids
/// are bare, the format's.
pub const JOB_IDS: &[(&str, &str)] = &[
    (openai::OpenAiVideos::NAME, "video_"),
    (gemini::GeminiOmni::NAME, gemini::omni::PREFIX),
    (gemini::GeminiOmni::NAME, gemini::omni::LEGACY_PREFIX),
    (openrouter::OpenRouterVideos::NAME, "gen-vid-"),
    (together::TogetherVideos::NAME, together::PREFIX),
    (empiriolabs::EmpirioLabsVideos::NAME, empiriolabs::PREFIX),
    (dashscope::DashScopeVideos::NAME, dashscope::videos::PREFIX),
    (zai::ZaiVideos::NAME, zai::PREFIX),
    (bfl::BflVideos::NAME, bfl::videos::PREFIX),
    (runway::RunwayVideos::NAME, runway::videos::PREFIX),
    (minimax::MiniMaxVideos::NAME, minimax::videos::PREFIX),
    (vidu::ViduVideos::NAME, vidu::PREFIX),
    (meta::MetaVideos::NAME, meta::videos::PREFIX),
];

/// What the video format named `format` starts its jobs' ids with, which
/// routes a follow-up to the job's provider: the spelling it gives now, then
/// those it gave before.
pub fn job_ids(format: &str) -> impl Iterator<Item = &'static str> {
    let known = JOB_IDS.iter().filter(move |(name, _)| *name == format);
    known.map(|(_, ids)| *ids)
}

/// Whether `id` is spelled as a job id a video format of this crate gives
/// out, perhaps wrapped in its provider's name (`<provider>~<id>`).
pub(crate) fn issued(id: &str) -> bool {
    let inner = id.split_once('~').map_or(id, |(_, inner)| inner);
    JOB_IDS.iter().any(|(_, ids)| inner.starts_with(ids))
}

/// What only format `F` of this crate reads of a value: no other crate can name it.
struct Own<F>(std::marker::PhantomData<fn() -> F>);

/// A format's own natives, which code that names the format reaches.
pub trait Natives: Sized + 'static {
    /// Its own fields in `native`: none if it holds another format's.
    fn fields(native: &Native) -> &Map<String, Value> {
        native.fields::<Own<Self>>()
    }
    /// Its own fields in `native`, edited by `edit`: another format's dropped.
    fn with_fields(native: &Native, edit: impl FnOnce(&mut Map<String, Value>)) -> Native {
        native.with_fields::<Own<Self>>(edit)
    }
}
impl Natives for openai::OpenAiImages {}
impl Natives for openai::OpenAiEmbeddings {}
impl Natives for cohere::CohereRerank {}
impl Natives for openai::OpenAiSpeech {}
impl Natives for openai::OpenAiTranscriptions {}
impl Natives for openai::OpenAiVideos {}
impl Natives for empiriolabs::EmpirioLabsVideos {}
impl Natives for gemini::GeminiEmbeddings {}
impl Natives for gemini::GeminiImages {}
impl Natives for gemini::GeminiSpeech {}
impl Natives for gemini::GeminiTranscriptions {}
impl Natives for gemini::GeminiOmni {}
impl Natives for minimax::MiniMaxVideos {}
impl Natives for openrouter::OpenRouterVideos {}
impl Natives for bfl::BflImages {}
impl Natives for bfl::BflVideos {}
impl Natives for runway::RunwayImages {}
impl Natives for runway::RunwayVideos {}
impl Natives for ideogram::IdeogramImages {}
impl Natives for dashscope::DashScopeImages {}
impl Natives for dashscope::DashScopeSpeech {}
impl Natives for dashscope::DashScopeTranscriptions {}
impl Natives for dashscope::DashScopeVideos {}
impl Natives for minimax::MiniMaxSpeech {}
impl Natives for elevenlabs::ElevenLabsSpeech {}
impl Natives for elevenlabs::ElevenLabsTranscriptions {}
impl Natives for together::TogetherVideos {}
impl Natives for zai::ZaiVideos {}
impl Natives for vidu::ViduVideos {}
impl Natives for meta::MetaTranscriptions {}
impl Natives for meta::MetaSegmentations {}
impl Natives for meta::MetaVideos {}
