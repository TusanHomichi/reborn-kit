use std::collections::VecDeque;

use bevy::ecs::message::Messages;
use bevy::input::InputPlugin;
use bevy::input::keyboard::KeyboardInput;
use bevy::time::TimePlugin;

use super::*;

fn nz(v: u32) -> NonZeroU32 {
    NonZeroU32::new(v).expect("non-zero test dimension")
}

#[test]
fn copy_rgb_rejects_bad_dimensions_pitch_and_lengths() {
    for (len, width, height, pitch) in [
        (7, 1, 2, 4),
        (9, 1, 2, 4),
        (8, 2, 2, 4),
        (0, 0, 1, 0),
        (0, 1, 0, 4),
        (8, 1, 2, usize::MAX),
        (0, usize::MAX, 1, 4),
    ] {
        assert!(
            matches!(
                copy_rgb(&vec![0; len], width, height, pitch),
                Err(HostError::InvalidReadbackBuffer { .. })
            ),
            "expected rejection for len={len} {width}x{height} pitch={pitch}"
        );
    }
}

#[test]
fn copy_rgb_strips_alpha_and_alignment_without_swapping_channels_or_rows() {
    let bytes = [
        1, 2, 3, 200, 4, 5, 6, 0, 9, 9, 9, 9, 7, 8, 9, 255, 10, 11, 12, 22, 9, 9, 9, 9,
    ];
    assert_eq!(
        copy_rgb(&bytes, 2, 2, 12).expect("valid RGBA8 readback"),
        [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
    );
}

#[test]
fn staging_layout_aligns_to_256_bytes_and_rejects_overflow() {
    let snes = checked_staging_layout(nz(256), nz(224)).expect("256x224");
    assert_eq!(snes.pitch, 1024);
    assert_eq!(snes.pitch_u32, 1024);
    assert_eq!(snes.buffer_size, 1024 * 224);

    let genesis = checked_staging_layout(nz(320), nz(224)).expect("320x224");
    assert_eq!(genesis.pitch, 1280);
    assert_eq!(genesis.pitch_u32, 1280);
    assert_eq!(genesis.buffer_size, 1280 * 224);

    // 1px wide -> 4 bytes -> aligned up to 256 bytes.
    let narrow = checked_staging_layout(nz(1), nz(3)).expect("1x3");
    assert_eq!(narrow.pitch, 256);
    assert_eq!(narrow.buffer_size, 768);

    assert!(checked_staging_layout(nz(u32::MAX), nz(1)).is_err());
}

#[test]
fn oversized_targets_fail_before_bevy_computes_their_pixel_count() {
    // Bevy computes the target pixel count in u32 even on a 64-bit host.
    assert!(matches!(
        checked_staging_layout(nz(65_536), nz(65_536)),
        Err(HostError::InvalidConfig(_))
    ));
    let edge = wgpu_types::Limits::default().max_texture_dimension_2d;
    assert!(checked_staging_layout(nz(edge), nz(edge)).is_ok());
    assert!(checked_staging_layout(nz(edge + 1), nz(1)).is_err());

    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    assert!(DisplayOutputTarget::insert_into(&mut world, nz(1), nz(edge + 1)).is_err());
    assert!(!world.contains_resource::<DisplayOutputTarget>());
    let mut images = world.resource_mut::<Assets<Image>>();
    assert!(crate::create_rgb_upload_image(&mut images, nz(edge + 1), nz(1)).is_err());
    assert!(images.is_empty());
}

#[test]
fn output_texture_descriptor_validation_rejects_missing_copy_src_msaa_wrong_dim_and_format() {
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let target = DisplayOutputTarget::insert_into(&mut world, nz(320), nz(224)).unwrap();
    let valid_desc = world
        .resource::<Assets<Image>>()
        .get(target.image())
        .expect("allocated target")
        .texture_descriptor
        .clone();

    // Positive control: DisplayOutputTarget::insert_into satisfies every check.
    validate_output_texture_descriptor(&valid_desc, nz(320), nz(224))
        .expect("valid display target descriptor");

    // Negative controls: every single required descriptor invariant is enforced.
    type Mutation = fn(&mut TextureDescriptor<'static>);
    let mutations: [(&str, Mutation); 7] = [
        ("missing COPY_SRC", |d| {
            d.usage.remove(TextureUsages::COPY_SRC)
        }),
        ("wrong format", |d| d.format = TextureFormat::Bgra8UnormSrgb),
        ("non-2D dimension", |d| d.dimension = TextureDimension::D3),
        ("MSAA sample_count", |d| d.sample_count = 4),
        ("wrong width", |d| d.size.width = 256),
        ("wrong height", |d| d.size.height = 240),
        ("multi-layer depth", |d| d.size.depth_or_array_layers = 2),
    ];
    for (label, mutate) in mutations {
        let mut mutated = valid_desc.clone();
        mutate(&mut mutated);
        assert!(
            matches!(
                validate_output_texture_descriptor(&mutated, nz(320), nz(224)),
                Err(HostError::InvalidOutputTexture { .. })
            ),
            "expected InvalidOutputTexture for {label}"
        );
    }
}

#[test]
fn driver_state_requires_two_consecutive_matching_ready_passes_and_runs_at_least_once() {
    let mut state = DriverState::<usize>::default();
    // Simulates boot -> new UI pipeline appearing on pass 3 -> stable on passes 4 & 5.
    let mut probes = VecDeque::from([Ok(None), Ok(Some(4)), Ok(Some(5)), Ok(Some(5))]);
    let mut calls = 0usize;

    state
        .settle(Duration::from_secs(1), None, || {
            calls += 1;
            probes.pop_front().expect("probe")
        })
        .expect("two-pass settle");

    assert_eq!(
        calls, 4,
        "must not settle on single-pass Some(4) or first Some(5)"
    );
    assert!(state.is_settled());
    assert_eq!(state.last_ready, Some(5));

    // Stepping invalidates settled state so subsequent UI changes must re-settle.
    state.mark_unsettled();
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);

    // Even a tight 1ns timeout must attempt at least one pass before reporting PrepareTimeout.
    let mut tight_calls = 0usize;
    let tight_err = state
        .settle(Duration::from_nanos(1), None, || {
            tight_calls += 1;
            Ok(Some(1))
        })
        .unwrap_err();
    assert!(matches!(tight_err, HostError::PrepareTimeout { .. }));
    assert_eq!(tight_calls, 1);

    // Matching on the very first pass succeeds even under a 1ns timeout.
    let mut immediate_calls = 0usize;
    state
        .settle(Duration::from_nanos(1), Some(5), || {
            immediate_calls += 1;
            Ok(Some(5))
        })
        .expect("single matching pass under tight timeout");
    assert_eq!(immediate_calls, 1);
    assert!(state.is_settled());

    // Negative control: never-settling probes hit PrepareTimeout and remain unsettled.
    state.mark_unsettled();
    let mut changing = 1usize;
    let timeout_err = state
        .settle(Duration::from_millis(5), None, || {
            changing += 1;
            std::thread::sleep(Duration::from_millis(2));
            Ok(Some(changing))
        })
        .unwrap_err();
    assert!(matches!(timeout_err, HostError::PrepareTimeout { .. }));
    assert!(!state.is_settled());
}

#[test]
fn check_settled_fails_closed_on_changed_gate_or_pipeline_signature() {
    let mut state = DriverState {
        last_ready: Some(vec![1u64, 2]),
        poisoned: None,
    };

    // Unchanged ready signature stays settled without requiring re-settle.
    assert_eq!(state.check_settled(|| Ok(Some(vec![1, 2]))), Ok(true));
    assert!(state.is_settled());

    // Gate error while settled must fail closed and mark unsettled.
    let gate_err = state
        .check_settled(|| Err(HostError::ReadinessGate("shader failed".into())))
        .unwrap_err();
    assert!(matches!(gate_err, HostError::ReadinessGate(_)));
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);

    // Gate flipping to not-ready (Ok(None)) while settled must mark unsettled and trigger re-settle.
    state.last_ready = Some(vec![1, 2]);
    assert_eq!(state.check_settled(|| Ok(None)), Ok(false));
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);

    // Same pipeline count with a different compiled ID (in-place shader reload) must trigger re-settle.
    state.last_ready = Some(vec![1, 2]);
    assert_eq!(state.check_settled(|| Ok(Some(vec![1, 3]))), Ok(false));
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);
}

