//! Ideogram's image generation, a generation run to its end: a provider
//! format of the [`image`](respan_gateway_media::image) kind,
//! [`IdeogramImages`].

use crate::Natives;
use crate::edge::{
    Aspect, Step, bind_waited, dimensions, gets, named_aspect, posts, sends, unsupported,
};
use crate::multipart::{self, Writer};
use crate::openai::{OpenAiImages, file_name};
use crate::options::{Setting, pass};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use respan_gateway_conversation::{Media, MediaSource};
use respan_gateway_conversation_http::fields::{invalid, merge_missing, set};
use respan_gateway_core::{Connection, ErrorCode, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::Method;
use respan_gateway_http::http::header::{CONTENT_TYPE, HeaderValue};
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::{escape, set_path};
use respan_gateway_http::{Connect, Encoder, KeyIn, ProviderIo, Reach, Upstream, native::Json};
use respan_gateway_media::image::{Image, Input, Output, Start};
use respan_gateway_media::video;
use serde_json::{Map, Value, json};
use std::borrow::Cow;

const NAME: &str = "ideogram-images";

type Key = crate::Own<IdeogramImages>;

/// The shapes Ideogram draws, as it spells each.
const SHAPES: [Aspect; 17] = [
    ("1x3", 1, 3),
    ("3x1", 3, 1),
    ("1x2", 1, 2),
    ("2x1", 2, 1),
    ("9x16", 9, 16),
    ("16x9", 16, 9),
    ("10x16", 10, 16),
    ("16x10", 16, 10),
    ("2x3", 2, 3),
    ("3x2", 3, 2),
    ("3x4", 3, 4),
    ("4x3", 4, 3),
    ("4x5", 4, 5),
    ("5x4", 5, 4),
    ("1x1", 1, 1),
    ("1x4", 1, 4),
    ("4x1", 4, 1),
];

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 7] = [
    ("magic_prompt", &[]),
    ("background", &[]),
    ("style_type", &[]),
    ("style_preset", &[]),
    ("style_codes", &[]),
    ("image_weight", &[]),
    ("enable_copyright_detection", &[]),
];

/// Ideogram's models on its own API, as a provider only. Each model is an
/// endpoint, `POST /image/generate/{model}` (`/image/generate/ideogram-4-6`),
/// asked to answer at once (`async`) with a `generation_id`:
/// `GET /generations/{generation_id}` is read until the generation ends,
/// within the call, so its client waits as for any other image. The key
/// goes in `Api-Key`.
///
/// A request needs a model. Its prompt is the `prompt`, its count the
/// `num_images`, and its `seed` and `negative_prompt` go as they are. The
/// images to edit go as files, in a form: Ideogram 4.5 and 4.6 take them at
/// the same endpoint, as `images`, with a mask as `mask`; an Ideogram
/// Vector model, at `/svg/generate/{model}`, as `images`; any other model
/// takes one, the `image` of `/image/remix/{model}`, or of
/// `/image/inpaint/{model}` with a mask. A mask goes as it is: Ideogram
/// reads its black as what to redraw. A `size` goes as it is for Ideogram
/// 4.5 and 4.6; it is the `resolution` of the others, or, for Ideogram 2,
/// the transparent models and the vector ones, which take no sides, the
/// `aspect_ratio` nearest it of those the model draws, and is refused,
/// 400, where none is near; `auto` sends none there. An `aspect_ratio`,
/// which Ideogram takes with no `resolution`, is sent without the `size`,
/// as Ideogram spells one, `16x9`, and a `resolution` as it is. An OpenAI
/// client's `quality` and `background`, but `auto`, go as they are; for a
/// model but Ideogram 4.5, 4.6 and the vector ones, which takes a
/// `rendering_speed` and no `quality`, a `quality` of `low`, `medium` or
/// `high` is its `turbo`, `default` or `quality`, and another is refused,
/// 400. The native fields of this format fill what those do not say.
/// An image by URL, which Ideogram does not read, a second image for a
/// model that takes one, a mask with no image, an `aspect_ratio` or a
/// `resolution` for Ideogram 4.5 and 4.6, which read neither, an
/// `output_format`, and a `response_format` but `url` are refused, 400,
/// before the call.
///
/// A generation is `pending` until it is `completed`: its images are the
/// `url` of each of its `data`, which Ideogram keeps for a while. An image
/// that did not pass its safety check has none and is left out; where none
/// did, and for a generation that `failed` as `content_policy_violation`,
/// the answer is a 400 coded `content_filter`; any other failure is a 502.
/// What the generation was charged, its `usage_cost_usd_micros`, where
/// Ideogram reports it, is a native `{"usage": {..}}` after the images.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`magic_prompt`, `background`, `style_type`,
/// `style_preset`, `style_codes`, `image_weight`,
/// `enable_copyright_detection`), which join the body;
/// another key, or one a field the request already maps holds, is refused,
/// 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdeogramImages;

