//! Deterministic `wasmi` engine construction and eager mount-time module
//! validation.

use crate::error::WasmError;
use crate::policy::{WasmPolicy, is_wasi_namespace};
use kit_pack::manifest::PackId;
use sha2::{Digest, Sha256};
use wasmi::{CompilationMode, Config, EnforcedLimits, Engine, Module};
use wasmparser::{
    CompositeInnerType, ElementItems, Parser, Payload, TypeRef, Validator, WasmFeatures,
};

const WASM_BINARY_MAGIC: &[u8; 4] = b"\0asm";

/// Fuel charged per initial 64 KiB linear-memory page declared by a module.
const INIT_FUEL_PER_MEMORY_PAGE: u64 = 16;
/// Byte granularity for charging active/passive data segments and import/export names.
const INIT_FUEL_BYTES_PER_UNIT: u64 = 64;
/// Element granularity for charging table and element-segment fuel.
const INIT_FUEL_ELEMS_PER_UNIT: u64 = 16;

// Mirror `wasmi::EnforcedLimits::strict()` inside our pre-scan so modules
// violating strict compiler bounds are rejected BEFORE `wasmi::Module::new`
// allocates any entries in the shared engine's append-only code map.
const STRICT_MAX_GLOBALS: usize = 1_000;
const STRICT_MAX_FUNCTIONS: usize = 10_000;
const STRICT_MAX_TABLES: usize = 100;
const STRICT_MAX_MEMORIES: usize = 1;
const STRICT_MAX_ELEMENT_SEGMENTS: usize = 1_000;
const STRICT_MAX_DATA_SEGMENTS: usize = 1_000;
const STRICT_MAX_PARAMS: usize = 32;
const STRICT_MAX_RESULTS: usize = 32;
const STRICT_MIN_AVG_BYTES_THRESHOLD: u64 = 1_000;
const STRICT_MIN_AVG_BYTES_PER_FN: u64 = 40;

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

        // Enforce import allowlists, import/export count bounds, start-fn
        // policy, and compute static initialization fuel BEFORE calling
        // `wasmi::Module::new` so rejected modules never allocate entries in
        // wasmi's append-only engine code map.
        let PreScan {
            init_fuel,
            imports,
            exports,
        } = prescan_module(bytes, &self.policy)?;

        let module = Module::new(&self.inner, bytes).map_err(|err| WasmError::InvalidModule {
            message: err.to_string(),
        })?;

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

