//! Offscreen stepping, two-pass pipeline settling, poison guard, and synchronous
//! RGB24 GPU readback.

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::render::RenderApp;
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::{
    Buffer, BufferDescriptor, BufferUsages, CachedPipelineState, CommandEncoderDescriptor,
    ComputePipelineId, Extent3d, MapMode, Pipeline, PipelineCache, PollType, RenderPipelineId,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDescriptor, TextureDimension, TextureFormat,
    TextureUsages,
};
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice, RenderQueue};
use bevy::render::texture::GpuImage;
use bevy::shader::ShaderCacheError;
use bevy::time::TimeUpdateStrategy;

use crate::HostError;
use crate::app::{AdapterReceipt, HeadlessConfig};
use crate::display::DisplayOutputTarget;
use crate::input::KeyboardEdgeFeeder;

/// Validated staging buffer layout for copying an RGBA8 render target to CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StagingLayout {
    pub(crate) pitch: usize,
    pub(crate) pitch_u32: u32,
    pub(crate) buffer_size: u64,
}

/// Computes a checked, 256-byte-aligned staging buffer layout for `width x height`
/// RGBA8 pixels without risking arithmetic overflow or `u32` truncation.
pub(crate) fn checked_staging_layout(
    width: NonZeroU32,
    height: NonZeroU32,
) -> Result<StagingLayout, HostError> {
    crate::display::check_extent(width, height)?;
    let row = width.get() as usize * 4;
    let pitch = RenderDevice::align_copy_bytes_per_row(row);
    let pitch_u32 = u32::try_from(pitch)
        .map_err(|_| HostError::InvalidConfig("aligned row pitch exceeds u32::MAX".to_owned()))?;
    let buffer_size = u64::from(pitch_u32) * u64::from(height.get());
    if buffer_size > wgpu_types::Limits::default().max_buffer_size {
        return Err(HostError::InvalidConfig(
            "readback exceeds the default WebGPU buffer limit".to_owned(),
        ));
    }
    Ok(StagingLayout {
        pitch,
        pitch_u32,
        buffer_size,
    })
}

/// Unique identity of a compiled GPU pipeline object in Bevy's [`PipelineCache`].
///
/// Tracking each compiled pipeline's atomic ID rather than only the ready count
/// ensures in-place shader reloads (which replace a pipeline with a new ID while
/// keeping the total count unchanged) trigger full two-pass re-settling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompiledPipelineKey {
    Render(RenderPipelineId),
    Compute(ComputePipelineId),
    Mesh(RenderPipelineId),
}

/// Validates that a GPU output texture descriptor is a non-MSAA 2D
/// `Rgba8UnormSrgb` texture of `width x height x 1` with `COPY_SRC` usage.
pub(crate) fn validate_output_texture_descriptor(
    desc: &TextureDescriptor<'_>,
    width: NonZeroU32,
    height: NonZeroU32,
) -> Result<(), HostError> {
    let expected_size = Extent3d {
        width: width.get(),
        height: height.get(),
        depth_or_array_layers: 1,
    };
    if desc.format != TextureFormat::Rgba8UnormSrgb
        || desc.dimension != TextureDimension::D2
        || desc.size != expected_size
        || desc.sample_count != 1
        || !desc.usage.contains(TextureUsages::COPY_SRC)
    {
        return Err(HostError::InvalidOutputTexture {
            detail: format!(
                "expected 2D Rgba8UnormSrgb {}x{}x1 (samples=1, COPY_SRC), got {:?} {:?} {}x{}x{} (samples={}, usage={:?})",
                width.get(),
                height.get(),
                desc.dimension,
                desc.format,
                desc.size.width,
                desc.size.height,
                desc.size.depth_or_array_layers,
                desc.sample_count,
                desc.usage,
            ),
        });
    }
    Ok(())
}

/// Pure settling and poison state machine extracted for deterministic non-GPU testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DriverState<S = Vec<CompiledPipelineKey>> {
    last_ready: Option<S>,
    poisoned: Option<String>,
}

