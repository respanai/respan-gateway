//! Meta's video generation (`muse-video-2.0`), over HTTP: a provider format
//! of the [`video`](respan_gateway_media::video) kind, [`MetaVideos`].

use crate::edge::{
    Aspect, bind_provider, content, ended_as, gets, job_error, job_of, named_aspect, posts,
    unsupported, whole_number,
};
use crate::openai::OpenAiVideos;
use crate::options::{Setting, pass};
use respan_gateway_conversation_http::fields::{invalid, media_url, merge_missing, set};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::request::Parts as RequestHead;
use respan_gateway_http::path::escape;
use respan_gateway_http::{Connect, Decoder, Encoder, ProviderIo, Upstream, Whole, native::Json};
use respan_gateway_media::video::{Create, Input, Job, Output, Status};
use serde_json::{Map, Value, json};

const NAME: &str = "meta-videos";

type Key = crate::Own<MetaVideos>;

/// What ends the path of a download, after its job's escaped id.
const CONTENT: &str = "/content";

/// What starts the id of a job of Meta's: its own ids start `video_`.
pub(crate) const PREFIX: &str = "meta_";

/// What `provider.options.<vendor>` lets through, and where it goes.
const OPTIONS: [Setting; 3] = [
    ("safety_identifier", &[]),
    ("reference_images", &[]),
    ("reference_audios", &[]),
];

/// The aspect ratios Meta draws (`16:9` through `21:9`).
const ASPECTS: [Aspect; 6] = [
    ("16:9", 16, 9),
    ("9:16", 9, 16),
    ("4:3", 4, 3),
    ("3:4", 3, 4),
    ("1:1", 1, 1),
    ("21:9", 21, 9),
];

/// Meta's video generation (`muse-video-2.0`): `POST /videos` makes a job,
/// `GET /videos/{id}` polls it and `GET /videos/{id}/content` downloads
/// its MP4, at the API's version, its base URL `https://api.meta.ai/v1`.
///
/// A creation needs a model (`muse-video-2.0`). Its prompt is `prompt`, its
/// `seconds` go as `duration`, its `aspect_ratio` (or the nearest of its
/// `size`) as `ratio`, its `resolution` as `resolution`, and its reference
/// image, a URL or a data URL of its bytes, as the one item of
/// `reference_images`. Its native fields of this format fill what those do
/// not say. `negative_prompt`, `seed` and `generate_audio` are refused,
/// 400, before any call.
///
/// A job's id is Meta's after `meta_`. It is `queued`, `in_progress`,
/// `completed` or `failed`, with `error` (`{code, message}`). Content is
/// relayed chunk by chunk as it comes; another format's operation, such as
/// OpenAI's remix, delete, list or thumbnail, is refused, 400, before any
/// call.
///
/// A client of OpenAI's endpoint may send the `provider.options` settings of
/// this format's vendor (`safety_identifier`, `reference_images`,
/// `reference_audios`), which join the body; another key, or one a field
/// the request already maps holds, is refused, 400.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetaVideos;

impl MetaVideos {
    /// The format's name, `meta-videos`.
    pub const NAME: &'static str = NAME;
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for MetaVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for MetaVideos {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        let vendor = io.vendor().unwrap_or("meta").to_owned();
        let call = move |head: &mut RequestHead, input: &Input| call(head, input, &vendor);
        Ok(bind_provider(io, NAME, call, |_, sent| {
            Some(match sent.uri().path().ends_with(CONTENT) {
                true => content(),
                false => Box::new(Whole::new(read_job)) as Box<dyn Decoder<Output>>,
            })
        }))
    }
}

/// The call of `input`: its method and path, and its body's encoder.
fn call(
    head: &mut RequestHead,
    input: &Input,
    vendor: &str,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let path = |id: &str, rest: &str| format!("/videos/{}{rest}", escape(id));
    match input {
        Input::Create(create) => posts(head, "/videos", &create_body(create, vendor)?),
        Input::Retrieve { id } => gets(head, &path(job_of("Meta", PREFIX, id)?, "")),
        Input::Content { id, .. } => gets(head, &path(job_of("Meta", PREFIX, id)?, CONTENT)),
        _ => Err(unsupported("Meta", input)),
    }
}

