//! Runway's video generation, over HTTP: a provider format of the
//! [`video`](respan_gateway_media::video) kind, [`RunwayVideos`].

use super::{charged, is_moderated, polls, ratio, refusal, versioned};
use crate::edge::{
    bind_provider_with, ended_as, job_of, posts, unsupported, video_at, whole_number,
};
use crate::openai::OpenAiVideos;
use crate::options::{Setting, pass};
use percent_encoding::percent_decode_str;
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::{Connect, Decoder, Encoder, ProviderIo, Upstream, Whole, native::Json};
use respan_gateway_media::video::{Create, Input, Job, JobError, Output, Status};
use serde_json::{Map, Value};

const NAME: &str = "runway-videos";

type Key = crate::Own<RunwayVideos>;

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 2] = [("contentModeration", &[]), ("videoUri", &[])];

/// What starts the id of a job of Runway's: its own ids are bare UUIDs.
pub(crate) const PREFIX: &str = "runway_";

/// Runway's video generation: a creation makes a task, which
/// `GET /tasks/{id}` polls. A bearer key, its base URL
/// `https://api.dev.runwayml.com/v1`; every call names the API's version,
/// `X-Runway-Version: 2024-11-06`.
///
/// A creation needs a model (`gen4.5`). Its prompt is the `promptText`, its
/// `seconds` the `duration`, its `size`, `WxH`, the `ratio` (`1280:720`),
/// which Runway takes as the pixels to draw, its `seed` as it is, and its
/// reference image, a URL or a data URL of its bytes, the `promptImage` the
/// video starts from. Its native fields of this format fill what those do
/// not say, such as the `videoUri` of a video to edit. It is a
/// `POST /video_to_video` where it names a `videoUri`,
/// a `POST /image_to_video` where it has a `promptImage`, and a
/// `POST /text_to_video` otherwise. A `negative_prompt`, a
/// `generate_audio`, an `aspect_ratio` and a `resolution` are refused, 400,
/// before any call.
///
/// A job's id is Runway's after `runway_`. It is `PENDING` or `THROTTLED`
/// (queued), `RUNNING`, `SUCCEEDED`, its videos the URLs of its `output`,
/// which Runway serves for a day or two, or `FAILED`, with its `failure` and
/// `failureCode`, coded `content_filter` where moderation refused it
/// (`SAFETY`); one `CANCELLED` is failed as that. A job made has the
/// seconds asked for; the credits one that ended was charged, its `cost`,
/// are the job's native `credits`. It serves a video only at its URL, so
/// content, like another format's operation, is refused, 400, before any
/// call.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor, `contentModeration` and the `videoUri` of a video
/// to edit, which join the body; another key, or one a field the request
/// already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunwayVideos;

