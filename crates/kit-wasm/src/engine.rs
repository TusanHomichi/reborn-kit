//! Deterministic `wasmi` engine construction and eager mount-time module
//! validation.

use crate::error::WasmError;
use crate::policy::{WasmPolicy, is_wasi_namespace};
use kit_pack::manifest::PackId;
use sha2::{Digest, Sha256};
use wasmi::{CompilationMode, Config, EnforcedLimits, Engine, Module};
use wasmparser::{DataKind, ElementItems, ElementKind, Parser, Payload, Validator, WasmFeatures};

const WASM_BINARY_MAGIC: &[u8; 4] = b"\0asm";

/// Fuel charged per initial 64 KiB linear-memory page declared by a module.
const INIT_FUEL_PER_MEMORY_PAGE: u64 = 16;
/// Byte granularity for charging active data-segment initialization fuel.
const INIT_FUEL_BYTES_PER_UNIT: u64 = 64;
/// Element granularity for charging table and active element-segment fuel.
const INIT_FUEL_ELEMS_PER_UNIT: u64 = 16;

/// One import declared by a [`CompiledModule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    /// Import module namespace.
    pub module: String,
    /// Import item name.
    pub name: String,
}

/// One export declared by a [`CompiledModule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDecl {
    /// Export name.
    pub name: String,
}

/// Shared deterministic WebAssembly engine configured with strict sandbox
/// policies.
///
/// Cheap to clone (`Arc`-backed inside `wasmi`) and safe to share across
/// compiled modules and threads.
#[derive(Debug, Clone)]
pub struct WasmEngine {
    pub(crate) inner: Engine,
    policy: WasmPolicy,
}

impl WasmEngine {
    /// Creates a new sandboxed engine enforcing `policy`.
    ///
    /// # Errors
    ///
    /// Returns [`WasmError::InvalidConfig`] if `policy` contains invalid bounds
    /// or attempts to allow a WASI namespace.
    pub fn new(policy: WasmPolicy) -> Result<Self, WasmError> {
        policy.validate()?;
        let mut cfg = Config::default();
        cfg.consume_fuel(true);
        cfg.compilation_mode(CompilationMode::Eager);
        cfg.ignore_custom_sections(true);
        cfg.allow_start_fn(policy.allow_start_fn);
        cfg.enforced_limits(EnforcedLimits::strict());
        cfg.set_max_recursion_depth(policy.max_recursion_depth);
        let min_stack = policy.max_stack_height_bytes.min(1024);
        cfg.set_min_stack_height(min_stack);
        cfg.set_max_stack_height(policy.max_stack_height_bytes);

        // Strict deterministic core feature profile: core MVP plus standard
        // Rust wasm32-unknown-unknown proposals; no multi-memory, reference
        // types, tail calls, extended const, custom page sizes, or wide
        // arithmetic.
        cfg.wasm_mutable_global(true);
        cfg.wasm_sign_extension(true);
        cfg.wasm_saturating_float_to_int(policy.allow_floats);
        cfg.wasm_multi_value(true);
        cfg.wasm_bulk_memory(true);
        cfg.wasm_multi_memory(false);
        cfg.wasm_reference_types(false);
        cfg.wasm_tail_call(false);
        cfg.wasm_extended_const(false);
        cfg.wasm_custom_page_sizes(false);
        cfg.wasm_wide_arithmetic(false);
        cfg.floats(policy.allow_floats);

        Ok(Self {
            inner: Engine::new(&cfg),
            policy,
        })
    }

    /// Active engine policy.
    #[must_use]
    pub const fn policy(&self) -> &WasmPolicy {
        &self.policy
    }

    /// Validates, eagerly compiles, and fingerprints binary `.wasm` bytes owned
    /// by `owner` at load-order `layer`.
    ///
    /// # Errors
    ///
    /// - [`WasmError::ModuleTooLarge`] if `bytes.len() > policy.max_module_bytes`.
    /// - [`WasmError::InvalidModule`] if `bytes` is not valid binary WASM or
    ///   violates engine feature/compilation limits.
    /// - [`WasmError::DisallowedImport`] if any import uses WASI or a namespace
    ///   outside [`WasmPolicy::allowed_import_modules`].
    /// - [`WasmError::LimitExceeded`] if import or export counts exceed policy.
    pub fn compile(
        &self,
        owner: PackId,
        layer: usize,
        bytes: &[u8],
    ) -> Result<CompiledModule, WasmError> {
        if bytes.len() > self.policy.max_module_bytes {
            return Err(WasmError::ModuleTooLarge {
                size: bytes.len(),
                limit: self.policy.max_module_bytes,
            });
        }
        if bytes.len() < WASM_BINARY_MAGIC.len() || &bytes[..4] != WASM_BINARY_MAGIC {
            return Err(WasmError::InvalidModule {
                message: "expected binary WebAssembly magic header (\\0asm)".to_owned(),
            });
        }

        // Enforce the exact allowed WasmFeatures profile independently of Cargo
        // feature unification on `wasmi` (so another crate enabling `wasmi`'s
        // `default`, `memory64`, or `simd` features can never widen this sandbox).
        let strict_features = strict_wasm_features(self.policy.allow_floats);
        Validator::new_with_features(strict_features)
            .validate_all(bytes)
            .map_err(|err| WasmError::InvalidModule {
                message: err.to_string(),
            })?;

        let init_fuel = compute_init_fuel(bytes)?;

        let module = Module::new(&self.inner, bytes).map_err(|err| WasmError::InvalidModule {
            message: err.to_string(),
        })?;

        let mut imports = Vec::new();
        for import in module.imports() {
            let mod_ns = import.module();
            let name = import.name();
            if is_wasi_namespace(mod_ns) {
                return Err(WasmError::DisallowedImport {
                    module: mod_ns.to_owned(),
                    name: name.to_owned(),
                    reason: "WASI imports are forbidden in kit-wasm".to_owned(),
                });
            }
            if !self.policy.allowed_import_modules.contains(mod_ns) {
                return Err(WasmError::DisallowedImport {
                    module: mod_ns.to_owned(),
                    name: name.to_owned(),
                    reason: "import module namespace is not in allowed_import_modules".to_owned(),
                });
            }
            imports.push(ImportDecl {
                module: mod_ns.to_owned(),
                name: name.to_owned(),
            });
            if imports.len() > self.policy.max_imports {
                return Err(WasmError::LimitExceeded {
                    limit: "import count",
                    found: imports.len(),
                    max: self.policy.max_imports,
                });
            }
        }

        let mut exports = Vec::new();
        for export in module.exports() {
            exports.push(ExportDecl {
                name: export.name().to_owned(),
            });
            if exports.len() > self.policy.max_exports {
                return Err(WasmError::LimitExceeded {
                    limit: "export count",
                    found: exports.len(),
                    max: self.policy.max_exports,
                });
            }
        }

        let sha256: [u8; 32] = Sha256::digest(bytes).into();
        Ok(CompiledModule {
            owner,
            layer,
            sha256,
            init_fuel,
            inner: module,
            imports,
            exports,
        })
    }
}

