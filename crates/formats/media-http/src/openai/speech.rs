//! OpenAI Audio Speech: `POST /audio/speech` (JSON), answered with the
//! audio's bytes or, if asked (`stream_format: "sse"`), a stream of events.

use super::{
    Fields, Form, as_usage_extras, b64, event_json, invalid, json_bytes, merge_missing, missing,
    post_to, read_usage, respond_client, sends, sent_fields, set, sse_event, streams, take_count,
    take_number, take_string, unb64, unreadable, usage_extras, write_usage,
};
use crate::edge::{bind_provider, ended_events, require_audio};
use futures::{Sink, ready};
use respan_gateway_conversation::Usage;
use respan_gateway_core::Provider;
use respan_gateway_core::{Connection, EventSink, Fault, Format, Native};
use respan_gateway_http::bytes::{Bytes, BytesMut};
use respan_gateway_http::content;
use respan_gateway_http::http::{self, Method, request::Parts as RequestHead};
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{ClientIo, Decoder, Encoder, ProviderIo, Reply, native::Json};
use respan_gateway_http::{Connect, Upstream};
use respan_gateway_media::speech::{Input, Output};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

const NAME: &str = "openai-speech";
const SNIFF_PREFIX: usize = 12;

type Key = crate::Own<OpenAiSpeech>;
const SPEECH: &str = "/audio/speech";

/// OpenAI Audio Speech, as OpenAI or a compatible vendor serves it: a
/// `POST` to a path ending in `/audio/speech`.
///
/// The audio's bytes decode into [`Output::Audio`] chunks as they come, and
/// are relayed so, the provider read no faster than the client takes them.
/// A stream of events decodes into the same chunks, from each
/// `speech.audio.delta`, and the usage of its `speech.audio.done`, failing
/// `truncated` without one. A client is answered in the framing it asked
/// for: the audio's bytes, labelled as their first bytes say, else as its
/// `response_format` names, or a stream of events. Raw audio that ends
/// without any audio in it is not answered as an empty success: it fails
/// `upstream`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenAiSpeech;

impl OpenAiSpeech {
    /// The format's name, `openai-speech`.
    pub const NAME: &'static str = NAME;
}

impl Format<ClientIo, Input, Output> for OpenAiSpeech {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), SPEECH)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        Ok(respond_client(io, decode_request, respond))
    }
}

/// Its spec's: a bearer key, over HTTP, beside its base URL.
impl Upstream for OpenAiSpeech {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for OpenAiSpeech {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let stream = streams(&io, &[SPEECH], asks_events);
        let owned = io.owns("provider");
        Ok(bind_provider(
            io,
            NAME,
            move |head, input| post(head, input, stream, owned),
            |head, _| Some(read_response(head)),
        ))
    }
}

/// Whether a request asks for a stream of events.
fn asks_events(fields: &Map<String, Value>) -> bool {
    fields.get("stream_format").and_then(Value::as_str) == Some("sse")
}

/// A client's request.
fn decode_request(_: &RequestHead, form: &Form) -> Result<Input, Fault> {
    let Fields { mut map, files } = form.fields()?;
    if let Some((name, _)) = files.first() {
        return Err(invalid(name, "is not a file this endpoint takes"));
    }
    let mut input = Input::new(take_string(&mut map, "input")?.ok_or_else(|| missing("input"))?);
    input.model = take_string(&mut map, "model")?;
    // A custom voice is an object, which stays native.
    if map.get("voice").is_some_and(Value::is_string) {
        input.voice = take_string(&mut map, "voice")?;
    }
    input.instructions = take_string(&mut map, "instructions")?;
    input.speed = take_number(&mut map, "speed")?;
    input.audio_format = take_string(&mut map, "response_format")?;
    input.sample_rate = take_count(&mut map, "sample_rate")?;
    map.remove("stream_format");
    input.native = Native::json::<Key>(map);
    Ok(input)
}

/// The call of `input`, in JSON. Audio of no format named is asked for as
/// `mp3`, the spec's default and the type a client is answered with, as a
/// compatible vendor may default to another.
fn post(
    head: &mut RequestHead,
    input: &Input,
    stream: bool,
    owned: bool,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    post_to(head, SPEECH, "application/json")?;
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    v.insert("input".into(), input.text.clone().into());
    set(&mut v, "voice", input.voice.clone());
    set(&mut v, "instructions", input.instructions.clone());
    let format = input.audio_format.as_deref().unwrap_or("mp3");
    v.insert("response_format".into(), format.into());
    set(&mut v, "speed", input.speed);
    set(&mut v, "sample_rate", input.sample_rate);
    merge_missing(&mut v, &sent_fields(input.native.fields::<Key>(), owned));
    if stream {
        v.insert("stream_format".into(), "sse".into());
    }
    Ok(sends(json_bytes(&v)?))
}