impl RunwayVideos {
    /// The format's name, `runway-videos`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for RunwayVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for RunwayVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().map(str::to_owned);
        let call =
            move |head: &mut RequestHead, input: &Input| call(head, input, vendor.as_deref());
        Ok(bind_provider_with(io, NAME, refusal, call, |_, sent| {
            let said: Value = serde_json::from_slice(sent.body()).unwrap_or_default();
            let seconds = whole_number(&said["duration"]).and_then(|s| u32::try_from(s).ok());
            // A poll's answer is of the task asked for.
            let asked = (sent.uri().path().rsplit_once("/tasks/"))
                .map(|(_, id)| percent_decode_str(id).decode_utf8_lossy().into_owned());
            let read =
                move |raw, out: &mut Vec<Output>| read_job(raw, asked.as_deref(), seconds, out);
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
            let path = match () {
                () if body.contains_key("videoUri") => "/video_to_video",
                () if body.contains_key("promptImage") => "/image_to_video",
                () => "/text_to_video",
            };
            versioned(head);
            posts(head, path, &body)
        }
        Input::Retrieve { id } => polls(head, job_of("Runway", PREFIX, id)?),
        _ => Err(unsupported("Runway", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = create.model.as_deref().filter(|model| !model.is_empty());
    let model = model.ok_or_else(|| Fault::bad_request("a video needs a model, such as gen4.5"))?;
    let said = [
        ("negative_prompt", create.negative_prompt.is_some()),
        ("generate_audio", create.generate_audio.is_some()),
        ("aspect_ratio", create.aspect_ratio.is_some()),
        ("resolution", create.resolution.is_some()),
    ];
    if let Some((field, _)) = said.iter().find(|(_, said)| *said) {
        return Err(invalid(field, "is not taken by Runway's video"));
    }
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    if !create.prompt.is_empty() {
        v.insert("promptText".into(), create.prompt.clone().into());
    }
    set(&mut v, "duration", create.seconds);
    set(
        &mut v,
        "ratio",
        create.size.as_deref().map(ratio).transpose()?,
    );
    set(&mut v, "seed", create.seed);
    set(
        &mut v,
        "promptImage",
        create.reference.as_ref().map(media_url),
    );
    pass::<OpenAiVideos>(&create.native, vendor, "Runway video", &OPTIONS, &mut v)?;
    merge_missing(&mut v, create.native.fields::<Key>());
    Ok(v)
}

/// The job of an answer `raw`: a task made, of the `seconds` asked for, or
/// a poll's of the task `asked`.
fn read_job(
    raw: Bytes,
    asked: Option<&str>,
    seconds: Option<u32>,
    out: &mut Vec<Output>,
) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let id = crate::edge::non_empty(&v["id"]);
    let has_job = id.is_some() || asked.is_some() && crate::edge::non_empty(&v["status"]).is_some();
    crate::edge::check_job(raw, &v, has_job)?;
    let id = id.or(asked).ok_or_else(|| unreadable("has no id"))?;
    let mut error = None;
    let status = match v["status"].as_str() {
        None | Some("PENDING" | "THROTTLED") => Status::Queued,
        Some("RUNNING") => Status::InProgress,
        Some("SUCCEEDED") => Status::Completed,
        Some("FAILED") => {
            let code = v["failureCode"].as_str();
            let code = match code {
                Some(code) if is_moderated(code) => Some("content_filter"),
                code => code,
            };
            let said = v["failure"].as_str().unwrap_or("failed");
            error = Some(JobError::new(code.map(str::to_owned), said));
            Status::Failed
        }
        Some("CANCELLED") => {
            error = ended_as(None, "cancelled");
            Status::Failed
        }
        Some(other) => Status::Native(Native::json::<Key>(other)),
    };
    let mut job = Job::new(format!("{PREFIX}{id}"), status);
    job.seconds = seconds;
    job.error = error;
    job.videos = (v["output"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(video_at)
        .collect();
    if job.status == Status::Completed && job.videos.is_empty() {
        return Err(unreadable("holds no video"));
    }
    if let Some(usage) = charged(&v) {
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
    use respan_gateway_http::http::{self, Method};
    use serde_json::json;

    fn created(create: &Create) -> (String, Value) {
        let mut head = http::Request::new(()).into_parts().0;
        call(&mut head, &Input::Create(create.clone()), Some("runway")).expect("a call");
        assert_eq!(head.method, Method::POST);
        assert_eq!(head.headers["x-runway-version"], "2024-11-06");
        let body = create_body(create, Some("runway")).expect("a body");
        (head.uri.path().to_owned(), Value::Object(body))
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
    fn a_creation_goes_where_what_it_starts_from_says() {
        let mut create = Create::new("a wave");
        create.model = Some("gen4.5".into());
        create.seconds = Some(5);
        create.size = Some("1280x720".into());
        create.seed = Some(7);
        let (path, body) = created(&create);
        assert_eq!(path, "/text_to_video");
        let want = json!({ "model": "gen4.5", "promptText": "a wave", "duration": 5,
            "ratio": "1280:720", "seed": 7 });
        assert_eq!(body, want);

        let at = MediaSource::Url("https://a.example/cat.png".into());
        create.reference = Some(Media::new("image/png", at));
        let (path, body) = created(&create);
        assert_eq!(path, "/image_to_video");
        assert_eq!(body["promptImage"], "https://a.example/cat.png");

        let mut edit = Create::new("make it snow");
        edit.model = Some("aleph2".into());
        let source = json!({ "videoUri": "https://a.example/in.mp4" });
        edit.native = Native::json::<Key>(source);
        let (path, body) = created(&edit);
        assert_eq!(path, "/video_to_video");
        assert_eq!(body["videoUri"], "https://a.example/in.mp4");
    }

    #[test]
    fn what_it_cannot_make_is_refused_before_the_call() {
        let refused = |edit: fn(&mut Create)| {
            let mut create = Create::new("a wave");
            create.model = Some("gen4.5".into());
            edit(&mut create);
            create_body(&create, None).is_err()
        };
        assert!(refused(|c| c.model = None));
        assert!(refused(|c| c.negative_prompt = Some("rain".into())));
        assert!(refused(|c| c.generate_audio = Some(true)));
        assert!(refused(|c| c.aspect_ratio = Some("16:9".into())));
        assert!(refused(|c| c.resolution = Some("720p".into())));
        assert!(refused(|c| c.size = Some("wide".into())));
    }

    #[test]
    fn a_job_is_polled_by_its_id_and_its_content_refused() {
        let mut head = http::Request::new(()).into_parts().0;
        let retrieve = Input::Retrieve {
            id: "runway_17f2".into(),
        };
        call(&mut head, &retrieve, None).expect("a call");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri.path(), "/tasks/17f2");
        assert_eq!(head.headers["x-runway-version"], "2024-11-06");
        let other = Input::Retrieve {
            id: "video_17f2".into(),
        };
        assert!(call(&mut head, &other, None).is_err());
        let content = Input::Content {
            id: "runway_17f2".into(),
            url: None,
        };
        let refused = call(&mut head, &content, None).err().expect("refused");
        assert_eq!(refused.code(), "unsupported");
    }

    #[test]
    fn an_error_without_a_job_reads_as_a_refusal() {
        for asked in [None, Some("8868")] {
            crate::edge::assert_job_refusal(|raw, out| read_job(raw, asked, None, out));
        }
        let failed = json!({"status": "FAILED", "error": "refused"});
        let job = read(failed, Some("8868"), None);
        assert_eq!(
            (job.id.as_str(), job.status),
            ("runway_8868", Status::Failed)
        );
    }

    #[test]
    fn a_job_is_read_by_its_status() {
        let made = read(
            json!({ "id": "17f2", "estimatedCost": { "credits": 60 } }),
            None,
            Some(5),
        );
        assert_eq!(made.id, "runway_17f2");
        assert_eq!(made.status, Status::Queued);
        assert_eq!(made.seconds, Some(5));
        for (status, want) in [
            ("PENDING", Status::Queued),
            ("THROTTLED", Status::Queued),
            ("RUNNING", Status::InProgress),
        ] {
            let job = read(json!({ "id": "17f2", "status": status }), None, None);
            assert_eq!(job.status, want, "{status}");
        }
        let done = json!({ "status": "SUCCEEDED", "output": ["https://cdn.example/out.mp4"],
            "cost": { "credits": 60 } });
        let job = read(done, Some("17f2"), None);
        assert_eq!(job.id, "runway_17f2");
        assert_eq!(job.status, Status::Completed);
        assert_eq!(job.videos, vec![video_at("https://cdn.example/out.mp4")]);
        assert_eq!(
            RunwayVideos::fields(&job.native).get("credits"),
            Some(&json!(60))
        );

        let moderated = json!({ "id": "17f2", "status": "FAILED",
            "failure": "The prompt was refused.", "failureCode": "SAFETY.INPUT.TEXT" });
        let error = read(moderated, None, None).error.expect("why");
        assert_eq!(error.code.as_deref(), Some("content_filter"));
        let failed = json!({ "id": "17f2", "status": "FAILED", "failure": "It broke.",
            "failureCode": "INTERNAL.BAD_OUTPUT.01" });
        let error = read(failed, None, None).error.expect("why");
        assert_eq!(error.code.as_deref(), Some("INTERNAL.BAD_OUTPUT.01"));
        let cancelled = read(json!({ "id": "17f2", "status": "CANCELLED" }), None, None);
        assert_eq!(cancelled.status, Status::Failed);

        let mut out = Vec::new();
        let empty = json!({ "id": "17f2", "status": "SUCCEEDED", "output": [] });
        assert!(read_job(Bytes::from(empty.to_string()), None, None, &mut out).is_err());
        assert!(read_job(Bytes::from("{}"), None, None, &mut out).is_err());
    }
}