impl IdeogramImages {
    /// The format's name, `ideogram-images`.
    pub const NAME: &'static str = NAME;
}

/// Its spec's: the key in `Api-Key`, over HTTP.
impl Upstream for IdeogramImages {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("api-key")
    }

    fn reach(&self) -> Reach {
        Reach::Http { follow: None }
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for IdeogramImages {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let post =
            move |head: &mut RequestHead, input: &Input| call(head, input, vendor.as_deref());
        Ok(bind_waited(io, NAME, post, poll, read))
    }
}

/// The poll of a generation, known by its id.
fn poll(
    head: &mut RequestHead,
    input: &video::Input,
) -> Result<Box<dyn Encoder<video::Input>>, Fault> {
    match input {
        video::Input::Retrieve { id } => gets(head, &format!("/generations/{}", escape(id))),
        _ => Err(unsupported("Ideogram", input)),
    }
}

/// Whether `model` draws vectors, at its own endpoint.
fn is_vector(model: &str) -> bool {
    model.starts_with("ideogram-vector")
}

/// Whether `model` takes the images to edit as a list, where it generates.
fn is_listed(model: &str) -> bool {
    model.starts_with("ideogram-4-5") || model.starts_with("ideogram-4-6") || is_vector(model)
}

/// Whether `model` takes a shape and no width and height.
fn is_shaped(model: &str) -> bool {
    model.starts_with("ideogram-2") || model.ends_with("-transparent") || is_vector(model)
}

/// The path of the endpoint, below the base URL, that runs `input` on
/// `model`: `/image/generate/ideogram-4-6`.
fn endpoint(model: &str, input: &Input) -> String {
    let action = match (
        is_vector(model),
        input.images.is_empty() || is_listed(model),
    ) {
        (true, _) => "svg/generate",
        (false, true) => "image/generate",
        (false, false) if input.mask.is_some() => "image/inpaint",
        (false, false) => "image/remix",
    };
    format!("/{action}/{}", escape(model))
}

/// The call for `input`, of a client that named `vendor`: JSON, or a form
/// where it has images.
fn call(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let model = input.model.as_deref().filter(|model| !model.is_empty());
    let model =
        model.ok_or_else(|| Fault::bad_request("an image needs a model, such as ideogram-4-6"))?;
    let v = body(input, model, vendor)?;
    let path = endpoint(model, input);
    if input.images.is_empty() {
        return posts(head, &path, &v);
    }
    let name = match is_listed(model) {
        true => "images",
        false => "image",
    };
    let files = input.images.iter().map(|media| (name, media));
    let mut form = Writer::with_boundary(multipart::random_boundary());
    for (name, value) in &v {
        write_field(&mut form, name, value);
    }
    for (name, media) in files.chain(input.mask.iter().map(|mask| ("mask", mask))) {
        let bytes = bytes_of(name, media)?;
        form.file(name, &file_name(media, name), &media.mime_type, &bytes);
    }
    let content_type = HeaderValue::from_str(&form.content_type())
        .map_err(|e| Fault::internal("a content type is no header").with_source(e))?;
    head.method = Method::POST;
    set_path(head, &path)?;
    head.headers.insert(CONTENT_TYPE, content_type);
    Ok(sends(form.finish()))
}

