//! Meta's Segment Anything models through `POST /responses`: a format of the
//! [`segmentation`](respan_gateway_media::segmentation) kind,
//! [`MetaSegmentations`].

use crate::edge::{
    bind_provider, boolean, content_type, ended_events, event_json, frame, json_bytes, posts,
    whole_json,
};
use crate::openai::{StreamResponse, sent_fields};
use respan_gateway_conversation::{Media, MediaSource};
use respan_gateway_conversation_http::Schema;
use respan_gateway_conversation_http::fields::{
    data_url, invalid, media_url, merge_missing, rest_of, set,
};
use respan_gateway_conversation_http::openai::OpenAiChat;
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{
    self, Method, request::Parts as RequestHead, response::Parts as ResponseHead,
};
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{All, ClientIo, Connect, Decoder, Encoder, ProviderIo, Upstream, Whole};
use respan_gateway_http::{content, native::Json, raw::Original};
use respan_gateway_media::segmentation::{Delta, Input, Output, Segmentation};
use serde_json::{Map, Value, json};

const NAME: &str = "meta-segmentations";

type Key = crate::Own<MetaSegmentations>;
const RESPONSES: &str = "/responses";
const DELTA: &str = "response.output_text.delta";
const COMPLETED: &str = "response.completed";

/// Meta's Segment Anything models (`sam-3.1`), as its Responses API serves
/// them: a client's `POST` of JSON to a path ending in `/meta/v1/responses`,
/// as OpenAI Responses has `/v1/responses`, and a provider called at
/// `/responses`. Its `input` is one
/// user message of an `input_text`, the prompt, and an `input_image` or an
/// `input_video`, at a URL, as a `data:` URL or by a file's id.
///
/// The other fields of a request, such as its `metadata`, which says how
/// masks are encoded, stay native. An image or a video named by a file's id
/// is no media the kind can say: its `input` stays native too, and is sent
/// as it came.
///
/// An answer's text is the objects found, a line a frame, each object a
/// `box` and a `mask` in Meta's own tokens, which the kind keeps as text: a
/// stream's `response.output_text.delta`s are [`Output::Delta`]s and its
/// `response.completed` the [`Output::Segmentation`], failing `truncated`
/// without one; a whole body is the segmentation alone. The usage's
/// `images_processed` is [`Output::Images`] and its `video_frames_processed`
/// [`Output::Frames`]. Every other event of a stream goes to a client as it
/// came.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetaSegmentations;

impl MetaSegmentations {
    /// The format's name, `meta-segmentations`.
    pub const NAME: &'static str = NAME;
    /// What the path its clients send to ends in.
    pub const PATH: &'static str = "/meta/v1/responses";
}

impl Format<ClientIo, Input, Output> for MetaSegmentations {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), Self::PATH)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        let original = io.extensions().get::<Original>().cloned();
        let read = original.clone();
        Ok(io.with_error(refusal).bind(
            move |_| {
                Box::new(move |raw: Bytes, out: &mut Vec<Input>| {
                    out.push(decode_request(fields(read.as_ref(), &raw)?)?);
                    Ok(())
                })
            },
            move |reply| {
                let mut head = reply.head();
                let encoder = response_encoder(asks_stream(original.as_ref()), &mut head);
                Ok(reply.write(head, encoder))
            },
        ))
    }
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for MetaSegmentations {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for MetaSegmentations {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let stream = match io.extensions().get::<StreamResponse>() {
            Some(StreamResponse(stream)) => *stream,
            None => asks_stream(io.extensions().get::<Original>()),
        };
        let owned = io.owns("provider");
        Ok(bind_provider(
            io,
            NAME,
            move |head, input| post(head, input, stream, owned),
            |head, _| Some(read_response(head)),
        ))
    }
}

/// The parts of a request's `input`: those of its messages' content, and
/// those it lists itself.
fn parts(input: &Value) -> Vec<&Value> {
    let mut found = Vec::new();
    for item in input.as_array().into_iter().flatten() {
        match item["content"].as_array() {
            Some(content) => found.extend(content),
            None => found.push(item),
        }
    }
    found
}

/// A request's body `raw` as a JSON object.
fn parse(raw: &Bytes) -> Result<Map<String, Value>, Fault> {
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(Fault::bad_request("the request body is not a JSON object")),
    }
}

