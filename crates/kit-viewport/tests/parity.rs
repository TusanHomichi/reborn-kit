//! Host geometry stays in the callers. Check the arithmetic they share
//! against an independent calculation over synthetic pixel grids.

use kit_viewport::{AxisClamp, Scaling, Size, fit_scale};
use proptest::prelude::*;

// Round to the reference precision after sizing a logical pixel and after
// sizing the image. Moving either rounding point can change the integer fit.
fn expected_width(width: u16, numerator: u16, denominator: u16) -> f32 {
    let pixel = (f64::from(numerator) / f64::from(denominator)) as f32;
    (f64::from(width) * f64::from(pixel)) as f32
}

fn check_fit(window: Size, logical: (u16, u16), aspect: (u16, u16), minimum: f32) {
    let (width, height) = logical;
    let (num, den) = aspect;
    let reference = Size::new(f32::from(width), f32::from(height))
        .with_pixel_aspect_x(f32::from(num) / f32::from(den));
    let display = expected_width(width, num, den);
    assert_eq!(reference.width.to_bits(), display.to_bits());
    let by_width = f64::from(window.width.max(1.0)) / f64::from(display.max(1.0));
    let by_height = f64::from(window.height.max(1.0)) / f64::from(height.max(1));
    let scale = by_width.min(by_height) as f32;
    let continuous = fit_scale(window, reference, Scaling::Fit { min_scale: minimum });
    let integer = fit_scale(window, reference, Scaling::Integer);
    assert_eq!(continuous.to_bits(), scale.max(minimum).to_bits());
    assert_eq!(integer, (scale as u32).max(1) as f32);
}

#[test]
fn fit_either_side_of_a_pixel_boundary() {
    let mut distinguishes_reordering = false;
    for width in [163, 255, 319, 341] {
        for (n, d) in [(7, 8), (1, 1), (12, 11), (19, 16)] {
            let display = expected_width(width, n, d);
            for multiple in 1..=8 {
                let edge = display * multiple as f32;
                for extent in [edge.next_down(), edge, edge.next_up()] {
                    let window = Size::new(extent, 8192.0);
                    check_fit(window, (width, 201), (n, d), 0.125);
                    let wrong_width = (f32::from(width) * f32::from(n)) / f32::from(d);
                    distinguishes_reordering |=
                        (extent / display).floor() != (extent / wrong_width).floor();
                }
            }
        }
    }
    assert!(distinguishes_reordering);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn scaling_matches_the_display_grid(
        w in 0u16..8192, h in 0u16..8192,
        a in 0u16..2048, b in 0u16..2048,
        n in 1u16..64, d in 1u16..64,
        lower in 1u8..=100,
    ) {
        check_fit(Size::new(f32::from(w), f32::from(h)),(a,b),(n,d),f32::from(lower)/100.0);
    }

    #[test]
    fn camera_axis_matches_half_pixel_centres(
        map in 0i32..65536, view in 1i32..8192, center in -32768i32..200000,
    ) {
        let clamped = AxisClamp { view_span: view as f32, map_span: map as f32 }.clamp(center as f32 * 0.5);
        let twice = if map <= view { map } else if center < view { view } else { center.min(2*map-view) };
        prop_assert_eq!(clamped.to_bits(), (twice as f32 * 0.5).to_bits());
    }
}
