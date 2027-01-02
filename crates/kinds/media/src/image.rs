//! The image kind: images generated from a prompt, or edits of source
//! images. A request with source images is an edit.
//!
//! A response is a sequence of events, the same for a stream and a whole
//! body: a [`Output::Start`], then an [`Output::Image`] for each image, with
//! [`Output::Usage`] and [`Output::Native`] among them.

use respan_gateway_conversation::{Media, Usage};
use respan_gateway_core::Native;

/// The kind's input: a request for images.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Input {
    /// The model asked for, if any; without one, the provider's default.
    pub model: Option<String>,
    /// What to draw, or how to change the source images.
    pub prompt: String,
    /// The source images of an edit; none for a generation.
    pub images: Vec<Media>,
    /// How many images, if not one.
    pub count: Option<u32>,
    /// Their size, as the provider names it, such as `1024x1024`.
    pub size: Option<String>,
    /// Their shape alone, as a width to a height, such as `16:9`.
    pub aspect_ratio: Option<String>,
    /// Their size as the provider's named tier, such as `2K`.
    pub resolution: Option<String>,
    /// A number that makes a draw repeat.
    pub seed: Option<i64>,
    /// What to leave out of the image.
    pub negative_prompt: Option<String>,
    /// Where an edit may change the source image: an image of the same size,
    /// whose transparent pixels are those to redraw.
    pub mask: Option<Media>,
    /// The images' file format, such as `png`.
    pub output_format: Option<String>,
    /// The request's fields the kind has no place for, such as a quality.
    pub native: Native,
}

impl Input {
    /// A generation of `prompt` alone.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Self::default()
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

    /// Whether it is an edit: it has source images.
    pub fn is_edit(&self) -> bool {
        !self.images.is_empty()
    }
}

/// The kind's output: one event of a response, streamed or not.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Output {
    /// The response begins.
    Start(Start),
    /// An image, in the order the provider gave them.
    Image(Image),
    /// Usage the provider reports, as an increment.
    Usage(Usage),
    /// An event the kind has no form for, as its format has it. Sent only in
    /// that format.
    Native(Native),
}

/// Which response the events belong to.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Start {
    /// The response's fields the kind has no place for, such as when it was
    /// made, or the size or background the provider chose.
    pub native: Native,
}

/// An image a provider made.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Image {
    /// The image: its bytes, or a URL the provider keeps it at.
    pub media: Media,
    /// Its fields the kind has no place for.
    pub native: Native,
}

impl Image {
    /// The image `media`.
    pub fn new(media: Media) -> Self {
        Self {
            media,
            native: Native::default(),
        }
    }
}
