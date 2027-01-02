//! Vidu's video generation, over HTTP: a provider format of the
//! [`video`](respan_gateway_media::video) kind, [`ViduVideos`].

use crate::edge::{
    Aspect, bind_provider, gets, job_of, named_aspect, posts, unsupported, video_at, whole_number,
};
use crate::openai::OpenAiVideos;
use crate::options::{Setting, pass};
use percent_encoding::percent_decode_str;
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::escape;
use respan_gateway_http::{
    Connect, Decoder, Encoder, KeyIn, ProviderIo, Upstream, Whole, native::Json,
};
use respan_gateway_media::video::{Create, Input, Job, JobError, Output, Status};
use serde_json::{Map, Value, json};

const NAME: &str = "vidu-videos";

type Key = crate::Own<ViduVideos>;

/// What `provider.options.vidu` lets through, and where it goes.
const OPTIONS: [Setting; 5] = [
    ("off_peak", &[]),
    ("movement_amplitude", &[]),
    ("voice_id", &[]),
    ("is_rec", &[]),
    ("watermark", &[]),
];

/// What starts the id of a job of Vidu's: its own ids are bare numbers.
pub(crate) const PREFIX: &str = "vidu_";

/// The shapes Vidu draws from a prompt alone.
const ASPECTS: [Aspect; 5] = [
    ("16:9", 16, 9),
    ("9:16", 9, 16),
    ("4:3", 4, 3),
    ("3:4", 3, 4),
    ("1:1", 1, 1),
];

/// The `err_code`s of a task Vidu's moderation ended.
const MODERATED: [&str; 5] = [
    "TaskPromptPolicyViolation",
    "CreationPolicyViolation",
    "AuditSubmitIllegal",
    "AuditFailed",
    "PhotoAuditNotPass",
];

/// Vidu's video generation: `POST /text2video` makes a task from a prompt
/// alone and `POST /img2video` one from an image that starts the video, and
/// `GET /tasks/{id}/creations` polls it. The key goes as `Authorization:
/// Token <key>`, its base URL is `https://api.vidu.com/ent/v2`.
///
/// A creation needs a model (`viduq3-pro`). Its prompt is the `prompt`, its
/// `seconds` the `duration`, its `resolution` and `seed` as they are, its
/// `generate_audio` the `audio`, and its native fields of this format as
/// they are. Its reference image, a URL or a data URL of its bytes, is the
/// one of `images`; a video from an image has the image's shape, so an
/// `aspect_ratio` beside one is refused, and without one the `aspect_ratio`
/// is the request's, or the nearest of its `size`. A `negative_prompt` is
/// refused, 400, before any call.
///
/// A job's id is Vidu's after `vidu_`. It is `created` or `queueing`, then
/// `processing`, until it is `success`, its videos the `url` of each of its
/// `creations`, which Vidu serves for a day; one `failed` says why in its
/// `err_msg`, or its `err_code` alone, coded `content_filter` where its
/// moderation ended it. The
/// `credits` a task cost are the job's native `credits`; a job made has the
/// seconds and the model its answer names. It serves a video only at its
/// URL, so content, like another format's operation, is refused, 400,
/// before any call.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`off_peak`, `movement_amplitude`, `voice_id`,
/// `is_rec`, `watermark`), which join the body; another key, or one a field the request
/// already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViduVideos;

impl ViduVideos {
    /// The format's name, `vidu-videos`.
    pub const NAME: &'static str = NAME;
}

/// Its spec's: the key after `Token`, over HTTP, beside its base URL.
impl Upstream for ViduVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        KeyIn::Scheme("Token")
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for ViduVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| call(head, input, vendor.as_deref());
        Ok(bind_provider(io, NAME, call, |_, sent| {
            // A poll's answer may leave its id out: it is the one asked for.
            let path = sent.uri().path().strip_suffix("/creations");
            let asked = path
                .and_then(|path| path.rsplit_once("/tasks/"))
                .map(|(_, id)| percent_decode_str(id).decode_utf8_lossy().into_owned());
            let read = move |raw, out: &mut Vec<Output>| read_job(raw, asked.as_deref(), out);
            Some(Box::new(Whole::new(read)) as Box<dyn Decoder<Output>>)
        }))
    }
}