impl<S> Default for DriverState<S> {
    fn default() -> Self {
        Self {
            last_ready: None,
            poisoned: None,
        }
    }
}

impl<S: PartialEq> DriverState<S> {
    pub(crate) fn check_not_poisoned(&self) -> Result<(), HostError> {
        if let Some(reason) = &self.poisoned {
            return Err(HostError::DriverPoisoned {
                reason: reason.clone(),
            });
        }
        Ok(())
    }

    pub(crate) fn poison(&mut self, reason: impl Into<String>) {
        self.last_ready = None;
        self.poisoned = Some(reason.into());
    }

    pub(crate) fn poison_reason(&self) -> Option<&str> {
        self.poisoned.as_deref()
    }

    pub(crate) fn mark_unsettled(&mut self) {
        self.last_ready = None;
    }

    pub(crate) fn is_settled(&self) -> bool {
        self.last_ready.is_some()
    }

    /// Runs `step_fn` only when not poisoned, marking the state unsettled on success.
    pub(crate) fn step<F>(&mut self, step_fn: F) -> Result<(), HostError>
    where
        F: FnOnce() -> Result<(), HostError>,
    {
        self.check_not_poisoned()?;
        step_fn()?;
        self.mark_unsettled();
        Ok(())
    }

    /// Re-validates a settled state against a read-only readiness probe without
    /// running an update pass. Returns `Ok(true)` only when already settled and
    /// `probe_ready` still reports the exact cached ready signature; otherwise
    /// marks the state unsettled and returns `Ok(false)` (or propagates errors).
    pub(crate) fn check_settled<F>(&mut self, probe_ready: F) -> Result<bool, HostError>
    where
        F: FnOnce() -> Result<Option<S>, HostError>,
    {
        self.check_not_poisoned()?;
        if !self.is_settled() {
            return Ok(false);
        }
        match probe_ready() {
            Ok(Some(ready)) if self.last_ready.as_ref() == Some(&ready) => Ok(true),
            Ok(_) => {
                self.mark_unsettled();
                Ok(false)
            }
            Err(err) => {
                self.mark_unsettled();
                Err(err)
            }
        }
    }

    /// Runs `step_once` (a single zero-fixed-step `App::update` + clock check +
    /// readiness probe) until two consecutive passes observe the same non-empty
    /// ready pipeline signature, always attempting at least one pass.
    pub(crate) fn settle<F>(
        &mut self,
        timeout: Duration,
        initial_last: Option<S>,
        step_once: F,
    ) -> Result<(), HostError>
    where
        F: FnMut() -> Result<Option<S>, HostError>,
    {
        self.check_not_poisoned()?;
        self.mark_unsettled();
        self.settle_from(Instant::now(), timeout, initial_last, step_once)
    }

    /// Forces at least one fresh zero-fixed-step render pass even when already
    /// settled, charging that first pass against `timeout`. If the fresh pass
    /// observes a different ready pipeline signature (including a new pipeline
    /// or an in-place shader reload), continues settling until two consecutive
    /// passes agree.
    pub(crate) fn force_rerender<F>(
        &mut self,
        timeout: Duration,
        step_once: F,
    ) -> Result<(), HostError>
    where
        F: FnMut() -> Result<Option<S>, HostError>,
    {
        self.check_not_poisoned()?;
        let previous = self.last_ready.take();
        self.settle_from(Instant::now(), timeout, previous, step_once)
    }

    fn settle_from<F>(
        &mut self,
        start: Instant,
        timeout: Duration,
        mut last: Option<S>,
        mut step_once: F,
    ) -> Result<(), HostError>
    where
        F: FnMut() -> Result<Option<S>, HostError>,
    {
        loop {
            let ready = step_once()?;
            if ready.is_some() && ready == last {
                self.last_ready = ready;
                return Ok(());
            }
            last = ready;
            if start.elapsed() >= timeout {
                return Err(HostError::PrepareTimeout { timeout });
            }
        }
    }
}

