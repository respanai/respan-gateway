//! OpenAI Images: `POST /images/generations` (JSON) and `POST
//! /images/edits` (a form, or JSON naming its images by URL), answered
//! whole in JSON or, if asked, as a stream of events.

use super::{
    Fields, Form, as_usage_extras, b64, bind_client, bind_provider, bytes_of, event_json,
    file_name, invalid, is_true, json_bytes, merge_missing, mime_of, missing, post_to, read_usage,
    rest_of, sends, sent_fields, set, sniff, sse_event, streams, take_count, take_integer,
    take_string, unb64, unix_now, unreadable, usage_extras, whole_json, write_field, write_usage,
};
use crate::edge::job_refused;
use crate::multipart::{self, Writer};
use respan_gateway_conversation::{Media, MediaSource, Usage};
use respan_gateway_conversation_http::fields::{data_url, media_url};
use respan_gateway_core::Provider;
use respan_gateway_core::{Connection, Fault, Format, Native};
use respan_gateway_http::bytes::{Bytes, BytesMut};
use respan_gateway_http::content;
use respan_gateway_http::http::{self, Method, request::Parts as RequestHead};
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{All, ClientIo, Decoder, Encoder, ProviderIo, Sse, Whole, native::Json};
use respan_gateway_http::{Connect, Upstream};
use respan_gateway_media::image::{Image, Input, Output, Start};
use serde_json::{Map, Value, json};

const NAME: &str = "openai-images";

type Key = crate::Own<OpenAiImages>;
const GENERATIONS: &str = "/images/generations";
const EDITS: &str = "/images/edits";

/// OpenAI Images, as OpenAI or a compatible vendor serves it: a `POST` to
/// a path ending in `/images/generations` or `/images/edits`.
///
/// An edit's images and mask are files of a form (`image`, or `image[]`
/// for several, and `mask`), or, in JSON, URLs (`images: [{"image_url"}]`,
/// `mask: {"image_url"}`); an image a client names by file id cannot be
/// relayed and is refused. A call writes an edit, a request with images, as
/// a form, or as JSON if an image or the mask is a URL, which a form cannot
/// hold.
///
/// A request's `model`, `prompt`, `n`, `size`, images and mask, and the
/// extra keys compatible vendors take under the kind's names,
/// `aspect_ratio`, `resolution`, `seed`, `negative_prompt` and
/// `output_format`, are typed; its other fields, such as its `quality` or
/// `user`, are its native fields.
///
/// A whole response decodes into a [`Start`] of its fields, `created` among
/// them, an [`Image`] per item of `data` (its `b64_json` decoded, or its
/// `url`, its other fields such as `revised_prompt` native), and its usage;
/// an image is of the answer's `output_format`, else of the type its bytes
/// say, else PNG. A stream decodes into a [`Start`] of its first image event's
/// fields, its `created_at` as `created`, an [`Image`] per completed image,
/// with its usage, and a partial image as a native event; a stream that ends
/// before the requested image count fails `truncated`. The stream stops
/// once that count is reached. Either is written to a client in the
/// framing it asked for, made now if no `created` says when; a whole body
/// has no partial images.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenAiImages;

impl OpenAiImages {
    /// The format's name, `openai-images`.
    pub const NAME: &'static str = NAME;
}

impl Format<ClientIo, Input, Output> for OpenAiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST
            && [GENERATIONS, EDITS]
                .iter()
                .any(|path| path_ends_with(request.uri(), path))
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        Ok(bind_client(io, decode_request, response_encoder))
    }
}

/// Its spec's: a bearer key, over HTTP, beside its base URL.
impl Upstream for OpenAiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for OpenAiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let stream = streams(&io, &[GENERATIONS, EDITS], |f| is_true(f.get("stream")));
        let owned = io.owns("provider");
        Ok(bind_provider(
            io,
            NAME,
            move |head, input| post(head, input, stream, owned),
            read_response,
        ))
    }
}

