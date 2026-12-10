//! ElevenLabs' speech recognition, `POST /speech-to-text`: a format of the
//! [`transcription`](respan_gateway_media::transcription) kind,
//! [`ElevenLabsTranscriptions`].

use super::{KEY, refusal};
use crate::edge::{bind_provider_with, sends};
use crate::multipart::{self, Writer};
use crate::openai::OpenAiTranscriptions;
use crate::options::{Setting, pass};
use respan_gateway_conversation::MediaSource;
use respan_gateway_conversation_http::fields::{invalid, merge_missing, rest_of, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::HeaderValue;
use respan_gateway_http::http::header::CONTENT_TYPE;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::{Connect, Encoder, KeyIn, ProviderIo, Upstream, Whole, native::Json};
use respan_gateway_media::transcription::{Input, Output, Segment, Task, Transcript, Word};
use serde_json::{Map, Value};

const NAME: &str = "elevenlabs-transcriptions";

type Key = crate::Own<ElevenLabsTranscriptions>;

/// What `provider.options.<vendor>` lets through.
const OPTIONS: [Setting; 4] = [
    ("diarize", &[]),
    ("num_speakers", &[]),
    ("tag_audio_events", &[]),
    ("timestamps_granularity", &[]),
];

/// ElevenLabs' speech recognition (`scribe_v2`): a `POST` to
/// `/speech-to-text` of a form. The key goes in `xi-api-key`.
///
/// The form is the model, as `model_id`, the audio, its bytes as the `file`
/// or its URL as the `source_url`, for ElevenLabs to fetch, the language,
/// as `language_code`, the temperature, and the input's native fields, such
/// as `diarize`. A translation and a prompt are refused, 400, before the
/// call.
///
/// An answer's text is its `text`, its language its `language_code`, its
/// length its `audio_duration_secs`, which is also the seconds billed,
/// [`Output::Seconds`]. Each of its `words` that is a word is a [`Word`],
/// what else it says of it, such as its `speaker_id`, native; where words
/// name their speakers, each run of one speaker's is a segment. An answer
/// of many transcripts, as `use_multi_channel` asks, is not read.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`diarize`, `num_speakers`, `tag_audio_events`,
/// `timestamps_granularity`), which join the form; another key, or one a
/// field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ElevenLabsTranscriptions;

impl ElevenLabsTranscriptions {
    /// The format's name, `elevenlabs-transcriptions`.
    pub const NAME: &'static str = NAME;
}

/// The key in `xi-api-key`, over HTTP, beside its base URL.
impl Upstream for ElevenLabsTranscriptions {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        KEY
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for ElevenLabsTranscriptions {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| post(head, input, vendor.as_deref());
        Ok(bind_provider_with(io, NAME, refusal, call, |_, _| {
            Some(Box::new(Whole::new(read_response)))
        }))
    }
}

/// The call of `input`: a form of its fields and its audio.
fn post(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    if input.task == Task::Translate {
        return Err(Fault::bad_request("ElevenLabs does not translate audio"));
    }
    if input.prompt.is_some() {
        return Err(invalid("prompt", "is not taken by ElevenLabs"));
    }
    let mut v = Map::new();
    set(&mut v, "model_id", input.model.clone());
    set(&mut v, "language_code", input.language.clone());
    set(&mut v, "temperature", input.temperature);
    if let MediaSource::Url(url) = &input.audio.source {
        v.insert("source_url".into(), url.clone().into());
    }
    let who = "ElevenLabs transcription";
    pass::<OpenAiTranscriptions>(&input.native, vendor, who, &OPTIONS, &mut v)?;
    merge_missing(&mut v, input.native.fields::<Key>());
    let mut form = Writer::with_boundary(multipart::random_boundary());
    respan_gateway_http::path::set_path(head, "/speech-to-text")?;
    let content_type = HeaderValue::from_str(&form.content_type())
        .map_err(|e| Fault::internal("a content type is no header").with_source(e))?;
    head.headers.insert(CONTENT_TYPE, content_type);
    for (name, value) in &v {
        match value {
            Value::Null => {}
            Value::String(text) => form.text(name, text),
            value => form.text(name, &value.to_string()),
        }
    }
    if let MediaSource::Bytes(audio) = &input.audio.source {
        let name = input.audio.name.as_deref().unwrap_or("audio");
        form.file("file", name, &input.audio.mime_type, audio);
    }
    Ok(sends(form.finish()))
}

/// The events of an answer: its transcript, then the seconds billed.
fn read_response(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let v = serde_json::from_slice::<Value>(&raw)
        .map_err(|_| Fault::upstream(format!("the provider's {NAME} response is not JSON")))?;
    let text = v["text"].as_str();
    let text = text.ok_or_else(|| Fault::upstream("ElevenLabs' answer holds no transcript"))?;
    let mut transcript = Transcript::new(text);
    transcript.language = v["language_code"].as_str().map(str::to_owned);
    transcript.duration = v["audio_duration_secs"].as_f64();
    for w in v["words"].as_array().into_iter().flatten() {
        let said = w["text"].as_str().unwrap_or_default();
        let start = w["start"].as_f64().unwrap_or(0.0);
        let end = w["end"].as_f64().unwrap_or(start);
        if let Some(speaker) = w["speaker_id"].as_str() {
            match transcript.segments.last_mut() {
                Some(segment) if segment.speaker.as_deref() == Some(speaker) => {
                    segment.text.push_str(said);
                    segment.end = end;
                }
                _ => {
                    let mut segment = Segment::new(start, end, said);
                    segment.speaker = Some(speaker.to_owned());
                    transcript.segments.push(segment);
                }
            }
        }
        if w["type"] == "word" {
            let mut word = Word::new(said, start, end);
            word.native = Native::json::<Key>(rest_of(w, &["text", "start", "end"]));
            transcript.words.push(word);
        }
    }
    let typed = ["text", "language_code", "audio_duration_secs", "words"];
    transcript.native = Native::json::<Key>(rest_of(&v, &typed));
    let billed = transcript.duration;
    out.push(Output::Transcript(transcript));
    out.extend(billed.map(Output::Seconds));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_conversation::Media;
    use respan_gateway_core::FaultKind;
    use respan_gateway_http::http;
    use serde_json::json;

    fn heard(source: MediaSource) -> Input {
        let mut input = Input::new(Media::new("audio/wav", source));
        input.model = Some("scribe_v2".into());
        input
    }

    fn sent(input: &Input, vendor: Option<&str>) -> Result<String, Fault> {
        let mut head = http::Request::new(()).into_parts().0;
        let mut out = Vec::new();
        post(&mut head, input, vendor)?.encode(input, &mut out)?;
        assert_eq!(head.uri, "/speech-to-text");
        Ok(String::from_utf8_lossy(&out.concat()).into_owned())
    }

    fn field(form: &str, name: &str) -> Option<String> {
        let named = format!("name=\"{name}\"");
        let part = form.split("\r\n--").find(|part| part.contains(&named))?;
        Some(part.split_once("\r\n\r\n")?.1.to_owned())
    }

    #[test]
    fn a_call_is_a_form_of_the_model_the_language_and_the_file() {
        let mut input = heard(MediaSource::Bytes(Bytes::from_static(b"RIFF")));
        input.language = Some("fr".into());
        input.native = ElevenLabsTranscriptions::with_fields(&Native::default(), |f| {
            f.insert("diarize".into(), true.into());
        });
        let form = sent(&input, None).expect("a call");
        assert_eq!(field(&form, "model_id").as_deref(), Some("scribe_v2"));
        assert_eq!(field(&form, "language_code").as_deref(), Some("fr"));
        assert_eq!(field(&form, "diarize").as_deref(), Some("true"));
        assert_eq!(field(&form, "file").as_deref(), Some("RIFF"));
        assert!(field(&form, "source_url").is_none());
    }

    #[test]
    fn audio_at_a_url_is_named_for_elevenlabs_to_fetch() {
        let input = heard(MediaSource::Url("https://example.com/a.wav".into()));
        let form = sent(&input, None).expect("a call");
        let url = field(&form, "source_url");
        assert_eq!(url.as_deref(), Some("https://example.com/a.wav"));
        assert!(field(&form, "file").is_none());
    }

    #[test]
    fn what_elevenlabs_cannot_do_is_refused_before_the_call() {
        let mut input = heard(MediaSource::Bytes(Bytes::from_static(b"RIFF")));
        input.task = Task::Translate;
        assert!(
            sent(&input, None)
                .expect_err("refused")
                .is(FaultKind::Client)
        );
        input.task = Task::default();
        input.prompt = Some("names".into());
        assert!(
            sent(&input, None)
                .expect_err("refused")
                .is(FaultKind::Client)
        );
    }

    #[test]
    fn an_answer_is_its_text_its_words_its_speakers_runs_and_its_seconds() {
        let word = |text: &str, kind: &str, start: f64, end: f64, speaker: &str| {
            json!({"text": text, "type": kind, "start": start, "end": end,
                "speaker_id": speaker, "logprob": 0.0})
        };
        let v = json!({"language_code": "en", "language_probability": 0.98,
            "text": "Hi there. Hello.", "audio_duration_secs": 2.5,
            "words": [word("Hi", "word", 0.0, 0.3, "speaker_0"),
                word(" ", "spacing", 0.3, 0.4, "speaker_0"),
                word("there.", "word", 0.4, 0.9, "speaker_0"),
                word("Hello.", "word", 1.5, 2.0, "speaker_1")]});
        let mut out = Vec::new();
        read_response(Bytes::from(v.to_string()), &mut out).expect("an answer");
        let [Output::Transcript(transcript), Output::Seconds(seconds)] = &out[..] else {
            panic!("a transcript and its seconds");
        };
        assert_eq!(*seconds, 2.5);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        let words: Vec<&str> = transcript.words.iter().map(|w| w.word.as_str()).collect();
        assert_eq!(words, ["Hi", "there.", "Hello."]);
        let native = ElevenLabsTranscriptions::fields(&transcript.words[0].native);
        assert_eq!(native["speaker_id"], "speaker_0");
        let runs: Vec<_> = transcript.segments.iter().collect();
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].text.as_str(), runs[0].end), ("Hi there.", 0.9));
        assert_eq!(runs[1].speaker.as_deref(), Some("speaker_1"));
        let native = ElevenLabsTranscriptions::fields(&transcript.native);
        assert_eq!(native["language_probability"], 0.98);
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_form_and_a_mapped_one_is_refused() {
        let with = |settings: Value| {
            let mut input = heard(MediaSource::Bytes(Bytes::from_static(b"RIFF")));
            input.native = OpenAiTranscriptions::with_fields(&Native::default(), |f| {
                let provider = json!({ "options": { "elevenlabs": settings } });
                f.insert("provider".into(), provider);
            });
            input
        };
        let form = sent(&with(json!({ "diarize": true })), Some("elevenlabs")).expect("a call");
        assert_eq!(field(&form, "diarize").as_deref(), Some("true"));
        for key in ["model_id", "webhook"] {
            let fault = sent(&with(json!({ key: 1 })), Some("elevenlabs")).expect_err("refused");
            let param = format!("provider.options.elevenlabs.{key}");
            assert!(fault.message().contains(&param));
        }
    }
}
