//! Software-Vulkan (lavapipe) integration tests for `kit-bevy-host`'s public
//! offscreen display, fixed-tick input, adapter attestation, and RGB24 readback
//! API using a minimal synthetic caller.
//!
//! Run explicitly under lavapipe (for example via Nix with `VK_DRIVER_FILES`
//! pointing at `lvp_icd.x86_64.json` and `cargo test --test display -- --ignored`).

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Mutex;
use std::time::Duration;

use bevy::camera::{ClearColorConfig, ScalingMode};
use bevy::ecs::message::{MessageReader, Messages};
use bevy::input::ButtonState;
use bevy::input::keyboard::KeyboardInput;
use bevy::prelude::*;
use bevy::render::RenderApp;
use bevy::render::render_resource::TextureUsages;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::view::{DebandDither, Msaa, Tonemapping};
use bevy::sprite::SpriteAlphaMode;
use kit_bevy_host::{
    AdapterBackend, AdapterDeviceType, AdapterPolicy, AdapterReceipt, DEFAULT_FIXED_HZ,
    DEFAULT_TIMEOUT, DisplayOutputTarget, HeadlessConfig, HostError, OffscreenDriver,
    clear_rgba8_image, configure_headless_app, create_rgb_upload_image, gpu_image_ready,
    upload_rgb24_to_rgba8_image,
};

static GPU_LOCK: Mutex<()> = Mutex::new(());

fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("non-zero display dimension")
}

