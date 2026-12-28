//! Typed sandbox, validation, fuel, capability, and trap errors for `kit-wasm`.

use kit_pack::manifest::PackId;
use std::fmt;

/// Typed host-side trap returned from a [`crate::HostLinker`] callback.
///
/// Converted into structured [`WasmError`] variants when execution unwinds out
/// of [`crate::WasmInstance::call`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmHostTrap {
    /// Host call or guest memory transfer exhausted the active fuel budget.
    OutOfFuel,
    /// Calling pack lacked a required capability.
    MissingCapability {
        /// Authoritative owning pack id.
        pack: PackId,
        /// Missing capability name.
        capability: String,
    },
    /// Guest pointer/length range fell outside linear memory bounds or the
    /// named memory export was missing.
    MemoryOutOfBounds {
        /// Requested byte offset.
        ptr: u32,
        /// Requested byte length.
        len: u32,
        /// Available linear memory size in bytes (`0` if memory is absent).
        memory_len: usize,
    },
    /// Per-call host linear-memory I/O byte budget exceeded.
    IoLimitExceeded {
        /// Attempted cumulative I/O bytes.
        attempted: usize,
        /// Configured per-call byte limit.
        limit: usize,
    },
    /// Guest bytes were not valid UTF-8.
    InvalidUtf8,
    /// Game-specific host callback failure message.
    Message(String),
}

impl fmt::Display for WasmHostTrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfFuel => f.write_str("host call exhausted fuel budget"),
            Self::MissingCapability { pack, capability } => {
                write!(f, "pack `{pack}` lacks required capability `{capability}`")
            }
            Self::MemoryOutOfBounds {
                ptr,
                len,
                memory_len,
            } => write!(
                f,
                "guest memory access [{ptr}..+{len}] out of bounds (memory size {memory_len})"
            ),
            Self::IoLimitExceeded { attempted, limit } => {
                write!(
                    f,
                    "host memory I/O ({attempted} bytes) exceeded per-call limit of {limit} bytes"
                )
            }
            Self::InvalidUtf8 => f.write_str("guest string is not valid UTF-8"),
            Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for WasmHostTrap {}
impl wasmi::errors::HostError for WasmHostTrap {}

/// Structured error produced while configuring, compiling, instantiating, or
/// executing a sandboxed WebAssembly module.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmError {
    /// Engine policy or resource limit configuration was invalid.
    InvalidConfig {
        /// Explanation of the invalid setting.
        message: String,
    },
    /// Raw `.wasm` binary exceeded `WasmPolicy::max_module_bytes`.
    ModuleTooLarge {
        /// Observed module size in bytes.
        size: usize,
        /// Configured maximum size in bytes.
        limit: usize,
    },
    /// Module failed binary magic, validation, or compilation checks.
    InvalidModule {
        /// Validation or compilation error text.
        message: String,
    },
    /// Module declared an import outside `WasmPolicy::allowed_import_modules`
    /// or a forbidden WASI namespace.
    DisallowedImport {
        /// Import module namespace.
        module: String,
        /// Import item name.
        name: String,
        /// Why the import was rejected.
        reason: String,
    },
    /// Module exceeded a static count limit (imports, exports, etc.).
    LimitExceeded {
        /// Name of the exceeded bound.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Module belonged to a different [`crate::WasmEngine`] instance.
    EngineMismatch,
    /// Instantiation failed (missing import, memory/table limit, etc.).
    InstantiationFailed {
        /// Underlying instantiation error text.
        message: String,
        /// Fuel consumed before instantiation failed.
        fuel_used: u64,
    },
    /// Exported function or memory was not present in the instance.
    MissingExport {
        /// Requested export name.
        name: String,
    },
    /// Exported function signature did not match the requested host types.
    SignatureMismatch {
        /// Export name.
        name: String,
        /// Mismatch detail.
        detail: String,
    },
    /// Execution exhausted its fuel budget (either in WASM or in a host call).
    OutOfFuel {
        /// Exact fuel consumed before exhaustion.
        fuel_used: u64,
    },
    /// Guest executed a WebAssembly trap (unreachable, integer divide by zero,
    /// stack overflow, out-of-bounds memory access, etc.).
    Trap {
        /// Optional WebAssembly trap code name.
        code: Option<String>,
        /// Diagnostic trap message.
        message: String,
        /// Exact fuel consumed before trapping.
        fuel_used: u64,
    },
    /// Guest called a capability-gated host import without the capability.
    MissingCapability {
        /// Authoritative owning pack id.
        pack: PackId,
        /// Missing capability name.
        capability: String,
        /// Exact fuel consumed before trapping.
        fuel_used: u64,
    },
    /// Host or guest memory access fell outside exported linear memory bounds.
    MemoryOutOfBounds {
        /// Requested offset.
        ptr: u32,
        /// Requested byte length.
        len: u32,
        /// Exported memory size in bytes.
        memory_len: usize,
        /// Exact fuel consumed before trapping (`0` for direct host reads/writes).
        fuel_used: u64,
    },
    /// Per-call host linear-memory I/O byte limit was exceeded.
    IoLimitExceeded {
        /// Attempted cumulative bytes.
        attempted: usize,
        /// Configured per-call limit.
        limit: usize,
        /// Exact fuel consumed before trapping.
        fuel_used: u64,
    },
    /// Host callback returned a game-defined trap or UTF-8 decode failure.
    HostTrap {
        /// Trap message.
        message: String,
        /// Exact fuel consumed before trapping.
        fuel_used: u64,
    },
    /// Instance previously trapped or ran out of fuel and cannot be called
    /// again; re-instantiate from the [`crate::CompiledModule`] to recover.
    InstancePoisoned,
}

