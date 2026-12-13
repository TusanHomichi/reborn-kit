//! Public RGB24 and receipt contracts, using only invented pixels.

use kit_oracle::{Error, FrameReceipt, Mismatch, Region, Rgb24, sha256};
use proptest::prelude::*;
use serde_json::json;

#[test]
fn the_buffer_must_contain_exactly_one_nonempty_frame() {
    for (w, h) in [(0, 0), (1, 0), (0, 1), (usize::MAX, 1), (2, usize::MAX)] {
        assert_eq!(Rgb24::new(w, h, &[]).unwrap_err(), Error::Dimensions);
    }
    for bytes in [0, 3, 5, 7, 9] {
        assert_eq!(
            Rgb24::new(1, 2, &vec![0; bytes]).unwrap_err(),
            Error::Length {
                expected: 6,
                actual: bytes
            }
        );
    }
    let bytes = [1; 6];
    let row = Rgb24::new(2, 1, &bytes).unwrap();
    let column = Rgb24::new(1, 2, &bytes).unwrap();
    let both = Region {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    assert_eq!(row.first_mismatch(column, both), Err(Error::Shape));
    assert_eq!(row.rmse(column, both), Err(Error::Shape));
}

#[test]
fn empty_and_overflowing_regions_always_fail() {
    let a = Rgb24::new(2, 2, &[1; 12]).unwrap();
    for (x, y, width, height) in [
        (0, 0, 0, 1),
        (0, 1, 1, 0),
        (1, 1, 2, 1),
        (0, 1, 1, 2),
        (usize::MAX, 0, 1, 1),
        (0, usize::MAX, 1, 1),
        (1, 0, usize::MAX, 1),
        (0, 1, 1, usize::MAX),
    ] {
        let region = Region {
            x,
            y,
            width,
            height,
        };
        let error = Error::OutsideFrame {
            region,
            width: 2,
            height: 2,
        };
        assert_eq!(a.rmse(a, region).unwrap_err(), error);
        assert_eq!(a.first_mismatch(a, region).unwrap_err(), error);
        assert_eq!(a.rows(region).err(), Some(error));
    }
}

#[test]
fn the_first_pixel_uses_absolute_coordinates_and_rgb_channel_order() {
    let left = [0; 60];
    let mut right = left;
    let a = Rgb24::new(5, 4, &left).unwrap();
    let region = Region {
        x: 1,
        y: 1,
        width: 3,
        height: 2,
    };
    for (x, y) in [(1, 0), (0, 1), (4, 1), (2, 3)] {
        right[(y * 5 + x) * 3] = 255;
    }
    let outside = Rgb24::new(5, 4, &right).unwrap();
    assert_eq!(a.first_mismatch(outside, region), Ok(None));
    assert_eq!(a.rmse(outside, region), Ok(0.0));
    // Last column of row 1 is earlier than the first column of row 2.
    right[24..27].copy_from_slice(&[0, 3, 4]);
    right[33] = 255;
    let b = Rgb24::new(5, 4, &right).unwrap();
    assert_eq!(
        a.first_mismatch(b, region),
        Ok(Some(Mismatch {
            x: 3,
            y: 1,
            left: [0; 3],
            right: [0, 3, 4],
        }))
    );
    assert_eq!(
        a.rmse(b, region),
        Ok(((25.0_f64 + 255.0 * 255.0) / 18.0).sqrt())
    );
}

proptest! {
    #[test]
    fn exact_subregions_agree_with_an_independent_pixel_walk(
        width in 1usize..18, height in 1usize..19,
        [a, b, c, d] in any::<[usize; 4]>(),
        changes in proptest::collection::vec((any::<usize>(), any::<u8>()), 0..48),
    ) {
        let x = a % width;
        let y = b % height;
        let w = 1 + c % (width - x);
        let h = 1 + d % (height - y);
        let region = Region { x, y, width: w, height: h };
        let lhs: Vec<_> = (0..width * height * 3).map(|i| i as u8).collect();
        let mut rhs = lhs.clone();
        for (i, value) in changes {
            rhs[i % lhs.len()] = value;
        }
        let left = Rgb24::new(width, height, &lhs).unwrap();
        let right = Rgb24::new(width, height, &rhs).unwrap();
        let mut first = None;
        let mut squares = 0_i64;
        for (i, (&a, &b)) in lhs.iter().zip(&rhs).enumerate() {
            let pixel = i / 3;
            let (col, row) = (pixel % width, pixel / width);
            if !(x..x+w).contains(&col) || !(y..y+h).contains(&row) {
                continue;
            }
            if first.is_none() && a != b {
                let rgb = pixel * 3..pixel * 3 + 3;
                first = Some(Mismatch {
                    x: col,
                    y: row,
                    left: lhs[rgb.clone()].try_into().unwrap(),
                    right: rhs[rgb].try_into().unwrap(),
                });
            }
            squares += (i64::from(a) - i64::from(b)).pow(2);
        }
        prop_assert_eq!(left.first_mismatch(right, region).unwrap(), first);
        let expected = (squares as f64 / (3 * w * h) as f64).sqrt();
        prop_assert_eq!(left.rmse(right, region).unwrap(), expected);
    }
}

#[test]
fn pins_bind_time_shape_and_all_channels() {
    const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(sha256(b"abc"), DIGEST);
    let rgb = Rgb24::new(1, 1, b"abc").unwrap();
    let pin = FrameReceipt::capture(7, rgb).unwrap();
    let text = format!(r#"{{"frame":7,"width":1,"height":1,"sha256":"{DIGEST}"}}"#);
    assert_eq!(serde_json::to_string(&pin).unwrap(), text);
    assert_eq!(serde_json::from_str::<FrameReceipt>(&text).unwrap(), pin);
    assert_eq!(pin.frame(), 7);
    assert_eq!(pin.dimensions(), (1, 1));
    assert_eq!(pin.sha256(), DIGEST);
    assert_eq!(pin.verify(7, rgb), Ok(()));
    assert_eq!(pin.verify(6, rgb), Err(Error::FrameNumber));
    assert_eq!(FrameReceipt::capture(0, rgb), Err(Error::FrameNumber));
    for pixel in [b"zbc", b"azc", b"abz"] {
        assert_eq!(
            pin.verify(7, Rgb24::new(1, 1, pixel).unwrap()),
            Err(Error::HashMismatch)
        );
    }
    let wide = FrameReceipt::capture(1, Rgb24::new(2, 1, b"abcdef").unwrap()).unwrap();
    assert_eq!(
        wide.verify(1, Rgb24::new(1, 2, b"abcdef").unwrap()),
        Err(Error::Shape)
    );
}

#[test]
fn malformed_receipts_fail_before_comparison() {
    let valid = json!({"frame":1,"width":1,"height":2,"sha256":"a".repeat(64)});
    let validator = jsonschema::draft202012::new(
        &serde_json::to_value(schemars::schema_for!(FrameReceipt)).unwrap(),
    )
    .unwrap();
    assert!(validator.is_valid(&valid));
    for (key, value) in [
        ("width", json!(0)),
        ("height", json!(0)),
        ("frame", json!(0)),
        ("frame", json!(-1)),
        ("sha256", json!("f".repeat(63))),
        ("sha256", json!("f".repeat(65))),
        ("sha256", json!("F".repeat(64))),
        ("sha256", json!("z".repeat(64))),
        ("unknown", json!(true)),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert!(
            serde_json::from_value::<FrameReceipt>(bad.clone()).is_err(),
            "{bad}"
        );
        assert!(!validator.is_valid(&bad), "{bad}");
    }
    assert!(FrameReceipt::from_digest(1, usize::MAX, 2, "0".repeat(64)).is_err());
}