/// Checks whether `handle` has been extracted and prepared as a [`GpuImage`] in
/// `RenderApp`. Convenient building block for consumer readiness gates.
#[must_use]
pub fn gpu_image_ready(app: &App, handle: &Handle<Image>) -> bool {
    let Some(render_app) = app.get_sub_app(RenderApp) else {
        return false;
    };
    render_app
        .world()
        .get_resource::<RenderAssets<GpuImage>>()
        .is_some_and(|images| images.get(handle).is_some())
}

/// Manages the synchronous GPU staging buffer, adapter provenance, real
/// keyboard-edge stepping, two-pass pipeline settling, clock-free re-rendering,
/// and fail-closed poison guard for a headless Bevy 0.20.1 `App`.
pub struct OffscreenDriver {
    buffer: Buffer,
    layout: StagingLayout,
    width: NonZeroU32,
    height: NonZeroU32,
    timeout: Duration,
    adapter_receipt: AdapterReceipt,
    feeder: KeyboardEdgeFeeder,
    state: DriverState,
}

impl OffscreenDriver {
    /// Finalizes `app` (`finish` + `cleanup`), verifies the selected GPU adapter
    /// against `HeadlessConfig::adapter`, and allocates the aligned readback
    /// staging buffer.
    ///
    /// # Errors
    ///
    /// Returns [`HostError`] if `DisplayOutputTarget`, `HeadlessConfig`,
    /// `RenderApp`, `RenderDevice`, or `RenderAdapterInfo` is missing, if
    /// `DisplayOutputTarget` dimensions disagree with `HeadlessConfig`, if the
    /// adapter fails policy verification, or if buffer dimensions overflow.
    pub fn finish_app(app: &mut App) -> Result<Self, HostError> {
        let config = *app
            .world()
            .get_resource::<HeadlessConfig>()
            .ok_or(HostError::MissingResource("HeadlessConfig"))?;
        let layout = config.validate_layout()?;

        let (width, height) = {
            let target = app
                .world()
                .get_resource::<DisplayOutputTarget>()
                .ok_or(HostError::MissingResource("DisplayOutputTarget"))?;
            (target.width(), target.height())
        };
        if width != config.width || height != config.height {
            return Err(HostError::InvalidConfig(format!(
                "DisplayOutputTarget size {}x{} does not match HeadlessConfig size {}x{}",
                width.get(),
                height.get(),
                config.width.get(),
                config.height.get(),
            )));
        }

        if app.get_sub_app(RenderApp).is_none() {
            return Err(HostError::MissingRenderApp);
        }

        app.finish();
        app.cleanup();

        let render_world = app
            .get_sub_app(RenderApp)
            .ok_or(HostError::MissingRenderApp)?
            .world();
        let adapter_info = render_world
            .get_resource::<RenderAdapterInfo>()
            .ok_or(HostError::MissingResource("RenderAdapterInfo"))?;
        let adapter_receipt = AdapterReceipt::from_adapter_info(adapter_info);
        adapter_receipt.verify(config.adapter)?;

        let device = render_world
            .get_resource::<RenderDevice>()
            .ok_or(HostError::MissingResource("RenderDevice"))?;
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("kit-bevy-host display readback"),
            size: layout.buffer_size,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        Ok(Self {
            buffer,
            layout,
            width,
            height,
            timeout: config.timeout,
            adapter_receipt,
            feeder: KeyboardEdgeFeeder::new(),
            state: DriverState::default(),
        })
    }

    /// Returns the captured [`AdapterReceipt`] recorded during [`Self::finish_app`].
    #[must_use]
    pub fn adapter_receipt(&self) -> &AdapterReceipt {
        &self.adapter_receipt
    }

    /// Returns the currently held keyboard keys tracked by the edge feeder.
    #[must_use]
    pub fn held_keys(&self) -> &BTreeSet<KeyCode> {
        self.feeder.held()
    }

