//! Two independently progressing clocks, with no console, emulator or media.
use kit_oracle::backend::{EmulatorBackend, Identity, WorkRam};
use kit_oracle::lockstep::{
    Counter, Fault, Position, RunError, by_boundary, by_counter, run, run_with_setup,
};
use proptest::prelude::*;
use std::num::NonZeroU32;

struct Device {
    boundary: &'static str,
    host: u64,
    increment: u64,
    game: u8,
    lag: Vec<u64>,
    attempts: Vec<u8>,
    consumed: Vec<u8>,
    error: Option<u64>,
}

impl Device {
    fn new(lag: &[u64]) -> Self {
        Self {
            boundary: "end of transfer",
            host: 0,
            increment: 1,
            game: 0,
            lag: lag.to_owned(),
            attempts: vec![],
            consumed: vec![],
            error: None,
        }
    }
}

impl EmulatorBackend for Device {
    type Input = u8;
    type Error = &'static str;

    fn identity(&self) -> Identity<'_> {
        Identity {
            producer: "model 1",
            boundary: self.boundary,
        }
    }

    fn host_frame(&self) -> u64 {
        self.host
    }

    fn advance(&mut self, input: &u8) -> Result<(), Self::Error> {
        self.attempts.push(*input);
        self.host = self.host.wrapping_add(self.increment);
        if self.error == Some(self.host) {
            return Err("interrupted");
        }
        if !self.lag.contains(&self.host) {
            self.game = self.game.wrapping_add(1);
            self.consumed.push(*input);
        }
        Ok(())
    }
}

impl WorkRam for Device {
    fn work_ram(&self, out: &mut Vec<u8>) -> Result<(), Self::Error> {
        out.clear();
        out.extend([self.game, self.consumed.last().copied().unwrap_or_default()]);
        Ok(())
    }
}

const CAP: NonZeroU32 = NonZeroU32::new(3).unwrap();
type Failure = RunError<&'static str, &'static str, &'static str>;

fn game(host: &Device) -> Result<Counter, &'static str> {
    let mut ram = vec![0xff];
    host.work_ram(&mut ram)?;
    Ok(ram[0].into())
}

fn same(_: Position, a: &Device, b: &Device) -> Result<(), &'static str> {
    if a.consumed == b.consumed {
        Ok(())
    } else {
        Err("different inputs")
    }
}

#[test]
fn different_lag_schedules_hold_each_input_to_consumption_including_wrap() {
    let mut a = Device::new(&[1, 4, 5]);
    let mut b = Device::new(&[1, 2, 4]);
    a.game = 254;
    b.game = 255;
    let mut positions = Vec::new();
    let last = run(
        by_counter(&mut a, game),
        by_counter(&mut b, game),
        [1, 2, 4],
        CAP,
        |pos, a, b| {
            positions.push((pos.input, pos.reference, pos.candidate));
            same(pos, a, b)
        },
    )
    .unwrap();
    assert_eq!(positions, [(1, 2, 3), (2, 3, 5), (3, 6, 6)]);
    assert_eq!(a.attempts, [1, 1, 2, 4, 4, 4]);
    assert_eq!(b.attempts, [1, 1, 1, 2, 2, 4]);
    assert_eq!(
        last,
        Position {
            input: 3,
            reference: 6,
            candidate: 6
        }
    );
    assert_eq!((a.game, b.game), (1, 2));
}

#[test]
fn the_same_inputs_by_video_frame_can_diverge_before_the_first_press_is_consumed() {
    let mut a = Device::new(&[]);
    let mut b = Device::new(&[1]);
    let error = run(by_boundary(&mut a), by_boundary(&mut b), [7, 0], CAP, same).unwrap_err();
    assert_eq!(
        error,
        RunError::Observation(
            Position {
                input: 1,
                reference: 1,
                candidate: 1
            },
            "different inputs"
        )
    );
    assert_eq!(a.attempts, [7]);
    assert!(b.consumed.is_empty());
}

#[test]
fn an_anchor_can_follow_boot_and_use_different_host_boundaries() {
    let mut a = Device::new(&[11, 14]);
    let mut b = Device::new(&[]);
    a.host = 10;
    b.host = 74;
    b.boundary = "native step";
    let p = run(
        by_counter(&mut a, game),
        by_boundary(&mut b),
        [6, 0, 9],
        CAP,
        same,
    )
    .unwrap();
    assert_eq!(
        p,
        Position {
            input: 3,
            reference: 15,
            candidate: 77
        }
    );
}

