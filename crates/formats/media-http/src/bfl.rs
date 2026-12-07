//! Black Forest Labs' image generation, a task run to its end: a provider
//! format of the [`image`](respan_gateway_media::image) kind, [`BflImages`],
//! and its video generation, [`BflVideos`].

use crate::Natives;
use crate::edge::{Step, bind_waited, dimensions, posts, sends, unsupported};
use crate::openai::OpenAiImages;
use crate::options::{Setting, pass};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use respan_gateway_conversation::{Media, MediaSource};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, ErrorCode, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::http::{Method, Uri};
use respan_gateway_http::path::{escape, set_location};
use respan_gateway_http::{Connect, Encoder, KeyIn, ProviderIo, Reach, Upstream, native::Json};
use respan_gateway_media::image::{Image, Input, Output, Start};
use respan_gateway_media::video;
use serde_json::{Map, Value, json};

pub(crate) mod videos;

pub use videos::BflVideos;

const NAME: &str = "bfl-images";

type Key = crate::Own<BflImages>;

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 7] = [
    ("safety_tolerance", &[]),
    ("prompt_upsampling", &[]),
    ("disable_pup", &[]),
    ("raw", &[]),
    ("steps", &[]),
    ("guidance", &[]),
    ("image_prompt_strength", &[]),
];

/// What a task reports of its charge when it is made.
pub(crate) const USAGE: [&str; 3] = ["cost", "input_mp", "output_mp"];

/// Black Forest Labs' FLUX models on its own API, as a provider only. Each
/// model is an endpoint, `POST /{model}` of JSON (`/flux-2-pro`), which
/// answers a task at once: its `polling_url`, at a host of the region that
/// runs it, is read with `GET` until the task ends, within the call, so its
/// client waits as for any other image. The key goes in `x-key`, and to the
/// base URL's host alone: a poll at another carries none, and needs none.
///
/// A request needs a model. Its prompt is the `prompt`; the images to edit,
/// each a URL or a data URL of its bytes, are FLUX.3's `images`, FLUX1.1
/// and FLUX.1 dev's one `image_prompt`, FLUX.1 Fill's one `image`, and any
/// other model's `input_image`, `input_image_2` and so on. A `size` is the
/// `width` and `height`, or, for Kontext and FLUX1.1 Ultra, which take none,
/// the `aspect_ratio` it has; `auto` sends none. Its `aspect_ratio`,
/// `resolution`, `seed` and `output_format` go as they are, and its native
/// fields of this format fill what those do not say. A mask, as a URL or a
/// data URL, is the `mask` of the first image, for FLUX.3.1 and FLUX.1 Fill,
/// which takes its bytes as bare base64.
/// It draws one image a call: a count above one, a mask for another model,
/// FLUX.1 Fill's mask by URL, and a `response_format` but `url` are refused,
/// 400, before the call.
///
/// A task is `Pending`, `Reasoning` or `Generating` until it is `Ready`:
/// its image is the `sample` of its `result`, at a URL Black Forest Labs
/// signs for about ten minutes. One it moderated (`Request Moderated`,
/// `Content Moderated`) is a 400 coded `content_filter` naming why; any
/// other end is a 502. What
/// the task said of its charge when made, its `cost` in credits and the
/// megapixels it read and drew (`input_mp`, `output_mp`), where the model
/// reports them, is a native `{"usage": {..}}` after the image.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`safety_tolerance`, `prompt_upsampling`,
/// `disable_pup`, `raw`, `steps`, `guidance`, `image_prompt_strength`),
/// which join the body; another key, or one a field the request already
/// maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BflImages;

impl BflImages {
    /// The format's name, `bfl-images`.
    pub const NAME: &'static str = NAME;
}

/// The locations its calls may name: Black Forest Labs' own hosts, over
/// HTTPS alone, as a task is polled at its region's.
pub(crate) fn regions(uri: &Uri) -> bool {
    let host = uri.host().unwrap_or_default();
    uri.scheme_str() == Some("https") && host.ends_with(".bfl.ai")
}

