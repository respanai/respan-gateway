//! Runway's image generation, a task run to its end: a provider format of
//! the [`image`](respan_gateway_media::image) kind, [`RunwayImages`], and
//! its video generation, [`RunwayVideos`].

use crate::Natives;
use crate::bfl::mime_of;
use crate::edge::{Step, bind_waited_with, dimensions, gets, posts, unsupported};
use crate::openai::OpenAiImages;
use crate::options::{Setting, pass};
use respan_gateway_conversation::{Media, MediaSource};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_conversation_http::read_provider_error;
use respan_gateway_core::{Connection, ErrorCode, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http;
use respan_gateway_http::http::header::{HeaderName, HeaderValue};
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::escape;
use respan_gateway_http::{Connect, Encoder, ProviderIo, Upstream, native::Json};
use respan_gateway_media::image::{Image, Input, Output, Start};
use respan_gateway_media::video;
use serde_json::{Map, Value, json};

pub(crate) mod videos;

pub use videos::RunwayVideos;

const NAME: &str = "runway-images";

type Key = crate::Own<RunwayImages>;

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 1] = [("contentModeration", &[])];

/// The version of Runway's API these formats speak, which every call names.
const VERSION: (&str, &str) = ("x-runway-version", "2024-11-06");

/// Runway's image models on its own API, as a provider only:
/// `POST /text_to_image` of JSON answers a task at once, and
/// `GET /tasks/{id}` is read until the task ends, within the call, so its
/// client waits as for any other image. A bearer key, its base URL
/// `https://api.dev.runwayml.com/v1`; every call names the API's version,
/// `X-Runway-Version: 2024-11-06`.
///
/// A request needs a model (`gen4_image`). Its prompt is the `promptText`;
/// the images to draw from, each a URL or a data URL of its bytes, are its
/// `referenceImages`; a `size`, `WxH`, is the `ratio` (`1920:1080`), which
/// Runway takes as the pixels to draw; its `seed` goes as it is, and its
/// native fields of this format fill what those do not say. It draws one
/// image a call, at a URL: a count above one, a mask, a `negative_prompt`,
/// an `aspect_ratio`, a `resolution`, an `output_format` and a
/// `response_format` but `url` are refused, 400, before the call.
///
/// A task is `PENDING`, `THROTTLED` or `RUNNING` until it has `SUCCEEDED`:
/// its images are the URLs of its `output`, which Runway serves for a day
/// or two. One that `FAILED` on moderation (a `failureCode` of `SAFETY`) is
/// a 400 coded `content_filter`; any other end is a 502. The credits a
/// task that ended was charged, its `cost`, are a native
/// `{"usage": {"credits": n}}` after the images.
///
/// A client of OpenAI's endpoint may send the `provider.options` setting of
/// this format's vendor, `contentModeration`, which joins the body; another
/// key, or one a field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunwayImages;

impl RunwayImages {
    /// The format's name, `runway-images`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for RunwayImages {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for RunwayImages {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let post = move |head: &mut RequestHead, input: &Input| {
            versioned(head);
            posts(head, "/text_to_image", &body(input, vendor.as_deref())?)
        };
        Ok(bind_waited_with(io, NAME, refusal, post, poll, read))
    }
}

/// Names the API's version in a call's `head`.
pub(crate) fn versioned(head: &mut RequestHead) {
    let (name, version) = VERSION;
    head.headers.insert(
        HeaderName::from_static(name),
        HeaderValue::from_static(version),
    );
}

/// The fault of a call Runway refused: its `error`, and, where it names the
/// fields it found wrong (`issues`), each one's path and what it says of it.
pub(crate) fn refusal(answer: http::Response<Bytes>) -> Fault {
    let (head, body) = answer.into_parts();
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let issues = v["issues"].as_array().into_iter().flatten();
    let issues: Vec<String> = (issues.take(3))
        .filter_map(|issue| {
            let path = issue["path"].as_array().into_iter().flatten();
            let path: Vec<String> = path
                .map(|part| {
                    part.as_str()
                        .map_or_else(|| part.to_string(), str::to_owned)
                })
                .collect();
            let said = issue["message"].as_str()?;
            Some(format!("{}: {said}", path.join(".")))
        })
        .collect();
    let body = match (v["error"].as_str(), issues.is_empty()) {
        (Some(error), false) => {
            let message = format!("{error}: {}", issues.join("; "));
            Bytes::from(json!({ "error": { "message": message } }).to_string())
        }
        _ => body,
    };
    read_provider_error(http::Response::from_parts(head, body))
}

/// The poll of the task `id`: `GET /tasks/{id}`.
pub(crate) fn polls<I: 'static>(
    head: &mut RequestHead,
    id: &str,
) -> Result<Box<dyn Encoder<I>>, Fault> {
    versioned(head);
    gets(head, &format!("/tasks/{}", escape(id)))
}

/// The poll of a task, known by the id its making gave.
fn poll(
    head: &mut RequestHead,
    input: &video::Input,
) -> Result<Box<dyn Encoder<video::Input>>, Fault> {
    match input {
        video::Input::Retrieve { id } => polls(head, id),
        _ => Err(unsupported("Runway", input)),
    }
}

