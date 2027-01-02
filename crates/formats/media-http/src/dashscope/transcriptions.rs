//! DashScope's speech recognition through `multimodal-generation`: a format
//! of the [`transcription`](respan_gateway_media::transcription) kind,
//! [`DashScopeTranscriptions`].

use super::{post_json, said_error, says_error};
use crate::edge::{bind_provider, sends};
use crate::openai::OpenAiTranscriptions;
use crate::options::{Setting, pass};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use respan_gateway_conversation::{MediaSource, Usage};
use respan_gateway_conversation_http::fields::{invalid, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::{Connect, Decoder, Encoder, ProviderIo, Upstream, Whole, native::Json};
use respan_gateway_media::transcription::{Input, Output, Task, Transcript};
use serde_json::{Map, Value, json};

const NAME: &str = "dashscope-transcriptions";

type Key = crate::Own<DashScopeTranscriptions>;
const GENERATION: &str = "/services/aigc/multimodal-generation/generation";

/// What `provider.options.qwen` lets through, into the `parameters`.
const OPTIONS: [Setting; 1] = [("asr_options", &[])];

/// Audio MIME types and the format DashScope names each by.
const FORMATS: &[(&str, &str)] = &[
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/ogg", "ogg"),
    ("audio/opus", "opus"),
    ("audio/flac", "flac"),
    ("audio/webm", "webm"),
    ("audio/aac", "aac"),
    ("audio/amr", "amr"),
];

/// DashScope's speech recognition, as Model Studio serves its recognition
/// models of a whole file (`qwen-audio-3.1-asr-flash`, `qwen3-asr-flash`,
/// `fun-asr-flash-*`): a `POST` of JSON to
/// `/services/aigc/multimodal-generation/generation`, a user message of the
/// audio, as a data URI of its bytes or its URL, for DashScope to fetch.
///
/// The audio's `format`, from its type, the language (as both
/// `language_hints` and `asr_options.language`) and the input's native
/// fields, such as `asr_options.enable_itn`, are its `parameters`. A translation, a prompt and a temperature are refused, 400,
/// before the call.
///
/// `qwen-audio-4-asr` takes the audio as an `input_audio` part and answers its
/// text at the top of its body, not in an `output`.
///
/// An answer's text is its `output.text`, or its first choice's text, a
/// [`Transcript`] of the seconds its usage counts. Its usage is the seconds
/// billed, [`Output::Seconds`], and its tokens, if any, [`Output::Usage`].
///
/// A client of OpenAI's endpoint may send the `provider.options.qwen`
/// settings of this vendor (`asr_options`, joined field by field to the `language`), which join the body; another key, or one
/// a field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DashScopeTranscriptions;

impl DashScopeTranscriptions {
    /// The format's name, `dashscope-transcriptions`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for DashScopeTranscriptions {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for DashScopeTranscriptions {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| post(head, input, vendor.as_deref());
        Ok(bind_provider(io, NAME, call, |_, _| Some(read_response())))
    }
}

/// The call of `input`: a user message of its audio.
fn post(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    if input.task == Task::Translate {
        return Err(Fault::bad_request("DashScope does not translate audio"));
    }
    if input.prompt.is_some() {
        return Err(invalid("prompt", "is not taken by DashScope"));
    }
    if input.temperature.is_some() {
        return Err(invalid("temperature", "is not taken by DashScope"));
    }
    let audio = &input.audio;
    let mime = audio.mime_type.split(';').next().unwrap_or_default().trim();
    let mime = mime.to_ascii_lowercase();
    let data = match &audio.source {
        MediaSource::Bytes(bytes) => format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
        MediaSource::Url(url) => url.clone(),
    };
    let named = audio.name.as_deref().and_then(|n| n.rsplit_once('.'));
    let format = FORMATS
        .iter()
        .find(|(m, _)| *m == mime)
        .map(|(_, f)| (*f).to_owned())
        .or_else(|| named.map(|(_, ext)| ext.to_ascii_lowercase()))
        .ok_or_else(|| invalid("file", "is audio of a type DashScope does not name"))?;
    post_json(head, GENERATION)?;
    let mut parameters = Map::new();
    parameters.insert("format".into(), format.into());
    // Qwen3-ASR reads `asr_options.language`, the others `language_hints`;
    // each model ignores the other's field.
    if let Some(language) = &input.language {
        parameters.insert("language_hints".into(), json!([language]));
        parameters.insert("asr_options".into(), json!({ "language": language }));
    }
    let who = "DashScope transcription";
    pass::<OpenAiTranscriptions>(&input.native, vendor, who, &OPTIONS, &mut parameters)?;
    merge_missing(&mut parameters, input.native.fields::<Key>());
    let mut body = Map::new();
    set(&mut body, "model", input.model.clone());
    let content = match input.model.as_deref() {
        Some("qwen-audio-4-asr") => {
            json!({ "type": "input_audio", "input_audio": { "data": data } })
        }
        _ => json!({ "audio": data }),
    };
    let message = json!({ "role": "user", "content": [content] });
    body.insert("input".into(), json!({ "messages": [message] }));
    body.insert("parameters".into(), parameters.into());
    let body = serde_json::to_vec(&body)
        .map_err(|e| Fault::internal("a body could not be written").with_source(e))?;
    Ok(sends(Bytes::from(body)))
}