#[derive(Resource, Clone)]
struct SurfaceHandle {
    image: Handle<Image>,
    width: NonZeroU32,
    height: NonZeroU32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TickObservation {
    tick: u64,
    pressed: BTreeSet<KeyCode>,
    just_pressed: BTreeSet<KeyCode>,
    just_released: BTreeSet<KeyCode>,
    messages: Vec<(KeyCode, ButtonState)>,
}

#[derive(Resource)]
struct SyntheticSim {
    width: usize,
    height: usize,
    ticks: u64,
    update_passes: u64,
    uploads: u64,
    corrupt_clock_in_update: bool,
    pending_upload: Option<Vec<u8>>,
    observations: Vec<TickObservation>,
    fixed_messages: Vec<(KeyCode, ButtonState)>,
    update_messages: Vec<(KeyCode, ButtonState)>,
}

impl SyntheticSim {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            ticks: 0,
            update_passes: 0,
            uploads: 0,
            corrupt_clock_in_update: false,
            pending_upload: None,
            observations: Vec::new(),
            fixed_messages: Vec::new(),
            update_messages: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelDiff {
    x: usize,
    y: usize,
    expected: [u8; 3],
    actual: [u8; 3],
}

fn synthetic_pattern(width: usize, height: usize, salt: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let xi = x as u8;
            let yi = y as u8;
            let r = xi
                .wrapping_mul(23)
                .wrapping_add(yi.wrapping_mul(11))
                .wrapping_add(salt);
            let g = xi
                .wrapping_mul(7)
                .wrapping_add(yi.wrapping_mul(37))
                .wrapping_add(salt.wrapping_mul(3))
                .wrapping_add(53);
            let b = xi
                .wrapping_mul(41)
                .wrapping_add(yi.wrapping_mul(19))
                .wrapping_add(salt.wrapping_mul(5))
                .wrapping_add(131);
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    rgb
}

fn key_signature(keys: &BTreeSet<KeyCode>) -> u8 {
    let mut acc = 0u8;
    for key in keys {
        let code: u8 = match key {
            KeyCode::ArrowRight => 17,
            KeyCode::Enter => 43,
            KeyCode::Space => 89,
            _ => 113,
        };
        acc = acc.wrapping_add(code);
    }
    acc
}

fn pattern_for_tick(
    width: usize,
    height: usize,
    tick: u64,
    pressed: &BTreeSet<KeyCode>,
) -> Vec<u8> {
    let salt = (tick as u8)
        .wrapping_mul(29)
        .wrapping_add(key_signature(pressed));
    synthetic_pattern(width, height, salt)
}

fn verify_rgb24_exact(
    expected: &[u8],
    actual: &[u8],
    width: usize,
    height: usize,
) -> Result<(), PixelDiff> {
    let expected_len = width * height * 3;
    assert_eq!(expected.len(), expected_len, "expected RGB24 byte length");
    assert_eq!(actual.len(), expected_len, "actual RGB24 byte length");
    for y in 0..height {
        for x in 0..width {
            let offset = (y * width + x) * 3;
            let exp = [expected[offset], expected[offset + 1], expected[offset + 2]];
            let act = [actual[offset], actual[offset + 1], actual[offset + 2]];
            if exp != act {
                return Err(PixelDiff {
                    x,
                    y,
                    expected: exp,
                    actual: act,
                });
            }
        }
    }
    Ok(())
}

fn setup_display(
    mut commands: Commands,
    surface: Res<SurfaceHandle>,
    target: Res<DisplayOutputTarget>,
) {
    let mut sprite = Sprite::from_image(surface.image.clone());
    sprite.alpha_mode = SpriteAlphaMode::Opaque;
    commands.spawn((sprite, Transform::IDENTITY));

    let (width, height) = target.size();
    commands.spawn((
        Camera2d,
        Camera {
            order: 0,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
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
        target.render_target(),
    ));
}

fn sim_fixed_tick(
    keys: Res<ButtonInput<KeyCode>>,
    mut reader: MessageReader<KeyboardInput>,
    mut sim: ResMut<SyntheticSim>,
) {
    sim.ticks += 1;
    let pressed: BTreeSet<KeyCode> = keys.get_pressed().copied().collect();
    let just_pressed: BTreeSet<KeyCode> = keys.get_just_pressed().copied().collect();
    let just_released: BTreeSet<KeyCode> = keys.get_just_released().copied().collect();
    let messages: Vec<(KeyCode, ButtonState)> =
        reader.read().map(|msg| (msg.key_code, msg.state)).collect();
    sim.fixed_messages.extend_from_slice(&messages);
    let next_rgb = pattern_for_tick(sim.width, sim.height, sim.ticks, &pressed);
    sim.pending_upload = Some(next_rgb);
    let tick = sim.ticks;
    sim.observations.push(TickObservation {
        tick,
        pressed,
        just_pressed,
        just_released,
        messages,
    });
}

fn sync_surface_in_update(
    mut reader: MessageReader<KeyboardInput>,
    mut sim: ResMut<SyntheticSim>,
    surface: Res<SurfaceHandle>,
    mut images: ResMut<Assets<Image>>,
) {
    sim.update_passes += 1;
    if sim.corrupt_clock_in_update {
        sim.ticks += 1;
    }
    for msg in reader.read() {
        sim.update_messages.push((msg.key_code, msg.state));
    }
    if let Some(rgb) = sim.pending_upload.take() {
        upload_rgb24_to_rgba8_image(
            &mut images,
            &surface.image,
            surface.width,
            surface.height,
            &rgb,
        )
        .expect("upload synthetic RGB24 frame in Update");
        sim.uploads += 1;
    }
}

fn surface_ready(app: &App) -> Result<bool, String> {
    let handle = &app.world().resource::<SurfaceHandle>().image;
    Ok(gpu_image_ready(app, handle))
}

fn read_clock(world: &World) -> (u64, Duration) {
    (
        world.resource::<SyntheticSim>().ticks,
        world.resource::<Time<Fixed>>().elapsed(),
    )
}

struct MinimalHost {
    app: App,
    driver: OffscreenDriver,
}

impl MinimalHost {
    fn new(width: NonZeroU32, height: NonZeroU32, initial_rgb: &[u8]) -> Self {
        Self::new_with_timeout(width, height, DEFAULT_TIMEOUT, initial_rgb)
    }

    fn new_with_timeout(
        width: NonZeroU32,
        height: NonZeroU32,
        timeout: Duration,
        initial_rgb: &[u8],
    ) -> Self {
        assert!(
            !(width.get() * 4).is_multiple_of(256),
            "test width {} must have a non-256-byte-aligned RGBA8 row stride",
            width.get()
        );

        let config = HeadlessConfig::new(
            width,
            height,
            DEFAULT_FIXED_HZ,
            AdapterPolicy::SoftwareVulkan,
            timeout,
        )
        .expect("valid headless config");
        let mut app = App::new();
        configure_headless_app(&mut app, config).expect("configure headless software Vulkan app");
        assert_eq!(
            app.world().resource::<DisplayOutputTarget>().size(),
            (width.get(), height.get())
        );

        let upload_image = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            let handle =
                create_rgb_upload_image(&mut images, width, height).expect("create upload image");
            upload_rgb24_to_rgba8_image(&mut images, &handle, width, height, initial_rgb)
                .expect("upload initial synthetic RGB24 frame");
            handle
        };

        app.insert_resource(SurfaceHandle {
            image: upload_image,
            width,
            height,
        });
        app.insert_resource(SyntheticSim::new(
            width.get() as usize,
            height.get() as usize,
        ));
        app.add_systems(Startup, setup_display);
        app.add_systems(FixedUpdate, sim_fixed_tick);
        app.add_systems(Update, sync_surface_in_update);

        let driver = OffscreenDriver::finish_app(&mut app)
            .expect("finish headless app on software Vulkan adapter");
        Self { app, driver }
    }

    fn upload_rgb24(&mut self, rgb: &[u8]) {
        let surface = self.app.world().resource::<SurfaceHandle>().clone();
        let mut images = self.app.world_mut().resource_mut::<Assets<Image>>();
        upload_rgb24_to_rgba8_image(
            &mut images,
            &surface.image,
            surface.width,
            surface.height,
            rgb,
        )
        .expect("overwrite synthetic RGB24 surface");
    }

    fn clear_rgba8(&mut self, rgba: [u8; 4]) {
        let surface = self.app.world().resource::<SurfaceHandle>().clone();
        let mut images = self.app.world_mut().resource_mut::<Assets<Image>>();
        clear_rgba8_image(
            &mut images,
            &surface.image,
            surface.width,
            surface.height,
            rgba,
        )
        .expect("clear synthetic RGBA8 surface");
    }

    fn sim(&self) -> &SyntheticSim {
        self.app.world().resource::<SyntheticSim>()
    }

    fn fixed_elapsed(&self) -> Duration {
        self.app.world().resource::<Time<Fixed>>().elapsed()
    }

    fn fixed_timestep(&self) -> Duration {
        self.app.world().resource::<Time<Fixed>>().timestep()
    }

    fn prepare(&mut self) -> Result<(), HostError> {
        self.driver
            .prepare(&mut self.app, surface_ready, read_clock)
    }

    fn read_rgb24(&mut self) -> Result<Vec<u8>, HostError> {
        self.driver
            .read_rgb24(&mut self.app, surface_ready, read_clock)
    }

    fn rerender_and_read_rgb24(&mut self) -> Result<Vec<u8>, HostError> {
        self.driver
            .rerender_and_read_rgb24(&mut self.app, surface_ready, read_clock)
    }

    fn step(&mut self, held: &[KeyCode]) -> Result<(), HostError> {
        self.driver.step(&mut self.app, held)
    }
}

fn assert_software_vulkan_attestation(host: &MinimalHost) {
    let receipt = host.driver.adapter_receipt().clone();
    receipt
        .verify(AdapterPolicy::SoftwareVulkan)
        .expect("captured receipt must satisfy SoftwareVulkan");
    assert_eq!(receipt.backend, AdapterBackend::Vulkan);
    assert_eq!(receipt.device_type, AdapterDeviceType::Cpu);
    assert!(
        !receipt.name.is_empty(),
        "adapter receipt must record non-empty adapter name"
    );

    let raw_info = host
        .app
        .get_sub_app(RenderApp)
        .expect("finished app must have RenderApp")
        .world()
        .resource::<RenderAdapterInfo>();
    assert_eq!(AdapterReceipt::from_adapter_info(raw_info), receipt);

    // Independent negative controls: wrong device type, wrong backend, and Noop must fail closed.
    for wrong_device in [
        AdapterDeviceType::DiscreteGpu,
        AdapterDeviceType::IntegratedGpu,
        AdapterDeviceType::VirtualGpu,
        AdapterDeviceType::Other,
    ] {
        let mut wrong = receipt.clone();
        wrong.device_type = wrong_device;
        assert!(
            matches!(
                wrong.verify(AdapterPolicy::SoftwareVulkan),
                Err(HostError::AdapterMismatch {
                    policy: AdapterPolicy::SoftwareVulkan,
                    ..
                })
            ),
            "SoftwareVulkan must reject device type {wrong_device:?}"
        );
    }
    for wrong_backend in [
        AdapterBackend::Dx12,
        AdapterBackend::Metal,
        AdapterBackend::Gl,
        AdapterBackend::BrowserWebGpu,
        AdapterBackend::Noop,
    ] {
        let mut wrong = receipt.clone();
        wrong.backend = wrong_backend;
        assert!(
            matches!(
                wrong.verify(AdapterPolicy::SoftwareVulkan),
                Err(HostError::AdapterMismatch {
                    policy: AdapterPolicy::SoftwareVulkan,
                    ..
                })
            ),
            "SoftwareVulkan must reject backend {wrong_backend:?}"
        );
    }
    let mut noop = receipt;
    noop.backend = AdapterBackend::Noop;
    assert!(matches!(
        noop.verify(AdapterPolicy::Auto),
        Err(HostError::AdapterMismatch {
            policy: AdapterPolicy::Auto,
            ..
        })
    ));
}

#[test]
#[ignore = "requires software Vulkan (lavapipe) ICD"]
fn rgb24_roundtrip_overwrite_rerender_input_and_negative_controls() {
    let _guard = GPU_LOCK.lock().unwrap_or_else(|err| err.into_inner());

    // 10x6 -> 40 RGBA8 bytes/row (non-256-byte-aligned; wgpu pads staging rows to 256 bytes).
    let (w, h) = (10usize, 6usize);
    let frame_a = synthetic_pattern(w, h, 0);
    let mut host = MinimalHost::new(nz(w as u32), nz(h as u32), &frame_a);

    assert_software_vulkan_attestation(&host);
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    assert_eq!(host.sim().update_passes, 0);

    // 1. First render roundtrip with zero simulation advancement.
    host.prepare().expect("prepare initial display");
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    assert!(
        host.sim().update_passes >= 2,
        "two-pass settling must run at least two zero-step updates"
    );

    let passes_after_prepare = host.sim().update_passes;
    let first_rgb = host.read_rgb24().expect("read first RGB24 frame");
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    assert_eq!(host.sim().update_passes, passes_after_prepare);
    verify_rgb24_exact(&frame_a, &first_rgb, w, h).expect("first render RGB24 roundtrip");

    // Independent negative controls: single-bit mutations across R, G, and B channels
    // including the last pixel before 256-byte row padding and the last row after padding.
    for (x, y, channel) in [(0, 0, 0), (w - 1, 0, 1), (w / 2, h - 1, 2)] {
        let mut corrupted = first_rgb.clone();
        corrupted[(y * w + x) * 3 + channel] ^= 1;
        let diff = verify_rgb24_exact(&frame_a, &corrupted, w, h)
            .expect_err("1-bit channel flip must be caught");
        assert_eq!((diff.x, diff.y), (x, y));
        assert_eq!(diff.actual[channel], diff.expected[channel] ^ 1);
    }

    // 2. Upload/overwrite with 1-LSB single-channel precision on the live GPU pipeline.
    let mut frame_a_lsb = frame_a.clone();
    let corner_offset = ((h - 1) * w + (w - 1)) * 3 + 1;
    frame_a_lsb[corner_offset] ^= 1;
    host.upload_rgb24(&frame_a_lsb);
    host.driver.mark_dirty();
    let lsb_rgb = host.read_rgb24().expect("read 1-LSB overwritten frame");
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    verify_rgb24_exact(&frame_a_lsb, &lsb_rgb, w, h)
        .expect("GPU roundtrip must preserve 1-LSB single-channel overwrite");
    let corner_diff = verify_rgb24_exact(&frame_a, &lsb_rgb, w, h)
        .expect_err("unmutated reference must reject live 1-LSB overwrite");
    assert_eq!((corner_diff.x, corner_diff.y), (w - 1, h - 1));
    assert_eq!(corner_diff.actual[1], corner_diff.expected[1] ^ 1);

    // 3. Overwrite while settled -> stale-frame negative control -> forced rerender.
    let frame_b = synthetic_pattern(w, h, 77);
    assert_ne!(frame_b, frame_a_lsb);
    host.upload_rgb24(&frame_b);

    // Negative control: without mark_dirty() or rerender_and_read_rgb24(), settled read_rgb24()
    // returns the previously rendered GPU target (stale frame), not the unrendered overwrite.
    let stale_rgb = host
        .read_rgb24()
        .expect("settled read_rgb24 reads prior target");
    assert_eq!(host.sim().ticks, 0);
    verify_rgb24_exact(&frame_a_lsb, &stale_rgb, w, h)
        .expect("settled read_rgb24 must still hold prior GPU frame");
    assert!(
        verify_rgb24_exact(&frame_b, &stale_rgb, w, h).is_err(),
        "stale frame must not match unrendered overwrite"
    );

    // Forced rerender executes a real zero-step render pass and picks up the overwritten texture.
    let passes_before_rerender = host.sim().update_passes;
    let rerendered_b = host
        .rerender_and_read_rgb24()
        .expect("forced rerender after overwrite");
    assert!(
        host.sim().update_passes > passes_before_rerender,
        "forced rerender must execute a fresh update pass"
    );
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    verify_rgb24_exact(&frame_b, &rerendered_b, w, h)
        .expect("forced rerender must return overwritten RGB24 pixels");

    // Forced rerender on an unchanged settled frame runs another real pass and stays bit-identical.
    let passes_before_idem = host.sim().update_passes;
    let uploads_before_idem = host.sim().uploads;
    let idem_b = host
        .rerender_and_read_rgb24()
        .expect("idempotent forced rerender");
    assert!(host.sim().update_passes > passes_before_idem);
    assert_eq!(host.sim().uploads, uploads_before_idem);
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    verify_rgb24_exact(&frame_b, &idem_b, w, h)
        .expect("idempotent forced rerender must match bit-for-bit");

    // Explicit surface clear overwrites all pixels cleanly after mark_dirty().
    host.clear_rgba8([23, 149, 211, 255]);
    host.driver.mark_dirty();
    let cleared_rgb = host.read_rgb24().expect("read cleared RGB24 surface");
    assert_eq!(host.sim().ticks, 0);
    let expected_clear = [23u8, 149, 211].repeat(w * h);
    verify_rgb24_exact(&expected_clear, &cleared_rgb, w, h)
        .expect("cleared surface RGB24 roundtrip");

    // 4. First input affects the first actual fixed tick even after zero-step renders.
    assert_eq!(host.sim().ticks, 0);
    assert!(host.sim().observations.is_empty());
    let fixed_step = host.fixed_timestep();
    assert_eq!(fixed_step, Time::<Fixed>::from_hz(60.0).timestep());

    let tick1_keys = BTreeSet::from([KeyCode::ArrowRight, KeyCode::Enter]);
    host.step(&[KeyCode::ArrowRight, KeyCode::Enter])
        .expect("step tick 1");
    assert_eq!(host.sim().ticks, 1);
    assert_eq!(host.fixed_elapsed(), fixed_step);
    assert_eq!(host.driver.held_keys(), &tick1_keys);
    assert_eq!(host.sim().observations.len(), 1);
    let obs1 = &host.sim().observations[0];
    assert_eq!(obs1.tick, 1);
    assert_eq!(obs1.pressed, tick1_keys);
    assert_eq!(obs1.just_pressed, tick1_keys);
    assert!(obs1.just_released.is_empty());
    assert_eq!(obs1.messages.len(), 2);
    assert!(
        obs1.messages
            .contains(&(KeyCode::ArrowRight, ButtonState::Pressed))
    );
    assert!(
        obs1.messages
            .contains(&(KeyCode::Enter, ButtonState::Pressed))
    );
    assert_eq!(host.sim().fixed_messages, host.sim().update_messages);

    let tick1_rgb = host.read_rgb24().expect("read tick 1 RGB24");
    assert_eq!(host.sim().ticks, 1);
    assert_eq!(host.fixed_elapsed(), fixed_step);
    let expected_tick1 = pattern_for_tick(w, h, 1, &tick1_keys);
    let neutral_tick1 = pattern_for_tick(w, h, 1, &BTreeSet::new());
    verify_rgb24_exact(&expected_tick1, &tick1_rgb, w, h)
        .expect("tick 1 rendered frame must reflect first input");
    assert!(
        verify_rgb24_exact(&neutral_tick1, &tick1_rgb, w, h).is_err(),
        "first input must produce distinct tick 1 output from neutral input"
    );

    // Tick 2 holds ArrowRight and releases Enter.
    let tick2_keys = BTreeSet::from([KeyCode::ArrowRight]);
    host.step(&[KeyCode::ArrowRight]).expect("step tick 2");
    assert_eq!(host.sim().ticks, 2);
    assert_eq!(host.fixed_elapsed(), fixed_step * 2);
    assert_eq!(host.driver.held_keys(), &tick2_keys);
    let obs2 = &host.sim().observations[1];
    assert_eq!(obs2.tick, 2);
    assert_eq!(obs2.pressed, tick2_keys);
    assert!(obs2.just_pressed.is_empty());
    assert_eq!(obs2.just_released, BTreeSet::from([KeyCode::Enter]));
    assert_eq!(obs2.messages, [(KeyCode::Enter, ButtonState::Released)]);
    assert_eq!(host.sim().fixed_messages, host.sim().update_messages);

    let tick2_rgb = host.read_rgb24().expect("read tick 2 RGB24");
    assert_eq!(host.sim().ticks, 2);
    assert_eq!(host.fixed_elapsed(), fixed_step * 2);
    let expected_tick2 = pattern_for_tick(w, h, 2, &tick2_keys);
    verify_rgb24_exact(&expected_tick2, &tick2_rgb, w, h)
        .expect("tick 2 rendered frame must reflect held/released transition");

    // 5. Negative control: simulation clock drift during zero-step rerender fails closed.
    host.app
        .world_mut()
        .resource_mut::<SyntheticSim>()
        .corrupt_clock_in_update = true;
    let drift_err = host
        .rerender_and_read_rgb24()
        .expect_err("clock mutation during rerender must fail closed");
    assert!(
        matches!(drift_err, HostError::RenderAdvancedClock { .. }),
        "expected RenderAdvancedClock, got {drift_err:?}"
    );
    assert_eq!(host.driver.poison_reason(), None);
}

#[test]
#[ignore = "requires software Vulkan (lavapipe) ICD"]
fn first_input_before_prepare_affects_first_fixed_tick() {
    let _guard = GPU_LOCK.lock().unwrap_or_else(|err| err.into_inner());

    // 7x5 -> 28 RGBA8 bytes/row (odd non-256-byte-aligned dimensions; padded to 256 bytes/row).
    let (w, h) = (7usize, 5usize);
    let initial = synthetic_pattern(w, h, 19);
    let mut host = MinimalHost::new(nz(w as u32), nz(h as u32), &initial);

    assert_software_vulkan_attestation(&host);
    assert_eq!(host.sim().ticks, 0);
    assert_eq!(host.fixed_elapsed(), Duration::ZERO);
    assert_eq!(host.sim().update_passes, 0);

    // Step immediately after finish_app with no prior prepare() or readback.
    let expected_keys = BTreeSet::from([KeyCode::Space]);
    host.step(&[KeyCode::Space]).expect("immediate first step");

    let fixed_step = host.fixed_timestep();
    assert_eq!(host.sim().ticks, 1);
    assert_eq!(host.fixed_elapsed(), fixed_step);
    assert_eq!(host.driver.held_keys(), &expected_keys);
    assert_eq!(host.sim().observations.len(), 1);
    let obs = &host.sim().observations[0];
    assert_eq!(obs.tick, 1);
    assert_eq!(obs.pressed, expected_keys);
    assert_eq!(obs.just_pressed, expected_keys);
    assert!(obs.just_released.is_empty());
    assert_eq!(obs.messages, [(KeyCode::Space, ButtonState::Pressed)]);
    assert_eq!(host.sim().fixed_messages, host.sim().update_messages);

    // Settling and reading back after the first step must not advance past tick 1.
    let rgb = host
        .read_rgb24()
        .expect("read 7x5 RGB24 frame after immediate first step");
    assert_eq!(host.sim().ticks, 1);
    assert_eq!(host.fixed_elapsed(), fixed_step);

    let expected_tick1 = pattern_for_tick(w, h, 1, &expected_keys);
    let neutral_tick1 = pattern_for_tick(w, h, 1, &BTreeSet::new());
    verify_rgb24_exact(&expected_tick1, &rgb, w, h)
        .expect("7x5 first-tick RGB24 must match Space input frame");
    assert!(
        verify_rgb24_exact(&neutral_tick1, &rgb, w, h).is_err(),
        "7x5 first-tick RGB24 must differ from neutral tick 1"
    );
    assert!(
        verify_rgb24_exact(&initial, &rgb, w, h).is_err(),
        "7x5 first-tick RGB24 must differ from initial pre-tick frame"
    );
}

#[test]
#[ignore = "requires software Vulkan (lavapipe) ICD"]
fn gpu_negative_controls_fail_closed() {
    let _guard = GPU_LOCK.lock().unwrap_or_else(|err| err.into_inner());

    let (w, h) = (10usize, 6usize);
    let initial = synthetic_pattern(w, h, 31);
    let mut host =
        MinimalHost::new_with_timeout(nz(w as u32), nz(h as u32), Duration::from_secs(2), &initial);
    host.prepare().expect("initial software Vulkan settle");

    // 1. Direct app.update() after step() must not advance another fixed tick.
    host.step(&[KeyCode::Space]).expect("step tick 1");
    let fixed_step = host.fixed_timestep();
    assert_eq!(host.sim().ticks, 1);
    assert_eq!(host.fixed_elapsed(), fixed_step);
    host.app.update();
    assert_eq!(
        host.sim().ticks,
        1,
        "step() must restore FixedTimesteps(0) after updating"
    );
    assert_eq!(host.fixed_elapsed(), fixed_step);

    // 2. Settled driver must fail closed when readiness gate changes to Err or Ok(false).
    host.prepare().expect("settle after tick 1");
    let gate_err = host
        .driver
        .read_rgb24(
            &mut host.app,
            |_| Err("readiness gate tripped".to_owned()),
            read_clock,
        )
        .expect_err("settled read_rgb24 must not bypass failing gate");
    assert!(matches!(gate_err, HostError::ReadinessGate(_)));

    host.prepare().expect("re-settle after gate error");
    let timeout_err = host
        .driver
        .read_rgb24(&mut host.app, |_| Ok(false), read_clock)
        .expect_err("settled read_rgb24 must not return stale pass when gate turns false");
    assert!(matches!(timeout_err, HostError::PrepareTimeout { .. }));

    // 3. Removing COPY_SRC from the live output texture must return InvalidOutputTexture
    // instead of panicking in wgpu or poisoning the driver.
    let output_handle = host
        .app
        .world()
        .resource::<DisplayOutputTarget>()
        .image()
        .clone();
    host.app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .get_mut(&output_handle)
        .expect("output image asset")
        .texture_descriptor
        .usage
        .remove(TextureUsages::COPY_SRC);
    host.driver.mark_dirty();
    let tex_err = host
        .read_rgb24()
        .expect_err("missing COPY_SRC must fail with InvalidOutputTexture");
    assert!(matches!(tex_err, HostError::InvalidOutputTexture { .. }));
    assert_eq!(host.driver.poison_reason(), None);

    // 4. Removing Messages<KeyboardInput> fails closed without mutating held keys or ticks.
    host.app
        .world_mut()
        .remove_resource::<Messages<KeyboardInput>>();
    let step_err = host
        .step(&[KeyCode::Enter])
        .expect_err("missing keyboard messages must fail closed");
    assert_eq!(
        step_err,
        HostError::MissingResource("Messages<KeyboardInput>")
    );
    assert_eq!(host.driver.held_keys(), &BTreeSet::from([KeyCode::Space]));
    assert_eq!(host.sim().ticks, 1);
}
