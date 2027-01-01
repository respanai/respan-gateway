//! Black Forest Labs' video generation, over HTTP: a provider format of the
//! [`video`](respan_gateway_media::video) kind, [`BflVideos`].

use super::{BflImages, USAGE, endpoint, regions, why};
use crate::edge::{
    Aspect, bind_provider, job_of, named_aspect, posts, sends, unsupported, video_at, whole_number,
};
use crate::openai::OpenAiVideos;
use crate::options::{Setting, pass};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::http::{Method, Uri};
use respan_gateway_http::path::{escape, set_location};
use respan_gateway_http::{
    Connect, Decoder, Encoder, KeyIn, ProviderIo, Reach, Upstream, Whole, native::Json,
};
use respan_gateway_media::video::{Create, Input, Job, JobError, Output, Status};
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock};

const NAME: &str = "bfl-videos";

type Key = crate::Own<BflVideos>;

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 1] = [("safety_tolerance", &[])];

/// What starts the id of a job of Black Forest Labs': its own ids are bare
/// UUIDs, and a task is polled at its region's host.
pub(crate) const PREFIX: &str = "bfl_";

/// The shapes FLUX 3 draws.
const ASPECTS: [Aspect; 8] = [
    ("21:9", 21, 9),
    ("2:1", 2, 1),
    ("16:9", 16, 9),
    ("4:3", 4, 3),
    ("1:1", 1, 1),
    ("3:4", 3, 4),
    ("9:16", 9, 16),
    ("9:21", 9, 21),
];

/// Black Forest Labs' FLUX 3 video generation: its model is an endpoint,
/// `POST /flux-3-video`, which answers a task at once, and the task's
/// `polling_url`, at a host of the region that runs it, is read with `GET`
/// until it ends. The key goes in `x-key`, its base URL is
/// `https://api.bfl.ai/v1`.
///
/// A creation needs a model. Its prompt is the `prompt`, its
/// `seconds` the `duration`, its `aspect_ratio` (or the nearest of its
/// `size`) and `resolution` as they are, its `generate_audio` as it is, and
/// its reference image, a URL or a data URL of its bytes, the one keyframe
/// that starts the video (`mode` `i2v`); without one the `mode` is `t2v`, or
/// `v2v` where its native fields name a `start_video`. A `seed` and a
/// `negative_prompt` are refused, 400, before any call.
///
/// A job's id is `bfl_`, the region's host and Black Forest Labs' own id,
/// which is all a poll needs. It is `Pending`, `Reasoning` or `Generating`
/// until it is `Ready`, its video the `sample` of its `result`; one moderated
/// is failed, coded `content_filter`, any other end failed as it says. The
/// `cost` in credits and the megapixels a task reports are the job's native
/// `cost`, `input_mp` and `output_mp`; a job made has the seconds asked for,
/// and a poll's none, as its answer does not say its length. It serves the
/// video only at its URL, so content, like another format's operation, is
/// refused, 400, before any call.
///
/// A client of OpenAI's endpoint may send the `provider.options` setting of
/// this format's vendor, `safety_tolerance`, which joins the body; another
/// key, or one a field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BflVideos;

impl BflVideos {
    /// The format's name, `bfl-videos`.
    pub const NAME: &'static str = NAME;
}

/// The key and the reach of its images.
impl Upstream for BflVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn key(&self) -> KeyIn {
        BflImages.key()
    }

    fn reach(&self) -> Reach {
        BflImages.reach()
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for BflVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let asked = Arc::new(OnceLock::new());
        let polled = asked.clone();
        let call = move |head: &mut RequestHead, input: &Input| {
            call(head, input, vendor.as_deref(), &asked)
        };
        Ok(bind_provider(io, NAME, call, move |_, sent| {
            let said: Value = serde_json::from_slice(sent.body()).unwrap_or_default();
            let seconds = whole_number(&said["duration"]).and_then(|s| u32::try_from(s).ok());
            let asked: Option<String> = polled.get().cloned();
            let read =
                move |raw, out: &mut Vec<Output>| read_job(raw, asked.as_deref(), seconds, out);
            Some(Box::new(Whole::new(read)) as Box<dyn Decoder<Output>>)
        }))
    }
}

