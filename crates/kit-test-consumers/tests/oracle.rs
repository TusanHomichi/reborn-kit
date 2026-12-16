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

    // Check an encoded recording independently of its decoded frame pins.
    let digest = kit_oracle::sha256_reader(export.as_slice()).unwrap();
    assert_eq!(digest, kit_oracle::sha256(&export));
    let truncated = &export[..export.len() - 1];
    assert_ne!(kit_oracle::sha256_reader(truncated).unwrap(), digest);

    // A competing exporter must leave the sealed recording readable.
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("recording");
    kit_io::create_private_dir(&dir).unwrap();
    let manifest = dir.join("frames.json");
    kit_io::publish_new(&manifest, &export).unwrap();
    assert!(kit_io::publish_new(&manifest, truncated).is_err());
    let saved = std::fs::read(manifest).unwrap();
    assert_eq!(kit_oracle::sha256(&saved), digest);
    let read: Recording = serde_json::from_slice(&saved).unwrap();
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

mod replay {
    use kit_oracle::backend::{EmulatorBackend, Identity, Video, WorkRam};
    use kit_oracle::lockstep::{Position, RunError, by_boundary, by_counter, run};
    use kit_oracle::{FrameReceipt, Rgb24};
    use std::num::NonZeroU32;

    // An independent recording includes a repeated frame between inputs.
    // The sample's first byte is the device clock, not the tape ordinal.
    struct Recording {
        index: usize,
        samples: [(u8, [u8; 6]); 4],
    }

    impl EmulatorBackend for Recording {
        type Input = [u8; 2];
        type Error = &'static str;
        fn identity(&self) -> Identity<'_> {
            Identity {
                producer: "recording v1",
                boundary: "after transfer",
            }
        }
        fn host_frame(&self) -> u64 {
            self.index as u64
        }
        fn advance(&mut self, _: &Self::Input) -> Result<(), Self::Error> {
            if self.index + 1 >= self.samples.len() {
                return Err("recording ended");
            }
            self.index += 1;
            Ok(())
        }
    }

    impl WorkRam for Recording {
        fn work_ram(&self, out: &mut Vec<u8>) -> Result<(), Self::Error> {
            out.clear();
            out.push(self.samples[self.index].0);
            Ok(())
        }
    }

    impl Video for Recording {
        fn video(&self) -> Result<Rgb24<'_>, Self::Error> {
            Rgb24::new(2, 1, &self.samples[self.index].1).map_err(|_| "invalid recording")
        }
    }

    #[derive(Default)]
    struct Display {
        frame: u64,
        pixels: [u8; 6],
    }

    impl EmulatorBackend for Display {
        type Input = [u8; 2];
        type Error = &'static str;
        fn identity(&self) -> Identity<'_> {
            Identity {
                producer: "display v1",
                boundary: "after draw",
            }
        }
        fn host_frame(&self) -> u64 {
            self.frame
        }
        fn advance(&mut self, input: &Self::Input) -> Result<(), Self::Error> {
            self.pixels[..3].fill(input[0]);
            self.pixels[3..].fill(input[1]);
            self.frame += 1;
            Ok(())
        }
    }

    impl Video for Display {
        fn video(&self) -> Result<Rgb24<'_>, Self::Error> {
            Rgb24::new(2, 1, &self.pixels).map_err(|_| "invalid display")
        }
    }

    #[test]
    fn comparison_names_both_host_frames_and_the_first_wrong_pixel() {
        let mut recording = Recording {
            index: 0,
            samples: [
                (254, [0; 6]),
                (255, [2, 2, 2, 3, 3, 3]),
                (255, [2, 2, 2, 3, 3, 3]),
                (0, [4, 4, 4, 5, 5, 5]),
            ],
        };
        let mut display = Display::default();
        let mut pins = Vec::new();
        let mut ram = Vec::new();
        let outcome = run(
            by_counter(&mut recording, |r| {
                r.work_ram(&mut ram)?;
                Ok(ram[0].into())
            }),
            by_boundary(&mut display),
            [[2, 3], [4, 6]],
            NonZeroU32::new(2).unwrap(),
            |point, r, d| {
                let frame = r.video().unwrap();
                pins.push(FrameReceipt::capture(point.reference, frame).unwrap());
                let image = d.video().unwrap();
                if let Some(pixel) = frame.first_mismatch(image, frame.bounds()).unwrap() {
                    return Err((pixel.x, pixel.y));
                }
                Ok(())
            },
        );
        assert_eq!(
            outcome,
            Err(RunError::Observation(
                Position {
                    input: 2,
                    reference: 3,
                    candidate: 2
                },
                (1, 0)
            ))
        );
        assert_eq!(pins.len(), 2);
        pins[1].verify(3, recording.video().unwrap()).unwrap();
        assert!(pins[1].verify(3, display.video().unwrap()).is_err());
    }
}
