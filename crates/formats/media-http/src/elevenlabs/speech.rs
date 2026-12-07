//! ElevenLabs' speech synthesis, `POST /text-to-speech/{voice_id}`: a format
//! of the [`speech`](respan_gateway_media::speech) kind,
//! [`ElevenLabsSpeech`].

use super::{KEY, refusal};
use crate::edge::{bind_provider_with, posts};
use crate::openai::OpenAiSpeech;
use crate::options::{Setting, pass};
use respan_gateway_conversation_http::fields::{invalid, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::escape;
use respan_gateway_http::{Connect, Decoder, Encoder, KeyIn, ProviderIo, Upstream, native::Json};
use respan_gateway_media::speech::{Input, Output};
use serde_json::{Map, Value};

const NAME: &str = "elevenlabs-speech";

type Key = crate::Own<ElevenLabsSpeech>;

/// The sample rates ElevenLabs writes PCM and WAV at.
const RATES: [u32; 7] = [8000, 16000, 22050, 24000, 32000, 44100, 48000];

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 9] = [
    ("stability", &["voice_settings"]),
    ("similarity_boost", &["voice_settings"]),
    ("style", &["voice_settings"]),
    ("use_speaker_boost", &["voice_settings"]),
    ("language_code", &[]),
    ("seed", &[]),
    ("previous_text", &[]),
    ("next_text", &[]),
    ("apply_text_normalization", &[]),
];

/// ElevenLabs' speech synthesis (`eleven_v3`, `eleven_flash_v2_5`): a `POST`
/// of JSON to `/text-to-speech/{voice_id}/stream`, the voice in the path and
/// the audio's format in the query, as `output_format`. The key goes in
/// `xi-api-key`.
///
/// The text and the model, as `model_id`, are its body, with the speed, as
/// `voice_settings.speed`, and the input's native fields: `voice_settings`
/// ones, such as `stability`, join theirs, the rest, such as `seed`, sit at
/// the top. A voice is needed, an id of ElevenLabs'. An audio format is
/// `mp3` (unless asked; 128 kbps at 44.1 kHz, or as a `sample_rate` of
/// 22050 or 24000 has it), `pcm` (at 24 kHz unless a `sample_rate` is
/// asked), `opus` (at 48 kHz) or `wav` (at 24 kHz unless a `sample_rate` is
/// asked; whole, at `/text-to-speech/{voice_id}`, as ElevenLabs streams
/// none), or one in ElevenLabs' own spelling, such as `mp3_44100_192` or
/// `ulaw_8000`, which goes as it is. Another format, a rate it has none at
/// and `instructions` are refused, 400, before the call.
///
/// The answer is the audio's bytes, [`Output::Audio`] chunks as they come.
/// A refusal's `detail` is the fault, its `status` the code.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`stability`, `similarity_boost`, `style` and
/// `use_speaker_boost` (in `voice_settings`), `language_code`, `seed`,
/// `previous_text`, `next_text` and `apply_text_normalization`), which join
/// the body; another key, or one a field the request already maps holds, is
/// refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ElevenLabsSpeech;

impl ElevenLabsSpeech {
    /// The format's name, `elevenlabs-speech`.
    pub const NAME: &'static str = NAME;
}

/// The key in `xi-api-key`, over HTTP, beside its base URL.
impl Upstream for ElevenLabsSpeech {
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

impl Format<ProviderIo, Output, Input> for ElevenLabsSpeech {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| post(head, input, vendor.as_deref());
        Ok(bind_provider_with(io, NAME, refusal, call, |_, _| {
            Some(Box::new(|bytes: Bytes, out: &mut Vec<Output>| {
                out.push(Output::Audio(bytes));
                Ok(())
            }) as Box<dyn Decoder<Output>>)
        }))
    }
}

/// ElevenLabs' `output_format` of the audio format and sample rate asked.
fn output_format(format: Option<&str>, rate: Option<u32>) -> Result<String, Fault> {
    let at = |rate: u32| match RATES.contains(&rate) {
        true => Ok(rate),
        false => Err(invalid(
            "sample_rate",
            &format!("{rate} is not a rate ElevenLabs writes"),
        )),
    };
    Ok(match (format.unwrap_or("mp3"), rate) {
        // Its own spelling: a codec, a rate and, of some, a bitrate.
        (own, _) if own.contains('_') => own.to_owned(),
        ("mp3", None | Some(44100)) => "mp3_44100_128".into(),
        ("mp3", Some(22050)) => "mp3_22050_32".into(),
        ("mp3", Some(24000)) => "mp3_24000_48".into(),
        ("opus", None | Some(48000)) => "opus_48000_128".into(),
        ("mp3" | "opus", Some(rate)) => {
            return Err(invalid(
                "sample_rate",
                &format!("{rate} is not a rate ElevenLabs writes that format at"),
            ));
        }
        // OpenAI's PCM is at 24 kHz.
        (format @ ("pcm" | "wav"), rate) => format!("{format}_{}", at(rate.unwrap_or(24000))?),
        (other, _) => {
            return Err(invalid(
                "response_format",
                &format!("{other} is not written by ElevenLabs: mp3, pcm, opus or wav"),
            ));
        }
    })
}

