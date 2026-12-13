//! Two differently shaped engines sharing `kit-viewport` through its public API
//! while keeping their own native dimensions, CRT ratios, widescreen policies,
//! and output representations.

use kit_viewport::{AxisClamp, Scaling, Size, fit_scale};

#[test]
fn camera_zoom_and_offscreen_frame_consumers_share_fit_and_clamp() {
    // Consumer 1: 320x224 camera-zoom engine with 14/15 CRT PAR and 0.01 fit floor.
    let zoom_base = Size::new(320.0, 224.0);
    let crt_ratio = 14.0_f32 / 15.0_f32;
    let zoom_scale = fit_scale(
        Size::new(1280.0, 800.0),
        zoom_base.with_pixel_aspect_x(crt_ratio),
        Scaling::Integer,
    );
    assert_eq!(zoom_scale, 3.0);
    assert!((zoom_scale * crt_ratio - 2.8).abs() < 1e-6);

    let wide_cam_x = AxisClamp {
        view_span: 398.0,
        map_span: 1024.0,
    }
    .clamp(900.0);
    assert_eq!(wide_cam_x, 825.0);

    // Consumer 2: 256x224 offscreen-frame engine with 8/7 CRT PAR and 0.25 fit floor.
    let offscreen_display = Size::new(256.0, 224.0).with_pixel_aspect_x(8.0 / 7.0);
    let offscreen_scale = fit_scale(
        Size::new(1280.0, 800.0),
        offscreen_display,
        Scaling::Integer,
    );
    assert_eq!(offscreen_scale, 3.0);
    let out_w = (offscreen_display.width * offscreen_scale)
        .round()
        .clamp(1.0, 1280.0) as u32;
    let out_h = (offscreen_display.height * offscreen_scale)
        .round()
        .clamp(1.0, 800.0) as u32;
    assert_eq!((out_w, out_h), (878, 672));

    let tiny_scale = fit_scale(
        Size::new(10.0, 10.0),
        offscreen_display,
        Scaling::Fit { min_scale: 0.25 },
    );
    assert_eq!(tiny_scale, 0.25);

    let room_cam = (
        AxisClamp {
            view_span: 256.0,
            map_span: 200.0,
        }
        .clamp(20.0),
        AxisClamp {
            view_span: 224.0,
            map_span: 160.0,
        }
        .clamp(20.0),
    );
    assert_eq!(room_cam, (100.0, 80.0));
}
