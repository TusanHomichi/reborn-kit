//! Real `KeyboardInput` press/release edge feeder for headless Bevy hosts.

use std::collections::BTreeSet;
use std::time::Duration;

use bevy::ecs::message::Messages;
use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput, NativeKey};
use bevy::prelude::{App, Entity, KeyCode, Real, Time, World};
use bevy::time::TimeUpdateStrategy;

use crate::HostError;

/// Tracks held keys and writes minimal real [`KeyboardInput`] press/release
/// messages into a Bevy [`World`].
///
/// Never mutates `ButtonInput<KeyCode>` directly and never clears
/// `Messages<KeyboardInput>`, preserving the exact `PreUpdate` -> `FixedUpdate`
/// -> `Update` input and UI flow used by desktop windowed runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeyboardEdgeFeeder {
    held: BTreeSet<KeyCode>,
}

impl KeyboardEdgeFeeder {
    /// Creates an empty feeder with no keys held.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            held: BTreeSet::new(),
        }
    }

    /// Deliver the next input and run one fixed step on an app using
    /// Bevy's time and input plugins. Both the simulation and UI receive
    /// the same events, even when no render pass preceded the first input.
    ///
    /// Restores `TimeUpdateStrategy::FixedTimesteps(0)` after `app.update()`
    /// so subsequent direct `app.update()` calls do not advance another tick.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::MissingResource`] without mutating held keys or
    /// advancing the app if `Time<Real>` or `Messages<KeyboardInput>` is absent.
    pub fn step(&mut self, app: &mut App, desired_keys: &[KeyCode]) -> Result<(), HostError> {
        let world = app.world_mut();
        if !world.contains_resource::<Time<Real>>() {
            return Err(HostError::MissingResource("Time<Real>"));
        }
        if !world.contains_resource::<Messages<KeyboardInput>>() {
            return Err(HostError::MissingResource("Messages<KeyboardInput>"));
        }
        // The real clock uses its first update to establish the origin.
        // Set it without running the app or consuming a keyboard event.
        {
            let mut clock = world.resource_mut::<Time<Real>>();
            if clock.first_update().is_none() {
                clock.update_with_duration(Duration::ZERO);
            }
        }
        self.apply(world, desired_keys)?;
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        app.update();
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        Ok(())
    }

    /// Emits [`KeyboardInput`] messages for the symmetric difference between
    /// currently held keys and `desired_keys`, then updates the held set.
    fn apply(&mut self, world: &mut World, desired_keys: &[KeyCode]) -> Result<(), HostError> {
        let desired: BTreeSet<KeyCode> = desired_keys.iter().copied().collect();
        for &key_code in self.held.symmetric_difference(&desired) {
            let state = if desired.contains(&key_code) {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            };
            if world
                .write_message(KeyboardInput {
                    key_code,
                    logical_key: Key::Unidentified(NativeKey::Unidentified),
                    state,
                    text: None,
                    repeat: false,
                    window: Entity::PLACEHOLDER,
                })
                .is_none()
            {
                return Err(HostError::MissingResource("Messages<KeyboardInput>"));
            }
        }
        self.held = desired;
        Ok(())
    }

    /// Returns the currently held key set.
    #[must_use]
    pub fn held(&self) -> &BTreeSet<KeyCode> {
        &self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::message::MessageReader;
    use bevy::input::InputPlugin;
    use bevy::prelude::*;
    use bevy::time::TimePlugin;

    #[derive(Resource, Default)]
    struct ObservedEdges {
        fixed_just_pressed: Vec<KeyCode>,
        fixed_just_released: Vec<KeyCode>,
        fixed_messages: Vec<(KeyCode, ButtonState)>,
        update_just_pressed: Vec<KeyCode>,
        update_messages: Vec<(KeyCode, ButtonState)>,
    }

    fn fixed_observer(
        keys: Res<ButtonInput<KeyCode>>,
        mut reader: MessageReader<KeyboardInput>,
        mut out: ResMut<ObservedEdges>,
    ) {
        out.fixed_just_pressed
            .extend(keys.get_just_pressed().copied());
        out.fixed_just_released
            .extend(keys.get_just_released().copied());
        for msg in reader.read() {
            out.fixed_messages.push((msg.key_code, msg.state));
        }
    }

    fn update_ui_observer(
        keys: Res<ButtonInput<KeyCode>>,
        mut reader: MessageReader<KeyboardInput>,
        mut out: ResMut<ObservedEdges>,
    ) {
        out.update_just_pressed
            .extend(keys.get_just_pressed().copied());
        for msg in reader.read() {
            out.update_messages.push((msg.key_code, msg.state));
        }
    }

    #[test]
    fn delivers_real_edges_to_both_fixed_update_and_update_ui_without_clearing_messages() {
        let mut app = App::new();
        app.add_plugins((TimePlugin, InputPlugin))
            .insert_resource(Time::<Fixed>::from_hz(60.0))
            .init_resource::<ObservedEdges>()
            .add_systems(FixedUpdate, fixed_observer)
            .add_systems(Update, update_ui_observer);

        let mut feeder = KeyboardEdgeFeeder::new();

        // Step 1: press Enter + ArrowRight (with duplicate Enter to verify deduplication).
        feeder
            .step(
                &mut app,
                &[KeyCode::Enter, KeyCode::ArrowRight, KeyCode::Enter],
            )
            .expect("step 1");
        {
            let obs = app.world().resource::<ObservedEdges>();
            assert!(obs.fixed_just_pressed.contains(&KeyCode::Enter));
            assert!(obs.fixed_just_pressed.contains(&KeyCode::ArrowRight));
            assert!(obs.update_just_pressed.contains(&KeyCode::Enter));
            assert!(obs.update_just_pressed.contains(&KeyCode::ArrowRight));
            assert_eq!(obs.fixed_messages.len(), 2);
            assert_eq!(obs.update_messages.len(), 2);
            assert_eq!(obs.fixed_messages, obs.update_messages);
        }

        // Step 2: hold ArrowRight and release Enter -> only one release edge emitted.
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .fixed_just_pressed
            .clear();
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .fixed_just_released
            .clear();
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .fixed_messages
            .clear();
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .update_just_pressed
            .clear();
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .update_messages
            .clear();

        feeder.step(&mut app, &[KeyCode::ArrowRight]).expect("step");
        {
            let keys = app.world().resource::<ButtonInput<KeyCode>>();
            assert!(!keys.pressed(KeyCode::Enter));
            assert!(keys.pressed(KeyCode::ArrowRight));
            let obs = app.world().resource::<ObservedEdges>();
            assert!(obs.fixed_just_pressed.is_empty());
            assert_eq!(obs.fixed_just_released, vec![KeyCode::Enter]);
            assert_eq!(
                obs.fixed_messages,
                vec![(KeyCode::Enter, ButtonState::Released)]
            );
            assert_eq!(obs.update_messages, obs.fixed_messages);
        }

        // Step 3: holding unchanged set emits zero messages.
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .fixed_messages
            .clear();
        app.world_mut()
            .resource_mut::<ObservedEdges>()
            .update_messages
            .clear();
        feeder.step(&mut app, &[KeyCode::ArrowRight]).expect("step");
        {
            let obs = app.world().resource::<ObservedEdges>();
            assert!(obs.fixed_messages.is_empty());
            assert!(obs.update_messages.is_empty());
        }
    }

    #[test]
    fn one_fixed_tick_per_input_even_after_zero_step_presentation() {
        let mut app = App::new();
        app.add_plugins((TimePlugin, InputPlugin))
            .insert_resource(Time::<Fixed>::from_hz(60.0))
            .init_resource::<ObservedEdges>()
            .add_systems(FixedUpdate, fixed_observer);

        let mut feeder = KeyboardEdgeFeeder::new();
        for tick in 1..=12 {
            feeder
                .step(&mut app, &[KeyCode::Enter])
                .expect("fixed step");
            let elapsed = app.world().resource::<Time<Fixed>>().elapsed();
            let step = app.world().resource::<Time<Fixed>>().timestep();
            assert_eq!(elapsed, step * tick);
            for _ in 0..tick % 3 {
                app.update();
                assert_eq!(app.world().resource::<Time<Fixed>>().elapsed(), elapsed);
            }
        }
        let obs = app.world().resource::<ObservedEdges>();
        assert_eq!(obs.fixed_just_pressed, [KeyCode::Enter]);
        assert_eq!(obs.fixed_messages, [(KeyCode::Enter, ButtonState::Pressed)]);
    }

    #[test]
    fn negative_control_clearing_keyboard_messages_starves_update_ui_readers() {
        fn bad_clear_messages(mut messages: ResMut<Messages<KeyboardInput>>) {
            messages.clear();
        }

        let mut app = App::new();
        app.add_plugins((TimePlugin, InputPlugin))
            .insert_resource(Time::<Fixed>::from_hz(60.0))
            .init_resource::<ObservedEdges>()
            .add_systems(FixedUpdate, bad_clear_messages)
            .add_systems(Update, update_ui_observer);

        let mut feeder = KeyboardEdgeFeeder::new();
        feeder.step(&mut app, &[KeyCode::Enter]).expect("step");

        // Demonstrates why clearing Messages<KeyboardInput> (as in ad-hoc fast-step
        // schedules) breaks Update/UI consumers.
        let obs = app.world().resource::<ObservedEdges>();
        assert_eq!(obs.update_just_pressed, [KeyCode::Enter]);
        assert!(obs.update_messages.is_empty());
    }

    #[test]
    fn step_restores_zero_fixed_timestep_strategy_for_subsequent_updates() {
        let mut app = App::new();
        app.add_plugins((TimePlugin, InputPlugin))
            .insert_resource(Time::<Fixed>::from_hz(60.0))
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));

        let mut feeder = KeyboardEdgeFeeder::new();
        feeder
            .step(&mut app, &[KeyCode::Enter])
            .expect("first step");
        assert!(matches!(
            *app.world().resource::<TimeUpdateStrategy>(),
            TimeUpdateStrategy::FixedTimesteps(0)
        ));
        let elapsed_after_step = app.world().resource::<Time<Fixed>>().elapsed();
        assert_eq!(
            elapsed_after_step,
            app.world().resource::<Time<Fixed>>().timestep()
        );

        // Direct presentation update after step() must not advance another fixed tick.
        app.update();
        assert_eq!(
            app.world().resource::<Time<Fixed>>().elapsed(),
            elapsed_after_step
        );
    }

    #[test]
    fn step_fails_closed_when_time_or_keyboard_messages_missing() {
        let mut feeder = KeyboardEdgeFeeder::new();

        // Missing Time<Real> fails closed without mutating held keys.
        let mut no_time = App::new();
        no_time.add_plugins(InputPlugin);
        assert_eq!(
            feeder.step(&mut no_time, &[KeyCode::Enter]),
            Err(HostError::MissingResource("Time<Real>"))
        );
        assert!(feeder.held().is_empty());

        // Missing Messages<KeyboardInput> fails closed without mutating held keys or clock.
        let mut no_input = App::new();
        no_input
            .add_plugins(TimePlugin)
            .insert_resource(Time::<Fixed>::from_hz(60.0));
        assert_eq!(
            feeder.step(&mut no_input, &[KeyCode::Enter]),
            Err(HostError::MissingResource("Messages<KeyboardInput>"))
        );
        assert!(feeder.held().is_empty());
        assert_eq!(
            no_input.world().resource::<Time<Real>>().first_update(),
            None
        );
        assert_eq!(
            no_input.world().resource::<Time<Fixed>>().elapsed(),
            Duration::ZERO
        );

        // Removing Messages<KeyboardInput> mid-run preserves previously held keys and elapsed time.
        let mut app = App::new();
        app.add_plugins((TimePlugin, InputPlugin))
            .insert_resource(Time::<Fixed>::from_hz(60.0));
        feeder
            .step(&mut app, &[KeyCode::ArrowRight])
            .expect("initial step");
        let elapsed = app.world().resource::<Time<Fixed>>().elapsed();
        app.world_mut().remove_resource::<Messages<KeyboardInput>>();

        assert_eq!(
            feeder.step(&mut app, &[KeyCode::Enter]),
            Err(HostError::MissingResource("Messages<KeyboardInput>"))
        );
        assert_eq!(feeder.held(), &BTreeSet::from([KeyCode::ArrowRight]));
        assert_eq!(app.world().resource::<Time<Fixed>>().elapsed(), elapsed);
    }
}
