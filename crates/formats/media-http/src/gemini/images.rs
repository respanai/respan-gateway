//! Gemini's image models, such as Nano Banana, through `generateContent`:
//! a format of the [`image`](respan_gateway_media::image) kind,
//! [`GeminiImages`].

use super::{field, is_segment, refusal};
use crate::edge::{bind_provider, named_aspect, sends};
use respan_gateway_conversation::{Media, MediaSource, Usage};
use respan_gateway_conversation_http::fields::{base64_bytes, invalid};
use respan_gateway_conversation_http::gemini::{call_of, media_part, sse, usage_body, usage_of};
use respan_gateway_core::{Connection, ErrorCode, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::header::CONTENT_TYPE;
use respan_gateway_http::http::{
    self, HeaderValue, Method, Uri, request::Parts as RequestHead, response::Parts as ResponseHead,
};
use respan_gateway_http::{All, ClientIo, Encoder, ProviderIo, Whole, native::Json};
use respan_gateway_http::{Connect, KeyIn, Upstream};
use respan_gateway_media::image::{Image, Input, Output, Start};
use serde_json::{Map, Value, json};

const NAME: &str = "gemini-images";

type Key = crate::Own<GeminiImages>;

/// Gemini's image models, such as Nano Banana, as the Gemini API serves
/// them: a `POST` to `.../models/{model}:generateContent`, its answer's
/// image parts the images.
///
/// A call is one user turn: the images to edit, as `inlineData` (or
/// `fileData`, for an image named by URL), then the prompt. Its `count` is
/// `candidateCount`, which Gemini's image models refuse above 1; its
/// `aspect_ratio` the `imageConfig`'s `aspectRatio` and its `resolution` its
/// `imageSize` (upper case), as given, and what they leave unsaid its `size`:
/// the nearest `aspectRatio` Gemini draws (within 5%, else 400), and an
/// `imageSize` of `2K` or `4K` for a size above 1K. As
/// Gemini edits by prompt alone, a mask is dropped. Its native fields go in
/// the body, `generationConfig` merged with what it says. An answer's images
/// are its parts' `inlineData` (or `fileData`), not its thoughts', its usage
/// `usageMetadata`'s; its text is dropped. An answer with no image is
/// refused, 400 `no_image`, saying why.
///
/// A client speaks it too, of any provider of the kind: a `POST` to
/// `.../models/{model}:generateContent` or `:streamGenerateContent` with
/// one user turn of text, the prompt, and images (`inlineData` or
/// `fileData`) to edit. Its `generationConfig`'s `candidateCount` is the
/// count, and its `imageConfig`'s `aspectRatio` and `imageSize` the
/// `aspect_ratio` and `resolution`, and, of an aspect ratio Gemini draws, a
/// size too;
/// `responseModalities` is dropped, as the answer is images; the rest of it,
/// and its other fields, are this format's native fields. The answer is
/// one candidate of the images as `inlineData` (or `fileData`, for an image
/// at a URL), and the usage as `usageMetadata`; a stream is that response,
/// once, in the framing it asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiImages;

impl GeminiImages {
    /// The format's name, `gemini-images`.
    pub const NAME: &'static str = NAME;

    /// The model a client's call at `uri` names, if it is one of this
    /// format's.
    pub fn model(uri: &Uri) -> Option<String> {
        call_of(uri).map(|(model, _)| model)
    }
}

/// Its spec's: the key in `x-goog-api-key`, over HTTP.
impl Upstream for GeminiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-goog-api-key")
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for GeminiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        Ok(bind_provider(io, NAME, call, |_, _| {
            Some(Box::new(Whole::new(read_response)))
        }))
    }
}

