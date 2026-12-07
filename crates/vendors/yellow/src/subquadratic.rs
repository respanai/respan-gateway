//! Subquadratic: Chat Completions and Responses, as OpenAI serves them, and
//! decisions in System One's contract, at `/systemone`.

use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_conversation_http::responses::OpenAiResponses;
use respan_gateway_decision_http::Decisions;

use respan_gateway_vendor_kit::decisions::SystemOne;
use respan_gateway_vendor_kit::{Dialected, Vendor};

/// Where its API is.
const BASE_URL: &str = "https://api.subq.ai/v1";

/// Subquadratic. Its Savant models chat; its Snap models answer decisions
/// only.
pub const VENDOR: Vendor = Vendor {
    id: "subquadratic",
    key_env: &["SUBQUADRATIC_API_KEY"],
    formats: &[
        (&OpenAiChat, Some(BASE_URL)),
        (&OpenAiResponses, Some(BASE_URL)),
        (&Dialected::new(Decisions, SystemOne), Some(BASE_URL)),
    ],
    ..Vendor::DEFAULT
};
