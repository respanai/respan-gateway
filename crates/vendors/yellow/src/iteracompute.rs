//! IteraCompute: Chat Completions, Responses, Messages and images, as OpenAI
//! and Anthropic serve them.

use respan_gateway_conversation_http::anthropic::AnthropicMessages;
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_conversation_http::responses::OpenAiResponses;
use respan_gateway_media_http::openai::OpenAiImages;

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.iteracompute.com/v1";

/// Where its Anthropic-compatible Messages API is: the format adds the `/v1`.
const MESSAGES_URL: &str = "https://api.iteracompute.com";

/// IteraCompute.
pub const VENDOR: Vendor = Vendor {
    id: "iteracompute",
    key_env: &["ITERACOMPUTE_API_KEY"],
    formats: &[
        (&OpenAiChat, Some(BASE_URL)),
        (&OpenAiResponses, Some(BASE_URL)),
        (&AnthropicMessages, Some(MESSAGES_URL)),
        (&OpenAiImages, Some(BASE_URL)),
    ],
    ..Vendor::DEFAULT
};

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_conversation_http::Schema;

    #[test]
    fn it_speaks_openai_and_anthropic_formats_at_its_endpoints() {
        let names: Vec<_> = VENDOR.formats.iter().map(|(f, _)| f.name()).collect();
        assert_eq!(
            names,
            [
                OpenAiChat::NAME,
                OpenAiResponses::NAME,
                AnthropicMessages::NAME,
                "openai-images",
            ]
        );
        assert_eq!(VENDOR.formats[0].1, Some(BASE_URL));
        assert_eq!(VENDOR.formats[1].1, Some(BASE_URL));
        // Messages' base leaves out the `/v1` its format adds.
        assert_eq!(VENDOR.formats[2].1, Some(MESSAGES_URL));
        assert_eq!(VENDOR.formats[3].1, Some(BASE_URL));
    }
}