#[test]
fn no_samples_and_a_blank_boundary_never_verify() {
    let mut a = Device::new(&[]);
    let mut b = Device::new(&[]);
    assert_eq!(
        run(by_boundary(&mut a), by_boundary(&mut b), [], CAP, same),
        Err(RunError::Empty)
    );
    b.boundary = "  ";
    assert_eq!(
        run(by_boundary(&mut a), by_boundary(&mut b), [1], CAP, same),
        Err(RunError::Candidate(0, Fault::UnknownOrigin))
    );
    assert!(a.attempts.is_empty() && b.attempts.is_empty());
}

#[test]
fn the_first_observation_error_stops_before_requesting_another_input() {
    let mut a = Device::new(&[]);
    let mut b = Device::new(&[1, 2]);
    let incoming = [5, 4]
        .into_iter()
        .chain(std::iter::from_fn(|| panic!("read past failure")));
    let e = run(
        by_counter(&mut a, game),
        by_counter(&mut b, game),
        incoming,
        CAP,
        |pos, _, _| if pos.input == 2 { Err(91) } else { Ok(()) },
    )
    .unwrap_err();
    assert_eq!(
        e,
        RunError::Observation(
            Position {
                input: 2,
                reference: 2,
                candidate: 4
            },
            91
        )
    );
}

#[test]
fn stall_limit_is_per_input_and_per_device() {
    let mut a = Device::new(&[1, 2]);
    let mut b = Device::new(&[1, 2, 4, 5, 6]);
    assert_eq!(
        run(
            by_counter(&mut a, game),
            by_counter(&mut b, game),
            [9, 7, 3],
            CAP,
            same
        ),
        Err(RunError::Candidate(2, Fault::Stalled(CAP)))
    );
    assert_eq!(a.host, 4);
    assert_eq!(b.attempts, [9, 9, 9, 7, 7, 7]);
    assert_eq!(b.consumed, [9]);
}

#[test]
fn a_failed_advance_and_a_failed_clock_read_keep_the_side_and_ordinal() {
    let mut a = Device::new(&[]);
    let mut b = Device::new(&[]);
    a.error = Some(2);
    let r: Result<Position, Failure> = run(
        by_boundary(&mut a),
        by_boundary(&mut b),
        [1, 2, 3],
        CAP,
        same,
    );
    assert_eq!(
        r,
        Err(RunError::Reference(2, Fault::Backend("interrupted")))
    );
    assert_eq!(b.attempts, [1]);

    let mut a = Device::new(&[]);
    let clock = |h: &Device| {
        if h.host == 2 {
            Err("lost observation")
        } else {
            game(h)
        }
    };
    assert_eq!(
        run(
            by_boundary(&mut a),
            by_counter(&mut b, clock),
            [2, 3],
            CAP,
            same
        ),
        Err(RunError::Candidate(1, Fault::Backend("lost observation")))
    );
    assert_eq!(a.host, 1);
}

#[test]
fn an_advance_must_move_exactly_one_host_boundary_even_if_the_game_clock_agrees() {
    for (before, increment, after) in [(0, 0, 0), (0, 2, 2), (u64::MAX, 1, 0)] {
        let mut a = Device::new(&[]);
        let mut b = Device::new(&[]);
        a.host = before;
        a.increment = increment;
        let e = run(
            by_counter(&mut a, game),
            by_counter(&mut b, game),
            [1],
            CAP,
            same,
        )
        .unwrap_err();
        assert_eq!(e, RunError::Reference(1, Fault::HostStep { before, after }));
        assert_eq!(b.host, 0);
    }
}

#[test]
fn a_skipped_counter_backwards_move_or_width_change_invalidates_the_frame() {
    for (before, after) in [
        (2u16.into(), 4u16.into()),
        (3u64.into(), 2u64.into()),
        (1u8.into(), 2u16.into()),
        (1u8.into(), 1u32.into()),
    ] {
        let mut a = Device::new(&[]);
        let mut b = Device::new(&[]);
        let clock = |h: &Device| Ok(if h.host == 0 { before } else { after });
        let e = run(
            by_boundary(&mut a),
            by_counter(&mut b, clock),
            [1],
            CAP,
            same,
        )
        .unwrap_err();
        assert_eq!(
            e,
            RunError::Candidate(1, Fault::CounterJump { before, after })
        );
    }
}