/// The fields of a call for `input` on `model` but its files, of a client
/// that named `vendor`.
fn body(input: &Input, model: &str, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let native = OpenAiImages::fields(&input.native);
    if input.mask.is_some() && input.images.is_empty() {
        return Err(invalid("mask", "needs an image to edit"));
    }
    if input.images.len() > 1 && !is_listed(model) {
        return Err(invalid("image", "must be one for this model"));
    }
    if is_listed(model) && !is_vector(model) {
        for (param, said) in [
            ("aspect_ratio", &input.aspect_ratio),
            ("resolution", &input.resolution),
        ] {
            if said.is_some() {
                return Err(invalid(
                    param,
                    "is not taken by this model, which takes a size",
                ));
            }
        }
    }
    if input.output_format.is_some() {
        return Err(invalid("output_format", "is not taken by Ideogram"));
    }
    if native.get("response_format").is_some_and(|f| f != "url") {
        return Err(invalid(
            "response_format",
            "must be url: Ideogram answers an image by URL",
        ));
    }
    let mut v = Map::new();
    v.insert("prompt".into(), input.prompt.clone().into());
    set(&mut v, "num_images", input.count);
    set(&mut v, "seed", input.seed);
    set(&mut v, "negative_prompt", input.negative_prompt.clone());
    let ratio = input.aspect_ratio.as_deref().map(|r| r.replace(':', "x"));
    set(&mut v, "aspect_ratio", ratio);
    set(&mut v, "resolution", input.resolution.clone());
    match input.size.as_deref() {
        Some(size) if is_listed(model) && !is_vector(model) => set(&mut v, "size", Some(size)),
        Some(size) if size != "auto" => {
            dimensions(size).ok_or_else(|| invalid("size", "must be WIDTHxHEIGHT"))?;
            let shape = match (input.aspect_ratio.is_some(), is_shaped(model)) {
                (true, _) => None,
                (false, true) => named_aspect(size, shapes(model), "Ideogram")?,
                (false, false) => {
                    v.entry("resolution").or_insert_with(|| size.into());
                    None
                }
            };
            set(&mut v, "aspect_ratio", shape.map(|((name, ..), _)| name));
        }
        _ => {}
    }
    let quality = native.get("quality").filter(|said| *said != "auto");
    match quality.map(|said| (said, is_listed(model))) {
        Some((said, true)) => set(&mut v, "quality", Some(said.clone())),
        Some((said, false)) => {
            let speed = match said.as_str() {
                Some("low") => "turbo",
                Some("medium") => "default",
                Some("high") => "quality",
                _ => return Err(invalid("quality", "must be low, medium or high")),
            };
            v.insert("rendering_speed".into(), speed.into());
        }
        None => {}
    }
    let background = native.get("background").filter(|said| *said != "auto");
    set(&mut v, "background", background.cloned());
    if !is_vector(model) {
        v.insert("async".into(), true.into());
    }
    pass::<OpenAiImages>(&input.native, vendor, "Ideogram image", &OPTIONS, &mut v)?;
    merge_missing(&mut v, input.native.fields::<Key>());
    Ok(v)
}

/// Add the field `name` of `value` to `form`: a list as one field for each
/// of its items, as Ideogram reads one.
fn write_field(form: &mut Writer, name: &str, value: &Value) {
    match value {
        Value::Null => {}
        Value::String(s) => form.text(name, s),
        Value::Array(items) => items.iter().for_each(|item| write_field(form, name, item)),
        v => form.text(name, &v.to_string()),
    }
}

/// The bytes of `media`, the file of the field `name`: its own, or a data
/// URL's. Ideogram reads no other URL, which is refused.
fn bytes_of<'a>(name: &str, media: &'a Media) -> Result<Cow<'a, [u8]>, Fault> {
    let refused = || invalid(name, "must be bytes or a data URL: Ideogram reads no URL");
    match &media.source {
        MediaSource::Bytes(bytes) => Ok(Cow::Borrowed(bytes)),
        MediaSource::Url(url) => {
            let data = url
                .strip_prefix("data:")
                .and_then(|d| d.split_once(";base64,"));
            let (_, data) = data.ok_or_else(refused)?;
            STANDARD.decode(data).map(Cow::Owned).map_err(|_| refused())
        }
    }
}