/// The decoder of a provider's answer of `head`: a stream of events, or the
/// audio's bytes, a chunk per frame as it comes.
fn read_response(head: &http::response::Parts) -> Box<dyn Decoder<Output>> {
    if content::is_stream(head) {
        return ended_events(require_audio(
            stream_event,
            "OpenAI's speech stream holds no audio",
        ));
    }
    Box::new(|bytes: Bytes, out: &mut Vec<Output>| {
        out.push(Output::Audio(bytes));
        Ok(())
    })
}

/// The events of one stream event; `done` once it said its end.
fn stream_event(done: &mut bool, raw: &[u8], out: &mut Vec<Output>) -> Result<(), Fault> {
    let Some(v) = event_json(NAME, raw)? else {
        return Ok(());
    };
    match v["type"].as_str() {
        Some("speech.audio.delta") => {
            let audio = v["audio"].as_str().and_then(unb64);
            let audio = audio.ok_or_else(|| unreadable(NAME, "holds audio not in base64"))?;
            out.push(Output::Audio(audio));
        }
        Some("speech.audio.done") => {
            *done = true;
            if v["usage"].is_object() {
                let (usage, extras) = read_usage(&v["usage"], &[])?;
                out.push(Output::Usage(usage));
                out.extend(usage_extras::<Key>(extras).map(Output::Native));
            }
        }
        _ => out.push(Output::Native(Native::json::<Key>(v))),
    }
    Ok(())
}

/// The sink of a response to a client that `asked` so, in the framing it
/// asked for: a stream of events, or the audio's bytes, labelled as its
/// first bytes say ([`Labelled`]).
fn respond(reply: Reply, asked: &Map<String, Value>) -> EventSink<Output> {
    let mut head = reply.head();
    if asks_events(asked) {
        super::content_type(&mut head, "text/event-stream");
        return reply.write(head, Box::new(StreamEncoder::default()));
    }
    let format = asked.get("response_format").and_then(Value::as_str);
    let named = audio_type(format.unwrap_or("mp3"));
    EventSink::new(Labelled {
        unopened: Some((reply, head, named)),
        prefix: BytesMut::new(),
        queued: VecDeque::new(),
        sink: None,
        heard: false,
    })
}

/// The audio's bytes, and nothing else, which raw audio has no place for.
fn raw_audio(event: &Output, out: &mut Vec<Bytes>) -> Result<(), Fault> {
    if let Output::Audio(bytes) = event {
        out.push(bytes.clone());
    }
    Ok(())
}

/// The type of audio whose first bytes are `bytes`, of those a speech
/// endpoint answers, as a compatible vendor may answer another format than
/// asked. Raw PCM has no header, so audio asked as PCM is not read.
fn heard_type(named: &str, bytes: &[u8]) -> Option<&'static str> {
    let heard = super::sniff(bytes);
    let speech = |t: &&str| matches!(*t, "audio/wav" | "audio/mpeg" | "audio/flac" | "audio/aac");
    heard.filter(speech).filter(|_| named != "audio/pcm")
}

/// Add at most the bytes needed for format sniffing to `prefix`.
fn hear_prefix(prefix: &mut BytesMut, bytes: &[u8]) -> bool {
    let remaining = SNIFF_PREFIX.saturating_sub(prefix.len());
    prefix.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
    prefix.len() == SNIFF_PREFIX
}

/// A response of raw audio whose head waits for enough audio to identify it,
/// else uses the client `named` type. What comes before is queued; a response
/// that ends with no audio at all fails `upstream`, not as a success of no
/// bytes.
struct Labelled {
    unopened: Option<(Reply, http::response::Parts, &'static str)>,
    prefix: BytesMut,
    queued: VecDeque<Result<Output, Fault>>,
    sink: Option<EventSink<Output>>,
    /// Whether any audio has come.
    heard: bool,
}

impl Labelled {
    /// Writes the head, labelled by `audio`, the first audio if any.
    fn open(&mut self, audio: Option<&[u8]>) {
        if let Some((reply, mut head, named)) = self.unopened.take() {
            let label = audio.and_then(|a| heard_type(named, a)).unwrap_or(named);
            super::content_type(&mut head, label);
            self.sink = Some(reply.write(head, Box::new(raw_audio)));
        }
    }

