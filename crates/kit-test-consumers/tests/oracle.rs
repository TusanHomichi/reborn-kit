//! Two consumers of a single capture. A regional comparison still needs an
//! intact reference image, including the pixels outside that region.

use kit_oracle::{FrameReceipt, Region, Rgb24};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recording {
    clock: String,
    frames: Vec<FrameReceipt>,
}

#[test]
fn the_reader_can_verify_the_full_recording_before_comparing_a_crop() {
    let source = b"abcdefghijklmnopqr";
    let recorded = Rgb24::new(3, 2, source).unwrap();
    let pin = FrameReceipt::capture(12, recorded).unwrap();
    let export = serde_json::to_vec(&Recording {
        clock: "after-draw".into(),
        frames: vec![pin],
    })
    .unwrap();

    let read: Recording = serde_json::from_slice(&export).unwrap();
    assert_eq!(read.clock, "after-draw");
    let [receipt] = read.frames.as_slice() else {
        panic!("expected a single frame")
    };
    let (width, height) = receipt.dimensions();
    let image = Rgb24::new(width, height, source).unwrap();
    receipt.verify(12, image).unwrap();

    let crop = Region {
        x: 1,
        y: 1,
        width: 2,
        height: 1,
    };
    let mut trial = *source;
    trial[0] ^= 1;
    let outside = Rgb24::new(width, height, &trial).unwrap();
    assert_eq!(image.rmse(outside, crop).unwrap(), 0.0);
    assert!(receipt.verify(12, outside).is_err());
    let first = image
        .first_mismatch(outside, image.bounds())
        .unwrap()
        .unwrap();
    assert_eq!((first.x, first.y), (0, 0));

    trial[17] ^= 1;
    let inside = Rgb24::new(width, height, &trial).unwrap();
    let diff = image.first_mismatch(inside, crop).unwrap().unwrap();
    assert_eq!(
        (diff.x, diff.y, diff.left, diff.right),
        (2, 1, *b"pqr", *b"pqs")
    );
    assert_eq!(image.rmse(inside, crop).unwrap(), (1.0_f64 / 6.0).sqrt());
}