/// A `size`, `WxH`, as Runway's `ratio`, `W:H`.
pub(crate) fn ratio(size: &str) -> Result<String, Fault> {
    let (w, h) = dimensions(size).ok_or_else(|| invalid("size", "must be WIDTHxHEIGHT"))?;
    Ok(format!("{w}:{h}"))
}

/// Whether a task's `failureCode` says moderation refused it.
pub(crate) fn is_moderated(code: &str) -> bool {
    code.split('.').any(|part| part == "SAFETY")
}

/// The credits a task `v` that ended was charged, as its native usage.
pub(crate) fn charged(v: &Value) -> Option<Value> {
    let credits = &v["cost"]["credits"];
    credits.is_number().then(|| json!({ "credits": credits }))
}

/// The body of a call for `input`, of a client that named `vendor`.
fn body(input: &Input, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = input.model.as_deref().filter(|model| !model.is_empty());
    let model =
        model.ok_or_else(|| Fault::bad_request("an image needs a model, such as gen4_image"))?;
    let native = OpenAiImages::fields(&input.native);
    if input.count.is_some_and(|count| count > 1) {
        return Err(invalid("n", "must be 1: Runway draws one image a call"));
    }
    if native.get("response_format").is_some_and(|f| f != "url") {
        return Err(invalid(
            "response_format",
            "must be url: Runway answers an image by URL",
        ));
    }
    let said = [
        ("mask", input.mask.is_some()),
        ("negative_prompt", input.negative_prompt.is_some()),
        ("aspect_ratio", input.aspect_ratio.is_some()),
        ("resolution", input.resolution.is_some()),
        ("output_format", input.output_format.is_some()),
    ];
    if let Some((field, _)) = said.iter().find(|(_, said)| *said) {
        return Err(invalid(field, "is not taken by Runway's images"));
    }
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    v.insert("promptText".into(), input.prompt.clone().into());
    let size = input.size.as_deref().filter(|size| *size != "auto");
    set(&mut v, "ratio", size.map(ratio).transpose()?);
    set(&mut v, "seed", input.seed);
    if !input.images.is_empty() {
        let references = input
            .images
            .iter()
            .map(|image| json!({ "uri": media_url(image) }));
        v.insert(
            "referenceImages".into(),
            references.collect::<Vec<_>>().into(),
        );
    }
    pass::<OpenAiImages>(&input.native, vendor, "Runway image", &OPTIONS, &mut v)?;
    merge_missing(&mut v, input.native.fields::<Key>());
    Ok(v)
}