/// The shapes `model` draws: Ideogram 4 and Vector, the last two as well.
fn shapes(model: &str) -> &'static [Aspect] {
    match model.starts_with("ideogram-4") || is_vector(model) {
        true => &SHAPES,
        false => SHAPES.split_at(15).0,
    }
}

/// What an answer `raw` says: a generation made; one not ended; its images
/// once completed; or its failure.
fn read(raw: Bytes) -> Result<Step<Output>, Fault> {
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    match (v["status"].as_str(), v["generation_id"].as_str()) {
        (Some("pending"), _) => Ok(Step::Pending),
        (Some("completed"), _) => drawn(&v),
        (Some("failed"), _) => {
            let why = v["failure_reason"].as_str().unwrap_or("failed");
            let fault = format!("Ideogram's generation failed: {why}");
            Err(match why {
                "content_policy_violation" => refused(fault),
                _ => Fault::upstream(fault),
            })
        }
        (Some(other), _) => Err(Fault::upstream(format!(
            "Ideogram's generation ended as '{other}'"
        ))),
        (None, _) if v["data"].is_array() => drawn(&v),
        (None, Some(id)) => Ok(Step::Wait(id.to_owned())),
        (None, None) => Err(Fault::upstream(
            "Ideogram's answer names no generation and no status",
        )),
    }
}

/// The outputs of a completed generation `v`: its images that passed the
/// safety check, then what it was charged, if it says.
fn drawn(v: &Value) -> Result<Step<Output>, Fault> {
    let mut outputs = vec![Output::Start(Start::default())];
    for item in v["data"].as_array().into_iter().flatten() {
        if let Some(at) = item["url"].as_str().filter(|at| !at.is_empty()) {
            let mime = item["mime_type"].as_str().unwrap_or_else(|| mime_of(at));
            let media = Media::new(mime, MediaSource::Url(at.to_owned()));
            outputs.push(Output::Image(Image::new(media)));
        }
    }
    if outputs.len() == 1 {
        return Err(refused(
            "Ideogram withheld the image: none passed its safety check".into(),
        ));
    }
    if v["usage_cost_usd_micros"].is_number() {
        let usage = json!({ "usage_cost_usd_micros": v["usage_cost_usd_micros"] });
        outputs.push(Output::Native(Native::json::<Key>(
            json!({ "usage": usage }),
        )));
    }
    Ok(Step::Done(outputs))
}

/// A 400 coded `content_filter`, saying `why`.
fn refused(why: String) -> Fault {
    Fault::bad_request(why).with(ErrorCode("content_filter".into()))
}

