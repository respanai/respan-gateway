//! MiniMax's video generation, `/v2/video_generation`: a provider format
//! of the [`video`](respan_gateway_media::video) kind, [`MiniMaxVideos`].

use crate::edge::{
    bind_jobs, derived, dimensions, ended_as, gets, job_error, job_of, nearest_ratio, posts,
    unsupported, video_at,
};
use crate::openai::OpenAiVideos;
use crate::options::{Setting, pass};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::escape;
use respan_gateway_http::{Connect, Encoder, ProviderIo, Upstream, native::Json};
use respan_gateway_media::video::{Create, Input, Job, Output, Status};
use serde_json::{Map, Value, json};

const NAME: &str = "minimax-videos";

type Key = crate::Own<MiniMaxVideos>;

/// What `provider.options.minimax` lets through, and where it goes.
const OPTIONS: [Setting; 1] = [("extra", &[])];

/// What starts the id of a job of MiniMax's: its own ids are bare numbers.
pub(crate) const PREFIX: &str = "minimax_";

/// The ratios, width to height, its models make.
const RATIOS: [(u32, u32); 6] = [(21, 9), (16, 9), (4, 3), (1, 1), (3, 4), (9, 16)];

/// MiniMax's video generation: `POST /v2/video_generation` makes a job and
/// `GET /v2/query/video_generation/{id}` polls it, at the API's host, its
/// base URL with no version.
///
/// A creation needs a model (`MiniMax-H3-Lite`); its `seconds` go as its
/// `duration`, its prompt as a `text` of its `content`, its reference image
/// as the `first_frame` image there, its `aspect_ratio` as a `ratio`, its
/// `resolution` and `generate_audio` as they are, else its `size` as a
/// `ratio` and a `resolution` (`480P` or `768P` by its short side, the ratio
/// the one of MiniMax's nearest, within 5%), and its native fields of this
/// format, such as `extra`, as they are, where nothing else has said them. Any other `size` is refused,
/// 400, before any call; with none, MiniMax's own answer says what is missing.
///
/// A job's id is MiniMax's after `minimax_`. It is `queued`, `running`,
/// `succeeded` once its video is made, or `failed` with the error MiniMax
/// gives, or `cancelled`, which is failed, as that. Its video is the `content.url` of
/// its task ([`Job::videos`]), a time-limited URL, and its `usage`, what it
/// bills, the job's native `usage`. It serves the video only there, so
/// content, like another format's operation, such as OpenAI's remix, delete,
/// list or thumbnail, is refused, 400, before any call.
///
/// A client of OpenAI's endpoint may send the `provider.options.minimax`
/// settings of this vendor (`extra`), which join the body; another key, or one
/// a field the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MiniMaxVideos;

