//! Checked CPU-to-RGBA8 upload helpers for software-rendered game framebuffers.

use std::num::NonZeroU32;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::{Assets, Handle, Image, Resource};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use crate::HostError;

fn checked_byte_len(
    width: NonZeroU32,
    height: NonZeroU32,
    channels: usize,
) -> Result<usize, HostError> {
    crate::display::check_extent(width, height)?;
    (width.get() as usize)
        .checked_mul(height.get() as usize)
        .and_then(|pixels| pixels.checked_mul(channels))
        .ok_or_else(|| HostError::SurfaceUpload {
            detail: format!(
                "surface dimensions {}x{} ({channels} Bpp) overflow byte count",
                width.get(),
                height.get()
            ),
        })
}

/// Allocates a CPU-writable `Rgba8UnormSrgb` 2D image with nearest sampling
/// suitable for uploading software-rendered RGB24 frames.
///
/// # Errors
///
/// Rejects dimensions above the default WebGPU 2D texture limit and byte
/// counts that overflow `usize`.
pub fn create_rgb_upload_image(
    images: &mut Assets<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
) -> Result<Handle<Image>, HostError> {
    let pixel_bytes = checked_byte_len(width, height, 4)?;
    let mut image = Image::new(
        Extent3d {
            width: width.get(),
            height: height.get(),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![0; pixel_bytes],
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::nearest();
    Ok(images.add(image))
}

fn with_validated_rgba8_pixels_mut<F>(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
    write_pixels: F,
) -> Result<(), HostError>
where
    F: FnOnce(&mut [u8]),
{
    let expected_rgba = checked_byte_len(width, height, 4)?;
    let mut image = images
        .get_mut(handle)
        .ok_or_else(|| HostError::SurfaceUpload {
            detail: "destination image asset missing".to_owned(),
        })?;
    let desc = &image.texture_descriptor;
    let expected_size = Extent3d {
        width: width.get(),
        height: height.get(),
        depth_or_array_layers: 1,
    };
    if desc.format != TextureFormat::Rgba8UnormSrgb
        || desc.dimension != TextureDimension::D2
        || desc.size != expected_size
        || desc.sample_count != 1
        || desc.mip_level_count != 1
    {
        return Err(HostError::SurfaceUpload {
            detail: format!(
                "expected 2D Rgba8UnormSrgb {}x{}x1 (samples=1, mips=1), got {:?} {:?} {}x{}x{} (samples={}, mips={})",
                width.get(),
                height.get(),
                desc.dimension,
                desc.format,
                desc.size.width,
                desc.size.height,
                desc.size.depth_or_array_layers,
                desc.sample_count,
                desc.mip_level_count,
            ),
        });
    }
    let Some(len) = image.data.as_deref().map(<[u8]>::len) else {
        return Err(HostError::SurfaceUpload {
            detail: "destination image has no CPU backing buffer".to_owned(),
        });
    };
    if len != expected_rgba {
        return Err(HostError::SurfaceUpload {
            detail: format!(
                "destination RGBA8 buffer length {len} does not match expected {expected_rgba}"
            ),
        });
    }
    // Only dereference `AssetMut` mutably after every check passes so failed
    // calls never emit a spurious `AssetEvent::Modified`.
    if let Some(dst) = image.data.as_deref_mut() {
        write_pixels(dst);
    }
    Ok(())
}

/// Expands tightly packed RGB24 bytes into an existing RGBA8 Bevy [`Image`] in
/// place with alpha set to `255`.
///
/// Validates descriptor format (`Rgba8UnormSrgb`), 2D `width x height x 1`
/// extent, `sample_count == 1`, `mip_level_count == 1`, and CPU backing buffer
/// length before taking mutable access, so failed uploads never emit
/// `AssetEvent::Modified`.
///
/// # Errors
///
/// Returns [`HostError::SurfaceUpload`] if `rgb24` length does not equal
/// `width * height * 3`, if the asset handle is missing, or if the destination
/// image descriptor or CPU backing buffer does not match `width x height`
/// 2D `Rgba8UnormSrgb`.
pub fn upload_rgb24_to_rgba8_image(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
    rgb24: &[u8],
) -> Result<(), HostError> {
    let expected_rgb = checked_byte_len(width, height, 3)?;
    if rgb24.len() != expected_rgb {
        return Err(HostError::SurfaceUpload {
            detail: format!(
                "RGB24 buffer length {} does not match {}x{} ({expected_rgb} bytes)",
                rgb24.len(),
                width.get(),
                height.get()
            ),
        });
    }
    with_validated_rgba8_pixels_mut(images, handle, width, height, |dst| {
        for (&[r, g, b], pixel) in rgb24
            .as_chunks::<3>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0)
        {
            *pixel = [r, g, b, 255];
        }
    })
}

/// Copies tightly packed straight-alpha RGBA8 bytes (`width * height * 4`)
/// into an existing 2D `Rgba8UnormSrgb` Bevy [`Image`] in place.
///
/// Validates descriptor metadata and CPU backing buffer length before taking
/// mutable access so failed uploads never emit `AssetEvent::Modified`.
///
/// # Errors
///
/// Returns [`HostError::SurfaceUpload`] if `rgba` length does not equal
/// `width * height * 4`, if the handle is missing, or if the destination
/// descriptor or backing buffer does not match `width x height` 2D
/// `Rgba8UnormSrgb`.
pub fn upload_rgba8_to_rgba8_image(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
    rgba: &[u8],
) -> Result<(), HostError> {
    let expected_rgba = checked_byte_len(width, height, 4)?;
    if rgba.len() != expected_rgba {
        return Err(HostError::SurfaceUpload {
            detail: format!(
                "RGBA8 buffer length {} does not match {}x{} ({expected_rgba} bytes)",
                rgba.len(),
                width.get(),
                height.get()
            ),
        });
    }
    with_validated_rgba8_pixels_mut(images, handle, width, height, |dst| {
        dst.copy_from_slice(rgba);
    })
}

/// Copies tightly packed straight-alpha RGBA8 bytes (`width * height * 4`)
/// into an existing 2D `Rgba8UnormSrgb` Bevy [`Image`] in place, remapping R,
/// G, and B channels through `channels` while preserving alpha.
///
/// Validates descriptor metadata and CPU backing buffer length before taking
/// mutable access so failed uploads never emit `AssetEvent::Modified`.
///
/// # Errors
///
/// Same failure conditions as [`upload_rgba8_to_rgba8_image`].
pub fn upload_rgba8_to_rgba8_image_with_lut(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
    rgba: &[u8],
    channels: &[u8; 256],
) -> Result<(), HostError> {
    let expected_rgba = checked_byte_len(width, height, 4)?;
    if rgba.len() != expected_rgba {
        return Err(HostError::SurfaceUpload {
            detail: format!(
                "RGBA8 buffer length {} does not match {}x{} ({expected_rgba} bytes)",
                rgba.len(),
                width.get(),
                height.get()
            ),
        });
    }
    with_validated_rgba8_pixels_mut(images, handle, width, height, |dst| {
        for (pixel, &[r, g, b, a]) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
        {
            *pixel = [
                channels[usize::from(r)],
                channels[usize::from(g)],
                channels[usize::from(b)],
                a,
            ];
        }
    })
}

/// Resource owning a nearest-sampled CPU-writable RGBA8 Bevy [`Image`] paired
/// with its non-zero logical dimensions for software RGB24/RGBA8 frame upload.
#[derive(Resource, Debug, Clone)]
pub struct Rgb24Surface {
    image: Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
}

impl Rgb24Surface {
    /// Allocates a zero-initialized surface image in `images`.
    ///
    /// # Errors
    ///
    /// Rejects dimensions exceeding the WebGPU 2D texture limit or overflowing
    /// byte counts.
    pub fn create(
        images: &mut Assets<Image>,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<Self, HostError> {
        let image = create_rgb_upload_image(images, width, height)?;
        Ok(Self {
            image,
            width,
            height,
        })
    }

    /// Allocates a surface image and populates it with `initial_rgb24`.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::SurfaceUpload`] if `initial_rgb24` length or
    /// dimensions are invalid; on error no orphaned asset is left in `images`.
    pub fn create_with_rgb24(
        images: &mut Assets<Image>,
        width: NonZeroU32,
        height: NonZeroU32,
        initial_rgb24: &[u8],
    ) -> Result<Self, HostError> {
        let expected_rgb = checked_byte_len(width, height, 3)?;
        if initial_rgb24.len() != expected_rgb {
            return Err(HostError::SurfaceUpload {
                detail: format!(
                    "RGB24 buffer length {} does not match {}x{} ({expected_rgb} bytes)",
                    initial_rgb24.len(),
                    width.get(),
                    height.get()
                ),
            });
        }
        let surface = Self::create(images, width, height)?;
        upload_rgb24_to_rgba8_image(images, &surface.image, width, height, initial_rgb24)?;
        Ok(surface)
    }

    /// Uploads a tightly packed RGB24 frame into this surface.
    ///
    /// # Errors
    ///
    /// See [`upload_rgb24_to_rgba8_image`].
    pub fn upload(&self, images: &mut Assets<Image>, rgb24: &[u8]) -> Result<(), HostError> {
        upload_rgb24_to_rgba8_image(images, &self.image, self.width, self.height, rgb24)
    }

    /// Uploads a tightly packed RGBA8 frame into this surface.
    ///
    /// # Errors
    ///
    /// See [`upload_rgba8_to_rgba8_image`].
    pub fn upload_rgba8(&self, images: &mut Assets<Image>, rgba: &[u8]) -> Result<(), HostError> {
        upload_rgba8_to_rgba8_image(images, &self.image, self.width, self.height, rgba)
    }

    /// Clears this surface to a constant RGBA8 pixel color.
    ///
    /// # Errors
    ///
    /// See [`clear_rgba8_image`].
    pub fn clear(&self, images: &mut Assets<Image>, rgba: [u8; 4]) -> Result<(), HostError> {
        clear_rgba8_image(images, &self.image, self.width, self.height, rgba)
    }

    /// Returns the underlying image asset handle.
    #[must_use]
    pub fn image(&self) -> &Handle<Image> {
        &self.image
    }

    /// Returns the surface width in pixels.
    #[must_use]
    pub const fn width(&self) -> NonZeroU32 {
        self.width
    }

    /// Returns the surface height in pixels.
    #[must_use]
    pub const fn height(&self) -> NonZeroU32 {
        self.height
    }

    /// Returns `(width, height)` in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width.get(), self.height.get())
    }
}

/// Fills an existing RGBA8 Bevy [`Image`] in place with a constant `rgba` color.
///
/// Useful for explicitly invalidating a software frame texture on unsupported
/// modes or render errors so stale pixels from an earlier frame cannot remain
/// visible on screen. Validates descriptor metadata and backing buffer before
/// mutating so failed clears never emit `AssetEvent::Modified`.
///
/// # Errors
///
/// Returns [`HostError::SurfaceUpload`] if the image handle is missing or its
/// descriptor or CPU backing buffer does not match `width x height` 2D
/// `Rgba8UnormSrgb`.
pub fn clear_rgba8_image(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
    rgba: [u8; 4],
) -> Result<(), HostError> {
    with_validated_rgba8_pixels_mut(images, handle, width, height, |dst| {
        for pixel in dst.as_chunks_mut::<4>().0 {
            *pixel = rgba;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nz(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v).expect("non-zero test dimension")
    }

    #[test]
    fn uploads_rgb24_and_clears_stale_pixels_without_channel_swap() {
        let mut images = Assets::<Image>::default();
        let handle = create_rgb_upload_image(&mut images, nz(2), nz(1)).expect("create image");
        let rgb = [10u8, 20, 30, 40, 50, 60];

        upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &rgb)
            .expect("upload RGB24");
        assert_eq!(
            images.get(&handle).unwrap().data.as_deref(),
            Some([10u8, 20, 30, 255, 40, 50, 60, 255].as_slice())
        );

        clear_rgba8_image(&mut images, &handle, nz(2), nz(1), [0, 0, 0, 255]).expect("clear RGBA8");
        assert_eq!(
            images.get(&handle).unwrap().data.as_deref(),
            Some([0u8, 0, 0, 255, 0, 0, 0, 255].as_slice())
        );

        let rgba = [1u8, 2, 3, 128, 4, 5, 6, 64];
        upload_rgba8_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &rgba)
            .expect("upload RGBA8");
        assert_eq!(
            images.get(&handle).unwrap().data.as_deref(),
            Some(rgba.as_slice())
        );

        let mut lut = [0u8; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = (i as u8).saturating_mul(2);
        }
        upload_rgba8_to_rgba8_image_with_lut(&mut images, &handle, nz(2), nz(1), &rgba, &lut)
            .expect("upload RGBA8 with LUT");
        assert_eq!(
            images.get(&handle).unwrap().data.as_deref(),
            Some([2u8, 4, 6, 128, 8, 10, 12, 64].as_slice())
        );

        // Rgb24Surface resource helper round-trip & invalid initial length leaves no orphan.
        let before_assets = images.len();
        assert!(Rgb24Surface::create_with_rgb24(&mut images, nz(2), nz(1), &[0; 3]).is_err());
        assert_eq!(images.len(), before_assets);

        let surface =
            Rgb24Surface::create_with_rgb24(&mut images, nz(2), nz(1), &rgb).expect("surface");
        assert_eq!(surface.size(), (2, 1));
        assert_eq!(
            images.get(surface.image()).unwrap().data.as_deref(),
            Some([10u8, 20, 30, 255, 40, 50, 60, 255].as_slice())
        );
        surface
            .clear(&mut images, [9, 8, 7, 255])
            .expect("clear surface");
        assert_eq!(
            images.get(surface.image()).unwrap().data.as_deref(),
            Some([9u8, 8, 7, 255, 9, 8, 7, 255].as_slice())
        );
    }

    #[test]
    fn upload_rejects_bad_lengths_missing_handle_and_missing_backing_buffer() {
        let mut images = Assets::<Image>::default();
        let handle = create_rgb_upload_image(&mut images, nz(2), nz(1)).expect("create image");

        // Wrong RGB24 lengths.
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &[1, 2, 3]),
            Err(HostError::SurfaceUpload { .. })
        ));
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &[0; 9]),
            Err(HostError::SurfaceUpload { .. })
        ));

        // Corrupted backing buffer size.
        images.get_mut(&handle).unwrap().data = Some(vec![0; 4]);
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &[0; 6]),
            Err(HostError::SurfaceUpload { .. })
        ));

        // Stripped CPU backing buffer.
        images.get_mut(&handle).unwrap().data = None;
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &[0; 6]),
            Err(HostError::SurfaceUpload { .. })
        ));

        // Missing asset handle.
        let missing = Handle::<Image>::default();
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &missing, nz(2), nz(1), &[0; 6]),
            Err(HostError::SurfaceUpload { .. })
        ));
    }

    #[test]
    fn upload_and_clear_reject_wrong_format_dimension_sample_mip_and_transposed_size() {
        let mut images = Assets::<Image>::default();

        // Wrong 4-Bpp format (Bgra8UnormSrgb) must not pass byte-length-only checks.
        let bgra = Image::new(
            Extent3d {
                width: 2,
                height: 1,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            vec![0; 8],
            TextureFormat::Bgra8UnormSrgb,
            RenderAssetUsages::default(),
        );
        let bgra_handle = images.add(bgra);
        assert!(matches!(
            upload_rgb24_to_rgba8_image(
                &mut images,
                &bgra_handle,
                nz(2),
                nz(1),
                &[1, 2, 3, 4, 5, 6]
            ),
            Err(HostError::SurfaceUpload { .. })
        ));
        assert!(matches!(
            clear_rgba8_image(&mut images, &bgra_handle, nz(2), nz(1), [0, 0, 0, 255]),
            Err(HostError::SurfaceUpload { .. })
        ));

        // 2x4 image has the same 32-byte backing buffer as 4x2, so dimensions must be checked.
        let tall = create_rgb_upload_image(&mut images, nz(2), nz(4)).expect("create 2x4 image");
        assert!(matches!(
            upload_rgb24_to_rgba8_image(&mut images, &tall, nz(4), nz(2), &[0; 24]),
            Err(HostError::SurfaceUpload { .. })
        ));
        assert!(matches!(
            clear_rgba8_image(&mut images, &tall, nz(4), nz(2), [0, 0, 0, 255]),
            Err(HostError::SurfaceUpload { .. })
        ));

        // Non-2D, multi-layer, MSAA, or mipmapped descriptors must be rejected.
        for mutate in [
            |img: &mut Image| img.texture_descriptor.dimension = TextureDimension::D3,
            |img: &mut Image| img.texture_descriptor.size.depth_or_array_layers = 2,
            |img: &mut Image| img.texture_descriptor.sample_count = 4,
            |img: &mut Image| img.texture_descriptor.mip_level_count = 2,
        ] {
            let handle =
                create_rgb_upload_image(&mut images, nz(2), nz(1)).expect("create 2x1 image");
            mutate(images.get_mut_untracked(&handle).unwrap());
            assert!(matches!(
                upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(1), &[0; 6]),
                Err(HostError::SurfaceUpload { .. })
            ));
            assert!(matches!(
                clear_rgba8_image(&mut images, &handle, nz(2), nz(1), [0, 0, 0, 255]),
                Err(HostError::SurfaceUpload { .. })
            ));
        }
    }

    #[test]
    fn failed_upload_and_clear_emit_no_modified_events_while_success_emits_one() {
        use bevy::asset::{AssetApp, AssetEvent, AssetPlugin};
        use bevy::ecs::message::Messages;
        use bevy::prelude::{App, MinimalPlugins};

        fn count_modified(app: &mut App, handle: &Handle<Image>) -> usize {
            app.update();
            app.world_mut()
                .resource_mut::<Messages<AssetEvent<Image>>>()
                .drain()
                .filter(|event| event.is_modified(handle.id()))
                .count()
        }

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>();

        let handle = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            create_rgb_upload_image(&mut images, nz(2), nz(4)).expect("create 2x4 image")
        };
        assert_eq!(count_modified(&mut app, &handle), 0);

        // Wrong RGB length and transposed dimensions emit zero Modified events.
        {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            assert!(
                upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(4), &[0; 3]).is_err()
            );
            assert!(
                upload_rgb24_to_rgba8_image(&mut images, &handle, nz(4), nz(2), &[0; 24]).is_err()
            );
            assert!(clear_rgba8_image(&mut images, &handle, nz(4), nz(2), [0, 0, 0, 255]).is_err());
        }
        assert_eq!(count_modified(&mut app, &handle), 0);

        // Corrupted backing buffer length and stripped backing buffer emit zero Modified events.
        {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            let original = images
                .get_mut_untracked(&handle)
                .unwrap()
                .data
                .replace(vec![0; 4]);
            assert!(
                upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(4), &[0; 24]).is_err()
            );
            assert!(clear_rgba8_image(&mut images, &handle, nz(2), nz(4), [0, 0, 0, 255]).is_err());

            images.get_mut_untracked(&handle).unwrap().data = None;
            assert!(
                upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(4), &[0; 24]).is_err()
            );
            assert!(clear_rgba8_image(&mut images, &handle, nz(2), nz(4), [0, 0, 0, 255]).is_err());

            images.get_mut_untracked(&handle).unwrap().data = original;
        }
        assert_eq!(count_modified(&mut app, &handle), 0);

        // Positive controls: valid upload and valid clear each emit exactly one Modified event.
        {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            upload_rgb24_to_rgba8_image(&mut images, &handle, nz(2), nz(4), &[7; 24])
                .expect("valid upload");
        }
        assert_eq!(count_modified(&mut app, &handle), 1);

        {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            clear_rgba8_image(&mut images, &handle, nz(2), nz(4), [1, 2, 3, 255])
                .expect("valid clear");
        }
        assert_eq!(count_modified(&mut app, &handle), 1);
    }
}
