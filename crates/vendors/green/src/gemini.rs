//! Google's Gemini API: Chat Completions at its OpenAI-compatible base, and
//! its own API beside it: `generateContent`, for chats and images, Gemini
//! Live, Omni videos, speech, transcriptions, embeddings and decisions.

use respan_gateway_conversation::{Content, Input, Output, Role};
use respan_gateway_conversation_http::Schema;
use respan_gateway_core::{Fault, Filter};
use respan_gateway_decision_http::GeminiDecisions;
use serde_json::Value;

use respan_gateway_conversation_http::gemini::{GeminiGenerate, needs_signatures};
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_media_http::gemini::{
    GeminiEmbeddings, GeminiImages, GeminiOmni, GeminiSpeech, GeminiTranscriptions,
};
use respan_gateway_realtime_ws::{GeminiLive, GeminiLiveInteractions};

use respan_gateway_vendor_kit::{
    Ask, Body, BoxFuture, Capability, Dialect, Dialected, Model, Models, Vendor, VendorProvider,
    built_wrong, http, json as body_json, models,
};

/// Its own API: `generateContent`, Omni videos, speech, transcriptions,
/// embeddings and decisions.
const API: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Where Live is: its origin, as Live's path is whole.
const LIVE: &str = "https://generativelanguage.googleapis.com";

/// Its OpenAI-compatible API, beside its own.
const OPENAI_API: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

/// Google's Gemini API: its own, and an OpenAI-compatible one beside it.
/// Its own `generateContent` comes first, so a client of another format is
/// translated to it, which says what Chat Completions cannot, such as
/// reasoning; a client of Chat Completions is sent to its
/// OpenAI-compatible endpoint as it is.
pub const VENDOR: Vendor = Vendor {
    id: "gemini",
    key_env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    formats: &[
        (&GeminiGenerate, Some(API)),
        (&Dialected::new(OpenAiChat, Gemini), Some(OPENAI_API)),
        (&GeminiLive, Some(LIVE)),
        (&GeminiLiveInteractions, Some(API)),
        (&GeminiImages, Some(API)),
        (&GeminiOmni, Some(API)),
        (&GeminiDecisions, Some(API)),
        (&GeminiEmbeddings, Some(API)),
        (&GeminiSpeech, Some(API)),
        (&GeminiTranscriptions, Some(API)),
    ],
    models: list_models,
    format_for: Some(format_for),
};

/// Whether `model` runs exclusively on the Live Interactions API
/// (`gemini-live-duplex-*`).
pub fn is_live_interactions_only(model: &str) -> bool {
    model.starts_with("gemini-live-duplex-")
}

/// Whether `model` accepts Live Interactions sessions (`gemini-live-duplex-*`
/// and `gemini-live-1`).
pub fn supports_live_interactions(model: &str) -> bool {
    is_live_interactions_only(model) || model == "gemini-live-1"
}

fn format_for(ask: &Ask, model: &Model) -> Option<&'static str> {
    if ask.kind != "realtime" {
        return None;
    }
    if is_live_interactions_only(&model.id)
        || (ask.format == GeminiLiveInteractions::NAME && supports_live_interactions(&model.id))
    {
        Some(GeminiLiveInteractions::NAME)
    } else {
        Some(GeminiLive::NAME)
    }
}

/// What a Gemini 3 model accepts as the signature of a function call made
/// elsewhere, as Google documents it.
pub use respan_gateway_conversation_http::gemini::SIGNATURE_PLACEHOLDER;

/// Gemini's Chat Completions: a Gemini 3 model refuses a function call in
/// the history without its thought signature, which Chat Completions
/// carries in the call's `extra_content`; and a reply's `extra_content` is
/// Gemini's alone. Its own format signs its calls itself.
#[derive(Debug, Clone, Copy)]
pub struct Gemini;

impl Dialect for Gemini {
    type Input = Input;
    type Output = Output;

    fn inputs(&self) -> Option<Box<dyn Filter<Input>>> {
        Some(Box::new(signed))
    }
}

/// `input` with, if its model needs them signed, the first call of each
/// assistant message without a signature signed with the placeholder, as
/// Gemini returns one only on the first of a turn's parallel calls. Chat
/// Completions writes each signature in its `extra_content`.
fn signed(input: &mut Input) -> Result<(), Fault> {
    if !needs_signatures(input.model.as_deref()) {
        return Ok(());
    }
    for message in input
        .messages
        .iter_mut()
        .filter(|m| m.role == Role::Assistant)
    {
        let content = &mut message.content;
        let first = content
            .iter()
            .position(|c| matches!(c, Content::ToolCall { .. }));
        let Some(at) = first else { continue };
        if !matches!(content.get(at + 1), Some(Content::Signature(_))) {
            content.insert(at + 1, Content::Signature(SIGNATURE_PLACEHOLDER.into()));
        }
    }
    Ok(())
}

/// Its models, as its own API lists them (`{"models": [{"name", ..}]}`),
/// each id without the `models/` it puts before it; as OpenAI lists them for
/// a provider of its OpenAI-compatible formats alone.
fn list_models(p: &VendorProvider) -> BoxFuture<'_, Models> {
    Box::pin(async move {
        // Its own API's base and key, as either format of it takes them.
        let own = match p.client_of(GeminiGenerate::NAME)? {
            Some(own) => Some(own),
            None => p.client_of(GeminiOmni::NAME)?,
        };
        let Some(own) = own else {
            return models::openai(p).await;
        };
        let call = http::Request::get("/models?pageSize=1000").body(Body::default());
        let (answer, _) = own.send(call.map_err(built_wrong)?).await?;
        let answer = body_json(answer).await?;
        let models = answer["models"].as_array().into_iter().flatten();
        let model = |m: &Value| {
            let name = m["name"].as_str()?;
            let mut model = Model::new(name.strip_prefix("models/").unwrap_or(name));
            model.display_name = m["displayName"].as_str().map(str::to_owned);
            model.description = m["description"].as_str().map(str::to_owned);
            model.context_window = m["inputTokenLimit"].as_u64();
            model.max_output_tokens = m["outputTokenLimit"].as_u64();
            // Its list says only whether one thinks; every model that
            // generates content calls tools.
            let methods = m["supportedGenerationMethods"].as_array();
            if methods.is_some_and(|ms| ms.iter().any(|m| m == "generateContent")) {
                model.can(Capability::Tools);
            }
            if m["thinking"] == true {
                model.can(Capability::Reasoning);
            }
            Some(model)
        };
        Ok(models.filter_map(model).collect())
    })
}
