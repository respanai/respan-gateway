//! OpenRouter: Chat Completions, Responses and Messages, for many vendors'
//! models, and images, embeddings, transcriptions, speech, videos and
//! decisions.

use respan_gateway_conversation::{Input, Output, Usage};
use respan_gateway_conversation_http::Schema;
use respan_gateway_conversation_http::anthropic::AnthropicMessages;
use respan_gateway_conversation_http::fields::media_url;
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_conversation_http::responses::OpenAiResponses;
use respan_gateway_core::{Fault, Filter};
use respan_gateway_decision_http::Decisions;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::Request;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::http::response::Parts as ResponseHead;
use respan_gateway_http::path::set_path;
use respan_gateway_media::{embedding, image, speech, transcription};
use respan_gateway_media_http::openai::{
    OpenAiEmbeddings, OpenAiImages, OpenAiSpeech, OpenAiTranscriptions,
};
use respan_gateway_media_http::{Natives, openrouter::OpenRouterVideos};
use serde_json::{Value, json};

use respan_gateway_vendor_kit::{Dialect, Dialected, Rewrite, Vendor};

/// Where its API is.
const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Where its Messages API is: the format adds the `/v1`.
const MESSAGES_URL: &str = "https://openrouter.ai/api";

/// The request field that is OpenRouter's own, not the gateway's: its
/// routing among the providers of a model.
const OWN_FIELDS: &[&str] = &["provider"];

/// Where its decisions are, in alpha: System One's contract, at
/// `/api/alpha/decisions`.
const DECISIONS_URL: &str = "https://openrouter.ai/api/alpha";

/// OpenRouter. Its models' names are `<vendor>/<model>`: a configured
/// provider named `<vendor>` takes the name first. A chat goes in its
/// client's format, Chat Completions for a client of another.
pub const VENDOR: Vendor = Vendor {
    id: "openrouter",
    key_env: &["OPENROUTER_API_KEY"],
    formats: &[
        (&Dialected::new(OpenAiChat, OpenRouter), Some(BASE_URL)),
        (&OpenAiResponses, Some(BASE_URL)),
        (&AnthropicMessages, Some(MESSAGES_URL)),
        (
            &Dialected::new(OpenAiImages, OpenRouterImages),
            Some(BASE_URL),
        ),
        (
            &Dialected::new(OpenAiEmbeddings, OpenRouterEmbeddings),
            Some(BASE_URL),
        ),
        (
            &Dialected::new(OpenAiTranscriptions, OpenRouterTranscriptions),
            Some(BASE_URL),
        ),
        (
            &Dialected::new(OpenAiSpeech, OpenRouterSpeech),
            Some(BASE_URL),
        ),
        (&OpenRouterVideos, Some(BASE_URL)),
        (&Decisions, Some(DECISIONS_URL)),
    ],
    ..Vendor::DEFAULT
};

/// OpenRouter's embeddings, which take its `provider`.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouterEmbeddings;

impl Dialect for OpenRouterEmbeddings {
    type Input = embedding::Input;
    type Output = embedding::Output;

    fn own_fields(&self) -> &'static [&'static str] {
        OWN_FIELDS
    }
}

/// OpenRouter's Chat Completions: a thinking budget, such as Anthropic's
/// clients send, is its `reasoning.max_tokens`.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouter;

impl Dialect for OpenRouter {
    type Input = Input;
    type Output = Output;

    fn inputs(&self) -> Option<Box<dyn Filter<Input>>> {
        Some(Box::new(reasoning_limit))
    }
}

/// `input` with a thinking budget as its `reasoning.max_tokens`.
fn reasoning_limit(input: &mut Input) -> Result<(), Fault> {
    let Some(budget) = input
        .options
        .reasoning
        .as_ref()
        .and_then(|r| r.budget_tokens)
    else {
        return Ok(());
    };
    let withheld = input.options.reasoning.take().and_then(|r| r.summary) == Some(false);
    let mut reasoning = json!({ "max_tokens": budget });
    if withheld {
        reasoning["exclude"] = true.into();
    }
    input.native = OpenAiChat::with_fields(&input.native, |fields| {
        fields.entry("reasoning").or_insert(reasoning);
    });
    Ok(())
}

/// OpenRouter's images, as they depart from OpenAI's: generations and edits
/// both at `/images`, an edit's images as JSON `input_references`, each a
/// URL or a data URL of its bytes, and its usage counted in Chat
/// Completions' `prompt_tokens` and `completion_tokens`. It takes no mask,
/// which is dropped.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouterImages;

impl Dialect for OpenRouterImages {
    type Input = image::Input;
    type Output = image::Output;

    fn own_fields(&self) -> &'static [&'static str] {
        OWN_FIELDS
    }

    fn inputs(&self) -> Option<Box<dyn Filter<image::Input>>> {
        Some(Box::new(referenced))
    }

    fn outputs(&self) -> Option<Box<dyn Filter<image::Output>>> {
        Some(Box::new(Counted))
    }

    fn request(&self, head: &mut RequestHead) -> Result<Option<Rewrite>, Fault> {
        set_path(head, "/images")?;
        Ok(None)
    }
}

