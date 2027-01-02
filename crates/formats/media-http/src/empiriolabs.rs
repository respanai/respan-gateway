//! EmpirioLabs AI's video generation, over HTTP, a provider format of the
//! [`video`](respan_gateway_media::video) kind, [`EmpirioLabsVideos`]; and
//! its images, OpenAI's but that it may answer one as a job
//! ([`EmpirioLabsImages`]).

use crate::edge::{
    Step, bind_jobs, bind_waited, derived, dimensions, ended_as, gets, job_error, job_in, job_of,
    nearest_ratio, posts, unsupported, video_at,
};
use crate::openai::OpenAiVideos;
use crate::openai::{OpenAiImages, images};
use crate::options::{Setting, pass};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_conversation_http::read_provider_error;
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::http::{self, StatusCode};
use respan_gateway_http::path::escape;
use respan_gateway_http::{Connect, Encoder, ProviderIo, Upstream, native::Json};
use respan_gateway_media::image;
use respan_gateway_media::video::{Create, Input, Job, Output, Status};
use serde_json::{Map, Value, json};

const NAME: &str = "empiriolabs-videos";

type Key = crate::Own<EmpirioLabsVideos>;

/// What `provider.options.empiriolabs` lets through, and where it goes.
const OPTIONS: [Setting; 1] = [("mode", &[])];

/// What starts the id of a job of EmpirioLabs AI's: its own ids are bare UUIDs.
pub(crate) const PREFIX: &str = "empiriolabs_";

/// The short sides, in pixels, of the resolutions its models document
/// (`480p`, `720p`, ...).
const SHORT_SIDES: [u32; 6] = [360, 480, 540, 720, 768, 1080];

/// The aspect ratios, width to height, its models document.
const ASPECTS: [(u32, u32); 8] = [
    (16, 9),
    (9, 16),
    (1, 1),
    (4, 3),
    (3, 4),
    (3, 2),
    (2, 3),
    (21, 9),
];

/// EmpirioLabs AI's video generation: `POST /v1/videos/generations` makes a
/// job and `GET /v1/jobs/{id}` polls it, at the API's host, its base URL
/// with no version.
///
/// A creation needs a model (`pixverse-v5`); its `seconds` go as its
/// `duration`, its reference image, a URL or a data URL of its bytes, as its
/// `image`, its `generate_audio` as the model's own audio switch (`audio` on
/// Pixverse v5.6 and Wan 2.6 and 3.0, `generate_audio_switch` on Pixverse
/// v6, `generate_audio` on Seedance 2, `sound` on Kling v3 and O3; a model
/// with none is sent none), its `aspect_ratio` and `resolution` as they are, else its `size`
/// as those, and its native fields of this format, such as `mode`, as they
/// are, which fill what neither says. A `size` whose short side is not
/// one its models document (360, 480, 540, 720, 768 or 1080) or whose shape
/// is not a documented ratio (16:9, 9:16, 1:1, 4:3, 3:4, 3:2, 2:3 or 21:9) is
/// refused, 400, before any call; a model that lacks the resolution
/// answers with its own error.
///
/// A job's id is the provider's after `empiriolabs_`. It is `processing`,
/// `completed` once its video is made, or `failed` with the error it gives;
/// `cancelled` is failed, as that. Its
/// videos are the `url`s of its `result`'s `data` ([`Job::videos`]), and the
/// `cost_usd` of its `usage`, what it charged, the job's native `cost_usd`.
/// It serves a video only there, so content, like another format's
/// operation, such as OpenAI's remix, delete, list or thumbnail, is
/// refused, 400, before any call.
///
/// A client of OpenAI's endpoint may send the `provider.options.empiriolabs`
/// settings of this vendor (`mode`), which join the body; another key, or one
/// a field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmpirioLabsVideos;

impl EmpirioLabsVideos {
    /// The format's name, `empiriolabs-videos`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for EmpirioLabsVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for EmpirioLabsVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| call(head, input, vendor.as_deref());
        Ok(bind_jobs(io, NAME, call, read_job))
    }
}