/// The decoder of DashScope's whole answer.
fn read_response() -> Box<dyn Decoder<Output>> {
    Box::new(Whole::new(|raw: Bytes, out: &mut Vec<Output>| {
        let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
        if says_error(&v) {
            return Err(said_error(raw, &v));
        }
        let output = &v["output"];
        let chosen = &output["choices"][0]["message"]["content"][0]["text"];
        let text = (output["text"].as_str())
            .or(chosen.as_str())
            .or(v["text"].as_str());
        let text = text.ok_or_else(|| Fault::upstream("DashScope's answer holds no transcript"))?;
        let usage = &v["usage"];
        let seconds = usage["duration"].as_f64().or(usage["seconds"].as_f64());
        let mut transcript = Transcript::new(text.trim());
        transcript.duration = seconds;
        out.push(Output::Transcript(transcript));
        let count = |key: &str| usage[key].as_u64().unwrap_or(0);
        let tokens = Usage::new(count("input_tokens"), count("output_tokens"));
        if !tokens.is_empty() {
            out.push(Output::Usage(tokens));
        }
        out.extend(seconds.map(Output::Seconds));
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_conversation::Media;
    use respan_gateway_http::http;

    fn read(v: Value) -> Vec<Output> {
        let mut out = Vec::new();
        let mut decoder = read_response();
        decoder
            .decode(Bytes::from(v.to_string()), &mut out)
            .expect("a body");
        decoder.end(Ok(()), &mut out).expect("an answer");
        out
    }

    #[test]
    fn a_language_is_sent_as_every_recognizer_reads_it() {
        let audio = Media::new("audio/wav", MediaSource::Bytes(Bytes::from_static(b"RIFF")));
        for model in ["qwen3-asr-flash", "qwen-audio-3.1-asr-flash"] {
            let mut input = Input::new(audio.clone());
            input.model = Some(model.into());
            input.language = Some("fr".into());
            let mut head = http::Request::new(()).into_parts().0;
            let mut body = Vec::new();
            let mut encoder = post(&mut head, &input, None).expect("a call");
            encoder.encode(&input, &mut body).expect("a body");
            let body: Value = serde_json::from_slice(&body[0]).expect("JSON");
            assert_eq!(body["parameters"]["asr_options"]["language"], "fr");
            assert_eq!(body["parameters"]["language_hints"], json!(["fr"]));
        }
    }

    #[test]
    fn qwen_audio_4_takes_an_input_audio_part() {
        let url = "https://example.com/a.wav";
        let mut input = Input::new(Media::new("audio/wav", MediaSource::Url(url.into())));
        input.model = Some("qwen-audio-4-asr".into());
        let mut head = http::Request::new(()).into_parts().0;
        let mut body = Vec::new();
        let mut encoder = post(&mut head, &input, None).expect("a call");
        encoder.encode(&input, &mut body).expect("a body");
        let body: Value = serde_json::from_slice(&body[0]).expect("JSON");
        assert_eq!(
            body["input"]["messages"][0]["content"],
            json!([{ "type": "input_audio", "input_audio": { "data": url } }])
        );
    }

    #[test]
    fn qwen_audio_4_answers_at_the_top_of_its_body() {
        let answer = json!({"sentence": {"text": "Hello. "}, "text": "Hello. ",
            "usage": {"duration": 3, "input_tokens": 0, "output_tokens": 0}});
        let mut transcript = Transcript::new("Hello.");
        transcript.duration = Some(3.0);
        assert_eq!(
            read(answer),
            [Output::Transcript(transcript), Output::Seconds(3.0)]
        );
    }

    #[test]
    fn an_answer_is_its_text_its_seconds_and_its_tokens() {
        let qwen_audio = json!({"output": {"output": {"text": "Hello. "}, "text": "Hello. "},
            "usage": {"duration": 3, "input_tokens": 32, "output_tokens": 5}});
        let qwen3 = json!({"output": {"choices": [{"message": {"content": [{"text": "Hello."}]}}]},
            "usage": {"seconds": 3, "input_tokens": 32, "output_tokens": 5}});
        for v in [qwen_audio, qwen3] {
            let mut transcript = Transcript::new("Hello.");
            transcript.duration = Some(3.0);
            assert_eq!(
                read(v),
                [
                    Output::Transcript(transcript),
                    Output::Usage(Usage::new(32, 5)),
                    Output::Seconds(3.0),
                ]
            );
        }
    }

    #[test]
    fn asr_options_of_this_vendor_join_the_parameters_but_not_over_the_language() {
        use crate::Natives;
        use crate::openai::OpenAiTranscriptions;
        use respan_gateway_core::Native;
        let audio = Media::new("audio/wav", MediaSource::Bytes(Bytes::from_static(b"RIFF")));
        let mut input = Input::new(audio);
        input.model = Some("qwen3-asr-flash".into());
        input.language = Some("fr".into());
        let provider = |options: Value| {
            OpenAiTranscriptions::with_fields(&Native::default(), |f| {
                let settings = json!({ "options": { "qwen": options } });
                f.insert("provider".into(), settings);
            })
        };
        let mut head = http::Request::new(()).into_parts().0;
        let sent = |input: &Input, head: &mut http::request::Parts| {
            let mut body = Vec::new();
            let mut encoder = post(head, input, Some("qwen"))?;
            encoder.encode(input, &mut body)?;
            Ok::<Value, Fault>(serde_json::from_slice(&body[0]).expect("JSON"))
        };
        input.native = provider(json!({ "asr_options": { "enable_itn": true } }));
        let body = sent(&input, &mut head).expect("a call");
        assert_eq!(
            body["parameters"]["asr_options"],
            json!({ "language": "fr", "enable_itn": true })
        );
        input.native = provider(json!({ "asr_options": { "language": "en" } }));
        let fault = sent(&input, &mut head).expect_err("refused");
        assert!(
            fault
                .message()
                .contains("provider.options.qwen.asr_options")
        );
        input.native = provider(json!({ "context": "x" }));
        let fault = sent(&input, &mut head).expect_err("refused");
        assert!(fault.message().contains("provider.options.qwen.context"));
    }
}