impl MiniMaxVideos {
    /// The format's name, `minimax-videos`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for MiniMaxVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for MiniMaxVideos {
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
        Input::Create(create) => posts(head, "/v2/video_generation", &create_body(create, vendor)?),
        Input::Retrieve { id } => {
            let id = job_of("MiniMax", PREFIX, id)?;
            gets(head, &format!("/v2/query/video_generation/{}", escape(id)))
        }
        _ => Err(unsupported("MiniMax", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: Option<&str>) -> Result<Map<String, Value>, Fault> {
    let model = create.model.as_deref();
    let model = model
        .ok_or_else(|| Fault::bad_request("a video needs a model, such as MiniMax-H3-Lite"))?;
    let mut content = vec![json!({ "type": "text", "text": create.prompt })];
    if let Some(reference) = &create.reference {
        let image = json!({ "url": media_url(reference) });
        content.push(json!({ "type": "image_url", "image_url": image, "role": "first_frame" }));
    }
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    v.insert("content".into(), content.into());
    set(&mut v, "duration", create.seconds);
    let said = (create.aspect_ratio.is_some(), create.resolution.is_some());
    let shape = derived(create.size.as_deref(), said, shape_of)?;
    let ratio = (create.aspect_ratio.clone()).or(shape.as_ref().map(|(r, _)| r.clone()));
    let resolution = (create.resolution.as_ref()).map(|r| r.to_ascii_uppercase());
    let resolution = resolution.or(shape.map(|(_, r)| r.to_owned()));
    set(&mut v, "ratio", ratio);
    set(&mut v, "resolution", resolution);
    set(&mut v, "generate_audio", create.generate_audio);
    pass::<OpenAiVideos>(&create.native, vendor, "MiniMax video", &OPTIONS, &mut v)?;
    merge_missing(&mut v, create.native.fields::<Key>());
    Ok(v)
}

/// MiniMax's ratio and resolution of a size `WxH`: the resolution is its
/// short side's, 480 or 768, the ratio the one of MiniMax's nearest (864x480
/// is 16:9).
fn shape_of(size: &str) -> Result<(String, &'static str), Fault> {
    let shape = dimensions(size).and_then(|(w, h)| {
        let resolution = match w.min(h) {
            480 => "480P",
            768 => "768P",
            _ => return None,
        };
        let (a, b) = nearest_ratio(w, h, &RATIOS)?;
        Some((format!("{a}:{b}"), resolution))
    });
    shape.ok_or_else(|| {
        invalid(
            "size",
            "is not one MiniMax makes: a short side of 480 or 768 pixels and a ratio of 21:9, 16:9, 4:3, 1:1, 3:4 or 9:16",
        )
    })
}

/// The job of an answer `raw`: a creation's `{task_id}`, or a poll's task,
/// nested in `task` or, as MiniMax's `flat` format has it, not.
fn read_job(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    // MiniMax may answer a refusal with a 200, saying it in `base_resp`.
    let said = v["base_resp"]["status_code"].as_i64().unwrap_or(0);
    if said != 0 {
        return Err(super::speech::said_error(said, &v));
    }
    if let Some(id) = crate::edge::non_empty(&v["task_id"]) {
        out.push(Output::Job(Job::new(
            format!("{PREFIX}{id}"),
            Status::Queued,
        )));
        return Ok(());
    }
    let task = v.get("task").unwrap_or(&v);
    let id = crate::edge::non_empty(&task["id"]).ok_or_else(|| unreadable("has no id"))?;
    let state = task["status"].as_str();
    let status = match state {
        Some("queued") => Status::Queued,
        Some("running") => Status::InProgress,
        Some("succeeded") => Status::Completed,
        Some("failed" | "cancelled") => Status::Failed,
        Some(other) => Status::Native(Native::json::<Key>(other)),
        None => return Err(unreadable("has no status")),
    };
    let mut job = Job::new(format!("{PREFIX}{id}"), status);
    job.model = task["model"].as_str().map(str::to_owned);
    job.seconds = task["duration"]
        .as_u64()
        .and_then(|s| u32::try_from(s).ok());
    job.error = match state {
        Some(ended @ "cancelled") => ended_as(job_error(&task["error"]), ended),
        _ => job_error(&task["error"]),
    };
    job.videos = (task["content"]["url"].as_str().map(video_at).into_iter()).collect();
    if let Some(usage) = task.get("usage").filter(|usage| usage.is_object()) {
        job.native = Native::json::<Key>(json!({ "usage": usage }));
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
    fn the_kinds_shape_and_audio_are_written_as_given() {
        let mut create = Create::new("a wave");
        create.model = Some("MiniMax-H3-Lite".into());
        create.size = Some("864x480".into());
        create.aspect_ratio = Some("4:3".into());
        create.resolution = Some("768p".into());
        create.generate_audio = Some(false);
        let body = Value::Object(create_body(&create, None).expect("written"));
        assert_eq!(body["ratio"], "4:3");
        assert_eq!(body["resolution"], "768P");
        assert_eq!(body["generate_audio"], false);
        create.aspect_ratio = None;
        create.resolution = None;
        let body = Value::Object(create_body(&create, None).expect("written"));
        assert_eq!(body["ratio"], "16:9");
        assert_eq!(body["resolution"], "480P");
    }

    #[test]
    fn a_creation_is_a_prompt_a_duration_a_size_and_a_first_frame() {
        let mut create = Create::new("a wave");
        create.model = Some("MiniMax-H3-Lite".into());
        create.seconds = Some(4);
        create.reference = Some(Media::new(
            "image/png",
            MediaSource::Url("https://a.example/cat.png".into()),
        ));
        let body = create_body(&create, None).expect("written");
        assert_eq!(
            Value::Object(body),
            json!({ "model": "MiniMax-H3-Lite", "duration": 4,
                "content": [{ "type": "text", "text": "a wave" },
                    { "type": "image_url", "role": "first_frame",
                        "image_url": { "url": "https://a.example/cat.png" } }] })
        );
        create.size = Some("864x480".into());
        let body = create_body(&create, None).expect("written");
        assert_eq!(
            (&body["ratio"], &body["resolution"]),
            (&json!("16:9"), &json!("480P"))
        );
        for size in ["768x1024", "768x768"] {
            assert!(
                create_body(
                    &{
                        let mut c = create.clone();
                        c.size = Some(size.into());
                        c
                    },
                    None
                )
                .is_ok()
            );
        }
        // A size that is no combination of MiniMax's is refused, not snapped.
        for size in ["1280x720", "480x1000", "wide"] {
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
            id: "minimax_4240".into(),
        };
        call(&mut head, &retrieve, None).expect("a call");
        assert_eq!(head.method, Method::GET);
        assert_eq!(head.uri.path(), "/v2/query/video_generation/4240");
        let content = Input::Content {
            id: "minimax_4240".into(),
            url: None,
        };
        let refused = call(&mut head, &content, None).err().expect("refused");
        assert_eq!(refused.code(), "unsupported");
    }

    #[test]
    fn a_refusal_said_in_a_success_is_no_job() {
        let said = json!({ "task_id": "", "base_resp": { "status_code": 2013, "status_msg": "invalid params" } });
        let mut out = Vec::new();
        let refused = read_job(Bytes::from(said.to_string()), &mut out).expect_err("no job");
        let status = refused.get::<respan_gateway_http_faults::Status>();
        assert_eq!(status.map(|s| s.0.as_u16()), Some(400));
        assert_eq!(refused.message(), "invalid params");
        // Nor is an empty id a job, on creation or poll.
        for empty in [
            json!({ "task_id": "" }),
            json!({ "task": { "id": "", "status": "succeeded" } }),
        ] {
            let mut out = Vec::new();
            assert!(read_job(Bytes::from(empty.to_string()), &mut out).is_err());
            assert!(out.is_empty());
        }
    }

    #[test]
    fn a_job_is_read_by_its_status() {
        let [Output::Job(job)] = &jobs(json!({ "task_id": "4240" }))[..] else {
            panic!("a job");
        };
        assert_eq!(
            (job.id.as_str(), job.status.clone()),
            ("minimax_4240", Status::Queued)
        );

        let running = json!({ "task": { "id": "4240", "model": "MiniMax-H3-Lite",
            "status": "running", "duration": 4, "resolution": "480P" } });
        let [Output::Job(job)] = &jobs(running)[..] else {
            panic!("a job");
        };
        assert_eq!(
            (job.status.clone(), job.model.as_deref(), job.seconds),
            (Status::InProgress, Some("MiniMax-H3-Lite"), Some(4))
        );

        let done = json!({ "task": { "id": "4240", "status": "succeeded", "duration": 4,
            "content": { "url": "https://cdn.example/out.mp4" },
            "usage": { "output_seconds": 4 } } });
        let [Output::Job(job)] = &jobs(done)[..] else {
            panic!("a job");
        };
        assert_eq!(job.video_url(), Some("https://cdn.example/out.mp4"));
        assert_eq!(
            MiniMaxVideos::fields(&job.native).get("usage"),
            Some(&json!({ "output_seconds": 4 }))
        );

        let failed = json!({ "task": { "id": "4240", "status": "failed",
            "error": { "code": "1026", "message": "sensitive content" } } });
        let [Output::Job(job)] = &jobs(failed)[..] else {
            panic!("a job");
        };
        assert_eq!(job.status, Status::Failed);
        assert_eq!(
            job.error,
            Some(JobError::new(Some("1026".into()), "sensitive content"))
        );
    }

    #[test]
    fn provider_options_of_this_vendor_join_the_body_and_a_mapped_one_is_refused() {
        use crate::Natives;
        use crate::openai::OpenAiVideos;
        let options = |settings: Value| {
            let provider = json!({ "options": { "minimax": settings, "other": { "x": 1 } } });
            let mut create = Create::new("a cat");
            create.model = Some("MiniMax-H3-Max".into());
            create.native = OpenAiVideos::with_fields(&Native::default(), |f| {
                f.insert("provider".into(), provider);
            });
            create
        };
        let create = options(json!({ "extra": json!({ "prompt_expansion_mode": "quality" }) }));
        let body = create_body(&create, Some("minimax")).expect("written");
        assert_eq!(body["extra"], json!({ "prompt_expansion_mode": "quality" }));
        let body = create_body(&create, Some("other-vendor")).expect("written");
        assert!(body.get("extra").is_none());
        let create = options(json!({ "resolution": "x" }));
        let fault = create_body(&create, Some("minimax")).expect_err("refused");
        assert!(
            fault
                .message()
                .contains("provider.options.minimax.resolution")
        );
    }
}
