//! Deterministic, fuel- and memory-bounded WebAssembly sandbox for replaceable
//! mod subsystems.
//!
//! `kit-wasm` wraps `wasmi` with a strict, game-agnostic sandbox profile:
//!
//! - **No WASI**: modules can only import host functions explicitly allowed by
//!   [`WasmPolicy::allowed_import_modules`] and registered in [`HostLinker`].
//! - **Deterministic execution**: eager compilation, Wasm 3.0 deterministic
//!   NaN canonicalization, `libm` math, B-tree internals, no SIMD/threads/memory64,
//!   and floating-point instructions disabled by default (opt-in via
//!   [`WasmPolicy::allow_floats`]).
//! - **Bounded resources**: fuel metering on both instantiation and calls,
//!   mandatory non-zero host-call fuel costs, linear memory and table limits via
//!   a custom `ResourceLimiter`, stack/recursion limits, and per-call host I/O byte caps.
//! - **Authoritative pack identity & capabilities**: every host callback receives
//!   a [`HostCaller`] carrying the owning [`PackId`](kit_pack::manifest::PackId),
//!   load-order layer, and granted [`CapabilitySet`](kit_runtime::CapabilitySet).
//! - **Fail-closed poisoning**: any trap or fuel exhaustion poisons the
//!   [`WasmInstance`] so partially mutated guest state cannot leak into later calls.

mod engine;
mod error;
mod host;
mod instance;
mod policy;

pub use engine::{CompiledModule, ExportDecl, ImportDecl, WasmEngine};
pub use error::{WasmError, WasmHostTrap};
pub use host::{HostCaller, HostFunc, HostLinker};
pub use instance::{CallOutcome, WasmInstance};
pub use policy::{WasmLimits, WasmPolicy};
pub use wasmi::{WasmParams, WasmResults, WasmTy};