/// The type of the image at `url`, by its path's extension: a PNG unless
/// it says another.
fn mime_of(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "image/png",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;
    use respan_gateway_http::http;

    /// An input for `model` with `native` as an OpenAI client sent it.
    fn input(model: &str, native: Value) -> Input {
        let mut input = Input::new("an apple");
        input.model = Some(model.into());
        let fields = native.as_object().cloned().unwrap_or_default();
        input.native = OpenAiImages::with_fields(&Native::default(), |f| *f = fields);
        input
    }

    fn png(bytes: &'static [u8]) -> Media {
        Media::new("image/png", MediaSource::Bytes(Bytes::from_static(bytes)))
    }

    fn sent(input: &Input) -> Value {
        let model = input.model.as_deref().unwrap_or_default();
        Value::Object(body(input, model, Some("ideogram")).expect("a body"))
    }

    /// The head and body of the call for `input`.
    fn called(input: &Input) -> (RequestHead, Bytes) {
        let (mut head, ()) = http::Request::new(()).into_parts();
        let mut encoder = call(&mut head, input, Some("ideogram")).expect("a call");
        let mut out = Vec::new();
        encoder.encode(input, &mut out).expect("a body");
        (head, out.concat().into())
    }

    #[test]
    fn a_generation_is_asked_to_answer_at_once_with_the_vendors_settings() {
        let options = json!({ "quality": "high", "background": "auto", "provider": { "options": {
            "ideogram": { "magic_prompt": "off" }, "other": { "x": 1 } } } });
        let mut i = input("ideogram-4-6", options);
        i.size = Some("1536x1024".into());
        i.seed = Some(7);
        i.count = Some(2);
        let want = json!({ "prompt": "an apple", "num_images": 2, "seed": 7, "size": "1536x1024",
            "quality": "high", "async": true, "magic_prompt": "off" });
        assert_eq!(sent(&i), want);
        let (head, _) = called(&i);
        assert_eq!(head.uri.path(), "/image/generate/ideogram-4-6");
        assert_eq!(head.headers[CONTENT_TYPE], "application/json");
    }

    #[test]
    fn a_quality_is_the_rendering_speed_of_a_model_that_takes_one() {
        let fast = sent(&input("ideogram-3", json!({ "quality": "low" })));
        assert_eq!(fast["rendering_speed"], "turbo");
        assert!(fast.get("quality").is_none());
        let unsaid = sent(&input("ideogram-3", json!({ "quality": "auto" })));
        assert!(unsaid.get("rendering_speed").is_none());
        let odd = input("ideogram-3", json!({ "quality": "very_low" }));
        let fault = body(&odd, "ideogram-3", None).expect_err("no such speed");
        assert_eq!(fault.kind(), FaultKind::Client);
        let own = sent(&input("ideogram-4-6", json!({ "quality": "very_low" })));
        assert_eq!(own["quality"], "very_low");
    }

    #[test]
    fn a_size_is_the_resolution_or_the_shape_the_model_takes() {
        let mut i = input("ideogram-3", json!({}));
        i.size = Some("1536x640".into());
        i.aspect_ratio = Some("16:9".into());
        let shaped = sent(&i);
        assert_eq!(shaped["aspect_ratio"], "16x9");
        assert!(shaped.get("resolution").is_none());
        i.aspect_ratio = None;
        assert_eq!(sent(&i)["resolution"], "1536x640");
        i.model = Some("ideogram-2a".into());
        let fault = body(&i, "ideogram-2a", None).expect_err("no such shape");
        assert_eq!(fault.kind(), FaultKind::Client);
        i.size = Some("1280x720".into());
        let shaped = sent(&i);
        assert_eq!(shaped["aspect_ratio"], "16x9");
        assert!(shaped.get("resolution").is_none());
        i.size = Some("2048x512".into());
        assert!(body(&i, "ideogram-2a", None).is_err());
        assert_eq!(
            body(&i, "ideogram-4-transparent", None).expect("a body")["aspect_ratio"],
            "4x1"
        );
        i.size = Some("auto".into());
        assert!(sent(&i).get("aspect_ratio").is_none());
        i.size = Some("wide".into());
        let fault = body(&i, "ideogram-2a", None).expect_err("no size");
        assert_eq!(fault.kind(), FaultKind::Client);
    }

    #[test]
    fn the_images_to_edit_go_as_files_where_the_model_takes_them() {
        let mut i = input("ideogram-4-6", json!({}));
        i.images = vec![png(b"one"), png(b"two")];
        i.mask = Some(png(b"mask"));
        let (head, form) = called(&i);
        assert_eq!(head.uri.path(), "/image/generate/ideogram-4-6");
        let content_type = head.headers[CONTENT_TYPE].to_str().expect("text");
        let boundary = multipart::boundary(content_type).expect("a form");
        let parts = multipart::parse(&boundary, &form).expect("a form");
        let names: Vec<&str> = parts.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(names, ["prompt", "async", "images", "images", "mask"]);

        i.model = Some("ideogram-3".into());
        let fault = body(&i, "ideogram-3", None).expect_err("two images");
        assert_eq!(fault.kind(), FaultKind::Client);
        i.images.truncate(1);
        assert_eq!(called(&i).0.uri.path(), "/image/inpaint/ideogram-3");
        i.mask = None;
        assert_eq!(called(&i).0.uri.path(), "/image/remix/ideogram-3");
        i.model = Some("ideogram-vector-1".into());
        assert_eq!(called(&i).0.uri.path(), "/svg/generate/ideogram-vector-1");
        assert!(sent(&i).get("async").is_none());
    }

    #[test]
    fn an_image_by_url_is_read_only_as_a_data_url() {
        let data = Media::new(
            "image/png",
            MediaSource::Url("data:image/png;base64,b25l".into()),
        );
        assert_eq!(&bytes_of("image", &data).expect("bytes")[..], b"one");
        let linked = Media::new(
            "image/png",
            MediaSource::Url("https://a.example/1.png".into()),
        );
        let fault = bytes_of("image", &linked).expect_err("a URL");
        assert_eq!(fault.kind(), FaultKind::Client);
    }

    #[test]
    fn what_ideogram_cannot_do_is_refused_before_the_call() {
        let mut masked = input("ideogram-3", json!({}));
        masked.mask = Some(png(b"mask"));
        let mut shaped = input("ideogram-4-6", json!({}));
        shaped.aspect_ratio = Some("16:9".into());
        let fault = body(&shaped, "ideogram-4-6", None).expect_err("a shape");
        assert_eq!(fault.kind(), FaultKind::Client);
        let mut formatted = input("ideogram-3", json!({}));
        formatted.output_format = Some("webp".into());
        let encoded = input("ideogram-3", json!({ "response_format": "b64_json" }));
        let unknown = input(
            "ideogram-3",
            json!({ "provider": { "options": { "ideogram": { "steps": 4 } } } }),
        );
        for i in [masked, formatted, encoded, unknown] {
            let fault = body(&i, "ideogram-3", Some("ideogram")).expect_err("refused");
            assert_eq!(fault.kind(), FaultKind::Client);
        }
        let (mut head, ()) = http::Request::new(()).into_parts();
        let fault = call(&mut head, &Input::new("an apple"), None).err();
        assert_eq!(fault.map(|f| f.kind()), Some(FaultKind::Client));
    }

    fn step(v: Value) -> Result<Step<Output>, Fault> {
        read(Bytes::from(v.to_string()))
    }

    #[test]
    fn a_generation_is_waited_for_until_it_is_completed() {
        let made = step(json!({ "generation_id": "g1", "seed": 7 })).expect("made");
        assert!(matches!(made, Step::Wait(id) if id == "g1"));
        let pending = step(json!({ "generation_id": "g1", "status": "pending" }));
        assert!(matches!(pending, Ok(Step::Pending)));
        let done = step(json!({ "generation_id": "g1", "status": "completed",
            "usage_cost_usd_micros": 60000, "data": [
                { "url": null, "is_image_safe": false },
                { "url": "https://ideogram.ai/api/images/a.png?exp=1", "is_image_safe": true },
                { "url": "https://ideogram.ai/a", "mime_type": "image/svg+xml" } ] }));
        let Ok(Step::Done(outputs)) = done else {
            panic!("a completed generation is its outputs");
        };
        let types: Vec<&str> = (outputs.iter())
            .filter_map(|output| match output {
                Output::Image(image) => Some(image.media.mime_type.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(types, ["image/png", "image/svg+xml"]);
        let usage = json!({ "usage": { "usage_cost_usd_micros": 60000 } });
        let said = outputs.iter().find_map(|output| match output {
            Output::Native(native) => Some(Value::Object(native.fields::<Key>().clone())),
            _ => None,
        });
        assert_eq!(said, Some(usage));
    }

    #[test]
    fn a_generation_withheld_or_failed_is_its_fault() {
        let withheld = step(json!({ "status": "completed", "data": [{ "url": null }] }));
        let violated = step(json!({ "status": "failed",
            "failure_reason": "content_policy_violation" }));
        for fault in [withheld, violated] {
            let fault = fault.err().expect("refused");
            assert_eq!(fault.kind(), FaultKind::Client);
            let code = fault.get::<ErrorCode>();
            assert_eq!(code.map(|code| &*code.0), Some("content_filter"));
        }
        let failed = step(json!({ "status": "failed" })).err().expect("failed");
        assert_eq!(failed.kind(), FaultKind::Provider);
        let empty = step(json!({})).err().expect("no generation");
        assert_eq!(empty.kind(), FaultKind::Provider);
    }
}