/// A task as a job's id spells it after the prefix: `<host>_<id>`, the host
/// of its region below `.bfl.ai` (`api.us7`) and Black Forest Labs' own id.
struct Task<'a> {
    host: &'a str,
    id: &'a str,
}

impl<'a> Task<'a> {
    fn parse(spelled: &'a str) -> Option<Self> {
        let (host, id) = spelled.split_once('_')?;
        let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
        let spelled = !host.is_empty() && host.chars().all(named) && !id.is_empty();
        spelled.then_some(Task { host, id })
    }

    /// Where it is polled, if that is a host of Black Forest Labs'.
    fn location(&self) -> Option<String> {
        let id = escape(self.id);
        let at = format!("https://{}.bfl.ai/v1/get_result?id={id}", self.host);
        at.parse::<Uri>().ok().filter(regions).map(|_| at)
    }
}

/// The id of the job whose task `id` is polled at `polling_url`, if that
/// names a host of Black Forest Labs' that an id can spell.
fn issued(polling_url: &str, id: &str) -> Option<String> {
    let uri = polling_url.parse::<Uri>().ok().filter(regions)?;
    let host = uri.host()?.strip_suffix(".bfl.ai")?;
    let spelled = format!("{host}_{id}");
    Task::parse(&spelled).map(|_| format!("{PREFIX}{spelled}"))
}

