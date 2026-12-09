//! Meta's Segment Anything models through `POST /responses`: a format of the
//! [`segmentation`](respan_gateway_media::segmentation) kind,
//! [`MetaSegmentations`].

use crate::edge::{bind_provider, ended_events, frame, posts};
use crate::openai::{
    Form, bind_client, content_type, event_json, is_true, json_bytes, sent_fields, streams,
    take_string, whole_json,
};
use respan_gateway_conversation::{Media, MediaSource};
use respan_gateway_conversation_http::fields::{
    data_url, invalid, media_url, merge_missing, rest_of, set,
};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, Method, request::Parts as RequestHead};
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{All, ClientIo, Connect, Decoder, Encoder, ProviderIo, Upstream, Whole};
use respan_gateway_http::{content, native::Json};
use respan_gateway_media::segmentation::{Delta, Input, Output, Segmentation};
use serde_json::{Map, Value, json};

const NAME: &str = "meta-segmentations";

type Key = crate::Own<MetaSegmentations>;
const RESPONSES: &str = "/responses";
const DELTA: &str = "response.output_text.delta";
const COMPLETED: &str = "response.completed";

/// Meta's Segment Anything models (`sam-3.1`), as its Responses API serves
/// them: a `POST` of JSON to a path ending in `/responses`, its `input` one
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
}

impl Format<ClientIo, Input, Output> for MetaSegmentations {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), RESPONSES)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        Ok(bind_client(io, decode_request, response_encoder))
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
        let stream = streams(&io, &[RESPONSES], |f| is_true(f.get("stream")));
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

/// A client's request.
fn decode_request(_: &RequestHead, form: &Form) -> Result<Input, Fault> {
    let mut map = form.fields()?.map;
    let model = take_string(&mut map, "model")?;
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
    let response = &fields["response"];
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
fn response_encoder(
    _request: &http::Request<Bytes>,
    asked: &Map<String, Value>,
    head: &mut http::response::Parts,
) -> Box<dyn Encoder<Output>> {
    match is_true(asked.get("stream")) {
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