/// The path of a model's endpoint below the base URL: `/flux-2-pro`.
pub(crate) fn endpoint(model: &str) -> String {
    let path: Vec<String> = model.split('/').map(escape).collect();
    format!("/{}", path.join("/"))
}

/// Its spec's: the key in `x-key`, over HTTP, a task's poll at the host
/// its answer names.
impl Upstream for BflImages {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-key")
    }

    fn reach(&self) -> Reach {
        Reach::Http {
            follow: Some(regions),
        }
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for BflImages {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let post = move |head: &mut RequestHead, input: &Input| {
            let model = input.model.as_deref().unwrap_or_default();
            posts(head, &endpoint(model), &body(input, vendor.as_deref())?)
        };
        Ok(bind_waited(io, NAME, post, poll, read))
    }
}

/// The poll of a task, known by the URL its making named.
fn poll(
    head: &mut RequestHead,
    input: &video::Input,
) -> Result<Box<dyn Encoder<video::Input>>, Fault> {
    match input {
        video::Input::Retrieve { id } => {
            head.method = Method::GET;
            set_location(head, id)?;
            Ok(sends(Bytes::new()))
        }
        _ => Err(unsupported("Black Forest Labs", input)),
    }
}

/// How a model takes the images to edit.
enum Sources {
    /// FLUX.3: a list, `images`.
    Listed,
    /// FLUX1.1 and FLUX.1 dev: one, `image_prompt`.
    Prompted,
    /// FLUX.1 Fill: one, `image`.
    Filled,
    /// Any other: `input_image`, `input_image_2` and so on.
    Numbered,
}

/// How `model` takes the images to edit.
fn sources(model: &str) -> Sources {
    if model.starts_with("flux-3") {
        Sources::Listed
    } else if model.starts_with("flux-pro-1.0-fill") {
        Sources::Filled
    } else if model.starts_with("flux-pro-1.1") || model.starts_with("flux-dev") {
        Sources::Prompted
    } else {
        Sources::Numbered
    }
}

/// Whether `model` takes a shape and no width and height.
fn is_shaped(model: &str) -> bool {
    model.starts_with("flux-kontext") || model.starts_with("flux-pro-1.1-ultra")
}

/// Whether `model` takes a mask of the first image to edit.
fn is_masked(model: &str) -> bool {
    model.starts_with("flux-3.1") || model.starts_with("flux-pro-1.0-fill")
}

/// The body of a call for `input`, of a client that named `vendor`.
fn body(input: &Input, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = input.model.as_deref().filter(|model| !model.is_empty());
    let model =
        model.ok_or_else(|| Fault::bad_request("an image needs a model, such as flux-2-pro"))?;
    let native = OpenAiImages::fields(&input.native);
    if input.mask.is_some() && !is_masked(model) {
        return Err(invalid("mask", "is not taken by this model"));
    }
    if input.count.is_some_and(|count| count > 1) {
        return Err(invalid(
            "n",
            "must be 1: Black Forest Labs draws one image a call",
        ));
    }
    if native.get("response_format").is_some_and(|f| f != "url") {
        return Err(invalid(
            "response_format",
            "must be url: Black Forest Labs answers an image by URL",
        ));
    }
    let mut v = Map::new();
    v.insert("prompt".into(), input.prompt.clone().into());
    let mut images = input.images.iter().map(media_url);
    match sources(model) {
        Sources::Listed if input.images.is_empty() => {}
        Sources::Listed => {
            v.insert("images".into(), images.collect::<Vec<_>>().into());
        }
        Sources::Prompted | Sources::Filled if input.images.len() > 1 => {
            return Err(invalid("image", "must be one for this model"));
        }
        Sources::Filled => set(&mut v, "image", images.next()),
        Sources::Prompted => set(&mut v, "image_prompt", images.next()),
        Sources::Numbered => {
            for (at, image) in images.enumerate() {
                let key = match at {
                    0 => "input_image".to_owned(),
                    at => format!("input_image_{}", at + 1),
                };
                v.insert(key, image.into());
            }
        }
    }
    let mask = input.mask.as_ref().map(|mask| match sources(model) {
        Sources::Filled => bare(mask),
        _ => Ok(media_url(mask)),
    });
    set(&mut v, "mask", mask.transpose()?);
    set(&mut v, "aspect_ratio", input.aspect_ratio.clone());
    if let Some(size) = input.size.as_deref().filter(|size| *size != "auto") {
        let (w, h) = dimensions(size).ok_or_else(|| invalid("size", "must be WIDTHxHEIGHT"))?;
        if !is_shaped(model) {
            v.insert("width".into(), w.into());
            v.insert("height".into(), h.into());
        } else if input.aspect_ratio.is_none() {
            let shared = common(w, h);
            let ratio = format!("{}:{}", w / shared, h / shared);
            v.insert("aspect_ratio".into(), ratio.into());
        }
    }
    set(&mut v, "resolution", input.resolution.clone());
    set(&mut v, "seed", input.seed);
    set(&mut v, "output_format", input.output_format.clone());
    pass::<OpenAiImages>(
        &input.native,
        vendor,
        "Black Forest Labs image",
        &OPTIONS,
        &mut v,
    )?;
    merge_missing(&mut v, input.native.fields::<Key>());
    Ok(v)
}