    /// Returns the reason this driver was poisoned, if any.
    #[must_use]
    pub fn poison_reason(&self) -> Option<&str> {
        self.state.poison_reason()
    }

    /// Marks the rendered output unsettled so the next [`Self::prepare`] or
    /// [`Self::read_rgb24`] runs two-pass zero-step settling before reading back.
    pub fn mark_dirty(&mut self) {
        self.state.mark_unsettled();
    }

    /// Advances the app by one real fixed step (`TimeUpdateStrategy::FixedTimesteps(1)`)
    /// with minimal real `KeyboardInput` transitions delivered into `World`,
    /// then restores `TimeUpdateStrategy::FixedTimesteps(0)`.
    ///
    /// Always marks the driver unsettled on success so dynamic UI/material
    /// pipelines introduced on this frame must pass two-pass settling before
    /// readback.
    ///
    /// # Errors
    ///
    /// Fails closed without mutating held keys or advancing `app` if the driver
    /// is poisoned ([`HostError::DriverPoisoned`]) or if `Time<Real>` or
    /// `Messages<KeyboardInput>` is missing ([`HostError::MissingResource`]).
    pub fn step(&mut self, app: &mut App, held: &[KeyCode]) -> Result<(), HostError> {
        let feeder = &mut self.feeder;
        self.state.step(|| feeder.step(app, held))
    }

    /// Ensures the offscreen display is settled with zero fixed steps
    /// (`TimeUpdateStrategy::FixedTimesteps(0)`).
    ///
    /// When already settled, re-checks `gate(app)` and `PipelineCache` without
    /// running another `app.update()` pass if the compiled pipeline signature is
    /// unchanged. If the driver is unsettled, `gate(app)` returns `Ok(false)`,
    /// or the compiled pipeline signature changed, runs zero-fixed-step updates
    /// until two consecutive passes observe the same non-empty compiled pipeline
    /// signature and `gate(app)` returns `Ok(true)`, while verifying that
    /// `clock(app.world())` never changes.
    ///
    /// # Errors
    ///
    /// Returns [`HostError`] if the driver is poisoned, if `gate` fails, if a
    /// pipeline fails to compile, if `clock` changes during preparation, or if
    /// settling exceeds the configured timeout.
    pub fn prepare<C, G, F>(
        &mut self,
        app: &mut App,
        mut gate: G,
        clock: F,
    ) -> Result<(), HostError>
    where
        C: PartialEq + fmt::Debug,
        G: FnMut(&App) -> Result<bool, String>,
        F: Fn(&World) -> C,
    {
        if self
            .state
            .check_settled(|| ready_pipelines(app, &mut gate))?
        {
            return Ok(());
        }
        let before = clock(app.world());
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        self.state.settle(self.timeout, None, || {
            run_zero_step_probe(app, &before, &mut gate, &clock)
        })
    }

    /// Settles rendering with zero fixed steps if needed, then copies
    /// [`DisplayOutputTarget`] synchronously into tightly packed RGB24 bytes.
    ///
    /// # Errors
    ///
    /// Returns [`HostError`] on poison, preparation error, texture mismatch, or
    /// GPU readback error.
    pub fn read_rgb24<C, G, F>(
        &mut self,
        app: &mut App,
        gate: G,
        clock: F,
    ) -> Result<Vec<u8>, HostError>
    where
        C: PartialEq + fmt::Debug,
        G: FnMut(&App) -> Result<bool, String>,
        F: Fn(&World) -> C,
    {
        self.prepare(app, gate, clock)?;
        self.copy_output_texture(app)
    }