/// Gemini's aspect ratios, and the size of each at 1K.
const ASPECTS: [(&str, u32, u32); 10] = [
    ("1:1", 1024, 1024),
    ("2:3", 832, 1248),
    ("3:2", 1248, 832),
    ("3:4", 864, 1184),
    ("4:3", 1184, 864),
    ("4:5", 896, 1152),
    ("5:4", 1152, 896),
    ("9:16", 768, 1344),
    ("16:9", 1344, 768),
    ("21:9", 1536, 672),
];

/// Gemini's image sizes above 1K, and how many times 1K each is.
const SIZES: [(&str, u32); 3] = [("1K", 1), ("2K", 2), ("4K", 4)];

/// The call of `input`: one user turn of its images and prompt.
fn call(head: &mut RequestHead, input: &Input) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let model = input.model.as_deref().unwrap_or_default();
    let model = model.strip_prefix("models/").unwrap_or(model);
    if !is_segment(model) {
        return Err(Fault::bad_request(
            "a Gemini image needs a model, such as gemini-2.5-flash-image",
        ));
    }
    head.uri = format!("/models/{model}:generateContent")
        .parse()
        .map_err(|e| Fault::internal("a call's path is no path").with_source(e))?;
    let json = HeaderValue::from_static("application/json");
    head.headers.insert(CONTENT_TYPE, json);
    let body = serde_json::to_vec(&body_of(input)?)
        .map_err(|e| Fault::internal("a body could not be written").with_source(e))?;
    Ok(sends(Bytes::from(body)))
}

/// A call's body: its turn, its `generationConfig`, and its native fields.
fn body_of(input: &Input) -> Result<Map<String, Value>, Fault> {
    let mut native = input.native.fields::<Key>().clone();
    let mut parts: Vec<Value> = input.images.iter().map(media_part).collect();
    parts.push(json!({ "text": input.prompt }));
    let mut config = match native.remove("generationConfig") {
        Some(Value::Object(config)) => config,
        None => Map::new(),
        Some(_) => return Err(invalid("generationConfig", "must be an object")),
    };
    if let Some(count) = input.count {
        config.insert("candidateCount".into(), count.into());
    }
    let derived = match (&input.aspect_ratio, input.size.as_deref()) {
        (None, Some(size)) => aspect_of(size)?,
        (Some(_), Some(size)) => aspect_of(size).ok().flatten(),
        _ => None,
    };
    let aspect = (input.aspect_ratio.clone()).or(derived.map(|(aspect, _)| aspect.to_owned()));
    let tier = (input.resolution.as_ref())
        .map(|tier| tier.to_ascii_uppercase())
        .or(derived.and_then(|(_, tier)| tier.map(str::to_owned)));
    if aspect.is_some() || tier.is_some() {
        let image = config.entry("imageConfig").or_insert_with(|| json!({}));
        if let Some(aspect) = aspect {
            image["aspectRatio"] = aspect.into();
        }
        if let Some(tier) = tier {
            image["imageSize"] = tier.into();
        }
    }
    let mut v = Map::new();
    v.insert(
        "contents".into(),
        json!([{ "role": "user", "parts": parts }]),
    );
    if !config.is_empty() {
        v.insert("generationConfig".into(), config.into());
    }
    for (key, value) in native {
        v.entry(key).or_insert(value);
    }
    Ok(v)
}

/// Gemini's aspect ratio of a size `WxH`, and its image size if above 1K;
/// none for `auto`.
fn aspect_of(size: &str) -> Result<Option<(&'static str, Option<&'static str>)>, Fault> {
    let Some(((aspect, aw, ah), long)) = named_aspect(size, &ASPECTS, "Gemini")? else {
        return Ok(None);
    };
    let times = f64::from(long) / f64::from(aw.max(ah));
    let size = match times {
        t if t <= 1.5 => None,
        t if t <= 3.0 => Some("2K"),
        _ => Some("4K"),
    };
    Ok(Some((aspect, size)))
}

