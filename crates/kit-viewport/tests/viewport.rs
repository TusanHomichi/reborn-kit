//! Public contract and property invariants for `kit-viewport`.

use kit_viewport::{AxisClamp, PixelRect, Scaling, Size, fit_rect, fit_scale, window_pixels};
use proptest::prelude::*;

#[test]
fn pixel_aspect_scales_only_width_preserving_exact_f32_product() {
    let base = Size::new(320.0, 224.0);
    assert_eq!(base.with_pixel_aspect_x(1.0), base);

    let narrow = base.with_pixel_aspect_x(14.0 / 15.0);
    assert_eq!(
        narrow.width.to_bits(),
        (320.0_f32 * (14.0 / 15.0)).to_bits()
    );
    assert_eq!(narrow.height, 224.0);

    let wide = Size::new(256.0, 224.0).with_pixel_aspect_x(8.0 / 7.0);
    assert_eq!(wide.width.to_bits(), (256.0_f32 * (8.0 / 7.0)).to_bits());
    assert_eq!(wide.height, 224.0);
}

#[test]
fn fit_scale_handles_continuous_integer_small_and_degenerate_windows() {
    let base = Size::new(320.0, 224.0);

    // Exact integer boundary: 959x672 floors to 2x, 960x672 hits 3x.
    assert_eq!(
        fit_scale(Size::new(959.0, 672.0), base, Scaling::Integer),
        2.0
    );
    assert_eq!(
        fit_scale(Size::new(960.0, 672.0), base, Scaling::Integer),
        3.0
    );

    // Small windows scale below 1.0 in Fit down to caller's min_scale, but stay >= 1.0 in Integer.
    assert_eq!(
        fit_scale(
            Size::new(160.0, 112.0),
            base,
            Scaling::Fit { min_scale: 0.01 }
        ),
        0.5
    );
    assert_eq!(
        fit_scale(Size::new(160.0, 112.0), base, Scaling::Integer),
        1.0
    );

    // Different caller lower bounds on tiny windows.
    assert_eq!(
        fit_scale(Size::new(1.0, 1.0), base, Scaling::Fit { min_scale: 0.01 }),
        0.01
    );
    assert_eq!(
        fit_scale(
            Size::new(10.0, 10.0),
            Size::new(256.0, 224.0),
            Scaling::Fit { min_scale: 0.25 }
        ),
        0.25
    );

    // Zero or negative window and reference sizes floor at 1.0 without dividing by zero.
    for win in [
        Size::new(0.0, 0.0),
        Size::new(-10.0, 0.0),
        Size::new(0.5, 0.5),
    ] {
        let s_fit = fit_scale(win, base, Scaling::Fit { min_scale: 0.01 });
        assert_eq!(s_fit, 0.01);
        let s_int = fit_scale(win, base, Scaling::Integer);
        assert_eq!(s_int, 1.0);
    }
    assert_eq!(
        fit_scale(
            Size::new(100.0, 50.0),
            Size::new(0.0, -5.0),
            Scaling::Fit { min_scale: 0.01 }
        ),
        50.0
    );
}

#[test]
fn fit_scale_preserves_crt_display_aspect_for_narrow_and_wide_pixels() {
    // Narrow pixels (14/15 on 320x224 -> exact 4:3 DAR).
    let narrow_ref = Size::new(320.0, 224.0).with_pixel_aspect_x(14.0 / 15.0);
    let scale = fit_scale(
        Size::new(1280.0, 800.0),
        narrow_ref,
        Scaling::Fit { min_scale: 0.01 },
    );
    let rendered_w = 320.0 * (scale * (14.0 / 15.0));
    let rendered_h = 224.0 * scale;
    assert!(((rendered_w / rendered_h) - (4.0 / 3.0)).abs() < 1e-4);

    // Wide pixels (8/7 on 256x224 -> 64:49 DAR).
    let wide_ref = Size::new(256.0, 224.0).with_pixel_aspect_x(8.0 / 7.0);
    let int_scale = fit_scale(Size::new(1280.0, 800.0), wide_ref, Scaling::Integer);
    assert_eq!(int_scale, 3.0);
}

