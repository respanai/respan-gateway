//! CoreWeave Serverless Inference serves Chat Completions and lists models
//! through its OpenAI-compatible API.

use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_vendor_kit::Vendor;

/// CoreWeave Serverless Inference.
pub const VENDOR: Vendor = Vendor {
    id: "coreweave",
    key_env: &["COREWEAVE_INFERENCE_API_KEY"],
    formats: &[(&OpenAiChat, Some("https://api.inference.wandb.ai/v1"))],
    ..Vendor::DEFAULT
};