/// The size, `WxH`, of an image of `aspect` and `size`, 1K if it says
/// none; none if Gemini's aspect ratios or sizes have no such one.
fn size_of(aspect: &str, size: Option<&str>) -> Option<String> {
    let (_, w, h) = ASPECTS.iter().find(|(a, ..)| *a == aspect)?;
    let times = match size {
        None => 1,
        Some(size) => SIZES.iter().find(|(s, _)| *s == size)?.1,
    };
    Some(format!("{}x{}", w * times, h * times))
}

/// The events of an answer: its images, then its usage. One with no image
/// is refused, saying why.
fn read_response(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let v = serde_json::from_slice::<Value>(&raw)
        .map_err(|_| Fault::upstream(format!("the provider's {NAME} response is not JSON")))?;
    out.push(Output::Start(Start::default()));
    let (mut images, mut said, mut why) = (0, Vec::new(), None);
    for candidate in v["candidates"].as_array().into_iter().flatten() {
        let parts = candidate["content"]["parts"].as_array();
        for part in parts.into_iter().flatten().filter(|p| p["thought"] != true) {
            match media_of(part) {
                Some(media) => {
                    out.push(Output::Image(Image::new(media)));
                    images += 1;
                }
                None => said.extend(part["text"].as_str()),
            }
        }
        why = why.or(candidate["finishReason"].as_str().filter(|r| *r != "STOP"));
    }
    let usage = &v["usageMetadata"];
    if usage.is_object() {
        out.push(Output::Usage(usage_of(usage)?));
    }
    if images > 0 {
        return Ok(());
    }
    let why = v["promptFeedback"]["blockReason"].as_str().or(why);
    let mut message = String::from("Gemini made no image");
    if let Some(why) = why {
        message.push_str(&format!(" ({why})"));
    }
    if !said.is_empty() {
        message.push_str(&format!(": {}", said.join("")));
    }
    Err(Fault::bad_request(message).with(ErrorCode("no_image".into())))
}

/// The image of a part, if it holds one: its bytes inline, or a file's URL.
fn media_of(part: &Value) -> Option<Media> {
    let data = field(part, "inlineData", "inline_data");
    if !data.is_null() {
        let mime = field(data, "mimeType", "mime_type")
            .as_str()
            .unwrap_or("image/png");
        let bytes = base64_bytes(data["data"].as_str()?)?;
        return Some(Media::new(mime, MediaSource::Bytes(bytes.into())));
    }
    let file = field(part, "fileData", "file_data");
    let mime = field(file, "mimeType", "mime_type")
        .as_str()
        .unwrap_or("image/png");
    let url = field(file, "fileUri", "file_uri").as_str()?;
    Some(Media::new(mime, MediaSource::Url(url.to_owned())))
}

// --- A client of Gemini's image models: its requests read, the kind's
// answers written.

impl Format<ClientIo, Input, Output> for GeminiImages {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && call_of(request.uri()).is_some()
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        Ok(io.with_error(refusal).bind(
            move |head| {
                let head = head.clone();
                Box::new(Whole::new(move |raw: Bytes, out: &mut Vec<Input>| {
                    out.push(read_request(&head, &raw)?);
                    Ok(())
                }))
            },
            move |reply| {
                let mut head = reply.head();
                let encoder = response_encoder(reply.request(), &mut head);
                Ok(reply.write(head, encoder))
            },
        ))
    }
}

/// A client's call: its model, its one turn, and its `generationConfig`.
fn read_request(head: &RequestHead, raw: &[u8]) -> Result<Input, Fault> {
    let model = GeminiImages::model(&head.uri)
        .ok_or_else(|| Fault::bad_request("the request is to no generateContent endpoint"))?;
    let mut v: Map<String, Value> = serde_json::from_slice(raw)
        .map_err(|_| Fault::bad_request("the request body is not a JSON object"))?;
    v.remove("model");
    let (prompt, images) = read_turn(v.remove("contents"))?;
    let mut input = Input::new(prompt);
    input.model = Some(model);
    input.images = images;
    match v.remove("generationConfig") {
        Some(Value::Object(config)) => {
            if let Some(rest) = read_config(config, &mut input)? {
                v.insert("generationConfig".into(), rest.into());
            }
        }
        None => {}
        Some(_) => return Err(invalid("generationConfig", "must be an object")),
    }
    input.native = Native::json::<Key>(v);
    Ok(input)
}