/// The call of `input`: its method and path, and its body's encoder.
fn call(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    match input {
        Input::Create(create) => {
            let body = create_body(create, vendor)?;
            let path = match body.contains_key("images") {
                true => "/img2video",
                false => "/text2video",
            };
            posts(head, path, &body)
        }
        Input::Retrieve { id } => {
            let id = job_of("Vidu", PREFIX, id)?;
            gets(head, &format!("/tasks/{}/creations", escape(id)))
        }
        _ => Err(unsupported("Vidu", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = create.model.as_deref().filter(|model| !model.is_empty());
    let model =
        model.ok_or_else(|| Fault::bad_request("a video needs a model, such as viduq3-pro"))?;
    if create.negative_prompt.is_some() {
        return Err(invalid("negative_prompt", "is not taken by Vidu's video"));
    }
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    v.insert("prompt".into(), create.prompt.clone().into());
    set(&mut v, "duration", create.seconds);
    set(&mut v, "resolution", create.resolution.clone());
    set(&mut v, "seed", create.seed);
    set(&mut v, "audio", create.generate_audio);
    match &create.reference {
        Some(_) if create.aspect_ratio.is_some() => {
            let why = "is the image's for Vidu's video from an image";
            return Err(invalid("aspect_ratio", why));
        }
        Some(reference) => _ = v.insert("images".into(), json!([media_url(reference)])),
        None => {
            let ratio = match (&create.aspect_ratio, create.size.as_deref()) {
                (Some(ratio), _) => Some(ratio.clone()),
                (None, Some(size)) => {
                    named_aspect(size, &ASPECTS, "Vidu")?.map(|((name, ..), _)| name.to_owned())
                }
                (None, None) => None,
            };
            set(&mut v, "aspect_ratio", ratio);
        }
    }
    pass::<OpenAiVideos>(&create.native, vendor, "Vidu video", &OPTIONS, &mut v)?;
    merge_missing(&mut v, create.native.fields::<Key>());
    Ok(v)
}

/// The job of an answer `raw`: a task made, which names itself, its model
/// and its seconds, or a poll's, its id the one `asked` for if it says none.
fn read_job(raw: Bytes, asked: Option<&str>, out: &mut Vec<Output>) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let id = crate::edge::non_empty(&v["task_id"]).or_else(|| crate::edge::non_empty(&v["id"]));
    crate::edge::job_refused(&raw, &v, id)?;
    let id = id.or(asked);
    let id = id.ok_or_else(|| unreadable("has no id"))?;
    let status = match v["state"].as_str() {
        Some("created" | "queueing") => Status::Queued,
        Some("processing") => Status::InProgress,
        Some("success") => Status::Completed,
        Some("failed") => Status::Failed,
        Some(other) => Status::Native(Native::json::<Key>(other)),
        None => return Err(unreadable("has no state")),
    };
    let mut job = Job::new(format!("{PREFIX}{id}"), status);
    job.model = v["model"].as_str().map(str::to_owned);
    job.seconds = whole_number(&v["duration"]).and_then(|s| u32::try_from(s).ok());
    if job.status == Status::Failed {
        let said = v["err_code"].as_str().filter(|code| !code.is_empty());
        let code = said.map(|code| match MODERATED.contains(&code) {
            true => "content_filter".to_owned(),
            false => code.to_owned(),
        });
        let why = v["err_msg"].as_str().filter(|why| !why.is_empty());
        job.error = Some(JobError::new(code, why.or(said).unwrap_or("failed")));
    }
    job.videos = (v["creations"].as_array().into_iter().flatten())
        .filter_map(|made| made["url"].as_str().filter(|url| !url.is_empty()))
        .map(video_at)
        .collect();
    if job.status == Status::Completed && job.videos.is_empty() {
        return Err(unreadable("holds no video"));
    }
    if v["credits"].is_number() {
        job.native = Native::json::<Key>(json!({ "credits": v["credits"] }));
    }
    out.push(Output::Job(job));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_conversation::{Media, MediaSource};
    use respan_gateway_http::http::{self, Method};

    fn create() -> Create {
        let mut create = Create::new("a fox");
        create.model = Some("viduq3-pro".into());
        create
    }

    fn read(raw: Value) -> Job {
        let mut out = Vec::new();
        read_job(Bytes::from(raw.to_string()), Some("8868"), &mut out).expect("a job");
        let Some(Output::Job(job)) = out.pop() else {
            panic!("a job");
        };
        job
    }

    #[test]
    fn a_creation_from_a_prompt_is_its_shape_its_length_and_its_sound() {
        let mut c = create();
        c.seconds = Some(8);
        c.size = Some("1280x720".into());
        c.resolution = Some("1080p".into());
        c.seed = Some(7);
        c.generate_audio = Some(false);
        let body = create_body(&c, None).expect("written");
        let want = json!({ "model": "viduq3-pro", "prompt": "a fox", "duration": 8,
            "resolution": "1080p", "seed": 7, "audio": false, "aspect_ratio": "16:9" });
        assert_eq!(Value::Object(body), want);
        c.size = Some("1000x300".into());
        assert!(create_body(&c, None).is_err());
        c.aspect_ratio = Some("9:16".into());
        assert_eq!(
            create_body(&c, None).expect("written")["aspect_ratio"],
            "9:16"
        );
        c.negative_prompt = Some("blur".into());
        assert!(create_body(&c, None).is_err());
        c.model = None;
        assert!(create_body(&create(), None).is_ok() && create_body(&c, None).is_err());
    }

    #[test]
    fn a_creation_from_an_image_goes_to_its_endpoint_with_the_images_shape() {
        let mut c = create();
        c.size = Some("1280x720".into());
        let at = "https://a.example/start.png";
        c.reference = Some(Media::new("image/png", MediaSource::Url(at.into())));
        let body = create_body(&c, None).expect("written");
        let want = json!({ "model": "viduq3-pro", "prompt": "a fox", "images": [at] });
        assert_eq!(Value::Object(body), want);
        let mut head = http::Request::new(()).into_parts().0;
        call(&mut head, &Input::Create(c.clone()), None).expect("a call");
        assert_eq!(
            (&head.method, head.uri.path()),
            (&Method::POST, "/img2video")
        );
        c.aspect_ratio = Some("16:9".into());
        assert!(create_body(&c, None).is_err());
        call(&mut head, &Input::Create(create()), None).expect("a call");
        assert_eq!(head.uri.path(), "/text2video");
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_body_and_others_are_refused() {
        let options = |settings: Value| {
            let provider = json!({ "options": { "vidu": settings, "other": { "x": 1 } } });
            let mut c = create();
            c.native = OpenAiVideos::with_fields(&Native::default(), |f| {
                f.insert("provider".into(), provider);
            });
            c
        };
        let c = options(json!({ "off_peak": true }));
        assert_eq!(
            create_body(&c, Some("vidu")).expect("written")["off_peak"],
            true
        );
        assert!(
            create_body(&c, Some("other-vendor"))
                .expect("written")
                .get("off_peak")
                .is_none()
        );
        let c = options(json!({ "callback_url": "https://a.example" }));
        assert!(create_body(&c, Some("vidu")).is_err());
    }

    #[test]
    fn a_job_is_polled_by_its_id_and_its_content_refused() {
        let mut head = http::Request::new(()).into_parts().0;
        let retrieve = Input::Retrieve {
            id: "vidu_8868".into(),
        };
        call(&mut head, &retrieve, None).expect("a call");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri.path(), "/tasks/8868/creations");
        let other = Input::Retrieve {
            id: "video_1".into(),
        };
        assert!(call(&mut head, &other, None).is_err());
        let content = Input::Content {
            id: "vidu_8868".into(),
            url: None,
        };
        let refused = call(&mut head, &content, None).err().expect("refused");
        assert_eq!(refused.code(), "unsupported");
    }

    #[test]
    fn an_error_said_in_a_success_is_no_job() {
        let said =
            json!({ "error": { "code": "CreditInsufficient", "message": "credit not enough" } });
        let mut out = Vec::new();
        let refused =
            read_job(Bytes::from(said.to_string()), Some("8868"), &mut out).expect_err("no job");
        assert_eq!(refused.message(), "credit not enough");
        let status = refused.get::<respan_gateway_http_faults::Status>();
        assert_eq!(status.map(|s| s.0.as_u16()), Some(502));
        assert!(out.is_empty());
    }

    #[test]
    fn a_task_is_read_by_its_state() {
        let made = json!({ "task_id": "9001", "state": "created", "model": "viduq3-pro",
            "duration": 8, "credits": 160 });
        let job = read(made);
        assert_eq!(
            (job.id.as_str(), job.status.clone()),
            ("vidu_9001", Status::Queued)
        );
        assert_eq!(
            (job.model.as_deref(), job.seconds),
            (Some("viduq3-pro"), Some(8))
        );
        let credits = ViduVideos::fields(&job.native).get("credits");
        assert_eq!(credits, Some(&json!(160)));

        assert_eq!(read(json!({ "state": "queueing" })).status, Status::Queued);
        let running = read(json!({ "state": "processing" }));
        assert_eq!(
            (running.id.as_str(), running.status),
            ("vidu_8868", Status::InProgress)
        );

        let done = json!({ "id": "8868", "state": "success", "err_code": "", "credits": 160,
            "creations": [{ "id": "c1", "url": "https://a.example/v.mp4",
                "cover_url": "https://a.example/c.jpg" }] });
        let job = read(done);
        assert_eq!(job.status, Status::Completed);
        assert_eq!(job.video_url(), Some("https://a.example/v.mp4"));

        let moderated = read(json!({ "state": "failed", "err_code": "CreationPolicyViolation" }));
        let said = JobError::new(Some("content_filter".into()), "CreationPolicyViolation");
        assert_eq!(
            (moderated.status, moderated.error),
            (Status::Failed, Some(said))
        );
        let told = json!({ "state": "failed", "err_code": "Internal", "err_msg": "no GPU" });
        let said = JobError::new(Some("Internal".into()), "no GPU");
        assert_eq!(read(told).error, Some(said));
        let failed = read(json!({ "state": "failed", "err_code": "" }));
        assert_eq!(failed.error, Some(JobError::new(None, "failed")));

        let mut out = Vec::new();
        let bare = json!({ "state": "success", "creations": [] });
        assert!(read_job(Bytes::from(bare.to_string()), Some("8868"), &mut out).is_err());
    }
}