impl WasmError {
    /// Returns the fuel consumed before this error occurred (`0` for compile,
    /// config, export-lookup, and poisoned-instance errors).
    #[must_use]
    pub const fn fuel_used(&self) -> u64 {
        match self {
            Self::InstantiationFailed { fuel_used, .. }
            | Self::OutOfFuel { fuel_used }
            | Self::Trap { fuel_used, .. }
            | Self::MissingCapability { fuel_used, .. }
            | Self::MemoryOutOfBounds { fuel_used, .. }
            | Self::IoLimitExceeded { fuel_used, .. }
            | Self::HostTrap { fuel_used, .. } => *fuel_used,
            Self::InvalidConfig { .. }
            | Self::ModuleTooLarge { .. }
            | Self::InvalidModule { .. }
            | Self::DisallowedImport { .. }
            | Self::LimitExceeded { .. }
            | Self::EngineMismatch
            | Self::MissingExport { .. }
            | Self::SignatureMismatch { .. }
            | Self::InstancePoisoned => 0,
        }
    }
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { message } => write!(f, "invalid wasm configuration: {message}"),
            Self::ModuleTooLarge { size, limit } => {
                write!(f, "wasm module size {size} exceeds limit of {limit} bytes")
            }
            Self::InvalidModule { message } => write!(f, "invalid wasm module: {message}"),
            Self::DisallowedImport {
                module,
                name,
                reason,
            } => write!(f, "disallowed wasm import `{module}.{name}`: {reason}"),
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "wasm {limit} ({found}) exceeds maximum of {max}")
            }
            Self::EngineMismatch => {
                f.write_str("compiled module belongs to a different WasmEngine")
            }
            Self::InstantiationFailed { message, fuel_used } => {
                write!(
                    f,
                    "wasm instantiation failed after {fuel_used} fuel: {message}"
                )
            }
            Self::MissingExport { name } => write!(f, "missing wasm export `{name}`"),
            Self::SignatureMismatch { name, detail } => {
                write!(f, "wasm export `{name}` signature mismatch: {detail}")
            }
            Self::OutOfFuel { fuel_used } => {
                write!(f, "wasm execution ran out of fuel after {fuel_used} fuel")
            }
            Self::Trap {
                code,
                message,
                fuel_used,
            } => match code {
                Some(code) => write!(f, "wasm trapped ({code}) after {fuel_used} fuel: {message}"),
                None => write!(f, "wasm trapped after {fuel_used} fuel: {message}"),
            },
            Self::MissingCapability {
                pack,
                capability,
                fuel_used,
            } => write!(
                f,
                "pack `{pack}` lacks required capability `{capability}` (after {fuel_used} fuel)"
            ),
            Self::MemoryOutOfBounds {
                ptr,
                len,
                memory_len,
                ..
            } => write!(
                f,
                "guest memory access [{ptr}..+{len}] out of bounds (memory size {memory_len})"
            ),
            Self::IoLimitExceeded {
                attempted, limit, ..
            } => write!(
                f,
                "host memory I/O ({attempted} bytes) exceeded per-call limit of {limit} bytes"
            ),
            Self::HostTrap { message, fuel_used } => {
                write!(f, "wasm host trap after {fuel_used} fuel: {message}")
            }
            Self::InstancePoisoned => {
                f.write_str("wasm instance is poisoned after a prior trap; re-instantiate first")
            }
        }
    }
}

impl std::error::Error for WasmError {}
