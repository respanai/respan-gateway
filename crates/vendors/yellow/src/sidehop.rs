//! Sidehop: Chat Completions as OpenAI serves them, and Messages as
//! Anthropic does.

use respan_gateway_conversation_http::anthropic::AnthropicMessages;
use respan_gateway_conversation_http::openai::OpenAiChat;

use respan_gateway_vendor_kit::Vendor;

/// Where its API is.
const BASE_URL: &str = "https://api.sidehop.com/v1";
/// Where its Anthropic-compatible Messages API is: the format adds the `/v1`.
const MESSAGES_URL: &str = "https://api.sidehop.com";

/// Sidehop. A chat goes in its client's format, Chat Completions for a
/// client of another.
pub const VENDOR: Vendor = Vendor {
    id: "sidehop",
    key_env: &["SIDEHOP_API_KEY"],
    formats: &[
        (&OpenAiChat, Some(BASE_URL)),
        (&AnthropicMessages, Some(MESSAGES_URL)),
    ],
    ..Vendor::DEFAULT
};

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_conversation_http::Schema;

    #[test]
    fn it_speaks_chat_first_and_messages_beside_it() {
        let names: Vec<_> = VENDOR.formats.iter().map(|(f, _)| f.name()).collect();
        assert_eq!(names, [OpenAiChat::NAME, AnthropicMessages::NAME]);
        // Messages' base leaves out the `/v1` its format adds.
        assert_eq!(VENDOR.formats[1].1, Some(MESSAGES_URL));
    }
}