struct PreScan {
    init_fuel: u64,
    imports: Vec<ImportDecl>,
    exports: Vec<ExportDecl>,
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

/// Validates policy rules (import allowlist, import/export count limits,
/// `allow_start_fn`, and every `wasmi::EnforcedLimits::strict()` bound) and
/// computes deterministic instantiation fuel covering functions, import/export
/// name allocations, linear memory allocation, table allocation, globals, and
/// data/element segments before `wasmi::Module::new` runs.
fn prescan_module(bytes: &[u8], policy: &WasmPolicy) -> Result<PreScan, WasmError> {
    let mut init_fuel = 1u64;
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut total_globals = 0usize;
    let mut total_functions = 0usize;
    let mut total_tables = 0usize;
    let mut total_memories = 0usize;
    let mut defined_functions = 0u64;
    let mut code_body_bytes = 0u64;

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|err| WasmError::InvalidModule {
            message: err.to_string(),
        })?;
        match payload {
            Payload::TypeSection(reader) => {
                for rec_group in reader {
                    let rec_group = rec_group.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    for sub_ty in rec_group.into_types() {
                        if let CompositeInnerType::Func(func_ty) = sub_ty.composite_type.inner {
                            if func_ty.params().len() > STRICT_MAX_PARAMS {
                                return Err(WasmError::LimitExceeded {
                                    limit: "function parameter count",
                                    found: func_ty.params().len(),
                                    max: STRICT_MAX_PARAMS,
                                });
                            }
                            if func_ty.results().len() > STRICT_MAX_RESULTS {
                                return Err(WasmError::LimitExceeded {
                                    limit: "function result count",
                                    found: func_ty.results().len(),
                                    max: STRICT_MAX_RESULTS,
                                });
                            }
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader {
                    let import = import.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    if is_wasi_namespace(import.module) {
                        return Err(WasmError::DisallowedImport {
                            module: import.module.to_owned(),
                            name: import.name.to_owned(),
                            reason: "WASI imports are forbidden in kit-wasm".to_owned(),
                        });
                    }
                    if !policy.allowed_import_modules.contains(import.module) {
                        return Err(WasmError::DisallowedImport {
                            module: import.module.to_owned(),
                            name: import.name.to_owned(),
                            reason: "import module namespace is not in allowed_import_modules"
                                .to_owned(),
                        });
                    }
                    match import.ty {
                        TypeRef::Func(_) => total_functions += 1,
                        TypeRef::Table(_) => total_tables += 1,
                        TypeRef::Memory(_) => total_memories += 1,
                        TypeRef::Global(_) => total_globals += 1,
                        TypeRef::Tag(_) => {}
                    }
                    let name_bytes = import.module.len().saturating_add(import.name.len()) as u64;
                    init_fuel = init_fuel
                        .saturating_add(1)
                        .saturating_add(name_bytes / INIT_FUEL_BYTES_PER_UNIT);
                    imports.push(ImportDecl {
                        module: import.module.to_owned(),
                        name: import.name.to_owned(),
                    });
                    if imports.len() > policy.max_imports {
                        return Err(WasmError::LimitExceeded {
                            limit: "import count",
                            found: imports.len(),
                            max: policy.max_imports,
                        });
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    init_fuel = init_fuel
                        .saturating_add(1)
                        .saturating_add(export.name.len() as u64 / INIT_FUEL_BYTES_PER_UNIT);
                    exports.push(ExportDecl {
                        name: export.name.to_owned(),
                    });
                    if exports.len() > policy.max_exports {
                        return Err(WasmError::LimitExceeded {
                            limit: "export count",
                            found: exports.len(),
                            max: policy.max_exports,
                        });
                    }
                }
            }
            Payload::StartSection { .. } if !policy.allow_start_fn => {
                return Err(WasmError::InvalidModule {
                    message: "WebAssembly `start` functions are disabled by policy".to_owned(),
                });
            }
            Payload::FunctionSection(reader) => {
                let count = reader.count();
                total_functions = total_functions.saturating_add(count as usize);
                defined_functions = defined_functions.saturating_add(u64::from(count));
                if total_functions > STRICT_MAX_FUNCTIONS {
                    return Err(WasmError::LimitExceeded {
                        limit: "function count",
                        found: total_functions,
                        max: STRICT_MAX_FUNCTIONS,
                    });
                }
                init_fuel = init_fuel.saturating_add(u64::from(count));
            }
            Payload::MemorySection(reader) => {
                total_memories = total_memories.saturating_add(reader.count() as usize);
                if total_memories > STRICT_MAX_MEMORIES {
                    return Err(WasmError::LimitExceeded {
                        limit: "memory count",
                        found: total_memories,
                        max: STRICT_MAX_MEMORIES,
                    });
                }
                for mem in reader {
                    let mem = mem.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let page_cost = mem.initial.saturating_mul(INIT_FUEL_PER_MEMORY_PAGE);
                    init_fuel = init_fuel.saturating_add(1).saturating_add(page_cost);
                }
            }
            Payload::TableSection(reader) => {
                total_tables = total_tables.saturating_add(reader.count() as usize);
                if total_tables > STRICT_MAX_TABLES {
                    return Err(WasmError::LimitExceeded {
                        limit: "table count",
                        found: total_tables,
                        max: STRICT_MAX_TABLES,
                    });
                }
                for table in reader {
                    let table = table.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let elem_cost = table.ty.initial / INIT_FUEL_ELEMS_PER_UNIT;
                    init_fuel = init_fuel.saturating_add(1).saturating_add(elem_cost);
                }
            }
            Payload::GlobalSection(reader) => {
                let count = reader.count();
                total_globals = total_globals.saturating_add(count as usize);
                if total_globals > STRICT_MAX_GLOBALS {
                    return Err(WasmError::LimitExceeded {
                        limit: "global count",
                        found: total_globals,
                        max: STRICT_MAX_GLOBALS,
                    });
                }
                init_fuel = init_fuel.saturating_add(u64::from(count));
            }
            Payload::DataSection(reader) => {
                let count = reader.count() as usize;
                if count > STRICT_MAX_DATA_SEGMENTS {
                    return Err(WasmError::LimitExceeded {
                        limit: "data segment count",
                        found: count,
                        max: STRICT_MAX_DATA_SEGMENTS,
                    });
                }
                for seg in reader {
                    let seg = seg.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let cost =
                        1u64.saturating_add(seg.data.len() as u64 / INIT_FUEL_BYTES_PER_UNIT);
                    init_fuel = init_fuel.saturating_add(cost);
                }
            }
            Payload::ElementSection(reader) => {
                let count = reader.count() as usize;
                if count > STRICT_MAX_ELEMENT_SEGMENTS {
                    return Err(WasmError::LimitExceeded {
                        limit: "element segment count",
                        found: count,
                        max: STRICT_MAX_ELEMENT_SEGMENTS,
                    });
                }
                for elem in reader {
                    let elem = elem.map_err(|err| WasmError::InvalidModule {
                        message: err.to_string(),
                    })?;
                    let count = match elem.items {
                        ElementItems::Functions(r) => u64::from(r.count()),
                        ElementItems::Expressions(_, r) => u64::from(r.count()),
                    };
                    let cost = 1u64.saturating_add(count / INIT_FUEL_ELEMS_PER_UNIT);
                    init_fuel = init_fuel.saturating_add(cost);
                }
            }
            Payload::CodeSectionEntry(body) => {
                code_body_bytes = code_body_bytes.saturating_add(body.range().len() as u64);
            }
            _ => {}
        }
    }

    if total_globals > STRICT_MAX_GLOBALS {
        return Err(WasmError::LimitExceeded {
            limit: "global count",
            found: total_globals,
            max: STRICT_MAX_GLOBALS,
        });
    }
    if total_functions > STRICT_MAX_FUNCTIONS {
        return Err(WasmError::LimitExceeded {
            limit: "function count",
            found: total_functions,
            max: STRICT_MAX_FUNCTIONS,
        });
    }
    if total_tables > STRICT_MAX_TABLES {
        return Err(WasmError::LimitExceeded {
            limit: "table count",
            found: total_tables,
            max: STRICT_MAX_TABLES,
        });
    }
    if total_memories > STRICT_MAX_MEMORIES {
        return Err(WasmError::LimitExceeded {
            limit: "memory count",
            found: total_memories,
            max: STRICT_MAX_MEMORIES,
        });
    }
    if code_body_bytes >= STRICT_MIN_AVG_BYTES_THRESHOLD && defined_functions > 0 {
        let avg = code_body_bytes / defined_functions;
        if avg < STRICT_MIN_AVG_BYTES_PER_FN {
            return Err(WasmError::InvalidModule {
                message: format!(
                    "average function body size ({avg} bytes) is below strict minimum of \
                     {STRICT_MIN_AVG_BYTES_PER_FN} bytes"
                ),
            });
        }
    }

    Ok(PreScan {
        init_fuel,
        imports,
        exports,
    })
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