    /// Forces a genuine zero-fixed-step render pass (`FixedTimesteps(0)` +
    /// `app.update()`), verifies `clock(app.world())` did not change, re-settles
    /// if any pipeline was added or recompiled (including in-place shader reloads),
    /// and synchronously reads back fresh RGB24 pixels from [`DisplayOutputTarget`].
    ///
    /// Use this for idempotence verification instead of calling [`Self::read_rgb24`]
    /// twice, which would short-circuit when already settled.
    ///
    /// # Errors
    ///
    /// Returns [`HostError`] on poison, clock drift, gate/pipeline failure,
    /// timeout, texture mismatch, or GPU readback error.
    pub fn rerender_and_read_rgb24<C, G, F>(
        &mut self,
        app: &mut App,
        mut gate: G,
        clock: F,
    ) -> Result<Vec<u8>, HostError>
    where
        C: PartialEq + fmt::Debug,
        G: FnMut(&App) -> Result<bool, String>,
        F: Fn(&World) -> C,
    {
        self.state.check_not_poisoned()?;
        let before = clock(app.world());
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        self.state.force_rerender(self.timeout, || {
            run_zero_step_probe(app, &before, &mut gate, &clock)
        })?;
        self.copy_output_texture(app)
    }

    fn copy_output_texture(&mut self, app: &App) -> Result<Vec<u8>, HostError> {
        let output = app
            .world()
            .get_resource::<DisplayOutputTarget>()
            .ok_or(HostError::MissingResource("DisplayOutputTarget"))?
            .image();
        let render_world = app
            .get_sub_app(RenderApp)
            .ok_or(HostError::MissingRenderApp)?
            .world();
        let device = render_world
            .get_resource::<RenderDevice>()
            .ok_or(HostError::MissingResource("RenderDevice"))?;
        let queue = render_world
            .get_resource::<RenderQueue>()
            .ok_or(HostError::MissingResource("RenderQueue"))?;
        let image = render_world
            .get_resource::<RenderAssets<GpuImage>>()
            .ok_or(HostError::MissingResource("RenderAssets<GpuImage>"))?
            .get(output)
            .ok_or_else(|| HostError::InvalidOutputTexture {
                detail: "display output GPU texture missing".to_owned(),
            })?;

        let desc = &image.texture_descriptor;
        validate_output_texture_descriptor(desc, self.width, self.height)?;

        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("kit-bevy-host copy display"),
        });
        encoder.copy_texture_to_buffer(
            image.texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.layout.pitch_u32),
                    rows_per_image: Some(self.height.get()),
                },
            },
            desc.size,
        );
        let submission = queue.submit([encoder.finish()]);
        let slice = self.buffer.slice(..);
        let (send, receive) = mpsc::sync_channel(1);
        slice.map_async(MapMode::Read, move |status| {
            let _ = send.send(status);
        });

        // Once `map_async` has been issued, any poll timeout, missing callback,
        // or map error leaves the staging buffer in an uncertain mapping state;
        // poison the driver so subsequent calls fail closed rather than panicking
        // inside wgpu.
        if let Err(err) = device.poll(PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(self.timeout),
        }) {
            let detail = format!("device poll failed: {err:?}");
            self.state.poison(detail.clone());
            return Err(HostError::ReadbackFailed { detail });
        }

        let map_status = match receive.try_recv() {
            Ok(status) => status,
            Err(_) => {
                let detail = "readback map callback missing after device poll".to_owned();
                self.state.poison(detail.clone());
                return Err(HostError::ReadbackFailed { detail });
            }
        };
        if let Err(err) = map_status {
            let detail = format!("cannot map display readback buffer: {err}");
            self.state.poison(detail.clone());
            return Err(HostError::ReadbackFailed { detail });
        }

        let result = slice
            .get_mapped_range()
            .map_err(|err| HostError::ReadbackFailed {
                detail: format!("cannot read mapped display buffer: {err}"),
            })
            .and_then(|rgba| {
                copy_rgb(
                    &rgba,
                    self.width.get() as usize,
                    self.height.get() as usize,
                    self.layout.pitch,
                )
            });
        self.buffer.unmap();
        result
    }
}

