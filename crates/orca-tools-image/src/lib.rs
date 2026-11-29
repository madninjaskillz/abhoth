//! Image tools (port of `OpenOrca.Tools.ImageGeneration`): `generate_image` and `edit_image`
//! call an OpenAI-compatible images API; `crop_image` and `resize_image` work on local files
//! with the `image` crate, built for PNG, JPEG, WebP, GIF and BMP only.

pub mod edit_local;
pub mod formats;
pub mod generate;
pub mod media;

use std::sync::Arc;

use orca_abstractions::Tool;
use orca_core::config::{ImageGenerationConfig, LmStudioConfig};

pub use edit_local::{CropImageTool, ResizeImageTool};
pub use generate::{
    EditImageTool, GenerateImageTool, SharedUncensored, active_image_model, resolve_image_model,
};
pub use media::{MakeMusicTool, MakeVideoTool, SpeakTool, TranscribeTool};

/// The image tools, in the C# registration order.
/// `lm`: the connection (router mode: the router's images route; else the Local Engines
/// image engine when one is exposed, else `imageGen` as it is).
pub fn all_tools(
    config: &ImageGenerationConfig,
    uncensored: Option<SharedUncensored>,
    lm: &LmStudioConfig,
) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(CropImageTool),
        Arc::new(EditImageTool::new(config.clone()).with_connection(lm)),
        Arc::new(GenerateImageTool::new(config.clone(), uncensored).with_connection(lm)),
        Arc::new(ResizeImageTool),
    ]
}
