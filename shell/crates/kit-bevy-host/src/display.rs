//! Shared offscreen RGBA8 sRGB display render target resource.

use std::num::NonZeroU32;

use bevy::camera::{
    ClearColorConfig, OrthographicProjection, Projection, RenderTarget, ScalingMode,
};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::ImageSampler;
use bevy::prelude::{
    Assets, Camera, Camera2d, Color, Commands, Entity, Handle, Image, Msaa, Resource, Sprite,
    Transform, World,
};
use bevy::render::render_resource::{TextureFormat, TextureUsages};
use bevy::sprite::SpriteAlphaMode;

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

/// Configuration for [`spawn_pixel_display`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelDisplaySpec {
    /// Logical frame width when no [`DisplayOutputTarget`] overrides it.
    pub width: NonZeroU32,
    /// Logical frame height when no [`DisplayOutputTarget`] overrides it.
    pub height: NonZeroU32,
    /// Camera render order (defaults to `0`).
    pub camera_order: isize,
    /// Background clear color (defaults to [`Color::BLACK`]).
    pub clear_color: Color,
}

impl PixelDisplaySpec {
    /// Creates a pixel display spec with `camera_order = 0` and black clear
    /// color.
    #[must_use]
    pub const fn new(width: NonZeroU32, height: NonZeroU32) -> Self {
        Self {
            width,
            height,
            camera_order: 0,
            clear_color: Color::BLACK,
        }
    }

    /// Sets [`Self::camera_order`].
    #[must_use]
    pub const fn with_camera_order(mut self, order: isize) -> Self {
        self.camera_order = order;
        self
    }

    /// Sets [`Self::clear_color`].
    #[must_use]
    pub const fn with_clear_color(mut self, color: Color) -> Self {
        self.clear_color = color;
        self
    }
}

/// Entities spawned by [`spawn_pixel_display`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelDisplayEntities {
    /// The opaque pixel-buffer `Sprite` entity.
    pub sprite: Entity,
    /// The `Camera2d` entity configured with `Msaa::Off`, `Tonemapping::None`,
    /// `DebandDither::Disabled`, and fixed orthographic scaling.
    pub camera: Entity,
}

/// Spawns an opaque `Sprite` for `image` and a matching 2D display camera
/// (`Msaa::Off`, `Tonemapping::None`, `DebandDither::Disabled`, fixed
/// orthographic projection), targeting `target` when `Some` or the primary
/// window when `None`.
pub fn spawn_pixel_display(
    commands: &mut Commands,
    image: Handle<Image>,
    spec: PixelDisplaySpec,
    target: Option<&DisplayOutputTarget>,
) -> PixelDisplayEntities {
    let mut sprite = Sprite::from_image(image);
    sprite.alpha_mode = SpriteAlphaMode::Opaque;
    let sprite_entity = commands.spawn((sprite, Transform::IDENTITY)).id();

    let (width, height) = target.map_or((spec.width.get(), spec.height.get()), |t| t.size());
    let mut camera = commands.spawn((
        Camera2d,
        Camera {
            order: spec.camera_order,
            clear_color: ClearColorConfig::Custom(spec.clear_color),
            ..Default::default()
        },
        Msaa::Off,
        Tonemapping::None,
        DebandDither::Disabled,
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::Fixed {
                width: width as f32,
                height: height as f32,
            },
            ..OrthographicProjection::default_2d()
        }),
    ));
    if let Some(target) = target {
        camera.insert(target.render_target());
    }
    PixelDisplayEntities {
        sprite: sprite_entity,
        camera: camera.id(),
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

    #[test]
    fn spawn_pixel_display_attaches_target_and_pixel_accurate_camera_components() {
        use bevy::prelude::App;

        let mut app = App::new();
        app.world_mut().insert_resource(Assets::<Image>::default());
        let w = NonZeroU32::new(256).expect("w");
        let h = NonZeroU32::new(240).expect("h");
        let target = DisplayOutputTarget::insert_into(app.world_mut(), w, h).expect("target");
        let image = target.image().clone();

        let entities = {
            let mut commands = app.world_mut().commands();
            spawn_pixel_display(
                &mut commands,
                image,
                PixelDisplaySpec::new(w, h).with_camera_order(2),
                Some(&target),
            )
        };
        app.world_mut().flush();

        let world = app.world();
        let sprite = world.get::<Sprite>(entities.sprite).expect("sprite");
        assert_eq!(sprite.alpha_mode, SpriteAlphaMode::Opaque);

        let cam = world.get::<Camera>(entities.camera).expect("camera");
        assert_eq!(cam.order, 2);
        assert_eq!(world.get::<Msaa>(entities.camera), Some(&Msaa::Off));
        assert_eq!(
            world.get::<Tonemapping>(entities.camera),
            Some(&Tonemapping::None)
        );
        assert_eq!(
            world.get::<DebandDither>(entities.camera),
            Some(&DebandDither::Disabled)
        );
        let rt = world
            .get::<RenderTarget>(entities.camera)
            .expect("render target");
        assert_eq!(rt.as_image(), Some(target.image()));
    }
}
