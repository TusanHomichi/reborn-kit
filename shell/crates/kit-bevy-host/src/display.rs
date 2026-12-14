//! Shared offscreen RGBA8 sRGB display render target resource.

use std::num::NonZeroU32;

use bevy::camera::RenderTarget;
use bevy::image::ImageSampler;
use bevy::prelude::{Assets, Handle, Image, Resource, World};
use bevy::render::render_resource::{TextureFormat, TextureUsages};

use crate::HostError;

/// Keep game images within the portable WebGPU 2D limit. Bevy multiplies
/// the dimensions as u32 before sizing a target's CPU backing storage.
pub(crate) fn check_extent(width: NonZeroU32, height: NonZeroU32) -> Result<(), HostError> {
    let edge = wgpu_types::Limits::default().max_texture_dimension_2d;
    if width.get() > edge || height.get() > edge {
        return Err(HostError::InvalidConfig(format!(
            "texture size {width}x{height} exceeds {edge} pixels per axis"
        )));
    }
    Ok(())
}

/// Offscreen RGBA8 sRGB render target shared by a game's display pass and UI pass.
///
/// Games attach both their display camera and their UI camera
/// (`IsDefaultUiCamera`, `ClearColorConfig::None`) to [`Self::render_target`]
/// when `Option<Res<DisplayOutputTarget>>` is `Some`, and to the primary window
/// when it is `None`.
#[derive(Resource, Debug, Clone)]
pub struct DisplayOutputTarget {
    image: Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
}

impl DisplayOutputTarget {
    /// Allocates a new `Rgba8UnormSrgb` render target texture with nearest
    /// sampling and `COPY_SRC | RENDER_ATTACHMENT | TEXTURE_BINDING` usage.
    fn allocate(images: &mut Assets<Image>, width: NonZeroU32, height: NonZeroU32) -> Self {
        let mut image = Image::new_target_texture(
            width.get(),
            height.get(),
            TextureFormat::Rgba8UnormSrgb,
            None,
        );
        image.texture_descriptor.usage |= TextureUsages::COPY_SRC
            | TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::TEXTURE_BINDING;
        image.sampler = ImageSampler::nearest();
        let handle = images.add(image);
        Self {
            image: handle,
            width,
            height,
        }
    }

    /// Allocates a [`DisplayOutputTarget`] in `world`'s `Assets<Image>` and
    /// inserts it as a resource.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::MissingResource`] if `Assets<Image>` is not installed
    /// in `world`, or [`HostError::InvalidConfig`] for dimensions exceeding
    /// the default WebGPU 2D texture limit.
    pub fn insert_into(
        world: &mut World,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<Self, HostError> {
        check_extent(width, height)?;
        let target = {
            let mut images = world
                .get_resource_mut::<Assets<Image>>()
                .ok_or(HostError::MissingResource("Assets<Image>"))?;
            Self::allocate(&mut images, width, height)
        };
        world.insert_resource(target.clone());
        Ok(target)
    }

    /// Returns the image handle backed by the offscreen render target.
    #[must_use]
    pub fn image(&self) -> &Handle<Image> {
        &self.image
    }

    /// Returns the non-zero pixel width of the display target.
    #[must_use]
    pub const fn width(&self) -> NonZeroU32 {
        self.width
    }

    /// Returns the non-zero pixel height of the display target.
    #[must_use]
    pub const fn height(&self) -> NonZeroU32 {
        self.height
    }

    /// Returns `(width, height)` in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width.get(), self.height.get())
    }

    /// Builds a Bevy [`RenderTarget::Image`] targeting this output texture.
    #[must_use]
    pub fn render_target(&self) -> RenderTarget {
        RenderTarget::Image(self.image.clone().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_srgb_nearest_target_with_required_usages() {
        let mut world = World::new();
        world.insert_resource(Assets::<Image>::default());

        let width = NonZeroU32::new(320).expect("non-zero width");
        let height = NonZeroU32::new(224).expect("non-zero height");
        let target =
            DisplayOutputTarget::insert_into(&mut world, width, height).expect("insert target");

        assert_eq!(target.width(), width);
        assert_eq!(target.height(), height);
        assert_eq!(target.size(), (320, 224));
        assert_eq!(target.render_target().as_image(), Some(target.image()));

        let installed = world.resource::<DisplayOutputTarget>();
        assert_eq!(installed.image(), target.image());

        let images = world.resource::<Assets<Image>>();
        let image = images.get(target.image()).expect("target image asset");
        let desc = &image.texture_descriptor;
        assert_eq!(desc.size.width, 320);
        assert_eq!(desc.size.height, 224);
        assert_eq!(desc.size.depth_or_array_layers, 1);
        assert_eq!(desc.format, TextureFormat::Rgba8UnormSrgb);
        assert!(desc.usage.contains(
            TextureUsages::COPY_SRC
                | TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::TEXTURE_BINDING
        ));
        assert!(matches!(
            &image.sampler,
            ImageSampler::Descriptor(sampler)
                if sampler.mag_filter == bevy::image::ImageFilterMode::Nearest
                    && sampler.min_filter == bevy::image::ImageFilterMode::Nearest
        ));
    }

    #[test]
    fn insert_into_fails_closed_when_image_assets_missing() {
        let mut world = World::new();
        let width = NonZeroU32::new(320).expect("non-zero width");
        let height = NonZeroU32::new(224).expect("non-zero height");

        let err = DisplayOutputTarget::insert_into(&mut world, width, height).unwrap_err();
        assert_eq!(err, HostError::MissingResource("Assets<Image>"));
        assert!(!world.contains_resource::<DisplayOutputTarget>());
    }
}