/// The call of `input`: its method and path, and its body's encoder; the id
/// of a poll is kept in `asked` for its answer.
fn call(
    head: &mut RequestHead,
    input: &Input,
    vendor: Option<&str>,
    asked: &OnceLock<String>,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    match input {
        Input::Create(create) => {
            let model = create.model.as_deref().filter(|model| !model.is_empty());
            let model = model
                .ok_or_else(|| Fault::bad_request("a video needs a model, such as flux-3-video"))?;
            posts(head, &endpoint(model), &create_body(create, vendor)?)
        }
        Input::Retrieve { id } => {
            let spelled = job_of("Black Forest Labs", PREFIX, id)?;
            let at = Task::parse(spelled).and_then(|task| task.location());
            let at = at.ok_or_else(|| {
                Fault::not_found(format!("no Black Forest Labs video job is {id:?}"))
            })?;
            head.method = Method::GET;
            set_location(head, &at)?;
            let _ = asked.set(id.clone());
            Ok(sends(Bytes::new()))
        }
        _ => Err(unsupported("Black Forest Labs", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let mut v = Map::new();
    v.insert("prompt".into(), create.prompt.clone().into());
    let said = [
        ("seed", create.seed.is_some()),
        ("negative_prompt", create.negative_prompt.is_some()),
    ];
    if let Some((field, _)) = said.iter().find(|(_, said)| *said) {
        return Err(invalid(field, "is not taken by Black Forest Labs' video"));
    }
    let ratio = match (&create.aspect_ratio, create.size.as_deref()) {
        (Some(ratio), _) => Some(ratio.clone()),
        (None, Some(size)) => named_aspect(size, &ASPECTS, "Black Forest Labs")?
            .map(|((name, ..), _)| name.to_owned()),
        (None, None) => None,
    };
    set(&mut v, "duration", create.seconds);
    set(&mut v, "aspect_ratio", ratio);
    set(&mut v, "resolution", create.resolution.clone());
    set(&mut v, "generate_audio", create.generate_audio);
    set(
        &mut v,
        "keyframes",
        create.reference.as_ref().map(media_url),
    );
    let who = "Black Forest Labs video";
    pass::<OpenAiVideos>(&create.native, vendor, who, &OPTIONS, &mut v)?;
    merge_missing(&mut v, create.native.fields::<Key>());
    let mode = match () {
        _ if v.contains_key("keyframes") => "i2v",
        _ if v.contains_key("start_video") => "v2v",
        _ => "t2v",
    };
    v.entry("mode").or_insert(mode.into());
    Ok(v)
}

/// The job of an answer `raw`: a task made, of the `seconds` asked for, whose
/// id is spelled from its `polling_url`, or a poll's of the job `asked`.
fn read_job(
    raw: Bytes,
    asked: Option<&str>,
    seconds: Option<u32>,
    out: &mut Vec<Output>,
) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let id = crate::edge::non_empty(&v["id"]);
    crate::edge::job_refused(&raw, &v, id)?;
    let made = crate::edge::non_empty(&v["polling_url"]).zip(id);
    let (id, seconds) = match (made, asked) {
        (Some((at, id)), _) => {
            let id = issued(at, id).ok_or_else(|| unreadable("is polled outside its hosts"))?;
            (id, seconds)
        }
        (None, Some(id)) => (id.to_owned(), None),
        (None, None) => return Err(unreadable("names no task")),
    };
    let mut error = None;
    let status = match v["status"].as_str() {
        None if made.is_some() => Status::Queued,
        Some("Pending") => Status::Queued,
        Some("Reasoning" | "Generating") => Status::InProgress,
        Some("Ready") => Status::Completed,
        Some(ended @ ("Request Moderated" | "Content Moderated")) => {
            error = Some(JobError::new(Some("content_filter".into()), why(&v, ended)));
            Status::Failed
        }
        Some(ended @ ("Error" | "Task not found" | "No Card Generated")) => {
            let said = v["details"]["error"].as_str().unwrap_or(ended);
            error = Some(JobError::new(None, said));
            Status::Failed
        }
        Some(other) => Status::Native(Native::json::<Key>(other)),
        None => return Err(unreadable("has no status")),
    };
    let mut job = Job::new(id, status);
    job.seconds = seconds;
    job.error = error;
    if job.status == Status::Completed {
        let at = v["result"]["sample"].as_str();
        job.videos = vec![video_at(at.ok_or_else(|| unreadable("holds no video"))?)];
    }
    let usage: Map<String, Value> = USAGE
        .iter()
        .filter(|key| v[**key].is_number())
        .map(|key| ((*key).to_owned(), v[*key].clone()))
        .collect();
    if !usage.is_empty() {
        job.native = Native::json::<Key>(usage);
    }
    out.push(Output::Job(job));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_conversation::{Media, MediaSource};
    use respan_gateway_http::http;
    use respan_gateway_http::path::Located;
    use serde_json::json;

    fn clip_at(url: &str) -> Media {
        Media::new("video/mp4", MediaSource::Url(url.into()))
    }

    fn body(create: &Create) -> Value {
        Value::Object(create_body(create, Some("bfl")).expect("a body"))
    }

    fn read(raw: Value, asked: Option<&str>, seconds: Option<u32>) -> Job {
        let mut out = Vec::new();
        read_job(Bytes::from(raw.to_string()), asked, seconds, &mut out).expect("a job");
        let Some(Output::Job(job)) = out.pop() else {
            panic!("a job");
        };
        job
    }

    #[test]
    fn a_flux_3_creation_is_its_prompt_its_shape_and_its_mode() {
        let mut c = Create::new("a fox");
        c.seconds = Some(8);
        c.size = Some("1280x720".into());
        c.resolution = Some("fhd".into());
        c.generate_audio = Some(false);
        let want = json!({ "prompt": "a fox", "duration": 8, "aspect_ratio": "16:9",
            "resolution": "fhd", "generate_audio": false, "mode": "t2v" });
        assert_eq!(body(&c), want);
        c.aspect_ratio = Some("9:16".into());
        c.reference = Some(clip_at("https://a.example/start.png"));
        let started = body(&c);
        assert_eq!(started["aspect_ratio"], "9:16");
        assert_eq!(started["keyframes"], "https://a.example/start.png");
        assert_eq!(started["mode"], "i2v");
        c.aspect_ratio = None;
        c.size = Some("wide".into());
        assert!(create_body(&c, None).is_err());
    }

    #[test]
    fn what_the_model_does_not_take_is_refused_before_the_call() {
        let refused = |edit: fn(&mut Create)| {
            let mut c = Create::new("a fox");
            edit(&mut c);
            create_body(&c, None).is_err()
        };
        assert!(refused(|c| c.seed = Some(1)));
        assert!(refused(|c| c.negative_prompt = Some("blur".into())));
        assert!(!refused(|_| {}));
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_body_and_others_are_refused() {
        let options = |settings: Value| {
            let provider = json!({ "options": { "bfl": settings, "other": { "x": 1 } } });
            let mut c = Create::new("a fox");
            c.native = OpenAiVideos::with_fields(&Native::default(), |f| {
                f.insert("provider".into(), provider);
            });
            c
        };
        let c = options(json!({ "safety_tolerance": 4 }));
        assert_eq!(body(&c)["safety_tolerance"], 4);
        let c = options(json!({ "steps": 4 }));
        assert!(create_body(&c, Some("bfl")).is_err());
    }

    #[test]
    fn a_task_is_polled_at_its_region_by_the_job_id_it_was_given() {
        let made = json!({ "id": "76da", "polling_url": "https://api.us7.bfl.ai/v1/get_result?id=76da",
            "cost": 20.0, "input_mp": null, "output_mp": 0.9 });
        let job = read(made, None, Some(8));
        assert_eq!(job.id, "bfl_api.us7_76da");
        assert_eq!((job.status.clone(), job.seconds), (Status::Queued, Some(8)));
        let usage = json!({ "cost": 20.0, "output_mp": 0.9 });
        assert_eq!(
            &Value::Object(BflVideos::fields(&job.native).clone()),
            &usage
        );

        let mut head = http::Request::new(()).into_parts().0;
        let retrieve = Input::Retrieve { id: job.id.clone() };
        let asked = OnceLock::new();
        call(&mut head, &retrieve, None, &asked).expect("a poll");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri, "https://api.us7.bfl.ai/v1/get_result?id=76da");
        assert!(head.extensions.get::<Located>().is_some());
        assert_eq!(asked.get(), Some(&job.id));

        let outside =
            json!({ "id": "1", "polling_url": "https://evil.example/v1/get_result?id=1" });
        let mut out = Vec::new();
        assert!(read_job(Bytes::from(outside.to_string()), None, None, &mut out).is_err());
        for id in ["video_1", "bfl_api.us7", "bfl_evil.com/x#_1"] {
            let retrieve = Input::Retrieve { id: id.into() };
            let failed = call(&mut head, &retrieve, None, &OnceLock::new()).is_err();
            assert!(failed, "{id}");
        }
        let content = Input::Content {
            id: job.id,
            url: None,
        };
        let refused = call(&mut head, &content, None, &OnceLock::new());
        assert_eq!(refused.err().expect("refused").code(), "unsupported");
    }

    #[test]
    fn a_task_is_read_by_its_status() {
        let asked = Some("bfl_api.us7_76da");
        let waits = |status: &str| read(json!({ "id": "76da", "status": status }), asked, None);
        assert_eq!(waits("Pending").status, Status::Queued);
        assert_eq!(waits("Generating").status, Status::InProgress);

        let ready = json!({ "id": "76da", "status": "Ready", "cost": 20.0,
            "result": { "sample": "https://delivery.us7.bfl.ai/a/sample.mp4?sig=x" } });
        let job = read(ready, asked, None);
        assert_eq!(job.status, Status::Completed);
        assert_eq!(job.seconds, None);
        let at = "https://delivery.us7.bfl.ai/a/sample.mp4?sig=x";
        assert_eq!(job.video_url(), Some(at));
        assert_eq!(
            BflVideos::fields(&job.native).get("cost"),
            Some(&json!(20.0))
        );

        let moderated = json!({ "id": "76da", "status": "Content Moderated",
            "details": { "Moderation Reasons": ["Violence"] } });
        let job = read(moderated, asked, None);
        let said = JobError::new(
            Some("content_filter".into()),
            "Content Moderated (Violence)",
        );
        assert_eq!((job.status, job.error), (Status::Failed, Some(said)));
        let errored = read(json!({ "id": "76da", "status": "Error" }), asked, None);
        assert_eq!(errored.status, Status::Failed);

        let mut out = Vec::new();
        let bare = json!({ "id": "76da", "status": "Ready" });
        assert!(read_job(Bytes::from(bare.to_string()), asked, None, &mut out).is_err());
    }

    #[test]
    fn an_error_said_in_a_success_is_no_job() {
        let said = json!({ "error": { "message": "Insufficient credits" } });
        for asked in [None, Some("bfl_api.us7_76da")] {
            let mut out = Vec::new();
            let refused =
                read_job(Bytes::from(said.to_string()), asked, None, &mut out).expect_err("no job");
            assert_eq!(refused.message(), "Insufficient credits");
            let status = refused.get::<respan_gateway_http_faults::Status>();
            assert_eq!(status.map(|s| s.0.as_u16()), Some(502));
            assert!(out.is_empty());
        }
    }
}
