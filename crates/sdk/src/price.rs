//! What a model costs.

use serde::{Deserialize, Serialize};

/// A model's price, in US dollars per million tokens, and per second of
/// audio for a model billed by its length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    /// Of each input token.
    pub input: f64,
    /// Of each output token.
    pub output: f64,
    /// Of each input token read from a cache; `input` if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<f64>,
    /// Of each input token written to a cache; `input` if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
    /// Of each input token written to a cache for the longer of the
    /// provider's two lifetimes; `cache_write` if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long: Option<f64>,
    /// Of each second of audio, as a transcription or live model may bill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_second: Option<f64>,
    /// Of each second of audio and video in a live session; `per_second` if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_video_per_second: Option<f64>,
    /// Of each second a live session spends in standby; unbilled when unset
    /// (never falls back to `per_second`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby_per_second: Option<f64>,
}

impl Price {
    /// A price of `input` and `output`, and of `cached_input` if it has
    /// its own.
    pub fn new(input: f64, output: f64, cached_input: Option<f64>) -> Self {
        Self {
            input,
            output,
            cached_input,
            cache_write: None,
            cache_write_long: None,
            per_second: None,
            audio_video_per_second: None,
            standby_per_second: None,
        }
    }

    /// What a typical call weighs it at, to rank models by: input, and
    /// output three times, as calls write less than they read.
    pub fn weight(&self) -> f64 {
        self.input + 3.0 * self.output
    }
}