/// Exact `wasmparser::WasmFeatures` profile enforced at compile time regardless
/// of any Cargo feature unification on `wasmi`.
fn strict_wasm_features(allow_floats: bool) -> WasmFeatures {
    let mut features = WasmFeatures::empty();
    features.set(WasmFeatures::MUTABLE_GLOBAL, true);
    features.set(WasmFeatures::SIGN_EXTENSION, true);
    features.set(WasmFeatures::MULTI_VALUE, true);
    features.set(WasmFeatures::BULK_MEMORY, true);
    features.set(WasmFeatures::SATURATING_FLOAT_TO_INT, allow_floats);
    features.set(WasmFeatures::FLOATS, allow_floats);
    features
}

/// Computes deterministic instantiation fuel covering linear memory allocation,
/// table allocation, globals, and active data/element segment initialization
/// that `wasmi` performs prior to executing any `start` function.
fn compute_init_fuel(bytes: &[u8]) -> Result<u64, WasmError> {
    let mut fuel = 1u64;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|err| WasmError::InvalidModule {
            message: err.to_string(),
        })?;
        match payload {
            Payload::MemorySection(reader) => {
                for mem in reader {
                    let mem = mem.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let page_cost = mem.initial.saturating_mul(INIT_FUEL_PER_MEMORY_PAGE);
                    fuel = fuel.saturating_add(1).saturating_add(page_cost);
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    let table = table.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let elem_cost = table.ty.initial / INIT_FUEL_ELEMS_PER_UNIT;
                    fuel = fuel.saturating_add(1).saturating_add(elem_cost);
                }
            }
            Payload::GlobalSection(reader) => {
                fuel = fuel.saturating_add(u64::from(reader.count()));
            }
            Payload::DataSection(reader) => {
                for seg in reader {
                    let seg = seg.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let cost = match seg.kind {
                        DataKind::Active { .. } => {
                            1u64.saturating_add(seg.data.len() as u64 / INIT_FUEL_BYTES_PER_UNIT)
                        }
                        DataKind::Passive => 1,
                    };
                    fuel = fuel.saturating_add(cost);
                }
            }
            Payload::ElementSection(reader) => {
                for elem in reader {
                    let elem = elem.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let cost = match elem.kind {
                        ElementKind::Active { .. } => {
                            let count = match elem.items {
                                ElementItems::Functions(r) => u64::from(r.count()),
                                ElementItems::Expressions(_, r) => u64::from(r.count()),
                            };
                            1u64.saturating_add(count / INIT_FUEL_ELEMS_PER_UNIT)
                        }
                        ElementKind::Passive | ElementKind::Declared => 1,
                    };
                    fuel = fuel.saturating_add(cost);
                }
            }
            _ => {}
        }
    }
    Ok(fuel)
}

/// Eagerly validated and compiled WebAssembly module tagged with its owning
/// pack, load-order layer, static initialization fuel cost, and SHA-256 digest.
#[derive(Debug, Clone)]
pub struct CompiledModule {
    owner: PackId,
    layer: usize,
    sha256: [u8; 32],
    init_fuel: u64,
    pub(crate) inner: Module,
    imports: Vec<ImportDecl>,
    exports: Vec<ExportDecl>,
}

impl CompiledModule {
    /// Owning pack identifier.
    #[must_use]
    pub const fn owner(&self) -> &PackId {
        &self.owner
    }

    /// Load-order layer index of the owning pack.
    #[must_use]
    pub const fn layer(&self) -> usize {
        self.layer
    }

    /// SHA-256 digest of the raw `.wasm` binary bytes.
    #[must_use]
    pub const fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    /// Deterministic initialization fuel charged during instantiation for
    /// declared memories, tables, globals, and data/element segments.
    #[must_use]
    pub const fn init_fuel(&self) -> u64 {
        self.init_fuel
    }

    /// Declared imports validated against [`WasmPolicy::allowed_import_modules`].
    #[must_use]
    pub fn imports(&self) -> &[ImportDecl] {
        &self.imports
    }

    /// Declared exports of this module.
    #[must_use]
    pub fn exports(&self) -> &[ExportDecl] {
        &self.exports
    }

    /// Whether the module exports an item named `name`.
    #[must_use]
    pub fn has_export(&self, name: &str) -> bool {
        self.exports.iter().any(|e| e.name == name)
    }
}
