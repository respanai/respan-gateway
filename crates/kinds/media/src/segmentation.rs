//! The segmentation kind: the objects of an image or a video, each a box and
//! a mask, found by a phrase or by marks on them.
//!
//! A response is a sequence of events, the same for a stream and a whole
//! body: a stream's [`Output::Delta`]s, then the [`Output::Segmentation`].
//! [`Output::Images`], [`Output::Frames`] and [`Output::Native`] come among
//! them.

use respan_gateway_conversation::Media;
use respan_gateway_core::Native;

/// The kind's input: an image or a video, and what to find in it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Input {
    /// The model asked for, if any.
    pub model: Option<String>,
    /// What to find: a phrase naming it, or marks on the objects, as the
    /// format writes them.
    pub prompt: String,
    /// The image or the video, if the request holds one the kind can say:
    /// one a provider keeps under an id stays the format's.
    pub media: Option<Media>,
    /// The request's fields the kind has no place for, such as how masks
    /// are encoded.
    pub native: Native,
}

impl Input {
    /// A segmentation by `prompt`.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            model: None,
            prompt: prompt.into(),
            media: None,
            native: Native::default(),
        }
    }

    /// The model asked for, if any.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Asks for `model`.
    pub fn set_model(&mut self, model: String) {
        self.model = Some(model);
    }
}

/// The kind's output: one event of a response, streamed or not.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Output {
    /// The next objects of a streamed segmentation, a frame's.
    Delta(Delta),
    /// The whole segmentation.
    Segmentation(Segmentation),
    /// Images the provider bills, as an increment.
    Images(u64),
    /// Video frames the provider bills, as an increment.
    Frames(u64),
    /// An event the kind has no form for, as its format has it. Sent only in
    /// that format.
    Native(Native),
}

/// The next objects of a streamed segmentation.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Delta {
    /// The objects, as the format writes them.
    pub text: String,
    /// Its fields the kind has no place for.
    pub native: Native,
}

impl Delta {
    /// The next objects, `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            native: Native::default(),
        }
    }
}

/// A whole segmentation.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Segmentation {
    /// Every object found, as the format writes them: none is empty.
    pub text: String,
    /// Its fields the kind has no place for.
    pub native: Native,
}

impl Segmentation {
    /// A segmentation of the objects `text` says.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            native: Native::default(),
        }
    }
}