#[test]
fn wrap_is_accepted_only_at_the_original_width() {
    for (before, after) in [
        (u8::MAX.into(), 0u8.into()),
        (u16::MAX.into(), 0u16.into()),
        (u32::MAX.into(), 0u32.into()),
        (u64::MAX.into(), 0u64.into()),
    ] {
        let mut a = Device::new(&[]);
        let mut b = Device::new(&[]);
        let clock = |h: &Device| Ok(if h.host == 0 { before } else { after });
        assert_eq!(
            run(
                by_boundary(&mut a),
                by_counter(&mut b, clock),
                [1],
                CAP,
                same
            )
            .unwrap()
            .input,
            1
        );
    }
}

proptest! {
    #[test]
    fn varying_lag_and_input_histories_replay_without_missing_or_repeating_a_press(
        tape in prop::collection::vec((any::<u8>(),0..=2u64,0..=2u64), 1..160),
        origin in any::<u8>()
    ) {
        let mut left = vec![];
        let mut right = vec![];
        let mut inputs = vec![];
        let mut expected = vec![];
        let (mut reference,mut candidate)=(0,0);
        for &(pad,a,b) in &tape {
            left.extend((1..=a).map(|lag|reference+lag));
            right.extend((1..=b).map(|lag|candidate+lag));
            reference+=a+1;
            candidate+=b+1;
            inputs.push(pad);
            expected.push((reference,candidate));
        }
        let mut a=Device::new(&left);
        let mut b=Device::new(&right);
        a.game = origin;
        let mut actual=vec![];
        let result=run(by_counter(&mut a,game),by_counter(&mut b,game),inputs.iter().copied(),CAP,|p,a,b|{
            actual.push((p.reference,p.candidate));
            same(p,a,b)
        });
        prop_assert!(result.is_ok());
        prop_assert_eq!(actual, expected);
        prop_assert_eq!(&a.consumed,&inputs);
        prop_assert_eq!(&b.consumed,&inputs);
    }
}

#[test]
fn setup_runs_once_before_both_hosts_even_with_independent_lag() {
    let mut a = Device::new(&[1, 2]);
    let mut b = Device::new(&[2]);
    let mut calls = vec![];
    let result = run_with_setup(
        by_counter(&mut a, game),
        by_counter(&mut b, game),
        [4, 6, 8],
        CAP,
        |n, pad, a, b| {
            calls.push((n, *pad, a.host, b.host));
            if n == 3 {
                return Err("unavailable patch");
            }
            Ok(())
        },
        |p, a, b| same(p, a, b),
    );
    assert_eq!(calls, [(1, 4, 0, 0), (2, 6, 3, 1), (3, 8, 4, 3)]);
    assert_eq!(result, Err(RunError::Setup(3, "unavailable patch")));
    assert_eq!(a.attempts, [4, 4, 4, 6]);
    assert_eq!(b.attempts, [4, 6, 6]);
}

#[test]
fn a_hook_cannot_advance_a_clock_outside_the_runner() {
    let mut a = Device::new(&[]);
    let mut b = Device::new(&[]);
    let result: Result<_, Failure> = run_with_setup(
        by_counter(&mut a, game),
        by_counter(&mut b, game),
        [1],
        CAP,
        |_, _, a, _| {
            a.game += 1;
            Ok(())
        },
        |_, _, _| panic!("untrustworthy comparison"),
    );
    assert_eq!(result, Err(RunError::Reference(1, Fault::HookMovedClock)));
    assert!(a.attempts.is_empty() && b.attempts.is_empty());
    let result: Result<_, Failure> = run_with_setup(
        by_counter(&mut a, game),
        by_counter(&mut b, game),
        [2],
        CAP,
        |_, _, _, _| Ok(()),
        |_, _, b| {
            b.host += 1;
            Ok(())
        },
    );
    assert_eq!(result, Err(RunError::Candidate(1, Fault::HookMovedClock)));
}