/// The prompt and images of `contents`, one user turn: its text parts,
/// joined, and its images.
fn read_turn(contents: Option<Value>) -> Result<(String, Vec<Media>), Fault> {
    let one_turn = || {
        invalid(
            "contents",
            "must be one user turn: an image is drawn of no history",
        )
    };
    let mut contents = match contents {
        Some(Value::Array(contents)) => contents,
        _ => return Err(one_turn()),
    };
    let (Some(turn), true) = (contents.pop(), contents.is_empty()) else {
        return Err(one_turn());
    };
    if !matches!(
        turn.get("role").and_then(Value::as_str),
        None | Some("user")
    ) {
        return Err(one_turn());
    }
    let (mut text, mut images) = (Vec::new(), Vec::new());
    for (i, part) in turn["parts"].as_array().into_iter().flatten().enumerate() {
        match (part["text"].as_str(), media_of(part)) {
            (Some(said), _) => text.push(said),
            (None, Some(media)) => images.push(media),
            (None, None) => {
                let param = format!("contents[0].parts[{i}]");
                let key = if part.get("inline_data").is_some() && part["inlineData"].is_null() {
                    "inline_data"
                } else {
                    "inlineData"
                };
                return Err(match part.get(key) {
                    Some(data) if data["data"].is_string() => {
                        invalid(&format!("{param}.{key}.data"), "is not valid base64")
                    }
                    Some(_) => invalid(&format!("{param}.{key}.data"), "is required"),
                    None => invalid(&param, "is neither text nor an image"),
                });
            }
        }
    }
    let prompt = text.join("\n");
    if prompt.is_empty() {
        return Err(invalid("contents", "must say what to draw, in text"));
    }
    Ok((prompt, images))
}

/// Reads a `generationConfig` into `input`: its `candidateCount`, and its
/// `imageConfig`'s aspect ratio and image size, which are also a size if one
/// can say them; the rest, if any, is given back.
fn read_config(
    mut config: Map<String, Value>,
    input: &mut Input,
) -> Result<Option<Map<String, Value>>, Fault> {
    config.remove("responseModalities");
    input.count = match config.remove("candidateCount") {
        None => None,
        Some(n) => Some(
            n.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("generationConfig.candidateCount", "must be a count"))?,
        ),
    };
    if let Some(Value::Object(image)) = config.get_mut("imageConfig") {
        let aspect = image.get("aspectRatio").and_then(Value::as_str);
        let tier = image.get("imageSize").and_then(Value::as_str);
        input.size = aspect.and_then(|aspect| size_of(aspect, tier));
        input.aspect_ratio = aspect.map(str::to_owned);
        input.resolution = tier.map(str::to_owned);
        image.remove("aspectRatio");
        image.remove("imageSize");
        if image.is_empty() {
            config.remove("imageConfig");
        }
    }
    Ok((!config.is_empty()).then_some(config))
}

/// The encoder of an answer to `request`: one response of its images and
/// usage, whole, or as a stream of it in the framing asked for.
fn response_encoder(
    request: &http::Request<Bytes>,
    head: &mut ResponseHead,
) -> Box<dyn Encoder<Output>> {
    let streams = call_of(request.uri()).is_some_and(|(_, m)| m == "streamGenerateContent");
    let sse = streams && sse(request.uri());
    let typed = if sse {
        "text/event-stream"
    } else {
        "application/json"
    };
    head.headers
        .insert(CONTENT_TYPE, HeaderValue::from_static(typed));
    Box::new(All::new(move |events: &[Output]| {
        let response = serde_json::to_string(&response_of(events))
            .map_err(|e| Fault::internal("a body could not be written").with_source(e))?;
        Ok::<_, Fault>(match (streams, sse) {
            (true, true) => format!("data: {response}\r\n\r\n"),
            (true, false) => format!("[{response}]"),
            _ => response,
        })
    }))
}

