//! Engine compilation policies and per-instance execution limits for `kit-wasm`.

use crate::error::WasmError;
use std::collections::BTreeSet;

/// Engine-wide sandbox and determinism policy used when constructing a
/// [`crate::WasmEngine`] and validating modules at mount time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmPolicy {
    /// Whether floating-point (`f32`/`f64`) instructions and types are allowed.
    ///
    /// Defaults to `false` for pure integer determinism. When enabled, `kit-wasm`
    /// compiles `wasmi` with the Wasm 3.0 `deterministic` profile and `libm`.
    pub allow_floats: bool,
    /// Whether WebAssembly `start` functions are allowed during instantiation.
    ///
    /// Defaults to `false` so modules cannot run hidden work at mount time;
    /// when enabled, execution is still strictly bounded by
    /// [`WasmLimits::instantiation_fuel`].
    pub allow_start_fn: bool,
    /// Maximum nested WASM call-stack depth before trapping deterministically.
    pub max_recursion_depth: usize,
    /// Maximum WASM value-stack size in bytes before trapping deterministically.
    pub max_stack_height_bytes: usize,
    /// Maximum raw `.wasm` binary size in bytes accepted by
    /// [`crate::WasmEngine::compile`].
    pub max_module_bytes: usize,
    /// Maximum number of imports declared by a single module.
    pub max_imports: usize,
    /// Maximum number of exports declared by a single module.
    pub max_exports: usize,
    /// Explicit allowlist of import module namespaces that compiled modules may
    /// reference (e.g. `"game"` or `"kit"`).
    ///
    /// Empty by default (pure compute modules with zero imports). WASI
    /// namespaces (`wasi_*` / `wasi:*`) are always rejected even if added here.
    pub allowed_import_modules: BTreeSet<String>,
}

impl Default for WasmPolicy {
    fn default() -> Self {
        Self {
            allow_floats: false,
            allow_start_fn: false,
            max_recursion_depth: 64,
            max_stack_height_bytes: 64 * 1024,
            max_module_bytes: 2 * 1024 * 1024,
            max_imports: 128,
            max_exports: 128,
            allowed_import_modules: BTreeSet::new(),
        }
    }
}

impl WasmPolicy {
    /// Returns a copy of this policy with `namespace` added to
    /// [`Self::allowed_import_modules`].
    #[must_use]
    pub fn allow_import_module(mut self, namespace: impl Into<String>) -> Self {
        self.allowed_import_modules.insert(namespace.into());
        self
    }

    /// Validates configuration invariants before constructing an engine.
    pub(crate) fn validate(&self) -> Result<(), WasmError> {
        if self.max_recursion_depth == 0 {
            return Err(WasmError::InvalidConfig {
                message: "max_recursion_depth must be at least 1".to_owned(),
            });
        }
        if self.max_stack_height_bytes < 1024 {
            return Err(WasmError::InvalidConfig {
                message: "max_stack_height_bytes must be at least 1024 bytes".to_owned(),
            });
        }
        if self.max_module_bytes == 0 {
            return Err(WasmError::InvalidConfig {
                message: "max_module_bytes must be greater than 0".to_owned(),
            });
        }
        for ns in &self.allowed_import_modules {
            if is_wasi_namespace(ns) {
                return Err(WasmError::InvalidConfig {
                    message: format!("WASI import namespace `{ns}` is forbidden in kit-wasm"),
                });
            }
        }
        Ok(())
    }
}

/// Returns `true` for WASI module namespace prefixes (`wasi_*` or `wasi:*`).
#[must_use]
pub(crate) fn is_wasi_namespace(module: &str) -> bool {
    let lower = module.to_ascii_lowercase();
    lower == "wasi" || lower.starts_with("wasi_") || lower.starts_with("wasi:")
}

/// Per-instance memory, table, fuel, and host-I/O resource limits enforced by
/// [`crate::WasmInstance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmLimits {
    /// Maximum linear memory size in bytes (e.g. `1024 * 1024` = 16 Wasm pages).
    pub max_memory_bytes: usize,
    /// Maximum number of elements in a WebAssembly table.
    pub max_table_elements: usize,
    /// Maximum fuel permitted during instantiation (including any `start` fn).
    pub instantiation_fuel: u64,
    /// Default fuel budget per [`crate::WasmInstance::call`] invocation.
    pub call_fuel: u64,
    /// Maximum cumulative bytes read or written across host linear-memory
    /// helpers during a single guest call.
    pub max_host_io_bytes: usize,
    /// Whether failed `memory.grow`/`table.grow` operations (exceeding
    /// [`Self::max_memory_bytes`], [`Self::max_table_elements`], or the
    /// module's own declared maximum) should trap rather than returning `-1`.
    ///
    /// Fuel exhaustion during growth always reports [`crate::WasmError::OutOfFuel`]
    /// regardless of this setting. Requests that fail architectural validation
    /// before consulting the resource limiter (such as growing by `u32::MAX`
    /// pages) still return `-1` per the core WebAssembly specification.
    pub trap_on_grow_failure: bool,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 1024 * 1024,
            max_table_elements: 1024,
            instantiation_fuel: 100_000,
            call_fuel: 100_000,
            max_host_io_bytes: 64 * 1024,
            trap_on_grow_failure: false,
        }
    }
}