/// What an answer `raw` says: a task made; one not ended; its images, and
/// what it was charged, once it succeeded; or its failure.
fn read(raw: Bytes) -> Result<Step<Output>, Fault> {
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    match (v["status"].as_str(), v["id"].as_str()) {
        (None, Some(id)) => Ok(Step::Wait(id.to_owned())),
        (None, None) => Err(Fault::upstream("Runway's answer names no task")),
        (Some("PENDING" | "THROTTLED" | "RUNNING"), _) => Ok(Step::Pending),
        (Some("SUCCEEDED"), _) => {
            let urls = v["output"].as_array().into_iter().flatten();
            let images = urls.filter_map(Value::as_str).map(|at| {
                let media = Media::new(mime_of(at), MediaSource::Url(at.to_owned()));
                Output::Image(Image::new(media))
            });
            let mut out = vec![Output::Start(Start::default())];
            out.extend(images);
            if out.len() == 1 {
                return Err(Fault::upstream("Runway's task holds no image"));
            }
            let usage = charged(&v).map(|usage| json!({ "usage": usage }));
            out.extend(usage.map(|usage| Output::Native(Native::json::<Key>(usage))));
            Ok(Step::Done(out))
        }
        (Some("FAILED"), _) => {
            let code = v["failureCode"].as_str().unwrap_or_default();
            let said = v["failure"].as_str().unwrap_or("it failed");
            match is_moderated(code) {
                true => Err(
                    Fault::bad_request(format!("Runway refused the image: {said}"))
                        .with(ErrorCode("content_filter".into())),
                ),
                false => Err(Fault::upstream(format!("Runway's task failed: {said}"))),
            }
        }
        (Some(other), _) => Err(Fault::upstream(format!("Runway's task ended as '{other}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;
    use respan_gateway_http::http::Method;

    /// An input for `model` with `native` as an OpenAI client sent it.
    fn input(model: &str, native: Value) -> Input {
        let mut input = Input::new("an apple");
        input.model = Some(model.into());
        let fields = native.as_object().cloned().unwrap_or_default();
        input.native = OpenAiImages::with_fields(&Native::default(), |f| *f = fields);
        input
    }

    fn image(url: &str) -> Media {
        Media::new("image/png", MediaSource::Url(url.into()))
    }

    fn sent(input: &Input) -> Value {
        Value::Object(body(input, Some("runway")).expect("a body"))
    }

    #[test]
    fn a_generation_is_its_prompt_its_ratio_and_the_vendors_setting() {
        let options = json!({ "provider": { "options": {
            "runway": { "contentModeration": { "publicFigureThreshold": "low" } } } } });
        let mut i = input("gen4_image", options);
        i.size = Some("1920x1080".into());
        i.seed = Some(7);
        i.count = Some(1);
        i.images = vec![image("https://a.example/1.png")];
        let want = json!({ "model": "gen4_image", "promptText": "an apple",
            "ratio": "1920:1080", "seed": 7,
            "referenceImages": [{ "uri": "https://a.example/1.png" }],
            "contentModeration": { "publicFigureThreshold": "low" } });
        assert_eq!(sent(&i), want);
        i.size = Some("auto".into());
        assert!(sent(&i).get("ratio").is_none());
        i.size = Some("wide".into());
        assert!(body(&i, None).is_err());
    }

    #[test]
    fn what_it_cannot_draw_is_refused_before_the_call() {
        let refused = |edit: fn(&mut Input)| {
            let mut i = input("gen4_image", json!({}));
            edit(&mut i);
            body(&i, None).err().map(|fault| fault.kind())
        };
        assert_eq!(refused(|i| i.count = Some(2)), Some(FaultKind::Client));
        assert_eq!(refused(|i| i.model = None), Some(FaultKind::Client));
        assert_eq!(
            refused(|i| i.mask = Some(image("https://a.example/m.png"))),
            Some(FaultKind::Client)
        );
        assert_eq!(
            refused(|i| i.aspect_ratio = Some("16:9".into())),
            Some(FaultKind::Client)
        );
        let b64 = input("gen4_image", json!({ "response_format": "b64_json" }));
        assert!(body(&b64, None).is_err());
    }

    #[test]
    fn a_task_made_is_polled_by_its_id_with_the_version() {
        let made = json!({ "id": "17f2", "estimatedCost": { "credits": 8 } });
        let Ok(Step::Wait(id)) = read(Bytes::from(made.to_string())) else {
            panic!("a task");
        };
        let mut head = http::Request::new(()).into_parts().0;
        poll(&mut head, &video::Input::Retrieve { id }).expect("a poll");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri.path(), "/tasks/17f2");
        assert_eq!(head.headers["x-runway-version"], "2024-11-06");
    }

    #[test]
    fn a_refusal_names_the_fields_runway_found_wrong() {
        let said = json!({ "error": "Validation of body failed", "issues": [
            { "code": "invalid_value", "path": ["ratio"], "message": "Invalid option" },
            { "code": "too_big", "path": ["referenceImages", 3], "message": "Too many" }] });
        let mut answer = http::Response::new(Bytes::from(said.to_string()));
        *answer.status_mut() = http::StatusCode::BAD_REQUEST;
        let fault = refusal(answer);
        assert_eq!(
            fault.message(),
            "Validation of body failed: ratio: Invalid option; referenceImages.3: Too many"
        );
        let mut plain = http::Response::new(Bytes::from(r#"{"error":"No credits"}"#));
        *plain.status_mut() = http::StatusCode::BAD_REQUEST;
        assert_eq!(refusal(plain).message(), "No credits");
    }

    #[test]
    fn a_task_is_read_by_its_status() {
        let step = |answer: Value| read(Bytes::from(answer.to_string()));
        for status in ["PENDING", "THROTTLED", "RUNNING"] {
            let waits = step(json!({ "id": "17f2", "status": status }));
            assert!(matches!(waits, Ok(Step::Pending)), "{status}");
        }
        let done = json!({ "id": "17f2", "status": "SUCCEEDED",
            "output": ["https://cdn.example/a/out.png?sig=x"], "cost": { "credits": 8 } });
        let Ok(Step::Done(out)) = step(done) else {
            panic!("an image");
        };
        let [
            Output::Start(_),
            Output::Image(drawn),
            Output::Native(native),
        ] = &out[..]
        else {
            panic!("an image and its charge");
        };
        assert_eq!(drawn.media.mime_type, "image/png");
        let usage = json!({ "credits": 8 });
        assert_eq!(RunwayImages::fields(native).get("usage"), Some(&usage));

        let moderated = json!({ "id": "17f2", "status": "FAILED",
            "failure": "The prompt was refused.", "failureCode": "SAFETY.INPUT.TEXT" });
        let fault = step(moderated).err().expect("refused");
        assert_eq!(fault.kind(), FaultKind::Client);
        assert_eq!(fault.code(), "content_filter");
        for ended in [
            json!({ "id": "17f2", "status": "FAILED", "failureCode": "INTERNAL" }),
            json!({ "id": "17f2", "status": "CANCELLED" }),
            json!({ "id": "17f2", "status": "SUCCEEDED", "output": [] }),
            json!({}),
        ] {
            let fault = step(ended.clone()).err().expect("failed");
            assert_eq!(fault.kind(), FaultKind::Provider, "{ended}");
        }
    }
}