#[test]
fn axis_clamp_centers_small_and_exact_maps_and_clamps_large_maps() {
    let large = AxisClamp {
        view_span: 398.0,
        map_span: 1024.0,
    };
    assert_eq!(large.clamp(0.0), 199.0);
    assert_eq!(large.clamp(160.0), 199.0);
    assert_eq!(large.clamp(199.0), 199.0);
    assert_eq!(large.clamp(512.0), 512.0);
    assert_eq!(large.clamp(825.0), 825.0);
    assert_eq!(large.clamp(900.0), 825.0);
    assert_eq!(large.clamp(1024.0), 825.0);

    // Narrow map centers at map_span * 0.5 regardless of target.
    let narrow = AxisClamp {
        view_span: 398.0,
        map_span: 360.0,
    };
    assert_eq!(narrow.clamp(-100.0), 180.0);
    assert_eq!(narrow.clamp(50.0), 180.0);
    assert_eq!(narrow.clamp(999.0), 180.0);

    // Exact-fit map centers at map_span * 0.5.
    let exact = AxisClamp {
        view_span: 398.0,
        map_span: 398.0,
    };
    assert_eq!(exact.clamp(0.0), 199.0);
    assert_eq!(exact.clamp(398.0), 199.0);
}

#[test]
fn fit_rect_centers_integer_and_falls_back_when_window_is_smaller_than_1x() {
    let reference = Size::new(320.0, 224.0);
    assert_eq!(fit_rect((0, 480), reference, Scaling::Integer, 0.01), None);
    assert_eq!(
        fit_rect((640, 0), Size::new(0.0, 224.0), Scaling::Integer, 0.01),
        None
    );

    // 1000x800 fits 3x (960x672) centered.
    assert_eq!(
        fit_rect((1000, 800), reference, Scaling::Integer, 0.01),
        Some(PixelRect {
            x: 20,
            y: 64,
            width: 960,
            height: 672,
        })
    );

    // 160x200 is smaller than 320x224 -> falls back to continuous fit (160x112 centered),
    // preserving aspect ratio even when fallback_min_scale or Fit::min_scale exceeds max_fit.
    let expected_small = Some(PixelRect {
        x: 0,
        y: 44,
        width: 160,
        height: 112,
    });
    assert_eq!(
        fit_rect((160, 200), reference, Scaling::Integer, 0.01),
        expected_small
    );
    assert_eq!(
        fit_rect((160, 200), reference, Scaling::Integer, 1.0),
        expected_small
    );
    assert_eq!(
        fit_rect((160, 200), reference, Scaling::Fit { min_scale: 1.0 }, 0.01),
        expected_small
    );

    assert_eq!(window_pixels((320, 224), 0, 1, 8), (320, 224));
    assert_eq!(window_pixels((320, 224), 3, 1, 8), (960, 672));
    assert_eq!(window_pixels((320, 224), 99, 1, 8), (2560, 1792));
    assert_eq!(window_pixels((256, 240), 4, 6, 1), (1024, 960));
}

proptest! {
    #[test]
    fn fit_scale_obeys_bounds_monotonicity_and_integrality(
        win_w in 0.0f32..8192.0,
        win_h in 0.0f32..8192.0,
        dw in 0.0f32..1024.0,
        dh in 0.0f32..1024.0,
        ref_w in 1.0f32..1024.0,
        ref_h in 1.0f32..1024.0,
        min_scale in 0.001f32..2.0,
    ) {
        let win = Size::new(win_w, win_h);
        let bigger = Size::new(win_w + dw, win_h + dh);
        let reference = Size::new(ref_w, ref_h);

        let fit = fit_scale(win, reference, Scaling::Fit { min_scale });
        let fit_big = fit_scale(bigger, reference, Scaling::Fit { min_scale });
        prop_assert!(fit.is_finite());
        prop_assert!(fit >= min_scale);
        prop_assert!(fit_big >= fit);

        let int = fit_scale(win, reference, Scaling::Integer);
        let int_big = fit_scale(bigger, reference, Scaling::Integer);
        prop_assert!(int.is_finite());
        prop_assert!(int >= 1.0);
        prop_assert_eq!(int.fract(), 0.0);
        prop_assert!(int_big >= int);
    }

    #[test]
    fn axis_clamp_stays_in_bounds_and_is_idempotent(
        center in -4096.0f32..8192.0,
        view_span in 1.0f32..2048.0,
        map_span in 1.0f32..4096.0,
    ) {
        let clamp = AxisClamp { view_span, map_span };
        let clamped = clamp.clamp(center);
        prop_assert!(clamped.is_finite());
        prop_assert_eq!(clamp.clamp(clamped).to_bits(), clamped.to_bits());
        if map_span <= view_span {
            prop_assert_eq!(clamped.to_bits(), (map_span * 0.5).to_bits());
        } else {
            let half = view_span * 0.5;
            prop_assert!(clamped >= half);
            prop_assert!(clamped <= map_span - half);
        }
    }
}