/// A mask as FLUX.1 Fill takes it: the base64 of its bytes, without a data
/// URL's head. It reads no other URL, which is refused.
fn bare(mask: &Media) -> Result<String, Fault> {
    match &mask.source {
        MediaSource::Bytes(bytes) => Ok(STANDARD.encode(bytes)),
        MediaSource::Url(url) => {
            let data = url
                .strip_prefix("data:")
                .and_then(|d| d.split_once(";base64,"));
            let data = data.map(|(_, data)| data.to_owned());
            data.ok_or_else(|| invalid("mask", "must be bytes: this model reads no URL"))
        }
    }
}

/// The greatest divisor two sides, neither zero, share.
fn common(a: u32, b: u32) -> u32 {
    match b {
        0 => a,
        b => common(b, a % b),
    }
}

/// What an answer `raw` says: a task made, with what it said of its
/// charge; one not ended; its image once ready; or its failure.
fn read(raw: Bytes) -> Result<Step<Output>, Fault> {
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    if let Some(at) = v["polling_url"].as_str() {
        let usage: Map<String, Value> = USAGE
            .iter()
            .filter(|key| v[**key].is_number())
            .map(|key| ((*key).to_owned(), v[*key].clone()))
            .collect();
        let said = match usage.is_empty() {
            true => Vec::new(),
            false => vec![Output::Native(Native::json::<Key>(
                json!({ "usage": usage }),
            ))],
        };
        return Ok(Step::Made(at.to_owned(), said));
    }
    match v["status"].as_str() {
        Some("Pending" | "Reasoning" | "Generating") => Ok(Step::Pending),
        Some("Ready") => {
            let at = v["result"]["sample"].as_str();
            let at = at.ok_or_else(|| Fault::upstream("Black Forest Labs' task holds no image"))?;
            let media = Media::new(mime_of(at), MediaSource::Url(at.to_owned()));
            Ok(Step::Done(vec![
                Output::Start(Start::default()),
                Output::Image(Image::new(media)),
            ]))
        }
        Some(moderated @ ("Request Moderated" | "Content Moderated")) => {
            let fault = format!(
                "Black Forest Labs refused the image: {}",
                why(&v, moderated)
            );
            Err(Fault::bad_request(fault).with(ErrorCode("content_filter".into())))
        }
        Some(other) => Err(Fault::upstream(format!(
            "Black Forest Labs' task ended as '{other}'"
        ))),
        None => Err(Fault::upstream(
            "Black Forest Labs' answer names no task and no status",
        )),
    }
}