/// The call of `input`: its method and path, and its body's encoder.
fn call(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    match input {
        Input::Create(create) => posts(
            head,
            "/v1/videos/generations",
            &create_body(create, vendor)?,
        ),
        Input::Retrieve { id } => {
            let id = job_of("EmpirioLabs AI", PREFIX, id)?;
            gets(head, &format!("/v1/jobs/{}", escape(id)))
        }
        _ => Err(unsupported("EmpirioLabs AI", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = create.model.as_deref();
    let model =
        model.ok_or_else(|| Fault::bad_request("a video needs a model, such as pixverse-v5"))?;
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    v.insert("prompt".into(), create.prompt.clone().into());
    set(&mut v, "duration", create.seconds);
    let said = (create.resolution.is_some(), create.aspect_ratio.is_some());
    let shape = derived(create.size.as_deref(), said, shape_of)?;
    let resolution = (create.resolution.as_ref()).map(|r| r.to_ascii_lowercase());
    let resolution = resolution.or(shape.as_ref().map(|(r, _)| r.clone()));
    let aspect = (create.aspect_ratio.clone()).or(shape.map(|(_, a)| a));
    set(&mut v, "resolution", resolution);
    set(&mut v, "aspect_ratio", aspect);
    if let Some(switch) = audio_switch(model) {
        set(&mut v, switch, create.generate_audio);
    }
    set(&mut v, "image", create.reference.as_ref().map(media_url));
    pass::<OpenAiVideos>(
        &create.native,
        vendor,
        "EmpirioLabs video",
        &OPTIONS,
        &mut v,
    )?;
    merge_missing(&mut v, create.native.fields::<Key>());
    Ok(v)
}

/// The key of a model's audio switch, a boolean, if it has one: the models'
/// own documented names, matched on the id or an alias, its separators
/// left out.
fn audio_switch(model: &str) -> Option<&'static str> {
    let id: String = model.chars().filter(char::is_ascii_alphanumeric).collect();
    let id = id.to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|n| id.contains(n));
    match () {
        _ if has(&["seedance20", "seedance25"]) => Some("generate_audio"),
        _ if has(&["pixversev6", "pixversec1"]) => Some("generate_audio_switch"),
        _ if has(&["pixversev56", "wan26", "wan30"]) => Some("audio"),
        _ if ["klingv3", "klingklingv3", "klingo3"].contains(&id.as_str()) => Some("sound"),
        _ => None,
    }
}

/// Its resolution and aspect ratio of a size `WxH`: the resolution is the
/// short side's, the aspect ratio the documented one nearest (854x480 is
/// 16:9).
fn shape_of(size: &str) -> Result<(String, String), Fault> {
    let shape = dimensions(size).and_then(|(w, h)| {
        let (a, b) = nearest_ratio(w, h, &ASPECTS)?;
        let short = w.min(h);
        (SHORT_SIDES.contains(&short)).then(|| (format!("{short}p"), format!("{a}:{b}")))
    });
    shape.ok_or_else(|| {
        invalid(
            "size",
            "is not one EmpirioLabs AI makes: a short side of 360, 480, 540, 720, 768 or 1080 pixels and a shape of 16:9, 9:16, 1:1, 4:3, 3:4, 3:2, 2:3 or 21:9",
        )
    })
}

/// The job of an answer `raw`.
fn read_job(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let id = crate::edge::non_empty(&v["job_id"]);
    crate::edge::job_refused(&raw, &v, id)?;
    let id = id.ok_or_else(|| unreadable("has no id"))?;
    let state = v["status"].as_str();
    let status = match state {
        Some("processing") => Status::InProgress,
        Some("completed") => Status::Completed,
        Some("failed" | "cancelled") => Status::Failed,
        Some(other) => Status::Native(Native::json::<Key>(other)),
        None => return Err(unreadable("has no status")),
    };
    let mut job = Job::new(format!("{PREFIX}{id}"), status);
    job.model = v["model"].as_str().map(str::to_owned);
    job.error = match state {
        Some(ended @ "cancelled") => ended_as(job_error(&v["error"]), ended),
        _ => job_error(&v["error"]),
    };
    let result = &v["result"];
    let data = result["data"].as_array().map_or(&[][..], Vec::as_slice);
    job.seconds = (data.first()).and_then(|d| u32::try_from(d["duration_seconds"].as_u64()?).ok());
    job.videos = (data.iter())
        .filter_map(|d| d["url"].as_str())
        .map(video_at)
        .collect();
    if let Some(cost) = result["usage"].get("cost_usd").filter(|c| c.is_number()) {
        job.native = Native::json::<Key>(json!({ "cost_usd": cost }));
    }
    out.push(Output::Job(job));
    Ok(())
}

/// OpenAI's images as EmpirioLabs AI serves them, a provider format of
/// OpenAI's name, `openai-images`: an image it did not finish within its
/// wait, about four minutes, or was not asked to wait for (`sync: false`),
/// it answers as a job, polled at `GET /jobs/{id}`, beside the images'
/// path, until it ends, within the call. The job's `result` is the answer
/// it would have given, and a job that failed a 502 of the error it gives.
/// It streams no images, so its answer is read whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmpirioLabsImages;

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for EmpirioLabsImages {
    fn name(&self) -> &str {
        OpenAiImages::NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, image::Output, image::Input> for EmpirioLabsImages {
    fn name(&self) -> &str {
        OpenAiImages::NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<image::Output, image::Input>, Fault> {
        let owned = io.owns("provider");
        let call = move |head: &mut RequestHead, input: &image::Input| {
            images::post(head, input, false, owned)
        };
        Ok(bind_waited(
            io,
            OpenAiImages::NAME,
            call,
            poll_image,
            read_image,
        ))
    }
}

/// The poll of an image's job: beside the images' path, whose base URL has
/// the version.
fn poll_image(head: &mut RequestHead, input: &Input) -> Result<Box<dyn Encoder<Input>>, Fault> {
    match input {
        Input::Retrieve { id } => {
            let id = job_of("EmpirioLabs AI", PREFIX, id)?;
            gets(head, &format!("/jobs/{}", escape(id)))
        }
        _ => Err(unsupported("EmpirioLabs AI", input)),
    }
}

/// What an image answer `raw` says: OpenAI's images, or, of a job, its
/// result's once it completed, its failure, or that it has not ended.
fn read_image(raw: Bytes) -> Result<Step<image::Output>, Fault> {
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let mut out = Vec::new();
    if v["job_id"].is_null() {
        images::decode_whole(raw, &mut out)?;
        return Ok(Step::Done(out));
    }
    let job = job_in(read_job, raw)?;
    match job.status {
        Status::InProgress => Ok(Step::Wait(job.id)),
        Status::Completed => {
            images::decode_whole(Bytes::from(v["result"].to_string()), &mut out)?;
            Ok(Step::Done(out))
        }
        Status::Failed => {
            let said = json!({ "error": v["error"] }).to_string();
            let mut answer = http::Response::new(Bytes::from(said));
            *answer.status_mut() = StatusCode::BAD_GATEWAY;
            Err(read_provider_error(answer))
        }
        _ => Err(Fault::upstream(
            "EmpirioLabs AI's job is in no state it documents",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_conversation::{Media, MediaSource};
    use respan_gateway_http::http::{self, Method};
    use respan_gateway_media::video::JobError;

    fn head() -> RequestHead {
        http::Request::new(()).into_parts().0
    }

    fn jobs(raw: Value) -> Vec<Output> {
        let mut out = Vec::new();
        read_job(Bytes::from(raw.to_string()), &mut out).expect("read");
        out
    }

    #[test]
    fn generated_audio_is_the_models_own_switch() {
        let body = |model: &str| {
            let mut create = Create::new("a wave");
            create.model = Some(model.into());
            create.generate_audio = Some(false);
            Value::Object(create_body(&create, None).expect("written"))
        };
        assert_eq!(body("pixverse-v5.6")["audio"], false);
        assert_eq!(body("pixverse-v5-6")["audio"], false);
        assert_eq!(body("pixverse/v6")["generate_audio_switch"], false);
        assert_eq!(body("seedance-2.0-pro")["generate_audio"], false);
        assert_eq!(body("alibaba/wan-2.6")["audio"], false);
        assert_eq!(body("kling-v3")["sound"], false);
        let none = [
            "pixverse-v5",
            "kling-3-0-turbo",
            "minimax-h3",
            "kling-v3-motion-control",
        ];
        for model in none {
            let sent = body(model);
            for key in ["audio", "generate_audio", "generate_audio_switch", "sound"] {
                assert!(sent.get(key).is_none(), "{model} {key}");
            }
        }
    }

    #[test]
    fn the_kinds_shape_is_written_as_given_and_a_size_fills_the_rest() {
        let mut create = Create::new("a wave");
        create.model = Some("pixverse-v5".into());
        create.size = Some("1280x720".into());
        create.aspect_ratio = Some("1:1".into());
        let body = Value::Object(create_body(&create, None).expect("written"));
        assert_eq!(body["aspect_ratio"], "1:1");
        assert_eq!(body["resolution"], "720p");
        create.resolution = Some("1080P".into());
        create.size = Some("odd".into());
        let body = Value::Object(create_body(&create, None).expect("written"));
        assert_eq!(body["resolution"], "1080p");
        create.aspect_ratio = None;
        assert!(
            create_body(&create, None).is_ok(),
            "a size none can say is ignored"
        );
    }

    #[test]
    fn a_creation_is_a_job_of_a_duration_an_image_and_a_size() {
        let mut create = Create::new("a wave");
        create.model = Some("pixverse-v5".into());
        create.seconds = Some(5);
        create.reference = Some(Media::new(
            "image/png",
            MediaSource::Url("https://a.example/cat.png".into()),
        ));
        let body = create_body(&create, None).expect("written");
        assert_eq!(
            Value::Object(body),
            json!({ "model": "pixverse-v5", "prompt": "a wave", "duration": 5,
                "image": "https://a.example/cat.png" })
        );
        create.size = Some("854x480".into());
        create.native = EmpirioLabsVideos::with_fields(&create.native, |f| {
            f.insert("resolution".into(), "1080p".into());
            f.insert("mode".into(), "t2v".into());
        });
        let body = create_body(&create, None).expect("written");
        assert_eq!(
            (&body["resolution"], &body["aspect_ratio"], &body["mode"]),
            (&json!("480p"), &json!("16:9"), &json!("t2v")),
            "the size wins, the native fills"
        );
        for size in ["1000x1000", "1280x721x", "wide"] {
            create.size = Some(size.into());
            assert!(create_body(&create, None).is_err(), "{size}");
        }
        create.size = None;
        create.model = None;
        assert!(create_body(&create, None).is_err());
    }

    #[test]
    fn a_job_is_polled_by_its_id_and_its_content_refused() {
        let mut head = head();
        let retrieve = Input::Retrieve {
            id: "empiriolabs_f040-ec72".into(),
        };
        call(&mut head, &retrieve, None).expect("a call");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri.path(), "/v1/jobs/f040-ec72");
        let content = Input::Content {
            id: "empiriolabs_f040-ec72".into(),
            url: None,
        };
        let refused = call(&mut head, &content, None).err().expect("refused");
        assert_eq!(refused.code(), "unsupported");
    }

    #[test]
    fn an_error_said_in_a_success_is_no_job() {
        let said =
            json!({ "error": { "code": "insufficient_credits", "message": "Not enough credits" } });
        let mut out = Vec::new();
        let refused = read_job(Bytes::from(said.to_string()), &mut out).expect_err("no job");
        assert_eq!(refused.message(), "Not enough credits");
        let status = refused.get::<respan_gateway_http_faults::Status>();
        assert_eq!(status.map(|s| s.0.as_u16()), Some(502));
        assert!(out.is_empty());
    }

    #[test]
    fn a_job_is_read_by_its_status() {
        let running = json!({ "job_id": "f040", "status": "processing",
            "endpoint": "/v1/videos/generations", "model": "pixverse-v5" });
        let [Output::Job(job)] = &jobs(running)[..] else {
            panic!("a job");
        };
        assert_eq!(
            (job.id.as_str(), job.status.clone(), job.model.as_deref()),
            ("empiriolabs_f040", Status::InProgress, Some("pixverse-v5"))
        );

        let done = json!({ "job_id": "f040", "status": "completed", "result": {
            "data": [{ "url": "https://media.example/a.mp4?token=x", "duration_seconds": 5 }],
            "usage": { "cost_usd": 0.23 } } });
        let [Output::Job(job)] = &jobs(done)[..] else {
            panic!("a job");
        };
        assert_eq!(job.video_url(), Some("https://media.example/a.mp4?token=x"));
        assert_eq!(job.seconds, Some(5));
        assert_eq!(
            EmpirioLabsVideos::fields(&job.native).get("cost_usd"),
            Some(&json!(0.23))
        );

        let failed = json!({ "job_id": "f040", "status": "failed",
            "error": { "code": "content_policy", "message": "refused" } });
        let [Output::Job(job)] = &jobs(failed)[..] else {
            panic!("a job");
        };
        assert_eq!(job.status, Status::Failed);
        assert_eq!(
            job.error,
            Some(JobError::new(Some("content_policy".into()), "refused"))
        );
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_body_and_a_mapped_one_is_refused() {
        use crate::Natives;
        use crate::openai::OpenAiVideos;
        let options = |settings: Value| {
            let provider = json!({ "options": { "empiriolabs": settings, "other": { "x": 1 } } });
            let mut create = Create::new("a cat");
            create.model = Some("pixverse-v5".into());
            create.native = OpenAiVideos::with_fields(&Native::default(), |f| {
                f.insert("provider".into(), provider);
            });
            create
        };
        let create = options(json!({ "mode": "t2v" }));
        let body = create_body(&create, Some("empiriolabs")).expect("written");
        assert_eq!(body["mode"], "t2v");
        let body = create_body(&create, Some("other-vendor")).expect("written");
        assert!(body.get("mode").is_none());
        let create = options(json!({ "aspect_ratio": "x" }));
        let fault = create_body(&create, Some("empiriolabs")).expect_err("refused");
        assert!(
            fault
                .message()
                .contains("provider.options.empiriolabs.aspect_ratio")
        );
    }
}