/// The fields of a client's request of body `raw`, parsed once for every
/// reader of the original.
fn fields(original: Option<&Original>, raw: &Bytes) -> Result<Map<String, Value>, Fault> {
    match original.and_then(|w| w.memo(|r| parse(r.body()))) {
        Some(parsed) => parsed.clone(),
        None => parse(raw),
    }
}

/// Whether the client's request to this format asked for a stream.
fn asks_stream(original: Option<&Original>) -> bool {
    let to_this = original
        .and_then(Original::get)
        .is_some_and(|r| path_ends_with(r.uri(), MetaSegmentations::PATH));
    let parsed = original.and_then(|w| w.memo(|r| parse(r.body())));
    let stream = parsed
        .and_then(|p| p.as_ref().ok())
        .and_then(|f| f.get("stream"));
    to_this && stream.and_then(boolean).unwrap_or(false)
}

/// A failure as the client reads it.
fn refusal(fault: &Fault, request: &http::Request<Bytes>, head: &mut ResponseHead) -> Bytes {
    OpenAiChat.refusal(fault, request, head)
}

/// A client's request of the fields `map`.
fn decode_request(mut map: Map<String, Value>) -> Result<Input, Fault> {
    let model = match map.remove("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(model)) => Some(model),
        Some(_) => return Err(invalid("model", "must be a string")),
    };
    map.remove("stream");
    let asked = map.get("input").cloned().unwrap_or_default();
    let (mut prompt, mut media, mut kept) = (None, None, false);
    for part in parts(&asked) {
        let kind = part["type"].as_str().unwrap_or_default();
        match kind {
            "input_text" if prompt.is_none() => prompt = part["text"].as_str(),
            "input_image" | "input_video" if media.is_none() && !kept => {
                let field = match kind {
                    "input_image" => "image_url",
                    _ => "video_url",
                };
                match part[field].as_str() {
                    Some(url) => media = Some(read_media(part, kind, field, url)?),
                    None => kept = true,
                }
            }
            _ => return Err(invalid("input", "takes one text and one image or video")),
        }
    }
    let prompt = prompt.ok_or_else(|| invalid("input", "holds no `input_text`"))?;
    if media.is_none() && !kept {
        return Err(invalid("input", "holds no image or video"));
    }
    let mut input = Input::new(prompt);
    input.model = model;
    input.media = media;
    if !kept {
        map.remove("input");
    }
    input.native = Native::json::<Key>(map);
    Ok(input)
}

/// The media of `part`, an `input_image` or an `input_video`, at `url`, its
/// `field`: the bytes of a `data:` URL, else the URL.
fn read_media(part: &Value, kind: &str, field: &str, url: &str) -> Result<Media, Fault> {
    let unreadable =
        |e: respan_gateway_conversation_http::fields::DataUrlError| invalid(field, e.reason());
    let (mime, source) = match data_url(url).map_err(unreadable)? {
        Some((mime, bytes)) => (mime, MediaSource::Bytes(bytes.into())),
        None => {
            let mime = match kind {
                "input_image" => "image/*",
                _ => "video/*",
            };
            (mime.to_owned(), MediaSource::Url(url.to_owned()))
        }
    };
    let mut media = Media::new(mime, source);
    media.native = Native::json::<Key>(rest_of(part, &["type", field]));
    Ok(media)
}

/// The `input` of a call: one user message of the prompt and the media.
fn write_input(input: &Input) -> Value {
    let mut content = vec![json!({ "type": "input_text", "text": input.prompt })];
    if let Some(media) = &input.media {
        let (kind, field) = match media.mime_type.starts_with("video/") {
            true => ("input_video", "video_url"),
            false => ("input_image", "image_url"),
        };
        let mut part = Map::new();
        part.insert("type".into(), kind.into());
        part.insert(field.into(), media_url(media).into());
        merge_missing(&mut part, media.native.fields::<Key>());
        content.push(part.into());
    }
    json!([{ "type": "message", "role": "user", "content": content }])
}

/// The call of `input`: its model, its `input` and its native fields.
fn post(
    head: &mut RequestHead,
    input: &Input,
    stream: bool,
    owned: bool,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    let native = sent_fields(input.native.fields::<Key>(), owned);
    if !native.contains_key("input") {
        v.insert("input".into(), write_input(input));
    }
    merge_missing(&mut v, &native);
    if stream {
        v.insert("stream".into(), true.into());
    }
    posts(head, RESPONSES, &v)
}