#[test]
fn force_rerender_handles_steady_dynamic_in_place_reload_error_and_timeout_budget() {
    let mut state = DriverState {
        last_ready: Some(vec![10u64, 20]),
        poisoned: None,
    };

    // Steady case: forces exactly 1 fresh update pass when signature stays identical.
    let mut steady_calls = 0usize;
    state
        .force_rerender(Duration::from_secs(1), || {
            steady_calls += 1;
            Ok(Some(vec![10, 20]))
        })
        .expect("steady rerender");
    assert_eq!(
        steady_calls, 1,
        "rerender must execute a real pass, never 0"
    );
    assert!(state.is_settled());

    // Dynamic pipeline case: new pipeline added (len 2 -> 3) requires two matching passes.
    let mut dynamic_probes =
        VecDeque::from([Ok(Some(vec![10, 20, 30])), Ok(Some(vec![10, 20, 30]))]);
    let mut dynamic_calls = 0usize;
    state
        .force_rerender(Duration::from_secs(1), || {
            dynamic_calls += 1;
            dynamic_probes.pop_front().expect("probe")
        })
        .expect("dynamic rerender settle");
    assert_eq!(dynamic_calls, 2);
    assert_eq!(state.last_ready, Some(vec![10, 20, 30]));

    // In-place shader reload: identical length (3) with one replaced pipeline ID (20 -> 40)
    // must NOT take the 1-pass shortcut and must run 2 passes to settle.
    let mut reload_probes =
        VecDeque::from([Ok(Some(vec![10, 40, 30])), Ok(Some(vec![10, 40, 30]))]);
    let mut reload_calls = 0usize;
    state
        .force_rerender(Duration::from_secs(1), || {
            reload_calls += 1;
            reload_probes.pop_front().expect("probe")
        })
        .expect("in-place reload rerender settle");
    assert_eq!(reload_calls, 2);
    assert_eq!(state.last_ready, Some(vec![10, 40, 30]));

    // Error on pass 1 clears the cached signature.
    let err = state
        .force_rerender(Duration::from_secs(1), || {
            Err(HostError::RenderAdvancedClock {
                detail: "10 -> 11".into(),
            })
        })
        .unwrap_err();
    assert!(matches!(err, HostError::RenderAdvancedClock { .. }));
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);

    // A slow first pass exceeding timeout must not receive a second full timeout budget.
    let mut calls = 0usize;
    let timeout_err = state
        .force_rerender(Duration::from_millis(5), || {
            calls += 1;
            std::thread::sleep(Duration::from_millis(10));
            Ok(Some(vec![calls as u64]))
        })
        .unwrap_err();
    assert!(matches!(timeout_err, HostError::PrepareTimeout { .. }));
    assert_eq!(calls, 1);
}