/// `input` with its images in `input_references`, and no mask.
fn referenced(input: &mut image::Input) -> Result<(), Fault> {
    input.native = OpenAiImages::with_fields(&input.native, |fields| {
        // WARN: OpenRouter takes no mask; it is dropped.
        fields.shift_remove("mask");
        if !input.images.is_empty() {
            let references = input
                .images
                .drain(..)
                .map(|m| json!({ "type": "image_url", "image_url": { "url": media_url(&m) } }));
            fields.insert(
                "input_references".into(),
                references.collect::<Vec<Value>>().into(),
            );
        }
    });
    Ok(())
}

/// Its usage's token counts as a [`Usage`], its other fields left native.
struct Counted;

impl Filter<image::Output> for Counted {
    fn edit(&mut self, value: image::Output, out: &mut Vec<image::Output>) -> Result<(), Fault> {
        let image::Output::Native(native) = &value else {
            out.push(value);
            return Ok(());
        };
        let usage = OpenAiImages::fields(native).get("usage");
        let Some(mut usage) = usage.and_then(Value::as_object).cloned() else {
            out.push(value);
            return Ok(());
        };
        let mut count = |key| usage.shift_remove(key).and_then(|n| n.as_u64());
        let (input, output) = (count("prompt_tokens"), count("completion_tokens"));
        if input.is_none() && output.is_none() {
            out.push(value);
            return Ok(());
        }
        usage.shift_remove("total_tokens");
        out.push(image::Output::Usage(Usage::new(
            input.unwrap_or(0),
            output.unwrap_or(0),
        )));
        let native =
            OpenAiImages::with_fields(native, |f| _ = f.insert("usage".into(), usage.into()));
        out.push(image::Output::Native(native));
        Ok(())
    }
}

/// OpenRouter's transcriptions, as they depart from OpenAI's: a model
/// billed by the second answers its usage's `seconds` with no `type`,
/// which is read as OpenAI's `duration`.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouterTranscriptions;

impl Dialect for OpenRouterTranscriptions {
    type Input = transcription::Input;
    type Output = transcription::Output;

    fn own_fields(&self) -> &'static [&'static str] {
        OWN_FIELDS
    }

    fn response(&self, _: &Request<Bytes>, head: &mut ResponseHead) -> Option<Rewrite> {
        crate::json_answer(head).then(|| Box::new(timed) as Rewrite)
    }
}

/// An answer with its usage of `seconds` typed a `duration`; any other as
/// it came.
fn timed(raw: Bytes) -> Result<Bytes, Fault> {
    let Ok(mut answer) = serde_json::from_slice::<Value>(&raw) else {
        return Ok(raw);
    };
    match answer["usage"].as_object_mut() {
        Some(usage) if usage.contains_key("seconds") && !usage.contains_key("type") => {
            usage.insert("type".into(), "duration".into());
        }
        _ => return Ok(raw),
    }
    let unwritten = |e| Fault::internal("an answer is no JSON").with_source(e);
    serde_json::to_vec(&answer)
        .map(Bytes::from)
        .map_err(unwritten)
}

/// OpenRouter's speech, as it departs from OpenAI's: asked for no
/// `response_format` it answers `pcm`, so it is asked for `mp3`, which
/// OpenAI answers then. A model that speaks `pcm` alone, as Gemini's and
/// HeyGen's do, refuses that itself, and is to be asked for `pcm`. Its
/// `pcm` is 16-bit as OpenAI's, at 24 kHz or, from some models, such as
/// Fish Audio's and HeyGen's, 44.1 kHz.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouterSpeech;

impl Dialect for OpenRouterSpeech {
    type Input = speech::Input;
    type Output = speech::Output;

    fn own_fields(&self) -> &'static [&'static str] {
        OWN_FIELDS
    }

    fn inputs(&self) -> Option<Box<dyn Filter<speech::Input>>> {
        Some(Box::new(in_mp3))
    }
}

