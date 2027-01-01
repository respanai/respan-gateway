//! Qwen, on Alibaba Cloud Model Studio's international site: Chat
//! Completions in its dialect and Responses as OpenAI serves them, speech,
//! transcriptions, images and videos on DashScope's own API, and Realtime
//! in OpenAI's beta protocol, which its Omni Realtime models speak.

use respan_gateway_conversation::{Input, Output};
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_conversation_http::responses::OpenAiResponses;
use respan_gateway_core::{Fault, Filter};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_media_http::dashscope::{
    DashScopeImages, DashScopeSpeech, DashScopeTranscriptions, DashScopeVideos,
};
use respan_gateway_realtime as realtime;
use respan_gateway_realtime_ws::OpenAiRealtimeBeta;

use respan_gateway_vendor_kit::{Dialect, Dialected, Rewrite, Vendor};
use serde_json::Value;

/// Where its OpenAI-compatible API is.
const BASE_URL: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";

/// Where DashScope's own API is.
const DASHSCOPE_URL: &str = "https://dashscope-intl.aliyuncs.com/api/v1";

/// Where its Realtime is.
const REALTIME_URL: &str = "wss://dashscope-intl.aliyuncs.com/api-ws/v1";

/// The rate its Realtime hears PCM at, and no other, in Hz.
const HEARD: u32 = 16_000;

/// Qwen.
pub const VENDOR: Vendor = Vendor {
    id: "qwen",
    key_env: &["DASHSCOPE_API_KEY"],
    formats: &[
        (&Dialected::new(OpenAiChat, QwenChat), Some(BASE_URL)),
        (&OpenAiResponses, Some(BASE_URL)),
        (&DashScopeSpeech, Some(DASHSCOPE_URL)),
        (&DashScopeTranscriptions, Some(DASHSCOPE_URL)),
        (&DashScopeImages, Some(DASHSCOPE_URL)),
        (&DashScopeVideos, Some(DASHSCOPE_URL)),
        (
            &Dialected::new(OpenAiRealtimeBeta::hearing(HEARD), QwenRealtime),
            Some(REALTIME_URL),
        ),
    ],
    ..Vendor::DEFAULT
};

/// Its Chat Completions: it reads an `input_audio` part's `data` as a URL,
/// so refuses OpenAI's bare base64 ("The provided URL does not appear to
/// be valid"), and takes the audio as a data URL.
#[derive(Debug, Clone, Copy)]
pub struct QwenChat;

impl Dialect for QwenChat {
    type Input = Input;
    type Output = Output;

    fn request(&self, _: &mut RequestHead) -> Result<Option<Rewrite>, Fault> {
        Ok(Some(Box::new(audio_urls)))
    }
}

/// A call's JSON with each `input_audio` part's base64 `data` as a data URL.
fn audio_urls(body: Bytes) -> Result<Bytes, Fault> {
    if !body.windows(13).any(|w| w == b"\"input_audio\"") {
        return Ok(body);
    }
    let unwritten = |e| Fault::internal("a call is no JSON object").with_source(e);
    let mut call: Value = serde_json::from_slice(&body).map_err(unwritten)?;
    let messages = call.get_mut("messages").and_then(Value::as_array_mut);
    let parts = messages
        .into_iter()
        .flatten()
        .filter_map(|message| message.get_mut("content")?.as_array_mut())
        .flatten();
    for part in parts {
        let data = part
            .get_mut("input_audio")
            .and_then(|audio| audio.get_mut("data"));
        if let Some(Value::String(data)) = data
            && !data.starts_with("data:")
        {
            data.insert_str(0, "data:;base64,");
        }
    }
    serde_json::to_vec(&call)
        .map(Bytes::from)
        .map_err(unwritten)
}

/// Its Realtime: it hears PCM at 16 kHz and speaks it at 24 kHz, and no
/// other, so a session names neither format, which it spells its own way,
/// and the user's audio is converted to the rate it hears.
#[derive(Debug, Clone, Copy)]
pub struct QwenRealtime;

impl Dialect for QwenRealtime {
    type Input = realtime::Input;
    type Output = realtime::Output;

    fn inputs(&self) -> Option<Box<dyn Filter<realtime::Input>>> {
        Some(Box::new(unnamed_audio))
    }
}

/// A session as Qwen takes it: its audio formats unnamed.
fn unnamed_audio(event: &mut realtime::Input) -> Result<(), respan_gateway_core::Fault> {
    if let realtime::Input::Session(session) = event {
        session.input_audio = None;
        session.output_audio = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_realtime::{AudioFormat, Input, Session};
    use serde_json::json;

    #[test]
    fn a_chats_audio_goes_as_a_data_url() {
        let sent = |body: Value| {
            let raw = Bytes::from(serde_json::to_vec(&body).expect("json"));
            let out = audio_urls(raw).expect("written");
            serde_json::from_slice::<Value>(&out).expect("json")
        };
        let audio = |data: &str| json!({"type": "input_audio", "input_audio": {"data": data, "format": "wav"}});
        let call = |part: Value| json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}, part]}]});
        let written = sent(call(audio("UklGRg==")));
        assert_eq!(written, call(audio("data:;base64,UklGRg==")));
        let url = call(audio("data:audio/wav;base64,UklGRg=="));
        assert_eq!(sent(url.clone()), url);
        let body = Bytes::from_static(br#"{"messages":[{"role":"user","content":"hi"}]}"#);
        assert_eq!(audio_urls(body.clone()).ok(), Some(body));
    }

    #[test]
    fn a_session_names_no_audio_format() {
        let mut session = Session::default();
        session.input_audio = Some(AudioFormat::pcm16(24_000));
        session.output_audio = Some(AudioFormat::pcm16(24_000));
        let mut event = Input::Session(session);
        unnamed_audio(&mut event).expect("edited");
        let Input::Session(session) = event else {
            panic!("a session");
        };
        assert_eq!(session.input_audio, None);
        assert_eq!(session.output_audio, None);
    }
}