/// What a moderated task `v` says of why: its state, and the reasons it names.
pub(crate) fn why(v: &Value, moderated: &str) -> String {
    let reasons = v["details"]["Moderation Reasons"].as_array();
    let reasons: Vec<&str> = (reasons.into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    match reasons.is_empty() {
        true => moderated.to_owned(),
        false => format!("{moderated} ({})", reasons.join(", ")),
    }
}

/// The type of the image at `url`, by its path's extension: a JPEG unless
/// it says another.
pub(crate) fn mime_of(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;
    use respan_gateway_http::http;
    use respan_gateway_http::path::Located;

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
        Value::Object(body(input, Some("bfl")).expect("a body"))
    }

    #[test]
    fn a_generation_is_its_prompt_its_sides_and_the_vendors_settings() {
        let options = json!({ "provider": { "options": {
            "bfl": { "safety_tolerance": 4 }, "other": { "x": 1 } } } });
        let mut i = input("flux-2-pro", options);
        i.size = Some("1536x1024".into());
        i.seed = Some(7);
        i.output_format = Some("png".into());
        i.count = Some(1);
        let want = json!({ "prompt": "an apple", "width": 1536, "height": 1024, "seed": 7,
            "output_format": "png", "safety_tolerance": 4 });
        assert_eq!(sent(&i), want);
        i.size = Some("auto".into());
        assert!(sent(&i).get("width").is_none());
    }

    #[test]
    fn the_images_to_edit_go_as_the_model_takes_them() {
        let mut i = input("flux-2-klein-4b", json!({}));
        i.images = vec![
            image("https://a.example/1.png"),
            image("https://a.example/2.png"),
        ];
        let numbered = sent(&i);
        assert_eq!(numbered["input_image"], "https://a.example/1.png");
        assert_eq!(numbered["input_image_2"], "https://a.example/2.png");
        i.model = Some("flux-3-image".into());
        let listed = json!(["https://a.example/1.png", "https://a.example/2.png"]);
        assert_eq!(sent(&i)["images"], listed);
        i.model = Some("flux-pro-1.1".into());
        assert!(body(&i, None).is_err(), "it takes one");
        i.images.truncate(1);
        assert_eq!(sent(&i)["image_prompt"], "https://a.example/1.png");
        i.model = Some("flux-pro-1.0-fill".into());
        i.mask = Some(image("data:image/png;base64,bWFzaw=="));
        let filled = sent(&i);
        assert_eq!(filled["image"], "https://a.example/1.png");
        assert_eq!(filled["mask"], "bWFzaw==");
        assert!(filled.get("input_image").is_none());
        i.mask = Some(Media::new("image/png", MediaSource::Bytes("mask".into())));
        assert_eq!(sent(&i)["mask"], "bWFzaw==");
        i.images.push(image("https://a.example/2.png"));
        assert!(body(&i, None).is_err(), "it takes one");
        i.images.truncate(1);
        i.mask = Some(image("https://a.example/m.png"));
        assert!(body(&i, None).is_err(), "it reads no mask by URL");
    }

    #[test]
    fn a_size_is_the_shape_of_a_model_that_takes_no_sides() {
        let mut i = input("flux-kontext-pro", json!({}));
        i.size = Some("1536x1024".into());
        assert_eq!(
            sent(&i),
            json!({ "prompt": "an apple", "aspect_ratio": "3:2" })
        );
        i.aspect_ratio = Some("16:9".into());
        assert_eq!(sent(&i)["aspect_ratio"], "16:9");
        i.size = Some("wide".into());
        assert!(body(&i, None).is_err());
    }

    #[test]
    fn what_it_cannot_draw_is_refused_before_the_call() {
        let refused = |edit: fn(&mut Input)| {
            let mut i = input("flux-2-pro", json!({}));
            edit(&mut i);
            body(&i, None).err().map(|fault| fault.kind())
        };
        assert_eq!(refused(|i| i.count = Some(2)), Some(FaultKind::Client));
        assert_eq!(
            refused(|i| i.mask = Some(image("https://a.example/m.png"))),
            Some(FaultKind::Client)
        );
        assert_eq!(refused(|i| i.model = None), Some(FaultKind::Client));
        let mut masked = input("flux-3.1-image", json!({}));
        masked.mask = Some(image("https://a.example/m.png"));
        assert_eq!(sent(&masked)["mask"], "https://a.example/m.png");
        let b64 = input("flux-2-pro", json!({ "response_format": "b64_json" }));
        assert!(body(&b64, None).is_err());
    }

    #[test]
    fn a_task_made_is_polled_where_it_says_and_keeps_its_charge() {
        let made = json!({ "id": "76da", "polling_url": "https://api.us7.bfl.ai/v1/get_result?id=76da",
            "cost": 1.5, "input_mp": 0.56, "output_mp": 1.0 });
        let Ok(Step::Made(at, said)) = read(Bytes::from(made.to_string())) else {
            panic!("a task");
        };
        let [Output::Native(native)] = &said[..] else {
            panic!("its usage");
        };
        let usage = json!({ "cost": 1.5, "input_mp": 0.56, "output_mp": 1.0 });
        assert_eq!(BflImages::fields(native).get("usage"), Some(&usage));
        let mut head = http::Request::new(()).into_parts().0;
        poll(&mut head, &video::Input::Retrieve { id: at }).expect("a poll");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri, "https://api.us7.bfl.ai/v1/get_result?id=76da");
        assert!(head.extensions.get::<Located>().is_some());

        let unpriced = json!({ "id": "1c22", "polling_url": "https://api.us2.bfl.ai/v1/get_result?id=1c22",
            "cost": null, "input_mp": null, "output_mp": null });
        let Ok(Step::Made(_, said)) = read(Bytes::from(unpriced.to_string())) else {
            panic!("a task");
        };
        assert!(said.is_empty());
    }

    #[test]
    fn a_task_is_read_by_its_status() {
        let step = |answer: Value| read(Bytes::from(answer.to_string()));
        for status in ["Pending", "Reasoning", "Generating"] {
            let waits = step(json!({ "id": "76da", "status": status, "result": null }));
            assert!(matches!(waits, Ok(Step::Pending)), "{status}");
        }
        let ready = json!({ "id": "76da", "status": "Ready",
            "result": { "sample": "https://delivery.us7.bfl.ai/a/sample.png?sig=x", "seed": 1 } });
        let Ok(Step::Done(out)) = step(ready) else {
            panic!("an image");
        };
        let [Output::Start(_), Output::Image(drawn)] = &out[..] else {
            panic!("an image");
        };
        assert_eq!(drawn.media.mime_type, "image/png");
        let at = MediaSource::Url("https://delivery.us7.bfl.ai/a/sample.png?sig=x".into());
        assert_eq!(drawn.media.source, at);

        let moderated = json!({ "id": "9110", "status": "Request Moderated", "result": null,
            "details": { "Moderation Reasons": ["Violence"] } });
        let fault = step(moderated).err().expect("refused");
        assert_eq!(fault.kind(), FaultKind::Client);
        assert_eq!(fault.code(), "content_filter");
        assert!(fault.message().ends_with("Request Moderated (Violence)"));
        for ended in [
            json!({ "status": "Error" }),
            json!({ "status": "Ready" }),
            json!({}),
        ] {
            let fault = step(ended.clone()).err().expect("failed");
            assert_eq!(fault.kind(), FaultKind::Provider, "{ended}");
        }
    }

    #[test]
    fn a_task_is_polled_only_at_its_own_hosts_over_https() {
        let allowed = |url: &str| url.parse::<Uri>().is_ok_and(|uri| regions(&uri));
        assert!(allowed("https://api.us7.bfl.ai/v1/get_result?id=1"));
        assert!(!allowed("http://api.us7.bfl.ai/v1/get_result?id=1"));
        assert!(!allowed("https://bfl.ai.example/v1/get_result?id=1"));
        assert!(!allowed("https://evilbfl.ai/v1/get_result?id=1"));
    }
}