/// A client's request, an edit if to `/images/edits`.
fn decode_request(head: &RequestHead, form: &Form) -> Result<Input, Fault> {
    let edit = path_ends_with(&head.uri, EDITS);
    let Fields { mut map, files } = form.fields()?;
    let prompt = take_string(&mut map, "prompt")?.ok_or_else(|| missing("prompt"))?;
    let mut input = Input::new(prompt);
    input.model = take_string(&mut map, "model")?;
    input.count = take_count(&mut map, "n")?;
    input.size = take_string(&mut map, "size")?;
    input.aspect_ratio = take_string(&mut map, "aspect_ratio")?;
    input.resolution = take_string(&mut map, "resolution")?;
    input.seed = take_integer(&mut map, "seed")?;
    input.negative_prompt = take_string(&mut map, "negative_prompt")?;
    input.output_format = take_string(&mut map, "output_format")?;
    input.mask = match map.remove("mask") {
        None | Some(Value::Null) => None,
        Some(mask) => Some(linked(&mask, "mask")?),
    };
    map.remove("stream");
    for (name, media) in files {
        match name.as_str() {
            "image" if edit => input.images.push(media),
            "mask" if edit && input.mask.is_none() => input.mask = Some(media),
            _ => return Err(invalid(&name, "is not a file this endpoint takes")),
        }
    }
    if edit {
        if let Some(images) = map.remove("images") {
            let images = images
                .as_array()
                .ok_or_else(|| invalid("images", "must be a list"))?;
            for image in images {
                input.images.push(linked(image, "images")?);
            }
        }
        if input.images.is_empty() {
            return Err(missing("image"));
        }
    }
    input.native = Native::json::<Key>(map);
    Ok(input)
}

