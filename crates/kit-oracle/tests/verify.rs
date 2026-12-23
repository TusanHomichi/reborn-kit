//! Integration tests for `kit_oracle::{hex_lower, encode_ppm}` and
//! `kit_oracle::verify::{compare_save_ram, verify_save_ram, verify_patched_scenario}`.

use kit_oracle::backend::{EmulatorBackend, Identity, PatchRam, SaveRam, WorkRam};
use kit_oracle::lockstep::RunError;
use kit_oracle::verify::{
    RamPatch, RamWatch, SaveObserveError, SaveRamMismatch, ScenarioObserveError, compare_save_ram,
    verify_patched_scenario, verify_save_ram,
};
use kit_oracle::{Rgb24, encode_ppm, hex_lower, sha256};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToyErr(&'static str);

impl fmt::Display for ToyErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ToyErr {}

struct ToyHost {
    frame: u64,
    ram: Vec<u8>,
    sram: Option<Vec<u8>>,
    drift_on_frame: Option<u64>,
}

impl ToyHost {
    fn new(ram_len: usize, sram: Option<Vec<u8>>) -> Self {
        Self {
            frame: 0,
            ram: vec![0; ram_len],
            sram,
            drift_on_frame: None,
        }
    }
}

impl EmulatorBackend for ToyHost {
    type Input = u8;
    type Error = ToyErr;

    fn identity(&self) -> Identity<'_> {
        Identity {
            producer: "toy",
            boundary: "end-of-frame",
        }
    }

    fn host_frame(&self) -> u64 {
        self.frame
    }

    fn advance(&mut self, input: &Self::Input) -> Result<(), Self::Error> {
        self.frame += 1;
        self.ram[0] = self.ram[0].wrapping_add(*input);
        if let Some(sram) = &mut self.sram {
            sram[0] = sram[0].wrapping_add(*input);
            if self.drift_on_frame == Some(self.frame) {
                sram[1] ^= 0xff;
            }
        }
        if self.drift_on_frame == Some(self.frame) {
            self.ram[2] ^= 0x01;
        }
        Ok(())
    }
}

impl WorkRam for ToyHost {
    fn work_ram(&self, out: &mut Vec<u8>) -> Result<(), Self::Error> {
        out.clear();
        out.extend_from_slice(&self.ram);
        Ok(())
    }
}

impl PatchRam for ToyHost {
    fn patch_ram(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let end = offset.checked_add(bytes.len()).ok_or(ToyErr("overflow"))?;
        if end > self.ram.len() {
            return Err(ToyErr("oob"));
        }
        self.ram[offset..end].copy_from_slice(bytes);
        Ok(())
    }
}

impl SaveRam for ToyHost {
    fn save_ram(&mut self) -> Result<Option<Vec<u8>>, Self::Error> {
        Ok(self.sram.clone())
    }
}

#[test]
fn hex_lower_and_encode_ppm_match_exact_bytes() {
    assert_eq!(hex_lower(&[]), "");
    assert_eq!(hex_lower(&[0x00, 0x0a, 0xde, 0xad, 0xff]), "000adeadff");

    let rgb = [255, 0, 128, 10, 20, 30];
    let frame = Rgb24::new(2, 1, &rgb).expect("valid 2x1");
    let ppm = encode_ppm(frame);
    let mut expected = b"P6\n2 1\n255\n".to_vec();
    expected.extend_from_slice(&rgb);
    assert_eq!(ppm, expected);
}