fn run_zero_step_probe<C, G, F>(
    app: &mut App,
    before: &C,
    gate: &mut G,
    clock: &F,
) -> Result<Option<Vec<CompiledPipelineKey>>, HostError>
where
    C: PartialEq + fmt::Debug,
    G: FnMut(&App) -> Result<bool, String>,
    F: Fn(&World) -> C,
{
    app.update();
    let after = clock(app.world());
    if &after != before {
        return Err(HostError::RenderAdvancedClock {
            detail: format!("{before:?} -> {after:?}"),
        });
    }
    ready_pipelines(app, gate)
}

fn ready_pipelines<G>(
    app: &App,
    gate: &mut G,
) -> Result<Option<Vec<CompiledPipelineKey>>, HostError>
where
    G: FnMut(&App) -> Result<bool, String>,
{
    if !gate(app).map_err(HostError::ReadinessGate)? {
        return Ok(None);
    }
    let output = app
        .world()
        .get_resource::<DisplayOutputTarget>()
        .ok_or(HostError::MissingResource("DisplayOutputTarget"))?
        .image();
    let render_world = app
        .get_sub_app(RenderApp)
        .ok_or(HostError::MissingRenderApp)?
        .world();
    let images = render_world
        .get_resource::<RenderAssets<GpuImage>>()
        .ok_or(HostError::MissingResource("RenderAssets<GpuImage>"))?;
    if images.get(output).is_none() {
        return Ok(None);
    }
    let cache = render_world
        .get_resource::<PipelineCache>()
        .ok_or(HostError::MissingResource("PipelineCache"))?;
    let mut ready = Vec::new();
    let mut waiting = cache.waiting_pipelines().next().is_some();
    for entry in cache.pipelines() {
        match &entry.state {
            CachedPipelineState::Ok(pipeline) => {
                let key = match pipeline {
                    Pipeline::RenderPipeline(p) => CompiledPipelineKey::Render(p.id()),
                    Pipeline::ComputePipeline(p) => CompiledPipelineKey::Compute(p.id()),
                    Pipeline::MeshPipeline(p) => CompiledPipelineKey::Mesh(p.id()),
                };
                ready.push(key);
            }
            CachedPipelineState::Queued
            | CachedPipelineState::Creating(_)
            | CachedPipelineState::Err(
                ShaderCacheError::ShaderNotLoaded(_)
                | ShaderCacheError::ShaderImportNotYetAvailable,
            ) => waiting = true,
            CachedPipelineState::Err(err) => {
                return Err(HostError::PipelineFailed(err.to_string()));
            }
        }
    }
    Ok((!waiting && !ready.is_empty()).then_some(ready))
}

/// Strips alpha and wgpu row-alignment padding from RGBA8 readback bytes
/// without swapping channels or rows.
///
/// # Errors
///
/// Returns [`HostError::InvalidReadbackBuffer`] if dimensions are zero, row
/// pitch is smaller than `width * 4`, or `pitch * height != rgba.len()`.
pub fn copy_rgb(
    rgba: &[u8],
    width: usize,
    height: usize,
    pitch: usize,
) -> Result<Vec<u8>, HostError> {
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| HostError::InvalidReadbackBuffer {
            detail: "row byte width overflow".to_owned(),
        })?;
    let out_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| HostError::InvalidReadbackBuffer {
            detail: "RGB24 output length overflow".to_owned(),
        })?;
    if width == 0
        || height == 0
        || pitch < row_bytes
        || pitch.checked_mul(height) != Some(rgba.len())
    {
        return Err(HostError::InvalidReadbackBuffer {
            detail: format!(
                "invalid row pitch or length for {width}x{height} (pitch={pitch}, len={})",
                rgba.len()
            ),
        });
    }
    let mut out = Vec::with_capacity(out_bytes);
    for row in rgba.chunks_exact(pitch) {
        for pixel in row[..row_bytes].as_chunks::<4>().0 {
            out.extend_from_slice(&pixel[..3]);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "readback_tests.rs"]
mod tests;