#[test]
fn poisoned_driver_refuses_step_check_settled_settle_and_rerender() {
    let mut state = DriverState {
        last_ready: Some(3usize),
        poisoned: None,
    };
    state.poison("device poll timed out");

    assert_eq!(state.poison_reason(), Some("device poll timed out"));
    assert!(!state.is_settled());

    let mut called = false;
    let check_err = state
        .check_settled(|| {
            called = true;
            Ok(Some(3))
        })
        .unwrap_err();
    assert!(matches!(check_err, HostError::DriverPoisoned { .. }));
    assert!(!called);

    let settle_err = state
        .settle(Duration::from_secs(1), None, || {
            called = true;
            Ok(Some(3))
        })
        .unwrap_err();
    assert!(matches!(settle_err, HostError::DriverPoisoned { .. }));
    assert!(
        !called,
        "poisoned driver must fail closed before running updates"
    );

    let rerender_err = state
        .force_rerender(Duration::from_secs(1), || {
            called = true;
            Ok(Some(3))
        })
        .unwrap_err();
    assert!(matches!(rerender_err, HostError::DriverPoisoned { .. }));
    assert!(!called);

    // Poisoned step must refuse before mutating KeyboardEdgeFeeder or advancing App.
    let mut app = App::new();
    app.add_plugins((TimePlugin, InputPlugin))
        .insert_resource(Time::<Fixed>::from_hz(60.0))
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    let mut feeder = KeyboardEdgeFeeder::new();

    let step_err = state
        .step(|| feeder.step(&mut app, &[KeyCode::Enter]))
        .unwrap_err();
    assert!(matches!(step_err, HostError::DriverPoisoned { .. }));
    assert!(feeder.held().is_empty());
    assert_eq!(
        app.world().resource::<Time<Fixed>>().elapsed(),
        Duration::ZERO
    );
}