/// A response of `events`: one candidate of their images, and their usage.
/// What a response has no place for, such as a preview, is dropped.
fn response_of(events: &[Output]) -> Value {
    let (mut parts, mut usage) = (Vec::new(), None);
    for event in events {
        match event {
            Output::Image(image) => parts.push(media_part(&image.media)),
            Output::Usage(u) => *usage.get_or_insert_with(Usage::default) += u,
            _ => {}
        }
    }
    let content = json!({ "role": "model", "parts": parts });
    let candidate = json!({ "content": content, "finishReason": "STOP", "index": 0 });
    let mut response = json!({ "candidates": [candidate] });
    if let Some(usage) = usage.and_then(|u| usage_body(&u, &Map::new())) {
        response["usageMetadata"] = usage;
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;

    fn request(path: &str, body: Value) -> Result<Input, Fault> {
        let head = http::Request::post(path).body(()).unwrap_or_default();
        read_request(&head.into_parts().0, body.to_string().as_bytes())
    }

    fn png(data: &'static [u8]) -> Media {
        Media::new("image/png", MediaSource::Bytes(Bytes::from_static(data)))
    }

    #[test]
    fn a_clients_turn_is_a_prompt_and_its_images() {
        let body = json!({
            "contents": [{ "role": "user", "parts": [
                { "inlineData": { "mimeType": "image/png", "data": "YQ==" } },
                { "text": "make it" },
                { "text": "blue" },
            ]}],
            "generationConfig": {
                "responseModalities": ["TEXT", "IMAGE"],
                "imageConfig": { "aspectRatio": "16:9", "imageSize": "2K" },
                "temperature": 1,
            },
            "safetySettings": [],
        });
        let path = "/v1beta/models/gpt-image-2:generateContent";
        let input = request(path, body).expect("a request");
        assert_eq!(input.model.as_deref(), Some("gpt-image-2"));
        assert_eq!(input.prompt, "make it\nblue");
        assert_eq!(input.images, [png(b"a")]);
        assert_eq!(input.size.as_deref(), Some("2688x1536"));
        let native = Value::Object(input.native.fields::<Key>().clone());
        let rest = json!({ "generationConfig": { "temperature": 1 }, "safetySettings": [] });
        assert_eq!(native, rest);
    }

    #[test]
    fn image_parts_accept_proto_field_names() {
        let path = "/v1beta/models/m:generateContent";
        let body = json!({"contents": [{"parts": [
            {"text": "combine"},
            {"inline_data": {"mime_type": "image/jpeg", "data": "YQ=="}},
            {"file_data": {"mimeType": "image/webp", "file_uri": "gs://bucket/image"}}
        ]}]});
        let mut invalid = body.clone();
        invalid["contents"][0]["parts"][1]["inline_data"]["data"] = "!".into();
        let error = request(path, invalid).expect_err("invalid base64");
        assert!(
            error
                .message()
                .contains("contents[0].parts[1].inline_data.data")
        );
        let input = request(path, body).expect("a request");
        assert_eq!(
            input.images,
            [
                Media::new("image/jpeg", MediaSource::Bytes(Bytes::from_static(b"a"))),
                Media::new("image/webp", MediaSource::Url("gs://bucket/image".into()))
            ]
        );
    }

    #[test]
    fn a_client_without_one_user_turn_of_text_is_refused() {
        let path = "/v1beta/models/m:generateContent";
        let text = |t: &str| json!({ "parts": [{ "text": t }] });
        let model = json!({ "role": "model", "parts": [{ "text": "a" }] });
        for contents in [
            json!([]),
            json!([text("a"), text("b")]),
            json!([model]),
            json!([{ "parts": [{ "functionCall": {} }] }]),
            json!([{ "parts": [{ "inlineData": { "mimeType": "image/png", "data": "YQ==" } }] }]),
        ] {
            let refused = request(path, json!({ "contents": contents }));
            assert!(
                refused.is_err_and(|f| f.is(FaultKind::Client)),
                "{contents}"
            );
        }
    }

    #[test]
    fn a_size_is_the_nearest_aspect_ratio_and_back() {
        for (size, aspect, image_size) in [
            ("1024x1024", "1:1", None),
            ("1536x1024", "3:2", None),
            ("1024x1536", "2:3", None),
            ("1792x1024", "16:9", None),
            ("2688x1536", "16:9", Some("2K")),
            ("4096x4096", "1:1", Some("4K")),
        ] {
            assert_eq!(
                aspect_of(size).ok(),
                Some(Some((aspect, image_size))),
                "{size}"
            );
        }
        assert_eq!(aspect_of("auto").ok(), Some(None));
        for size in ["1000x100", "big", "0x5"] {
            assert!(aspect_of(size).is_err(), "{size}");
        }
        assert_eq!(size_of("3:2", None).as_deref(), Some("1248x832"));
        assert_eq!(size_of("9:16", Some("4K")).as_deref(), Some("3072x5376"));
        assert_eq!(size_of("1:4", None), None);
    }

    #[test]
    fn an_explicit_aspect_ratio_and_tier_are_written_as_given() {
        let mut input = Input::new("blue");
        input.model = Some("gemini-3.1-flash-image".into());
        input.size = Some("1792x1024".into());
        input.aspect_ratio = Some("1:8".into());
        input.resolution = Some("2k".into());
        let body = body_of(&input).expect("a body");
        let image = &body["generationConfig"]["imageConfig"];
        assert_eq!(image, &json!({ "aspectRatio": "1:8", "imageSize": "2K" }));
        input.aspect_ratio = None;
        input.resolution = None;
        let body = body_of(&input).expect("a body");
        let image = &body["generationConfig"]["imageConfig"];
        assert_eq!(image, &json!({ "aspectRatio": "16:9" }));
    }

    #[test]
    fn a_clients_image_config_is_its_aspect_ratio_tier_and_size() {
        let config = json!({ "imageConfig": { "aspectRatio": "21:9", "imageSize": "4K" } });
        let body =
            json!({ "contents": [{ "parts": [{ "text": "p" }] }], "generationConfig": config });
        let input = request("/models/m:generateContent", body).expect("a call");
        assert_eq!(input.aspect_ratio.as_deref(), Some("21:9"));
        assert_eq!(input.resolution.as_deref(), Some("4K"));
        assert_eq!(input.size.as_deref(), Some("6144x2688"));
        assert!(input.native.fields::<Key>().is_empty());
    }

    #[test]
    fn a_call_is_one_turn_of_its_images_then_its_prompt() {
        let mut input = Input::new("blue");
        input.model = Some("gemini-3.1-flash-image".into());
        input.images = vec![png(b"a")];
        input.size = Some("1536x1024".into());
        let generation = json!({ "generationConfig": { "temperature": 1 } });
        input.native = Native::json::<Key>(generation);
        let mut head = http::Request::new(()).into_parts().0;
        let encoder = call(&mut head, &input).expect("a call");
        assert_eq!(
            head.uri.path(),
            "/models/gemini-3.1-flash-image:generateContent"
        );
        let written = {
            let mut encoder = encoder;
            encoder.encode_all(&[input])
        };
        let written: Value =
            serde_json::from_slice(&written.unwrap_or_default()).unwrap_or_default();
        let want = json!({
            "contents": [{ "role": "user", "parts": [
                { "inlineData": { "mimeType": "image/png", "data": "YQ==" } },
                { "text": "blue" },
            ]}],
            "generationConfig": { "temperature": 1, "imageConfig": { "aspectRatio": "3:2" } },
        });
        assert_eq!(written, want);
    }

    #[test]
    fn an_answers_images_are_its_parts_but_thoughts() {
        let answer = json!({
            "candidates": [{ "content": { "parts": [
                { "text": "here", "thought": true },
                { "inlineData": { "mimeType": "image/png", "data": "Yg==" }, "thought": true },
                { "text": "here it is" },
                { "inlineData": { "mimeType": "image/jpeg", "data": "YQ==" }, "thoughtSignature": "s" },
            ]}, "finishReason": "STOP" }],
            "usageMetadata": { "promptTokenCount": 3, "candidatesTokenCount": 5, "thoughtsTokenCount": 2 },
        });
        let mut out = Vec::new();
        read_response(Bytes::from(answer.to_string()), &mut out).expect("an answer");
        let jpeg = Media::new("image/jpeg", MediaSource::Bytes(Bytes::from_static(b"a")));
        let mut usage = Usage::new(3, 7);
        usage.reasoning_tokens = 2;
        let want = [
            Output::Start(Start::default()),
            Output::Image(Image::new(jpeg)),
            Output::Usage(usage),
        ];
        assert_eq!(out, want);
    }

    #[test]
    fn an_answer_without_an_image_says_why() {
        let answer = json!({
            "candidates": [{ "content": { "parts": [{ "text": "I cannot." }] },
                "finishReason": "IMAGE_SAFETY" }],
        });
        let mut out = Vec::new();
        let refused = read_response(Bytes::from(answer.to_string()), &mut out);
        let refused = refused.expect_err("no image");
        assert!(refused.is(FaultKind::Client));
        assert!(
            refused.message().contains("IMAGE_SAFETY"),
            "{}",
            refused.message()
        );
        assert!(
            refused.message().contains("I cannot."),
            "{}",
            refused.message()
        );
    }

    #[test]
    fn a_response_is_written_in_the_framing_asked() {
        let events = [
            Output::Start(Start::default()),
            Output::Image(Image::new(png(b"a"))),
            Output::Usage(Usage::new(3, 5)),
        ];
        let written = |path: &str| {
            let request = http::Request::post(path)
                .body(Bytes::new())
                .unwrap_or_default();
            let mut head = http::Response::new(()).into_parts().0;
            let mut encoder = response_encoder(&request, &mut head);
            let body = encoder.encode_all(&events).unwrap_or_default();
            (
                head.headers[CONTENT_TYPE].clone(),
                String::from_utf8_lossy(&body).into_owned(),
            )
        };
        let whole = json!({
            "candidates": [{ "content": { "role": "model", "parts": [
                { "inlineData": { "mimeType": "image/png", "data": "YQ==" } },
            ]}, "finishReason": "STOP", "index": 0 }],
            "usageMetadata": { "promptTokenCount": 3, "candidatesTokenCount": 5, "totalTokenCount": 8 },
        });
        let (typed, body) = written("/v1beta/models/m:generateContent");
        assert_eq!(typed, "application/json");
        assert_eq!(
            serde_json::from_str::<Value>(&body).ok(),
            Some(whole.clone())
        );
        let (typed, body) = written("/v1beta/models/m:streamGenerateContent?alt=sse");
        assert_eq!(typed, "text/event-stream");
        let event = body
            .strip_prefix("data: ")
            .and_then(|b| b.strip_suffix("\r\n\r\n"));
        let event = event.and_then(|e| serde_json::from_str::<Value>(e).ok());
        assert_eq!(event, Some(whole.clone()));
        let (_, body) = written("/v1beta/models/m:streamGenerateContent");
        assert_eq!(
            serde_json::from_str::<Value>(&body).ok(),
            Some(json!([whole]))
        );
    }
}