    /// Keep only enough bytes to identify the formats accepted by speech.
    fn hear(&mut self, bytes: &[u8]) {
        let Some((_, _, named)) = &self.unopened else {
            return;
        };
        if *named == "audio/pcm" {
            self.open(None);
        } else if hear_prefix(&mut self.prefix, bytes) {
            let prefix = std::mem::take(&mut self.prefix);
            self.open(Some(&prefix));
        }
    }

    /// Sends what is queued, once the response is open.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Fault>> {
        let Some(sink) = &mut self.sink else {
            return Poll::Ready(Ok(()));
        };
        while !self.queued.is_empty() {
            ready!(Pin::new(&mut *sink).poll_ready(cx))?;
            if let Some(item) = self.queued.pop_front() {
                Pin::new(&mut *sink).start_send(item)?;
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl Sink<Result<Output, Fault>> for Labelled {
    type Error = Fault;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Fault>> {
        let this = self.get_mut();
        ready!(this.poll_send(cx))?;
        match &mut this.sink {
            Some(sink) => Pin::new(sink).poll_ready(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn start_send(self: Pin<&mut Self>, item: Result<Output, Fault>) -> Result<(), Fault> {
        let this = self.get_mut();
        match &item {
            Ok(Output::Audio(bytes)) if !bytes.is_empty() => {
                this.heard = true;
                this.hear(bytes);
            }
            Ok(_) => {}
            Err(_) => {
                let prefix = std::mem::take(&mut this.prefix);
                this.open((!prefix.is_empty()).then_some(prefix.as_ref()));
            }
        }
        this.queued.push_back(item);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Fault>> {
        let this = self.get_mut();
        ready!(this.poll_send(cx))?;
        match &mut this.sink {
            Some(sink) => Pin::new(sink).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Fault>> {
        let this = self.get_mut();
        // Still unopened with no audio heard: the stream ended empty. Fail it
        // as an error that arrived before any audio would, not as a 200 of
        // no bytes.
        if this.unopened.is_some() && !this.heard {
            this.open(None);
            this.queued
                .push_back(Err(Fault::upstream("the provider's speech holds no audio")));
        }
        if this.unopened.is_some() {
            let prefix = std::mem::take(&mut this.prefix);
            this.open((!prefix.is_empty()).then_some(prefix.as_ref()));
        }
        ready!(this.poll_send(cx))?;
        match &mut this.sink {
            Some(sink) => Pin::new(sink).poll_close(cx),
            None => Poll::Ready(Ok(())),
        }
    }
}

/// The content type of audio of file format `format`.
fn audio_type(format: &str) -> &'static str {
    match format {
        "mp3" => "audio/mpeg",
        "opus" => "audio/opus",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "pcm" => "audio/pcm",
        _ => "application/octet-stream",
    }
}

/// Writes a stream of events: each chunk at once, and the end, with the
/// usage reported, when the stream ends well.
#[derive(Debug, Default)]
struct StreamEncoder {
    usage: Option<Usage>,
    extras: Map<String, Value>,
}

impl StreamEncoder {
    fn encode_into(&mut self, event: &Output, out: &mut BytesMut) -> Result<(), Fault> {
        let v = match event {
            Output::Audio(bytes) => {
                let mut v = Map::new();
                v.insert("type".into(), "speech.audio.delta".into());
                v.insert("audio".into(), b64(bytes).into());
                Value::Object(v)
            }
            Output::Usage(u) => {
                *self.usage.get_or_insert_with(Usage::default) += u;
                return Ok(());
            }
            Output::Native(n) => match n.value::<Key>() {
                Some(v) => match as_usage_extras(v) {
                    Some(more) => {
                        merge_missing(&mut self.extras, more);
                        return Ok(());
                    }
                    None => v.clone(),
                },
                None => return Ok(()),
            },
            _ => return Ok(()),
        };
        out.extend_from_slice(sse_event(&v).as_bytes());
        Ok(())
    }

    fn end_into(&mut self, end: &Result<(), Fault>, out: &mut BytesMut) -> Result<(), Fault> {
        end.clone()?;
        let mut v = Map::new();
        v.insert("type".into(), "speech.audio.done".into());
        if let Some(usage) = self.usage {
            let mut u = write_usage(&usage);
            merge_missing(&mut u, &self.extras);
            v.insert("usage".into(), u.into());
        }
        out.extend_from_slice(sse_event(&v.into()).as_bytes());
        Ok(())
    }
}

impl Encoder<Output> for StreamEncoder {
    fn encode(&mut self, event: &Output, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        crate::edge::frame(frames, |out| self.encode_into(event, out))
    }

    fn end(&mut self, end: Result<(), Fault>, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        crate::edge::frame(frames, |out| self.end_into(&end, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use serde_json::json;

    fn streamed() -> Box<dyn Decoder<Output>> {
        let head = http::Response::builder()
            .header("content-type", "text/event-stream")
            .body(())
            .expect("response")
            .into_parts()
            .0;
        read_response(&head)
    }

    #[tokio::test]
    async fn raw_speech_waits_for_a_split_header_but_relays_pcm_at_once() {
        use futures::{SinkExt, StreamExt};
        use respan_gateway_core::EventStream;
        use respan_gateway_http::Body;

        for (format, first, rest, mime) in [
            ("pcm", "RI", "", "audio/pcm"),
            ("mp3", "R", "IFF1234WAVEfmt ", "audio/wav"),
        ] {
            let request = http::Request::post("/audio/speech")
                .header("content-type", "application/json")
                .body(Body::full(
                    json!({"input":"hi","response_format":format}).to_string(),
                ))
                .expect("request");
            let (io, answer) = ClientIo::accept(request, 1024);
            let (incoming, mut sink) = OpenAiSpeech.bind(io).expect("bind");
            incoming.await.expect("input");
            sink.prepare(&mut EventStream::empty()).expect("prepare");
            let send = async {
                for part in [first, rest].into_iter().filter(|s| !s.is_empty()) {
                    sink.send(Ok(Output::Audio(Bytes::from_static(part.as_bytes()))))
                        .await
                        .expect("send");
                }
            };
            let receive = async {
                let (mut response, _completion) = answer.await.expect("response");
                assert_eq!(response.headers()["content-type"], mime);
                for part in [first, rest].into_iter().filter(|s| !s.is_empty()) {
                    assert_eq!(
                        response
                            .body_mut()
                            .next()
                            .await
                            .expect("chunk")
                            .expect("audio"),
                        part
                    );
                }
                response
            };
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                futures::join!(send, receive)
            })
            .await
            .expect("audio before close");
        }
    }

    #[tokio::test]
    async fn raw_speech_sniffs_a_short_stream_on_close() {
        use futures::{SinkExt, StreamExt};
        use respan_gateway_core::EventStream;
        use respan_gateway_http::Body;

        let request = http::Request::post("/audio/speech")
            .header("content-type", "application/json")
            .body(Body::full(
                json!({"input":"hi","response_format":"mp3"}).to_string(),
            ))
            .expect("request");
        let (io, answer) = ClientIo::accept(request, 1024);
        let (incoming, mut sink) = OpenAiSpeech.bind(io).expect("bind");
        incoming.await.expect("input");
        let writer = tokio::spawn(async move {
            sink.prepare(&mut EventStream::empty()).expect("prepare");
            sink.send(Ok(Output::Audio(Bytes::from_static(b"fLaC"))))
                .await
                .expect("send");
            sink.close().await.expect("close");
        });
        let (mut response, _completion) =
            tokio::time::timeout(std::time::Duration::from_secs(2), answer)
                .await
                .expect("response timeout")
                .expect("response");
        assert_eq!(response.headers()["content-type"], "audio/flac");
        let chunk = response
            .body_mut()
            .next()
            .await
            .expect("chunk")
            .expect("audio");
        assert_eq!(chunk, "fLaC");
        writer.await.expect("writer");
    }

    #[test]
    fn a_speech_stream_stops_at_its_done_event() {
        let stream = concat!(
            "data: {\"type\":\"speech.audio.delta\",\"audio\":\"aGk=\"}\n\n",
            "data: {\"type\":\"speech.audio.done\",\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}\n\n",
            "data: {\"error\":{\"message\":\"after completion\"}}\n\n",
        );
        for cut in 0..=stream.len() {
            let mut decoder = streamed();
            let mut events = Vec::new();
            for part in [&stream.as_bytes()[..cut], &stream.as_bytes()[cut..]] {
                decoder
                    .decode(Bytes::copy_from_slice(part), &mut events)
                    .unwrap_or_else(|e| panic!("cut at {cut}: {e}"));
            }
            assert!(decoder.done(), "cut at {cut}");
            decoder.end(Ok(()), &mut events).expect("complete");
            assert_eq!(
                events,
                [
                    Output::Audio(Bytes::from_static(b"hi")),
                    Output::Usage(Usage::new(2, 3)),
                ],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_speech_stream_without_its_done_event_still_fails() {
        let mut decoder = streamed();
        let mut events = Vec::new();
        decoder
            .decode(
                Bytes::from_static(
                    b"data: {\"type\":\"speech.audio.delta\",\"audio\":\"aGk=\"}\n\n",
                ),
                &mut events,
            )
            .expect("audio");
        assert!(!decoder.done());
        let error = decoder.end(Ok(()), &mut events).expect_err("truncated");
        assert_eq!(error.code(), "truncated");

        let mut decoder = streamed();
        let error = decoder
            .decode(
                Bytes::from_static(b"data: {\"error\":{\"message\":\"before completion\"}}\n\n"),
                &mut Vec::new(),
            )
            .expect_err("provider error");
        assert_eq!(error.message(), "before completion");
        assert!(!decoder.done());
    }
    #[test]
    fn a_sample_rate_is_the_kinds_and_written_back() {
        let body = serde_json::json!({"input": "hi", "voice": "alloy", "sample_rate": 16000});
        let head = http::Request::post(SPEECH).body(()).unwrap_or_default();
        let (head, raw) = (head.into_parts().0, Bytes::from(body.to_string()));
        let form = Form {
            headers: &head.headers,
            raw: &raw,
            original: None,
        };
        let mut input = decode_request(&head, &form).expect("a request");
        assert_eq!(input.sample_rate, Some(16000));
        assert!(input.native.fields::<Key>().is_empty());
        let mut head = head;
        let mut out = Vec::new();
        post(&mut head, &input, false, false)
            .expect("a call")
            .encode(&input, &mut out)
            .expect("a body");
        let sent: Value = serde_json::from_slice(&out.concat()).expect("JSON");
        assert_eq!(sent["sample_rate"], 16000);
        input.sample_rate = None;
        out.clear();
        post(&mut head, &input, false, false)
            .expect("a call")
            .encode(&input, &mut out)
            .expect("a body");
        let sent: Value = serde_json::from_slice(&out.concat()).expect("JSON");
        assert!(sent.get("sample_rate").is_none());
    }

    #[test]
    fn a_call_does_not_carry_the_clients_provider_field_on() {
        let mut input = Input::new("hi");
        input.native = OpenAiSpeech::with_fields(&Native::default(), |f| {
            f.insert(
                "provider".into(),
                json!({ "options": { "minimax": { "pitch": 3 } } }),
            );
            f.insert("user".into(), "u".into());
        });
        for carried in [false, true] {
            let mut head = http::Request::new(()).into_parts().0;
            let mut out = Vec::new();
            let mut call = post(&mut head, &input, false, carried).expect("a call");
            call.encode(&input, &mut out).expect("a body");
            let sent: Value = serde_json::from_slice(&out.concat()).expect("JSON");
            assert_eq!(sent.get("provider").is_some(), carried);
            assert_eq!(sent["user"], "u");
        }
    }

    #[test]
    fn an_sse_speech_stream_that_ends_without_audio_is_refused() {
        let mut decoder = streamed();
        let mut out = Vec::new();
        let done = "data: {\"type\":\"speech.audio.done\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0,\"total_tokens\":2}}\n\n";
        let fault = decoder
            .decode(Bytes::from_static(done.as_bytes()), &mut out)
            .and_then(|()| decoder.end(Ok(()), &mut out))
            .expect_err("empty sse stream");
        assert!(fault.is(respan_gateway_core::FaultKind::Provider));
        assert_eq!(fault.message(), "OpenAI's speech stream holds no audio");
    }

    #[tokio::test]
    async fn a_raw_speech_response_that_ends_without_audio_is_refused() {
        use futures::SinkExt;

        let body = json!({"model": "gpt-4o-mini-tts", "input": "hi"});
        let req = http::Request::builder()
            .method(Method::POST)
            .uri("/v1/audio/speech")
            .header("content-type", "application/json")
            .body(respan_gateway_http::Body::full(Bytes::from(
                body.to_string(),
            )))
            .expect("request");
        let (io, answer) = ClientIo::accept(req, 1024);
        let (opening, mut sink) = OpenAiSpeech.bind(io).expect("bound");
        assert!(opening.await.is_ok());
        let writer = tokio::spawn(async move {
            let mut usage =
                respan_gateway_core::EventStream::single(Output::Usage(Usage::new(1, 0)));
            sink.prepare(&mut usage).expect("prepared");
            sink.send(Ok(Output::Usage(Usage::new(1, 0))))
                .await
                .expect("usage sent");
            sink.close().await
        });
        let (response, done) = tokio::time::timeout(std::time::Duration::from_secs(5), answer)
            .await
            .expect("answer timed out")
            .expect("response");
        let status = response.status();
        let bytes = respan_gateway_http::http_body_util::BodyExt::collect(response.into_body())
            .await
            .expect("body")
            .to_bytes();
        let _ = done.await;
        let _ = writer.await.expect("writer task");
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(status, http::StatusCode::BAD_GATEWAY, "{text}");
        assert!(text.contains("no audio"), "{text}");
    }
}