/// A creation's JSON body.
fn create_body(create: &Create, vendor: &str) -> Result<Map<String, Value>, Fault> {
    let model = create.model.as_deref().filter(|model| !model.is_empty());
    let model =
        model.ok_or_else(|| Fault::bad_request("a video needs a model, such as muse-video-2.0"))?;
    let said = [
        ("negative_prompt", create.negative_prompt.is_some()),
        ("seed", create.seed.is_some()),
        ("generate_audio", create.generate_audio.is_some()),
    ];
    if let Some((field, _)) = said.iter().find(|(_, said)| *said) {
        return Err(invalid(field, "is not taken by Meta's video"));
    }
    let mut v = Map::new();
    v.insert("model".into(), model.into());
    v.insert("prompt".into(), create.prompt.clone().into());
    set(&mut v, "duration", create.seconds);
    let ratio = match (&create.aspect_ratio, create.size.as_deref()) {
        (Some(ratio), _) => Some(ratio.clone()),
        (None, Some(size)) => {
            named_aspect(size, &ASPECTS, "Meta")?.map(|((name, ..), _)| name.to_owned())
        }
        (None, None) => None,
    };
    set(&mut v, "ratio", ratio);
    set(&mut v, "resolution", create.resolution.clone());
    if let Some(reference) = &create.reference {
        v.insert(
            "reference_images".into(),
            json!([{ "image_url": media_url(reference) }]),
        );
    }
    pass::<OpenAiVideos>(&create.native, Some(vendor), "Meta video", &OPTIONS, &mut v)?;
    merge_missing(&mut v, create.native.fields::<Key>());
    Ok(v)
}