/// The decoder of a provider's answer of `head`: a stream of events, or a
/// whole response.
fn read_response(head: &http::response::Parts) -> Box<dyn Decoder<Output>> {
    match content::is_stream(head) {
        true => ended_events(stream_event),
        false => Box::new(Whole::new(|raw: Bytes, out: &mut Vec<Output>| {
            let v = whole_json(NAME, raw, |v| v["object"] == "response")?;
            read_whole(Map::from_iter([("response".to_owned(), v)]), out)
        })),
    }
}

/// The events of one stream event; `done` once it said its end.
fn stream_event(done: &mut bool, raw: &[u8], out: &mut Vec<Output>) -> Result<(), Fault> {
    let Some(v) = event_json(NAME, raw)? else {
        return Ok(());
    };
    match v["type"].as_str() {
        Some(DELTA) => {
            let mut delta = Delta::new(v["delta"].as_str().unwrap_or_default());
            delta.native = Native::json::<Key>(rest_of(&v, &["type", "delta"]));
            out.push(Output::Delta(delta));
        }
        Some(COMPLETED) => {
            *done = true;
            read_whole(rest_of(&v, &["type"]), out)?;
        }
        Some("response.failed" | "response.incomplete") => return Err(failed(&v["response"])),
        _ => out.push(Output::Native(Native::json::<Key>(v))),
    }
    Ok(())
}

/// The fault of a response that ended without its segmentation.
fn failed(response: &Value) -> Fault {
    let said = response["error"]["message"].as_str();
    Fault::upstream(said.unwrap_or("the provider's segmentation did not complete"))
}

/// The events of a whole response, the `response` of `fields`: its
/// segmentation, the fields its native, then what its usage bills.
fn read_whole(fields: Map<String, Value>, out: &mut Vec<Output>) -> Result<(), Fault> {
    let Some(response) = fields.get("response") else {
        return Err(Fault::upstream("the provider's answer holds no response"));
    };
    if response["status"] == "failed" || response["status"] == "incomplete" {
        return Err(failed(response));
    }
    let mut text = String::new();
    for item in response["output"].as_array().into_iter().flatten() {
        for part in item["content"].as_array().into_iter().flatten() {
            text.push_str(part["text"].as_str().unwrap_or_default());
        }
    }
    let images = response["usage"]["images_processed"].as_u64();
    let frames = response["usage"]["video_frames_processed"].as_u64();
    let mut segmentation = Segmentation::new(text);
    segmentation.native = Native::json::<Key>(fields);
    out.push(Output::Segmentation(segmentation));
    out.extend(images.map(Output::Images));
    out.extend(frames.map(Output::Frames));
    Ok(())
}

/// The encoder of a response to a client's request, in the framing it
/// asked for.
fn response_encoder(stream: bool, head: &mut ResponseHead) -> Box<dyn Encoder<Output>> {
    match stream {
        true => {
            content_type(head, "text/event-stream");
            Box::new(StreamEncoder)
        }
        false => {
            content_type(head, "application/json");
            Box::new(All::new(encode_whole))
        }
    }
}

/// The response a segmentation is written as: its own, as its provider gave
/// it, else one of its text alone.
fn response_of(segmentation: &Segmentation) -> Map<String, Value> {
    let mut fields = segmentation.native.fields::<Key>().clone();
    if !fields.contains_key("response") {
        let content = json!([{ "type": "output_text", "text": segmentation.text }]);
        let message = json!({ "type": "message", "role": "assistant", "content": content });
        let response = json!({ "object": "response", "status": "completed", "output": [message] });
        fields.insert("response".into(), response);
    }
    fields
}

/// A whole body: the response of the events' segmentation.
fn encode_whole(events: &[Output]) -> Result<Bytes, Fault> {
    let segmentation = events.iter().rev().find_map(|event| match event {
        Output::Segmentation(segmentation) => Some(segmentation),
        _ => None,
    });
    let segmentation = segmentation.ok_or_else(Fault::truncated)?;
    match response_of(segmentation).remove("response") {
        Some(Value::Object(response)) => json_bytes(&response),
        _ => Err(Fault::internal("a segmentation's response is no object")),
    }
}

/// Writes a stream of events, each as it comes, then its `[DONE]`.
#[derive(Debug)]
struct StreamEncoder;

/// One server-sent event of `v`, named by its `type`, as Meta writes them.
fn sse_event(v: &Value) -> String {
    respan_gateway_sse::event(v["type"].as_str(), v)
}