/// An image a JSON edit names by URL, `{"image_url": ..}`; a data URL is
/// its bytes.
fn linked(v: &Value, param: &str) -> Result<Media, Fault> {
    if v.get("file_id").is_some() {
        return Err(invalid(param, "names a file id, which cannot be relayed"));
    }
    let url = v["image_url"]
        .as_str()
        .ok_or_else(|| invalid(param, "must name an image_url"))?;
    if let Some((mime, bytes)) = data_url(url).map_err(|e| invalid(param, e.reason()))? {
        return Ok(Media::new(mime, MediaSource::Bytes(bytes.into())));
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let mime = mime_of(None, path, &[]);
    Ok(Media::new(mime, MediaSource::Url(url.to_owned())))
}

/// The call of `input`: a generation in JSON; an edit as a form, or in
/// JSON if an image or the mask is not bytes.
pub(crate) fn post(
    head: &mut RequestHead,
    input: &Input,
    stream: bool,
    owned: bool,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let mut v = fields(input, stream, owned);
    let count = match v.get("n") {
        Some(Value::String(count)) => count.trim().parse::<u32>().ok(),
        Some(count) => count.as_u64().and_then(|n| u32::try_from(n).ok()),
        None => None,
    };
    head.extensions
        .insert(ImageCount(count.unwrap_or(1).max(1)));
    if !input.is_edit() {
        post_to(head, GENERATIONS, "application/json")?;
        return Ok(sends(json_bytes(&v)?));
    }
    let mask = input.mask.as_ref().filter(|m| bytes_of(m).is_some());
    if (input.mask.is_some() && mask.is_none())
        || !input.images.iter().all(|media| bytes_of(media).is_some())
    {
        let link = |media: &Media| json!({ "image_url": media_url(media) });
        v.insert("images".into(), input.images.iter().map(link).collect());
        post_to(head, EDITS, "application/json")?;
        return Ok(sends(json_bytes(&v)?));
    }
    v.shift_remove("mask");
    let mut form = Writer::with_boundary(multipart::random_boundary());
    post_to(head, EDITS, &form.content_type())?;
    for (name, value) in &v {
        write_field(&mut form, name, value);
    }
    let name = match input.images.len() {
        1 => "image",
        _ => "image[]",
    };
    let files = input.images.iter().map(|media| (name, media));
    for (name, media) in files.chain(mask.into_iter().map(|mask| ("mask", mask))) {
        let bytes = bytes_of(media).cloned().unwrap_or_default();
        form.file(name, &file_name(media, "image"), &media.mime_type, &bytes);
    }
    Ok(sends(form.finish()))
}

/// The fields of a call but its images: its typed fields, then its native
/// ones.
fn fields(input: &Input, stream: bool, owned: bool) -> Map<String, Value> {
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    v.insert("prompt".into(), input.prompt.clone().into());
    set(&mut v, "n", input.count);
    set(&mut v, "size", input.size.clone());
    set(&mut v, "aspect_ratio", input.aspect_ratio.clone());
    set(&mut v, "resolution", input.resolution.clone());
    set(&mut v, "seed", input.seed);
    set(&mut v, "negative_prompt", input.negative_prompt.clone());
    set(&mut v, "output_format", input.output_format.clone());
    if let Some(mask) = &input.mask {
        v.insert("mask".into(), json!({ "image_url": media_url(mask) }));
    }
    merge_missing(&mut v, &sent_fields(input.native.fields::<Key>(), owned));
    if stream {
        v.insert("stream".into(), true.into());
    }
    v
}

#[derive(Clone, Copy)]
struct ImageCount(u32);

/// The decoder of a provider's answer of `head`: a stream of events, or one
/// JSON body.
fn read_response(
    head: &http::response::Parts,
    request: &http::Request<Bytes>,
) -> Option<Box<dyn Decoder<Output>>> {
    Some(match content::is_stream(head) {
        true => Box::new(Sse::new(Streamed {
            shared: None,
            remaining: request
                .extensions()
                .get::<ImageCount>()
                .map_or(1, |count| count.0),
        })),
        false => Box::new(Whole::new(decode_whole)),
    })
}

impl Decoder<Output> for Streamed {
    fn decode(&mut self, raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.event(&raw, out)
    }

    fn end(&mut self, end: Result<(), Fault>, _: &mut Vec<Output>) -> Result<(), Fault> {
        end?;
        if self.done() {
            Ok(())
        } else {
            Err(Fault::truncated())
        }
    }

    fn done(&self) -> bool {
        self.remaining == 0
    }
}

/// The events of a whole JSON response.
pub(crate) fn decode_whole(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let raw_body = raw.clone();
    let v = whole_json(NAME, raw, |v| v["data"].is_array())?;
    let Some(images) = v["data"].as_array().filter(|images| !images.is_empty()) else {
        job_refused(&raw_body, &v, None)?;
        return Err(unreadable(NAME, "holds no images"));
    };
    let format = v["output_format"].as_str();
    let mut start = Start::default();
    start.native = Native::json::<Key>(rest_of(&v, &["data", "usage"]));
    out.push(Output::Start(start));
    for item in images {
        let mut image = Image::new(media_of(item, format)?);
        image.native = Native::json::<Key>(rest_of(item, &["b64_json", "url"]));
        out.push(Output::Image(image));
    }
    read_usage_into(&v["usage"], out)
}

/// The events of a usage object, if `u` is one.
fn read_usage_into(u: &Value, out: &mut Vec<Output>) -> Result<(), Fault> {
    if u.is_object() {
        let (usage, extras) = read_usage(u, &[])?;
        out.push(Output::Usage(usage));
        out.extend(usage_extras::<Key>(extras).map(Output::Native));
    }
    Ok(())
}

/// The image of an item or event `v`, of file format `format`; of none,
/// the type its bytes say, else PNG.
fn media_of(v: &Value, format: Option<&str>) -> Result<Media, Fault> {
    let typed = |format: &str| match format {
        "jpg" | "jpeg" => "image/jpeg".to_owned(),
        other => format!("image/{other}"),
    };
    let mime = |bytes: &[u8]| {
        let sniffed = || {
            sniff(bytes)
                .filter(|m| m.starts_with("image/"))
                .map(Into::into)
        };
        format
            .map(typed)
            .or_else(sniffed)
            .unwrap_or_else(|| typed("png"))
    };
    match (v["b64_json"].as_str(), v["url"].as_str()) {
        (Some(data), _) => {
            let bytes =
                unb64(data).ok_or_else(|| unreadable(NAME, "holds an image not in base64"))?;
            Ok(Media::new(mime(&bytes), MediaSource::Bytes(bytes)))
        }
        (None, Some(url)) => Ok(Media::new(mime(&[]), MediaSource::Url(url.to_owned()))),
        (None, None) => Err(unreadable(NAME, "holds an image with no b64_json or url")),
    }
}

/// The fields of a stream's image event that say the image itself.
const EVENT_FIELDS: &[&str] = &[
    "type",
    "b64_json",
    "url",
    "created_at",
    "partial_image_index",
    "usage",
];

/// Reads a stream: its first image event's other fields are its [`Start`]'s,
/// and a later one keeps those it says otherwise.
#[derive(Debug)]
struct Streamed {
    shared: Option<Map<String, Value>>,
    remaining: u32,
}

impl Streamed {
    fn event(&mut self, raw: &[u8], out: &mut Vec<Output>) -> Result<(), Fault> {
        let Some(v) = event_json(NAME, raw)? else {
            return Ok(());
        };
        let kind = v["type"].as_str().unwrap_or_default();
        let (_, step) = kind.split_once('.').unwrap_or_default();
        let ours = kind.starts_with("image_generation.") || kind.starts_with("image_edit.");
        let mut fields = rest_of(&v, EVENT_FIELDS);
        match &self.shared {
            _ if !ours || !matches!(step, "partial_image" | "completed") => {}
            None => {
                set(&mut fields, "created", v["created_at"].as_u64());
                let shared = std::mem::take(&mut fields);
                let mut start = Start::default();
                start.native = Native::json::<Key>(shared.clone());
                self.shared = Some(shared);
                out.push(Output::Start(start));
            }
            Some(shared) => fields.retain(|k, value| shared.get(k) != Some(value)),
        }
        // A preview, as another event, is OpenAI's alone: written as it is.
        if !ours || step != "completed" {
            out.push(Output::Native(Native::json::<Key>(v)));
            return Ok(());
        }
        let mut image = Image::new(media_of(&v, v["output_format"].as_str())?);
        image.native = Native::json::<Key>(fields);
        out.push(Output::Image(image));
        self.remaining = self.remaining.saturating_sub(1);
        read_usage_into(&v["usage"], out)
    }
}

/// The encoder of a response to a client's `request`, in the framing it
/// asked for.
fn response_encoder(
    request: &http::Request<Bytes>,
    asked: &Map<String, Value>,
    head: &mut http::response::Parts,
) -> Box<dyn Encoder<Output>> {
    if !is_true(asked.get("stream")) {
        super::content_type(head, "application/json");
        return Box::new(All::new(encode_whole));
    }
    super::content_type(head, "text/event-stream");
    let prefix = match path_ends_with(request.uri(), EDITS) {
        true => "image_edit",
        false => "image_generation",
    };
    Box::new(StreamEncoder {
        prefix,
        created: unix_now().into(),
        shared: Map::new(),
        pending: None,
        usage: None,
        extras: Map::new(),
    })
}

/// An image's data item or event fields: its bytes, or its URL.
fn image_fields(media: &Media, native: &Native) -> Map<String, Value> {
    let mut v = Map::new();
    match &media.source {
        MediaSource::Bytes(bytes) => v.insert("b64_json".into(), b64(bytes).into()),
        MediaSource::Url(url) => v.insert("url".into(), url.clone().into()),
    };
    merge_missing(&mut v, native.fields::<Key>());
    v
}

/// A whole response of `events`.
fn encode_whole(events: &[Output]) -> Result<Bytes, Fault> {
    let (mut start, mut data, mut usage, mut extras) = (None, Vec::new(), None, Map::new());
    for event in events {
        match event {
            Output::Start(s) => start = Some(s),
            Output::Image(image) => {
                data.push(Value::Object(image_fields(&image.media, &image.native)))
            }
            Output::Usage(u) => *usage.get_or_insert_with(Usage::default) += u,
            // A body has no place for another event.
            Output::Native(n) => {
                if let Some(more) = n.value::<Key>().and_then(as_usage_extras) {
                    merge_missing(&mut extras, more);
                }
            }
            _ => {}
        }
    }
    let mut native = start
        .map(|s| s.native.fields::<Key>().clone())
        .unwrap_or_default();
    let created = native.shift_remove("created").unwrap_or(unix_now().into());
    let mut body = Map::new();
    body.insert("created".into(), created);
    body.insert("data".into(), data.into());
    if let Some(usage) = usage {
        let mut u = write_usage(&usage);
        merge_missing(&mut u, &extras);
        body.insert("usage".into(), u.into());
    }
    merge_missing(&mut body, &native);
    json_bytes(&body)
}

/// Writes a stream of events in order: a native event at once, and a
/// completed image when the next event that is not its usage comes or the
/// stream ends, with the usage reported until then.
struct StreamEncoder {
    prefix: &'static str,
    created: Value,
    shared: Map<String, Value>,
    pending: Option<Map<String, Value>>,
    usage: Option<Usage>,
    extras: Map<String, Value>,
}

impl StreamEncoder {
    fn flush(&mut self, out: &mut BytesMut) {
        let Some(mut v) = self.pending.take() else {
            return;
        };
        if let Some(usage) = self.usage.take() {
            let mut u = write_usage(&usage);
            merge_missing(&mut u, &std::mem::take(&mut self.extras));
            v.insert("usage".into(), u.into());
        }
        out.extend_from_slice(sse_event(&Value::Object(v)).as_bytes());
    }
}

impl StreamEncoder {
    fn encode_into(&mut self, event: &Output, out: &mut BytesMut) -> Result<(), Fault> {
        match event {
            Output::Start(start) => {
                self.shared = start.native.fields::<Key>().clone();
                if let Some(created) = self.shared.shift_remove("created") {
                    self.created = created;
                }
            }
            Output::Image(image) => {
                self.flush(out);
                let mut v = Map::new();
                v.insert("type".into(), format!("{}.completed", self.prefix).into());
                merge_missing(&mut v, &image_fields(&image.media, &image.native));
                v.insert("created_at".into(), self.created.clone());
                merge_missing(&mut v, &self.shared);
                self.pending = Some(v);
            }
            Output::Usage(u) => *self.usage.get_or_insert_with(Usage::default) += u,
            Output::Native(n) => {
                if let Some(v) = n.value::<Key>() {
                    match as_usage_extras(v) {
                        Some(more) => merge_missing(&mut self.extras, more),
                        None => {
                            self.flush(out);
                            out.extend_from_slice(sse_event(v).as_bytes());
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn end_into(&mut self, end: &Result<(), Fault>, out: &mut BytesMut) -> Result<(), Fault> {
        self.flush(out);
        end.clone()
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
    use futures::{SinkExt, StreamExt, TryStreamExt, executor::block_on, stream};
    use respan_gateway_core::{EventStream, Extensions, FaultKind};
    use respan_gateway_http::{Body, connect};

    #[test]
    fn a_whole_response_without_images_is_an_upstream_fault() {
        for body in [
            json!({"created": 1, "data": []}),
            json!({"created": 1, "data": [], "usage": {"input_tokens": 4, "output_tokens": 0}}),
        ] {
            let mut events = Vec::new();
            let fault = decode_whole(Bytes::from(body.to_string()), &mut events)
                .expect_err("a response without images must fail");
            assert!(fault.is(FaultKind::Provider));
            assert!(events.is_empty());
        }
        let error =
            json!({"created": 1, "data": [], "error": {"message": "content policy violation"}});
        let mut events = Vec::new();
        let fault = decode_whole(Bytes::from(error.to_string()), &mut events)
            .expect_err("a provider error with empty data must fail");
        assert!(
            fault.message().contains("content policy violation"),
            "{fault}"
        );
        assert!(events.is_empty());
    }

    fn edit(body: Value) -> Result<Input, Fault> {
        request(EDITS, body)
    }

    fn generation(body: Value) -> Result<Input, Fault> {
        request(GENERATIONS, body)
    }

    fn request(path: &str, body: Value) -> Result<Input, Fault> {
        let head = http::Request::post(path).body(()).unwrap_or_default();
        let (head, raw) = (head.into_parts().0, Bytes::from(body.to_string()));
        let form = Form {
            headers: &head.headers,
            raw: &raw,
            original: None,
        };
        decode_request(&head, &form)
    }

    #[test]
    fn an_image_of_no_output_format_is_of_the_type_its_bytes_say() {
        let mut out = Vec::new();
        let webp = r#"{"created": 1, "data": [{"b64_json": "UklGRvoKAABXRUJQVlA4"}]}"#;
        decode_whole(Bytes::from_static(webp.as_bytes()), &mut out).expect("read");
        let typed = |out: &[Output]| match out.get(1) {
            Some(Output::Image(image)) => image.media.mime_type.clone(),
            _ => String::new(),
        };
        assert_eq!(typed(&out), "image/webp");
        let said = r#"{"created": 1, "output_format": "jpeg", "data": [{"b64_json": "UklGRvoKAABXRUJQVlA4"}]}"#;
        out.clear();
        decode_whole(Bytes::from_static(said.as_bytes()), &mut out).expect("read");
        assert_eq!(typed(&out), "image/jpeg", "as the answer says");
    }

    #[test]
    fn the_kinds_extra_keys_are_typed_and_written_back() {
        let body = json!({
            "prompt": "a fox", "size": "1024x1024", "aspect_ratio": "16:9",
            "resolution": "2K", "seed": "7", "negative_prompt": "blur",
            "output_format": "webp", "quality": "high",
        });
        let input = generation(body.clone()).expect("a generation");
        assert_eq!(input.aspect_ratio.as_deref(), Some("16:9"));
        assert_eq!(input.resolution.as_deref(), Some("2K"));
        assert_eq!(input.seed, Some(7));
        assert_eq!(input.negative_prompt.as_deref(), Some("blur"));
        assert_eq!(input.output_format.as_deref(), Some("webp"));
        let native = Value::Object(input.native.fields::<Key>().clone());
        assert_eq!(native, json!({"quality": "high"}));
        let written = Value::Object(fields(&input, false, false));
        assert_eq!(written["aspect_ratio"], "16:9");
        assert_eq!(written["seed"], 7);
        assert_eq!(written["quality"], "high");
        assert!(generation(json!({"prompt": "p", "seed": "x"})).is_err());
    }

    #[test]
    fn a_json_edit_names_its_images_by_url_and_is_written_so() {
        let body = json!({
            "prompt": "p",
            "images": [
                {"image_url": "data:image/png;base64,iVBO"},
                {"image_url": "https://x.test/a.webp?s=1"},
            ],
            "mask": {"image_url": "data:image/png;base64,bWFzaw=="},
            "quality": "high",
        });
        let mut input = edit(body.clone()).expect("an edit");
        let first = MediaSource::Bytes(Bytes::from_static(b"\x89PN"));
        assert_eq!(input.images[0].source, first);
        assert_eq!(input.images[1].mime_type, "image/webp");
        let native = input.native.fields::<Key>().clone();
        assert_eq!(Value::Object(native), json!({"quality": "high"}));
        assert_eq!(
            input.mask.as_ref().map(|m| m.source.clone()),
            Some(MediaSource::Bytes(Bytes::from_static(b"mask")))
        );
        let mut head = http::Request::new(()).into_parts().0;
        let encoder = post(&mut head, &input, false, false).expect("a call");
        assert_eq!(head.uri.path(), EDITS);
        assert_eq!(head.headers[http::header::CONTENT_TYPE], "application/json");
        let written = {
            let mut encoder = encoder;
            encoder.encode_all(std::slice::from_ref(&input))
        }
        .expect("a body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(written, body);
        // Of bytes alone, it is a form, its mask a file.
        input.images.pop();
        let mut encoder = post(&mut head, &input, false, false).expect("a call");
        let written = encoder.encode_all(&[input]).unwrap_or_default();
        let written = String::from_utf8_lossy(&written);
        assert!(
            written.contains(
                "name=\"mask\"; filename=\"image.png\"\r\nContent-Type: image/png\r\n\r\nmask"
            ),
            "{written}"
        );
    }

    #[test]
    fn a_stream_of_two_images_is_written_in_order() {
        let image = |data: &'static [u8]| {
            let media = Media::new("image/png", MediaSource::Bytes(Bytes::from_static(data)));
            Output::Image(Image::new(media))
        };
        let partial = || {
            let v = json!({"type": "image_generation.partial_image", "b64_json": "YQ=="});
            Output::Native(Native::json::<Key>(v))
        };
        let mut start = Start::default();
        start.native = Native::json::<Key>(Map::from_iter([("created".into(), json!(1))]));
        let events = [
            Output::Start(start),
            partial(),
            image(b"a"),
            Output::Usage(Usage::new(1, 2)),
            partial(),
            image(b"b"),
            Output::Usage(Usage::new(3, 4)),
        ];
        let encoder = Box::new(StreamEncoder {
            prefix: "image_generation",
            created: Value::Null,
            shared: Map::new(),
            pending: None,
            usage: None,
            extras: Map::new(),
        });
        let written = {
            let mut encoder: Box<dyn Encoder<Output>> = encoder;
            encoder.encode_all(&events)
        }
        .expect("a stream");
        let written = String::from_utf8_lossy(&written);
        let seen: Vec<(String, u64, Value)> = written
            .split("\n\n")
            .filter_map(|e| serde_json::from_str::<Value>(e.strip_prefix("data: ")?).ok())
            .map(|v| {
                let kind = v["type"].as_str().unwrap_or_default().to_owned();
                let used = v["usage"]["input_tokens"].as_u64().unwrap_or(0);
                (kind, used, v["created_at"].clone())
            })
            .collect();
        let want = [
            ("image_generation.partial_image", 0, Value::Null),
            ("image_generation.completed", 1, json!(1)),
            ("image_generation.partial_image", 0, Value::Null),
            ("image_generation.completed", 3, json!(1)),
        ];
        assert_eq!(seen, want.map(|(k, n, at)| (k.to_owned(), n, at)));
    }

    const IMAGE_A: &str = concat!(
        "data: {\"type\":\"image_generation.completed\",",
        "\"b64_json\":\"YQ==\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}\n\n"
    );
    const IMAGE_B: &str =
        "data: {\"type\":\"image_generation.completed\",\"b64_json\":\"Yg==\"}\n\n";
    const TRAILING_ERROR: &str =
        "data: {\"type\":\"error\",\"error\":{\"message\":\"after completion\"}}\n\n";

    fn image_stream(
        count: Option<u32>,
        native_count: Option<u32>,
        chunks: &'static [&'static str],
        forbid_more_polls: bool,
    ) -> EventStream<Output> {
        let send = move |request: http::Request<Body>| async move {
            let encoded = request.body().full_bytes().expect("read the image request");
            let request: Value = serde_json::from_slice(encoded).expect("JSON image request");
            assert_eq!(request["n"], json!(count.or(native_count)));
            let frames = stream::iter(
                chunks
                    .iter()
                    .map(|chunk| Ok(Bytes::from_static(chunk.as_bytes()))),
            );
            let body = if forbid_more_polls {
                Body::stream(frames.chain(stream::poll_fn(|_| {
                    panic!("the image stream read past the final completion")
                })))
            } else {
                Body::stream(frames)
            };
            let response = http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(body)
                .expect("an image response");
            Ok((response, None))
        };
        let io = connect(send, 1024)(Extensions::new());
        let (incoming, mut outgoing) = OpenAiImages.bind(io).expect("bind the format");
        let mut input = Input::new("a prompt");
        input.count = count;
        if let Some(n) = native_count {
            input.native = Native::json::<Key>(Map::from_iter([("n".into(), json!(n))]));
        }
        outgoing
            .prepare(&mut EventStream::single(input))
            .expect("prepare the request");
        let (answer, sent) = block_on(async { futures::join!(incoming, outgoing.close()) });
        sent.expect("send the request");
        answer.expect("open the response")
    }

    #[test]
    fn a_completed_image_ignores_a_trailing_error() {
        let events = block_on(
            image_stream(None, None, &[IMAGE_A, TRAILING_ERROR], false).try_collect::<Vec<_>>(),
        )
        .expect("the completed image succeeds");
        assert!(matches!(
            events.as_slice(),
            [Output::Start(_), Output::Image(_), Output::Usage(_)]
        ));
    }

    #[test]
    fn a_two_image_stream_finishes_without_waiting_for_eof() {
        for (count, native_count) in [(Some(2), None), (None, Some(2))] {
            let events = block_on(
                image_stream(count, native_count, &[IMAGE_A, IMAGE_B], true)
                    .try_collect::<Vec<_>>(),
            )
            .expect("both images succeed");
            let images: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    Output::Image(image) => Some(&image.media.source),
                    _ => None,
                })
                .collect();
            assert_eq!(
                images,
                [
                    &MediaSource::Bytes(Bytes::from_static(b"a")),
                    &MediaSource::Bytes(Bytes::from_static(b"b")),
                ]
            );
        }
    }

    #[test]
    fn an_image_stream_cut_before_completion_is_truncated() {
        for (count, frames) in [(None, &[][..]), (Some(2), &[IMAGE_A][..])] {
            let fault = block_on(image_stream(count, None, frames, false).try_collect::<Vec<_>>())
                .expect_err("not all requested images arrived");
            assert_eq!(fault.to_string(), Fault::truncated().to_string());
        }
    }

    #[test]
    fn an_image_named_by_file_id_is_refused() {
        let refused = edit(json!({"prompt": "p", "images": [{"file_id": "file-1"}]}));
        assert!(refused.is_err_and(|f| f.is(FaultKind::Client)));
    }
}