#[test]
fn save_ram_comparison_and_lockstep_verification() {
    assert_eq!(compare_save_ram(None, None, Some(4)), None);
    assert_eq!(
        compare_save_ram(Some(&[1, 2]), None, Some(2)),
        Some(SaveRamMismatch::Presence {
            expected_present: true,
            actual_present: false
        })
    );
    assert_eq!(
        compare_save_ram(Some(&[1, 2]), Some(&[1, 2]), Some(4)),
        Some(SaveRamMismatch::Length {
            expected: 2,
            actual: 2
        })
    );
    assert_eq!(
        compare_save_ram(Some(&[1, 2, 3]), Some(&[1, 9, 3]), None),
        Some(SaveRamMismatch::Byte { offset: 1 })
    );

    let mut r = ToyHost::new(8, Some(vec![0; 4]));
    let mut c = ToyHost::new(8, Some(vec![0; 4]));
    let ok = verify_save_ram(
        &mut r,
        &mut c,
        [1, 2, 3],
        Some(4),
        Some(|bytes: Option<&[u8]>| Ok(format!("SECRET_{}", bytes.map_or(0u8, |b| b[0])))),
    )
    .expect("matching save ram");
    assert_eq!(ok.final_classification.as_deref(), Some("SECRET_6"));
    assert!(!format!("{ok:?}").contains("SECRET_"));
    assert_eq!(ok.final_sha256, Some(sha256(&[6, 0, 0, 0])));

    let mut r2 = ToyHost::new(8, Some(vec![0; 4]));
    let mut c2 = ToyHost::new(8, Some(vec![0; 4]));
    c2.drift_on_frame = Some(2);
    let err = verify_save_ram::<_, _, (), fn(Option<&[u8]>) -> Result<(), String>>(
        &mut r2,
        &mut c2,
        [1, 1, 1],
        Some(4),
        None,
    )
    .expect_err("frame 2 drift");
    assert!(matches!(
        err,
        RunError::Observation(
            _,
            SaveObserveError::Mismatch(SaveRamMismatch::Byte { offset: 1 })
        )
    ));

    // Redaction check: neither Display nor Debug may expose classifier payloads or errors.
    let mut r3 = ToyHost::new(8, Some(vec![1; 4]));
    let mut c3 = ToyHost::new(8, Some(vec![1; 4]));
    let mut calls = 0usize;
    let cls_mismatch = verify_save_ram(
        &mut r3,
        &mut c3,
        [0],
        Some(4),
        Some(|_: Option<&[u8]>| {
            calls += 1;
            Ok(if calls == 1 {
                "SECRET_EXPECTED_PAYLOAD".to_owned()
            } else {
                "SECRET_ACTUAL_PAYLOAD".to_owned()
            })
        }),
    )
    .expect_err("classification mismatch");
    let disp = cls_mismatch.to_string();
    let dbg = format!("{cls_mismatch:?}");
    assert!(!disp.contains("SECRET_"));
    assert!(!dbg.contains("SECRET_"));

    let mut r4 = ToyHost::new(8, Some(vec![1; 4]));
    let mut c4 = ToyHost::new(8, Some(vec![1; 4]));
    let cls_err = verify_save_ram(
        &mut r4,
        &mut c4,
        [0],
        Some(4),
        Some(|_: Option<&[u8]>| -> Result<u8, String> { Err("SECRET_ERR_DETAIL".to_owned()) }),
    )
    .expect_err("classifier error");
    assert!(!cls_err.to_string().contains("SECRET_"));
    assert!(!format!("{cls_err:?}").contains("SECRET_"));
}

#[test]
fn patched_scenario_verifies_watches_and_catches_drift_or_oob() {
    let patches = [RamPatch {
        offset: 1,
        bytes: vec![0xaa, 0xbb],
    }];
    let watches = [RamWatch {
        label: "state",
        offset: 0,
        len: 3,
    }];

    let mut r = ToyHost::new(8, None);
    let mut c = ToyHost::new(8, None);
    let ok = verify_patched_scenario(&mut r, &mut c, &patches, &watches, [5, 7])
        .expect("matching scenario");
    assert_eq!(ok.final_watch_sha256, sha256(&[12, 0xaa, 0xbb]));

    let mut r2 = ToyHost::new(8, None);
    let mut c2 = ToyHost::new(8, None);
    c2.drift_on_frame = Some(2);
    let err = verify_patched_scenario(&mut r2, &mut c2, &patches, &watches, [5, 7])
        .expect_err("must detect watch mismatch");
    assert!(matches!(
        err,
        RunError::Observation(_, ScenarioObserveError::Mismatch(m))
            if m.label == "state" && m.offset == 2 && m.expected == 0xbb && m.actual == 0xba
    ));

    let bad_watches = [RamWatch {
        label: "oob",
        offset: 6,
        len: 4,
    }];
    let mut r3 = ToyHost::new(8, None);
    let mut c3 = ToyHost::new(8, None);
    let oob_err =
        verify_patched_scenario(&mut r3, &mut c3, &[], &bad_watches, [1]).expect_err("oob watch");
    assert!(matches!(
        oob_err,
        RunError::Observation(
            _,
            ScenarioObserveError::WatchOutOfBounds { label: "oob", .. }
        )
    ));
}
