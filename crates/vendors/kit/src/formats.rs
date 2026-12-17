//! Every spec's format, as a provider of no vendor speaks it ([`FORMATS`]),
//! and a format by name, as a vendor speaks it or as its spec has it
//! ([`format()`]).

use respan_gateway_conversation_http::anthropic::AnthropicMessages;
use respan_gateway_conversation_http::bedrock::BedrockConverse;
use respan_gateway_conversation_http::gemini::GeminiGenerate;
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_conversation_http::responses::OpenAiResponses;
use respan_gateway_decision_http::{Decisions, GeminiDecisions, OpenAiDecisions};
use respan_gateway_media_http::bedrock::{BedrockEmbeddings, BedrockImages};
use respan_gateway_media_http::bfl::{BflImages, BflVideos};
use respan_gateway_media_http::cohere::CohereRerank;
use respan_gateway_media_http::dashscope::{
    DashScopeImages, DashScopeSpeech, DashScopeTranscriptions, DashScopeVideos,
};
use respan_gateway_media_http::elevenlabs::{ElevenLabsSpeech, ElevenLabsTranscriptions};
use respan_gateway_media_http::empiriolabs::EmpirioLabsVideos;
use respan_gateway_media_http::gemini::{
    GeminiEmbeddings, GeminiImages, GeminiOmni, GeminiSpeech, GeminiTranscriptions,
};
use respan_gateway_media_http::ideogram::IdeogramImages;
use respan_gateway_media_http::meta::{MetaSegmentations, MetaTranscriptions, MetaVideos};
use respan_gateway_media_http::minimax::{MiniMaxSpeech, MiniMaxVideos};
use respan_gateway_media_http::openai::{
    OpenAiEmbeddings, OpenAiImages, OpenAiSpeech, OpenAiTranscriptions, OpenAiVideos,
};
use respan_gateway_media_http::openrouter::OpenRouterVideos;
use respan_gateway_media_http::runway::{RunwayImages, RunwayVideos};
use respan_gateway_media_http::together::TogetherVideos;
use respan_gateway_media_http::vidu::ViduVideos;
use respan_gateway_media_http::zai::ZaiVideos;
use respan_gateway_passthrough_http::Passthrough;
use respan_gateway_realtime_ws::{
    DashScopeLive, GeminiLive, GeminiLiveInteractions, MistralRealtime, OpenAiLive, OpenAiRealtime,
    OpenAiRealtimeBeta, PhonicSts,
};

use crate::{Upstream, Vendor};

/// Every spec's format, as a provider of no vendor speaks it: as its spec
/// has it reached ([`Upstream`]), with no departure of a vendor's.
pub const FORMATS: &[&dyn Upstream] = &[
    &OpenAiChat,
    &OpenAiResponses,
    &AnthropicMessages,
    &GeminiGenerate,
    &BedrockConverse,
    &OpenAiRealtime,
    &OpenAiRealtimeBeta::DEFAULT,
    &OpenAiLive,
    &DashScopeLive::DEFAULT,
    &GeminiLive,
    &GeminiLiveInteractions,
    &MistralRealtime,
    &PhonicSts,
    &OpenAiImages,
    &OpenAiTranscriptions,
    &OpenAiSpeech,
    &OpenAiEmbeddings,
    &CohereRerank,
    &OpenAiVideos,
    &GeminiOmni,
    &OpenRouterVideos,
    &TogetherVideos,
    &EmpirioLabsVideos,
    &ZaiVideos,
    &MetaTranscriptions,
    &MetaVideos,
    &MiniMaxVideos,
    &MiniMaxSpeech,
    &ElevenLabsSpeech,
    &ElevenLabsTranscriptions,
    &GeminiImages,
    &BedrockEmbeddings,
    &BedrockImages,
    &GeminiEmbeddings,
    &GeminiSpeech,
    &GeminiTranscriptions,
    &DashScopeImages,
    &BflImages,
    &BflVideos,
    &ViduVideos,
    &RunwayImages,
    &RunwayVideos,
    &IdeogramImages,
    &DashScopeSpeech,
    &DashScopeTranscriptions,
    &DashScopeVideos,
    &Decisions,
    &OpenAiDecisions::DEFAULT,
    &GeminiDecisions,
    &MetaSegmentations,
    &Passthrough,
];

/// Format `name` as `vendor` speaks it, at its base URL; else as its spec
/// has it ([`FORMATS`]), at none. `None` for a format of neither.
pub fn format(
    vendor: Option<&Vendor>,
    name: &str,
) -> Option<(&'static dyn Upstream, Option<&'static str>)> {
    let own = vendor.and_then(|v| v.format(name));
    let spec = || FORMATS.iter().copied().find(|f| f.name() == name);
    own.or_else(|| spec().map(|f| (f, None)))
}