#[test]
fn driver_state_step_propagates_input_errors_and_invalidates_settled_only_on_success() {
    let mut app = App::new();
    app.add_plugins((TimePlugin, InputPlugin))
        .insert_resource(Time::<Fixed>::from_hz(60.0))
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    let mut feeder = KeyboardEdgeFeeder::new();
    let mut state = DriverState {
        last_ready: Some(5usize),
        poisoned: None,
    };

    // Missing keyboard messages fails closed without unsettling or advancing time.
    app.world_mut().remove_resource::<Messages<KeyboardInput>>();
    assert_eq!(
        state.step(|| feeder.step(&mut app, &[KeyCode::Enter])),
        Err(HostError::MissingResource("Messages<KeyboardInput>"))
    );
    assert!(state.is_settled());
    assert_eq!(state.last_ready, Some(5));
    assert!(feeder.held().is_empty());

    // Restoring keyboard messages lets step succeed, unsettle state, and restore FixedTimesteps(0).
    app.init_resource::<Messages<KeyboardInput>>();
    state
        .step(|| feeder.step(&mut app, &[KeyCode::Enter]))
        .expect("healthy step");
    assert!(!state.is_settled());
    assert_eq!(state.last_ready, None);
    assert_eq!(feeder.held(), &BTreeSet::from([KeyCode::Enter]));
    assert!(matches!(
        *app.world().resource::<TimeUpdateStrategy>(),
        TimeUpdateStrategy::FixedTimesteps(0)
    ));
}

#[test]
fn finish_app_returns_explicit_errors_when_resources_size_or_render_app_invalid() {
    let mut empty = App::new();
    assert!(matches!(
        OffscreenDriver::finish_app(&mut empty),
        Err(HostError::MissingResource("HeadlessConfig"))
    ));

    let mut no_target = App::new();
    no_target.insert_resource(HeadlessConfig::software_vulkan(nz(256), nz(224)));
    assert!(matches!(
        OffscreenDriver::finish_app(&mut no_target),
        Err(HostError::MissingResource("DisplayOutputTarget"))
    ));

    // Mismatched DisplayOutputTarget vs HeadlessConfig dimensions must fail closed.
    let mut mismatched = App::new();
    mismatched.insert_resource(HeadlessConfig::software_vulkan(nz(320), nz(224)));
    mismatched.init_resource::<Assets<Image>>();
    DisplayOutputTarget::insert_into(mismatched.world_mut(), nz(256), nz(224))
        .expect("insert mismatched target");
    assert!(matches!(
        OffscreenDriver::finish_app(&mut mismatched),
        Err(HostError::InvalidConfig(_))
    ));

    let mut no_render = App::new();
    no_render.insert_resource(HeadlessConfig::software_vulkan(nz(256), nz(224)));
    no_render.init_resource::<Assets<Image>>();
    DisplayOutputTarget::insert_into(no_render.world_mut(), nz(256), nz(224))
        .expect("insert matching target");
    assert!(matches!(
        OffscreenDriver::finish_app(&mut no_render),
        Err(HostError::MissingRenderApp)
    ));
}