/// The call of `input`.
fn post(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let voice = input.voice.as_deref();
    let voice = voice.ok_or_else(|| invalid("voice", "is needed by ElevenLabs"))?;
    if input.instructions.is_some() {
        return Err(invalid("instructions", "is not taken by ElevenLabs"));
    }
    let format = output_format(input.audio_format.as_deref(), input.sample_rate)?;
    let mut native = input.native.fields::<Key>().clone();
    let mut voice_settings = match native.remove("voice_settings") {
        Some(Value::Object(fields)) => fields,
        _ => Map::new(),
    };
    set(&mut voice_settings, "speed", input.speed);
    let mut v = Map::new();
    v.insert("text".into(), input.text.clone().into());
    set(&mut v, "model_id", input.model.clone());
    if !voice_settings.is_empty() {
        v.insert("voice_settings".into(), voice_settings.into());
    }
    pass::<OpenAiSpeech>(&input.native, vendor, "ElevenLabs speech", &OPTIONS, &mut v)?;
    merge_missing(&mut v, &native);
    // ElevenLabs streams no WAV.
    let stream = match format.starts_with("wav_") {
        true => "",
        false => "/stream",
    };
    let path = format!(
        "/text-to-speech/{}{stream}?output_format={}",
        escape(voice),
        escape(&format)
    );
    posts(head, &path, &v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_core::{FaultKind, Native};
    use respan_gateway_http::http;
    use serde_json::json;

    fn sent(input: &Input, vendor: Option<&str>) -> Result<(String, Value), Fault> {
        let mut head = http::Request::new(()).into_parts().0;
        let mut out = Vec::new();
        post(&mut head, input, vendor)?.encode(input, &mut out)?;
        let body = serde_json::from_slice(&out.concat()).expect("a JSON body");
        Ok((head.uri.to_string(), body))
    }

    fn spoken() -> Input {
        let mut input = Input::new("hi");
        input.model = Some("eleven_flash_v2_5".into());
        input.voice = Some("JBFqnCBsd6RMkjVDRZzb".into());
        input
    }

    #[test]
    fn a_call_names_its_voice_and_format_and_sends_the_text_model_and_speed() {
        let mut input = spoken();
        input.speed = Some(1.1);
        input.native = ElevenLabsSpeech::with_fields(&Native::default(), |f| {
            f.insert("voice_settings".into(), json!({ "stability": 0.4 }));
            f.insert("seed".into(), 7.into());
        });
        let (uri, v) = sent(&input, None).expect("a call");
        assert_eq!(
            uri,
            "/text-to-speech/JBFqnCBsd6RMkjVDRZzb/stream?output_format=mp3_44100_128"
        );
        let settings = json!({ "stability": 0.4, "speed": 1.1 });
        let body = json!({ "text": "hi", "model_id": "eleven_flash_v2_5",
            "voice_settings": settings, "seed": 7 });
        assert_eq!(v, body);
    }

    #[test]
    fn a_format_is_elevenlabs_own_at_the_rate_asked() {
        let of = |format: Option<&str>, rate| output_format(format, rate);
        assert_eq!(of(None, Some(24000)).expect("mp3"), "mp3_24000_48");
        assert_eq!(of(Some("pcm"), None).expect("pcm"), "pcm_24000");
        assert_eq!(of(Some("pcm"), Some(16000)).expect("pcm"), "pcm_16000");
        assert_eq!(of(Some("opus"), None).expect("opus"), "opus_48000_128");
        assert_eq!(of(Some("ulaw_8000"), None).expect("its own"), "ulaw_8000");
        for (format, rate) in [("aac", None), ("pcm", Some(11025)), ("opus", Some(24000))] {
            let fault = of(Some(format), rate).expect_err("a refusal");
            assert!(fault.is(FaultKind::Client));
        }
    }

    #[test]
    fn a_wav_is_asked_whole() {
        let mut input = spoken();
        input.audio_format = Some("wav".into());
        let (uri, _) = sent(&input, None).expect("a call");
        assert_eq!(
            uri,
            "/text-to-speech/JBFqnCBsd6RMkjVDRZzb?output_format=wav_24000"
        );
    }

    #[test]
    fn what_elevenlabs_cannot_do_is_refused_before_the_call() {
        let mut input = spoken();
        input.instructions = Some("softly".into());
        assert!(
            sent(&input, None)
                .expect_err("refused")
                .is(FaultKind::Client)
        );
        input.instructions = None;
        input.voice = None;
        assert!(
            sent(&input, None)
                .expect_err("refused")
                .is(FaultKind::Client)
        );
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_body_and_a_mapped_one_is_refused() {
        let with = |settings: Value| {
            let mut input = spoken();
            input.speed = Some(1.1);
            input.native = OpenAiSpeech::with_fields(&Native::default(), |f| {
                let provider = json!({ "options": { "elevenlabs": settings } });
                f.insert("provider".into(), provider);
            });
            input
        };
        let input = with(json!({ "stability": 0.4, "language_code": "de" }));
        let (_, v) = sent(&input, Some("elevenlabs")).expect("a call");
        assert_eq!(
            v["voice_settings"],
            json!({ "speed": 1.1, "stability": 0.4 })
        );
        assert_eq!(v["language_code"], "de");
        let (_, v) = sent(&input, Some("other-vendor")).expect("a call");
        assert!(v.get("language_code").is_none());
        for key in ["speed", "model_id", "text", "output_format"] {
            let fault = sent(&with(json!({ key: 1 })), Some("elevenlabs")).expect_err("refused");
            let param = format!("provider.options.elevenlabs.{key}");
            assert!(fault.message().contains(&param));
        }
    }
}