/// `input` asking for `mp3`, unless it asks for a format.
fn in_mp3(input: &mut speech::Input) -> Result<(), Fault> {
    input.audio_format.get_or_insert_with(|| "mp3".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_conversation::{Media, MediaSource};
    use respan_gateway_core::Native;
    use serde_json::from_value;

    #[test]
    fn an_edits_images_are_its_input_references() {
        let mut input = image::Input::new("a hat on it");
        input.images = vec![Media::new(
            "image/png",
            MediaSource::Url("https://a.example/cat.png".into()),
        )];
        let mask = json!({ "mask": { "image_url": "https://a.example/mask.png" } });
        input.native =
            OpenAiImages::with_fields(&input.native, |f| *f = from_value(mask).expect("an object"));
        referenced(&mut input).expect("taken");
        assert!(input.images.is_empty());
        let fields = OpenAiImages::fields(&input.native);
        assert_eq!(
            fields["input_references"],
            json!([{ "type": "image_url", "image_url": { "url": "https://a.example/cat.png" } }])
        );
        assert!(!fields.contains_key("mask"), "a mask is dropped");
    }

    #[test]
    fn its_usage_counts_are_a_usage() {
        let usage =
            json!({ "usage": { "prompt_tokens": 6, "completion_tokens": 1290, "cost": 0.04 } });
        let mut out = Vec::new();
        let native = OpenAiImages::with_fields(&Native::default(), |f| {
            *f = from_value(usage).expect("an object")
        });
        Counted
            .edit(image::Output::Native(native), &mut out)
            .expect("counted");
        assert!(matches!(&out[0], image::Output::Usage(u) if *u == Usage::new(6, 1290)));
        assert!(
            matches!(&out[1], image::Output::Native(n) if Value::Object(OpenAiImages::fields(n).clone()) == json!({ "usage": { "cost": 0.04 } }))
        );
    }

    #[test]
    fn it_speaks_chat_first_and_responses_and_messages_beside_it() {
        let names: Vec<_> = VENDOR.formats.iter().map(|(f, _)| f.name()).collect();
        assert_eq!(
            names[..3],
            [
                OpenAiChat::NAME,
                OpenAiResponses::NAME,
                AnthropicMessages::NAME
            ]
        );
        // Messages' base leaves out the `/v1` its format adds; decisions
        // are in alpha.
        assert!(VENDOR.formats.iter().all(|(f, base)| *base
            == Some(match f.name() {
                AnthropicMessages::NAME => MESSAGES_URL,
                "decisions" => DECISIONS_URL,
                _ => BASE_URL,
            })));
    }

    #[test]
    fn its_responses_usage_reads_with_its_own_fields_beside() {
        use respan_gateway_conversation::Output;
        let body = json!({
            "id": "gen-1", "object": "response", "created_at": 1, "status": "completed",
            "model": "openai/gpt-5.5-codex",
            "output": [{ "id": "msg_1", "type": "message", "status": "completed", "role": "assistant",
                "content": [{ "type": "output_text", "text": "hi", "annotations": [] }] }],
            "usage": { "input_tokens": 5, "output_tokens": 2, "total_tokens": 7,
                "input_tokens_details": { "cached_tokens": 1 },
                "output_tokens_details": { "reasoning_tokens": 0 },
                "cost": 0.0001, "is_byok": false },
        });
        let mut out = Vec::new();
        OpenAiResponses.decode_body(&body, &mut out).expect("read");
        let usage = out.iter().find_map(|o| match o {
            Output::Usage(u) => Some(*u),
            _ => None,
        });
        assert_eq!(
            usage.map(|u| (u.input_tokens, u.output_tokens)),
            Some((5, 2))
        );
    }

    #[test]
    fn a_thinking_budget_is_its_reasoning_limit() {
        use respan_gateway_conversation_http::anthropic::AnthropicMessages;
        let mut messages = AnthropicMessages
            .decode_json(&json!({
                "max_tokens": 9000,
                "messages": [{ "role": "user", "content": "hi" }],
                "thinking": { "type": "enabled", "budget_tokens": 2048 },
                "context_management": { "edits": [] },
            }))
            .expect("read");
        reasoning_limit(&mut messages).expect("taken");
        assert!(messages.options.reasoning.is_none());
        let sent = OpenAiChat.encode_request(&messages).expect("written");
        assert_eq!(sent["reasoning"], json!({ "max_tokens": 2048 }));
        assert!(sent.get("reasoning_effort").is_none());
        // Without a budget the input is as it came.
        let plain = AnthropicMessages
            .decode_json(&json!({
                "max_tokens": 9,
                "messages": [{ "role": "user", "content": "hi" }],
            }))
            .expect("read");
        let mut taken = plain.clone();
        reasoning_limit(&mut taken).expect("taken");
        assert_eq!(taken, plain);
    }

    #[test]
    fn its_images_are_at_images() {
        let call = respan_gateway_vendor_kit::http::Request::post("/images/generations")
            .body(())
            .expect("a call");
        let mut head = call.into_parts().0;
        OpenRouterImages.request(&mut head).expect("a path");
        assert_eq!(head.uri.path(), "/images");
    }

    #[test]
    fn its_seconds_of_audio_are_a_duration() {
        let timed = |v: Value| -> Value {
            let raw = Bytes::from(v.to_string());
            serde_json::from_slice(&timed(raw).expect("read")).expect("JSON")
        };
        assert_eq!(
            timed(json!({ "text": "hi", "usage": { "seconds": 2, "cost": 0.0002 } }))["usage"],
            json!({ "seconds": 2, "cost": 0.0002, "type": "duration" })
        );
        let tokens = json!({ "text": "hi", "usage": { "input_tokens": 19, "output_tokens": 10 } });
        assert_eq!(timed(tokens.clone()), tokens);
    }

    #[test]
    fn speech_of_no_format_is_asked_in_mp3() {
        let mut input = speech::Input::new("hi");
        in_mp3(&mut input).expect("taken");
        assert_eq!(input.audio_format.as_deref(), Some("mp3"));
        input.audio_format = Some("pcm".into());
        in_mp3(&mut input).expect("taken");
        assert_eq!(input.audio_format.as_deref(), Some("pcm"));
    }
}