/// The job of an answer `raw`.
fn read_job(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let unreadable = |what: &str| Fault::upstream(format!("the provider's {NAME} job {what}"));
    let v = serde_json::from_slice::<Value>(&raw).unwrap_or_default();
    let id = crate::edge::non_empty(&v["id"]);
    crate::edge::job_refused(&raw, &v, id)?;
    let id = id.ok_or_else(|| unreadable("has no id"))?;
    let status = match v["status"].as_str() {
        Some("queued") => Status::Queued,
        Some("in_progress") => Status::InProgress,
        Some("completed") => Status::Completed,
        Some("failed") => Status::Failed,
        Some(other) => Status::Native(Native::json::<Key>(other)),
        None => return Err(unreadable("has no status")),
    };
    let mut job = Job::new(format!("{PREFIX}{id}"), status);
    job.model = v["model"].as_str().map(str::to_owned);
    job.size = v["size"].as_str().map(str::to_owned);
    job.seconds = whole_number(&v["seconds"]).and_then(|s| u32::try_from(s).ok());
    if job.status == Status::Failed {
        job.error = ended_as(job_error(&v["error"]), "failed");
    }
    out.push(Output::Job(job));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Natives;
    use respan_gateway_conversation::{Media, MediaSource};
    use respan_gateway_core::FaultKind;
    use respan_gateway_http::http::{self, Method};

    fn head() -> RequestHead {
        http::Request::new(()).into_parts().0
    }

    fn jobs(raw: Value) -> Vec<Output> {
        let mut out = Vec::new();
        read_job(Bytes::from(raw.to_string()), &mut out).expect("read");
        out
    }

    #[test]
    fn a_creation_maps_duration_ratio_resolution_and_reference_image() {
        let mut create = Create::new("a calm ocean wave");
        create.model = Some("muse-video-2.0".into());
        create.seconds = Some(10);
        create.size = Some("1280x720".into());
        create.resolution = Some("720p".into());
        create.reference = Some(Media::new(
            "image/png",
            MediaSource::Url("https://a.example/frame.png".into()),
        ));
        let body = Value::Object(create_body(&create, "meta").expect("written"));
        assert_eq!(
            body,
            json!({
                "model": "muse-video-2.0",
                "prompt": "a calm ocean wave",
                "duration": 10,
                "ratio": "16:9",
                "resolution": "720p",
                "reference_images": [{ "image_url": "https://a.example/frame.png" }],
            })
        );
        create.size = None;
        create.aspect_ratio = Some("21:9".into());
        create.reference = Some(Media::new(
            "image/png",
            MediaSource::Bytes(Bytes::from_static(b"png")),
        ));
        let body = Value::Object(create_body(&create, "meta").expect("written"));
        assert_eq!(body["ratio"], "21:9");
        assert_eq!(
            body["reference_images"],
            json!([{ "image_url": "data:image/png;base64,cG5n" }])
        );
    }

    #[test]
    fn what_it_cannot_take_is_refused_before_the_call() {
        let refused = |edit: fn(&mut Create)| {
            let mut create = Create::new("a wave");
            create.model = Some("muse-video-2.0".into());
            edit(&mut create);
            create_body(&create, "meta").expect_err("refused")
        };
        assert!(refused(|c| c.model = None).is(FaultKind::Client));
        assert!(refused(|c| c.negative_prompt = Some("blur".into())).is(FaultKind::Client));
        assert!(refused(|c| c.seed = Some(7)).is(FaultKind::Client));
        assert!(refused(|c| c.generate_audio = Some(true)).is(FaultKind::Client));
        assert!(refused(|c| c.size = Some("wide".into())).is(FaultKind::Client));
    }

    #[test]
    fn provider_options_allow_safe_fields_and_refuse_video_inputs_or_conflicts() {
        let mut create = Create::new("a wave");
        create.model = Some("muse-video-2.0".into());
        create.native = OpenAiVideos::with_fields(&Native::default(), |f| {
            f.insert(
                "provider".into(),
                json!({
                    "options": {
                        "meta": {
                            "safety_identifier": "u123",
                            "reference_images": [{ "image_url": "https://a.example/1.png" }],
                            "reference_audios": [{ "audio_url": "https://a.example/v.wav" }],
                        }
                    }
                }),
            );
        });
        let body = Value::Object(create_body(&create, "meta").expect("written"));
        assert_eq!(body["safety_identifier"], "u123");
        assert_eq!(
            body["reference_images"],
            json!([{ "image_url": "https://a.example/1.png" }])
        );
        assert_eq!(
            body["reference_audios"],
            json!([{ "audio_url": "https://a.example/v.wav" }])
        );

        for forbidden in ["reference_videos", "previous_video"] {
            let mut bad = Create::new("a wave");
            bad.model = Some("muse-video-2.0".into());
            bad.native = OpenAiVideos::with_fields(&Native::default(), |f| {
                f.insert(
                    "provider".into(),
                    json!({ "options": { "meta": { forbidden: [{ "video_id": "v1" }] } } }),
                );
            });
            let fault = create_body(&bad, "meta").expect_err("refused");
            assert!(fault.is(FaultKind::Client));
        }

        create.reference = Some(Media::new(
            "image/png",
            MediaSource::Url("https://a.example/first.png".into()),
        ));
        let conflict = create_body(&create, "meta").expect_err("refused");
        assert!(conflict.is(FaultKind::Client));
    }

    #[test]
    fn a_job_is_polled_and_downloaded_by_its_prefixed_id_and_other_ops_are_refused() {
        let mut h = head();
        call(
            &mut h,
            &Input::Retrieve {
                id: "meta_video_abc/1".into(),
            },
            "meta",
        )
        .expect("a call");
        assert_eq!(h.method, Method::GET);
        assert_eq!(h.uri.path(), "/videos/video_abc%2F1");

        let mut h = head();
        call(
            &mut h,
            &Input::Content {
                id: "meta_video_abc".into(),
                url: None,
            },
            "meta",
        )
        .expect("a call");
        assert_eq!(h.method, Method::GET);
        assert_eq!(h.uri.path(), "/videos/video_abc/content");

        let mut h = head();
        let bad_prefix = call(
            &mut h,
            &Input::Retrieve {
                id: "video_abc".into(),
            },
            "meta",
        )
        .err()
        .expect("wrong prefix");
        assert!(bad_prefix.is(FaultKind::Client));
        assert!(bad_prefix.message().contains("no Meta video job"));

        let mut h = head();
        let native = Input::Native {
            id: Some("meta_video_abc".into()),
            native: Native::json::<()>(json!({ "method": "DELETE" })),
        };
        let refused = call(&mut h, &native, "meta").err().expect("refused");
        assert_eq!(refused.code(), "unsupported");
    }

    #[test]
    fn a_job_is_read_by_its_status_and_fields() {
        let queued = json!({
            "id": "video_abc", "status": "queued", "model": "muse-video-2.0",
            "size": "1280x720", "seconds": "10"
        });
        assert!(matches!(
            &jobs(queued)[..],
            [Output::Job(j)] if j.id == "meta_video_abc"
                && j.status == Status::Queued
                && j.model.as_deref() == Some("muse-video-2.0")
                && j.size.as_deref() == Some("1280x720")
                && j.seconds == Some(10)
        ));

        let running = json!({ "id": "video_abc", "status": "in_progress" });
        assert!(matches!(
            &jobs(running)[..],
            [Output::Job(j)] if j.status == Status::InProgress
        ));

        let done = json!({
            "id": "video_abc", "status": "completed", "model": "muse-video-2.0",
            "size": "1280x720", "seconds": "10"
        });
        assert!(matches!(
            &jobs(done)[..],
            [Output::Job(j)] if j.status == Status::Completed && j.seconds == Some(10)
        ));

        let failed = json!({
            "id": "video_abc", "status": "failed",
            "error": { "code": "content_policy_violation", "message": "blocked", "retryable": false }
        });
        let [Output::Job(job)] = &jobs(failed)[..] else {
            panic!("a job");
        };
        assert_eq!(job.status, Status::Failed);
        assert_eq!(
            job.error.as_ref().and_then(|e| e.code.as_deref()),
            Some("content_policy_violation")
        );
        assert_eq!(
            job.error.as_ref().map(|e| e.message.as_str()),
            Some("blocked")
        );

        let mut out = Vec::new();
        assert!(read_job(Bytes::from_static(br#"{"status":"queued"}"#), &mut out).is_err());
        assert!(read_job(Bytes::from_static(br#"{"id":"video_abc"}"#), &mut out).is_err());
    }

    #[test]
    fn an_error_said_in_a_success_is_no_job() {
        let said = json!({
            "error": { "message": "Insufficient balance", "type": "invalid_request_error" }
        });
        let mut out = Vec::new();
        let refused = read_job(Bytes::from(said.to_string()), &mut out).expect_err("no job");
        assert_eq!(refused.message(), "Insufficient balance");
        let status = refused.get::<respan_gateway_http_faults::Status>();
        assert_eq!(status.map(|s| s.0.as_u16()), Some(502));
        assert!(out.is_empty());
    }
}
