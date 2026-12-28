//! Capability-gated, namespace-enforcing, bounded command buffers.
//!
//! Instead of mutating live game state directly from hooks, scripts, or WASM
//! providers, mods emit typed commands into a [`CommandBuffer`]. Every push
//! checks:
//! 1. Buffer capacity (`max_commands`),
//! 2. Required capability against the pack's granted [`CapabilitySet`], and
//! 3. `<pack_id>:` state-key ownership via [`kit_state::StateKey`] (unless the
//!    pack holds an explicit cross-pack capability).

use kit_pack::manifest::PackId;
use kit_state::StateKey;
use std::collections::BTreeSet;
use std::fmt;

/// Capabilities actively granted to one executing pack (intersection of what
/// the host offers and what the pack declared in `mod.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySet {
    caps: BTreeSet<String>,
}

impl CapabilitySet {
    /// Empty capability set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes the granted capabilities for a pack by intersecting
    /// `host_caps` with `pack_declared_caps`.
    #[must_use]
    pub fn granted(host_caps: &BTreeSet<String>, pack_declared_caps: &BTreeSet<String>) -> Self {
        let caps = host_caps
            .intersection(pack_declared_caps)
            .cloned()
            .collect();
        Self { caps }
    }

    /// Grants a single capability directly (useful in tests or trusted roots).
    pub fn insert(&mut self, capability: impl Into<String>) {
        self.caps.insert(capability.into());
    }

    /// Whether `capability` is granted.
    #[must_use]
    pub fn contains(&self, capability: &str) -> bool {
        self.caps.contains(capability)
    }

    /// All granted capability names in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.caps.iter().map(String::as_str)
    }
}

/// Game-defined authorization policy for one command type `C`.
pub trait CommandPolicy {
    /// Capability required to emit this command, or `None` if always allowed.
    fn required_capability(&self) -> Option<&str>;

    /// If this command mutates a namespaced mod state key (`<pack_id>:<name>`),
    /// returns that key so [`CommandBuffer`] validates syntax and ownership.
    fn state_key(&self) -> Option<&str> {
        None
    }

    /// Optional capability name that permits mutating a foreign pack's state
    /// namespace (default: `None`, so packs may only write their own keys).
    fn cross_pack_state_capability(&self) -> Option<&str> {
        None
    }
}

/// One authorized command paired with its emitting pack and layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEnvelope<C> {
    /// Load-order layer of the emitting pack.
    pub layer: usize,
    /// Emitting pack identifier.
    pub pack: PackId,
    /// Game-defined command payload.
    pub command: C,
}

/// Failure emitting a command into a [`CommandBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandError {
    /// Buffer reached its deterministic `max_commands` limit.
    BufferFull {
        /// Configured maximum commands.
        limit: usize,
    },
    /// Emitting pack lacked a required capability.
    MissingCapability {
        /// Emitting pack id.
        pack: PackId,
        /// Required capability name.
        capability: String,
    },
    /// Command targeted an invalid `<pack_id>:<name>` state key.
    InvalidStateKey {
        /// Emitting pack id.
        pack: PackId,
        /// Rejected key string.
        key: String,
        /// Validation reason from `kit-state`.
        reason: String,
    },
    /// Pack attempted to write another pack's `<pack_id>:` namespace without
    /// the cross-pack capability.
    ForeignNamespace {
        /// Emitting pack id.
        pack: PackId,
        /// Owner pack named in the key.
        owner: String,
        /// Full key string.
        key: String,
    },
    /// Active event dispatch exceeded `RuntimeBudget::max_commands_per_event`.
    EventLimitExceeded {
        /// Configured per-event command limit.
        limit: usize,
    },
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferFull { limit } => {
                write!(f, "command buffer full (limit {limit} commands)")
            }
            Self::MissingCapability { pack, capability } => {
                write!(f, "pack `{pack}` lacks required capability `{capability}`")
            }
            Self::InvalidStateKey { pack, key, reason } => {
                write!(f, "pack `{pack}` used invalid state key `{key}`: {reason}")
            }
            Self::ForeignNamespace { pack, owner, key } => {
                write!(
                    f,
                    "pack `{pack}` cannot write foreign state key `{key}` owned by `{owner}`"
                )
            }
            Self::EventLimitExceeded { limit } => {
                write!(f, "event dispatch exceeded limit of {limit} commands")
            }
        }
    }
}

impl std::error::Error for CommandError {}

/// Bounded, capability-gated queue of deterministic commands emitted during a
/// tick or event dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBuffer<C> {
    max_commands: usize,
    entries: Vec<CommandEnvelope<C>>,
}

impl<C> CommandBuffer<C> {
    /// Creates an empty command buffer holding at most `max_commands` entries.
    #[must_use]
    pub fn new(max_commands: usize) -> Self {
        Self {
            max_commands,
            entries: Vec::new(),
        }
    }

    /// Configured maximum number of commands.
    #[must_use]
    pub const fn max_commands(&self) -> usize {
        self.max_commands
    }

    /// Number of currently queued commands.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the buffer contains no commands.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Queued commands in deterministic emission order.
    #[must_use]
    pub fn entries(&self) -> &[CommandEnvelope<C>] {
        &self.entries
    }

    /// Validates and appends `command` emitted by `pack` at `layer` under
    /// `granted` capabilities.
    ///
    /// # Errors
    ///
    /// [`CommandError`] if capacity is exhausted, a required capability is
    /// missing, or a state key is malformed or owned by another pack.
    pub fn push(
        &mut self,
        layer: usize,
        pack: &PackId,
        granted: &CapabilitySet,
        command: C,
    ) -> Result<(), CommandError>
    where
        C: CommandPolicy,
    {
        if self.entries.len() >= self.max_commands {
            return Err(CommandError::BufferFull {
                limit: self.max_commands,
            });
        }
        if let Some(cap) = command.required_capability()
            && !granted.contains(cap)
        {
            return Err(CommandError::MissingCapability {
                pack: pack.clone(),
                capability: cap.to_owned(),
            });
        }
        if let Some(raw_key) = command.state_key() {
            let parsed = StateKey::parse(raw_key).map_err(|err| CommandError::InvalidStateKey {
                pack: pack.clone(),
                key: raw_key.to_owned(),
                reason: err.to_string(),
            })?;
            if parsed.pack_id() != pack.as_str() {
                let allowed_cross = command
                    .cross_pack_state_capability()
                    .is_some_and(|cap| granted.contains(cap));
                if !allowed_cross {
                    return Err(CommandError::ForeignNamespace {
                        pack: pack.clone(),
                        owner: parsed.pack_id().to_owned(),
                        key: raw_key.to_owned(),
                    });
                }
            }
        }
        self.entries.push(CommandEnvelope {
            layer,
            pack: pack.clone(),
            command,
        });
        Ok(())
    }

    /// Drains all queued commands in deterministic emission order so the game
    /// can apply them at a tick boundary.
    pub fn drain(&mut self) -> Vec<CommandEnvelope<C>> {
        std::mem::take(&mut self.entries)
    }

    /// Discards all queued commands (for example when rolling back a faulted
    /// event dispatch).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