impl Encoder<Output> for StreamEncoder {
    fn encode(&mut self, event: &Output, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        let v = match event {
            Output::Delta(delta) => {
                let mut v = Map::new();
                v.insert("type".into(), DELTA.into());
                v.insert("delta".into(), delta.text.clone().into());
                merge_missing(&mut v, delta.native.fields::<Key>());
                Value::Object(v)
            }
            Output::Segmentation(segmentation) => {
                let mut v = response_of(segmentation);
                v.insert("type".into(), COMPLETED.into());
                Value::Object(v)
            }
            Output::Native(native) => match native.value::<Key>() {
                Some(v) => v.clone(),
                None => return Ok(()),
            },
            _ => return Ok(()),
        };
        frame(frames, |out| {
            out.extend_from_slice(sse_event(&v).as_bytes());
            Ok(())
        })
    }

    fn end(&mut self, end: Result<(), Fault>, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        end?;
        frames.push(Bytes::from_static(b"data: [DONE]\n\n"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(usage: Value) -> Value {
        let content = json!([{ "type": "output_text", "text": "<0f>0<|box;x1=1|>\n" }]);
        json!({
            "type": COMPLETED,
            "sequence_number": 9,
            "response": {
                "object": "response",
                "status": "completed",
                "output": [{ "type": "message", "content": content }],
                "usage": usage,
            },
        })
    }

    fn event(v: &Value) -> Vec<u8> {
        sse_event(v).into_bytes()
    }

    #[test]
    fn a_stream_is_its_deltas_then_its_segmentation_and_what_it_bills() {
        let (mut done, mut out) = (false, Vec::new());
        let created = json!({ "type": "response.created", "response": {} });
        let delta = json!({ "type": DELTA, "delta": "<0f>0<|box;x1=1|>\n", "content_index": 0 });
        let last = completed(json!({ "video_frames_processed": 171 }));
        for v in [&created, &delta, &last] {
            stream_event(&mut done, &event(v), &mut out).expect("an event");
        }
        assert!(done);
        let [
            Output::Native(_),
            Output::Delta(first),
            Output::Segmentation(whole),
            Output::Frames(171),
        ] = out.as_slice()
        else {
            panic!("events: {out:?}");
        };
        assert_eq!(first.text, "<0f>0<|box;x1=1|>\n");
        assert_eq!(whole.text, first.text);
        // A client is written each event as it came.
        let mut frames = Vec::new();
        for event in &out {
            StreamEncoder.encode(event, &mut frames).expect("a frame");
        }
        StreamEncoder.end(Ok(()), &mut frames).expect("an end");
        let written: Vec<Value> = (frames.iter())
            .filter_map(|frame| respan_gateway_sse::event_json(frame))
            .collect();
        assert_eq!(written, [created, delta, last]);
        assert_eq!(
            frames.last().map(|f| &f[..]),
            Some(&b"data: [DONE]\n\n"[..])
        );
    }

    #[test]
    fn a_whole_response_bills_its_images_and_is_written_as_it_came() {
        let response = completed(json!({ "images_processed": 1 }))["response"].take();
        let mut out = Vec::new();
        let fields = Map::from_iter([("response".to_owned(), response.clone())]);
        read_whole(fields, &mut out).expect("a response");
        assert!(matches!(
            out.as_slice(),
            [Output::Segmentation(_), Output::Images(1)]
        ));
        let body = encode_whole(&out).expect("a body");
        let written: Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(written, response);
    }

    #[test]
    fn a_response_that_failed_is_the_providers_fault() {
        let response = json!({ "status": "failed", "error": { "message": "no frames" } });
        let fields = Map::from_iter([("response".to_owned(), response)]);
        let fault = read_whole(fields, &mut Vec::new()).expect_err("a fault");
        assert_eq!(fault.message(), "no frames");
    }

    #[test]
    fn a_call_names_a_video_as_one() {
        let mut input = Input::new("car");
        let url = MediaSource::Url("https://a.example/v.mp4".into());
        input.media = Some(Media::new("video/*", url));
        let sent = write_input(&input);
        let part = &sent[0]["content"][1];
        assert_eq!(part["type"], "input_video");
        assert_eq!(part["video_url"], "https://a.example/v.mp4");
        assert_eq!(sent[0]["content"][0]["text"], "car");
    }
}
