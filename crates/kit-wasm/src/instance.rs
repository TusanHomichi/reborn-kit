//! Instantiated sandboxed WASM modules with fuel accounting, `StoreLimits`,
//! and fail-closed trap poisoning.

use crate::engine::{CompiledModule, WasmEngine};
use crate::error::{WasmError, WasmHostTrap};
use crate::host::{HostLinker, WasmHostState};
use crate::policy::WasmLimits;
use kit_pack::manifest::PackId;
use kit_runtime::CapabilitySet;
use wasmi::{
    Engine, Extern, Instance, Store, StoreLimitsBuilder, TrapCode, WasmParams, WasmResults,
};

/// Successful invocation outcome carrying the return value, exact fuel used,
/// and number of host calls performed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOutcome<T> {
    /// Return value from the exported WASM function.
    pub value: T,
    /// Total fuel consumed (WASM instructions + host-call fuel + I/O fuel).
    pub fuel_used: u64,
    /// Number of host imports invoked during this call.
    pub host_calls: u64,
}

/// Live sandboxed instance of a [`CompiledModule`] backed by a dedicated
/// `wasmi::Store` with fuel metering and `StoreLimits`.
///
/// Any runtime trap or fuel exhaustion poisons the instance so partially
/// mutated guest linear memory or globals cannot affect subsequent calls.
pub struct WasmInstance<S> {
    store: Store<WasmHostState<S>>,
    instance: Instance,
    limits: WasmLimits,
    module_sha256: [u8; 32],
    instantiation_fuel_used: u64,
    poisoned: bool,
}

impl<S: 'static> WasmInstance<S> {
    /// Instantiates `module` under `engine` and `linker` with authoritative
    /// `granted` capabilities, `limits`, and initial host state `user`.
    ///
    /// # Errors
    ///
    /// Returns [`WasmError::EngineMismatch`] if `module` or `linker` belongs to
    /// a different engine, or [`WasmError::OutOfFuel`] /
    /// [`WasmError::InstantiationFailed`] / trap errors if instantiation fails.
    pub fn instantiate(
        engine: &WasmEngine,
        module: &CompiledModule,
        linker: &HostLinker<S>,
        granted: CapabilitySet,
        limits: WasmLimits,
        user: S,
    ) -> Result<Self, WasmError> {
        if !Engine::same(&engine.inner, module.inner.engine())
            || !Engine::same(&engine.inner, &linker.engine().inner)
        {
            return Err(WasmError::EngineMismatch);
        }

        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.max_memory_bytes)
            .table_elements(limits.max_table_elements)
            .instances(1)
            .memories(1)
            .tables(1)
            .trap_on_grow_failure(limits.trap_on_grow_failure)
            .build();

        let state = WasmHostState {
            store_limits,
            owner: module.owner().clone(),
            layer: module.layer(),
            granted,
            max_host_io_bytes: limits.max_host_io_bytes,
            io_bytes_used: 0,
            host_calls: 0,
            user,
        };

        let init_fuel = module.init_fuel();
        if limits.instantiation_fuel < init_fuel {
            return Err(WasmError::OutOfFuel {
                fuel_used: limits.instantiation_fuel,
            });
        }
        let start_fuel_budget = limits.instantiation_fuel - init_fuel;

        let mut store = Store::new(&engine.inner, state);
        store.limiter(|s| &mut s.store_limits);
        store
            .set_fuel(start_fuel_budget)
            .map_err(|err| WasmError::InvalidConfig {
                message: format!("failed to set instantiation fuel: {err}"),
            })?;

        let instance = match linker
            .inner
            .instantiate_and_start(&mut store, &module.inner)
        {
            Ok(instance) => instance,
            Err(err) => {
                let start_used = start_fuel_budget.saturating_sub(store.get_fuel().unwrap_or(0));
                let fuel_used = init_fuel.saturating_add(start_used);
                return Err(classify_instantiation_error(err, fuel_used));
            }
        };

        let start_used = start_fuel_budget.saturating_sub(store.get_fuel().unwrap_or(0));
        let instantiation_fuel_used = init_fuel.saturating_add(start_used);

        Ok(Self {
            store,
            instance,
            limits,
            module_sha256: *module.sha256(),
            instantiation_fuel_used,
            poisoned: false,
        })
    }

    /// Invokes exported function `export` with `params` under the configured
    /// [`WasmLimits::call_fuel`] budget.
    pub fn call<Params, Results>(
        &mut self,
        export: &str,
        params: Params,
    ) -> Result<CallOutcome<Results>, WasmError>
    where
        Params: WasmParams,
        Results: WasmResults,
    {
        self.call_with_fuel(export, params, self.limits.call_fuel)
    }

    /// Invokes exported function `export` with `params` under an explicit
    /// `fuel_budget` (for example the remaining slice of a shared per-tick
    /// simulation budget).
    ///
    /// On any trap or fuel exhaustion, marks this instance poisoned and returns
    /// an error whose [`WasmError::fuel_used`] reports the exact fuel spent.
    pub fn call_with_fuel<Params, Results>(
        &mut self,
        export: &str,
        params: Params,
        fuel_budget: u64,
    ) -> Result<CallOutcome<Results>, WasmError>
    where
        Params: WasmParams,
        Results: WasmResults,
    {
        if self.poisoned {
            return Err(WasmError::InstancePoisoned);
        }

        let func = self.instance.get_func(&self.store, export).ok_or_else(|| {
            WasmError::MissingExport {
                name: export.to_owned(),
            }
        })?;
        let typed = func.typed::<Params, Results>(&self.store).map_err(|err| {
            WasmError::SignatureMismatch {
                name: export.to_owned(),
                detail: err.to_string(),
            }
        })?;

        {
            let data = self.store.data_mut();
            data.io_bytes_used = 0;
            data.host_calls = 0;
        }
        self.store
            .set_fuel(fuel_budget)
            .map_err(|err| WasmError::InvalidConfig {
                message: format!("failed to set call fuel: {err}"),
            })?;

        // Poison BEFORE entering guest/host execution and clear only on clean
        // return so an unwinding panic caught by the embedder cannot leave
        // partially mutated guest state callable.
        self.poisoned = true;
        match typed.call(&mut self.store, params) {
            Ok(value) => {
                self.poisoned = false;
                let fuel_used = fuel_budget.saturating_sub(self.store.get_fuel().unwrap_or(0));
                let host_calls = self.store.data().host_calls;
                Ok(CallOutcome {
                    value,
                    fuel_used,
                    host_calls,
                })
            }
            Err(err) => {
                let fuel_used = fuel_budget.saturating_sub(self.store.get_fuel().unwrap_or(0));
                Err(classify_call_error(err, fuel_used))
            }
        }
    }

    /// Reads `len` bytes from exported linear memory `memory_name` at `ptr`
    /// between calls (subject to `WasmLimits::max_host_io_bytes`).
    pub fn read_memory(&self, memory_name: &str, ptr: u32, len: u32) -> Result<Vec<u8>, WasmError> {
        if self.poisoned {
            return Err(WasmError::InstancePoisoned);
        }
        let len_usize = len as usize;
        if len_usize > self.limits.max_host_io_bytes {
            return Err(WasmError::IoLimitExceeded {
                attempted: len_usize,
                limit: self.limits.max_host_io_bytes,
                fuel_used: 0,
            });
        }
        let Some(Extern::Memory(mem)) = self.instance.get_export(&self.store, memory_name) else {
            return Err(WasmError::MissingExport {
                name: memory_name.to_owned(),
            });
        };
        let data = mem.data(&self.store);
        let start = ptr as usize;
        let Some(end) = start.checked_add(len_usize).filter(|&e| e <= data.len()) else {
            return Err(WasmError::MemoryOutOfBounds {
                ptr,
                len,
                memory_len: data.len(),
                fuel_used: 0,
            });
        };
        Ok(data[start..end].to_vec())
    }

    /// Writes `bytes` into exported linear memory `memory_name` at `ptr`
    /// between calls (subject to `WasmLimits::max_host_io_bytes`).
    pub fn write_memory(
        &mut self,
        memory_name: &str,
        ptr: u32,
        bytes: &[u8],
    ) -> Result<(), WasmError> {
        if self.poisoned {
            return Err(WasmError::InstancePoisoned);
        }
        if bytes.len() > self.limits.max_host_io_bytes {
            return Err(WasmError::IoLimitExceeded {
                attempted: bytes.len(),
                limit: self.limits.max_host_io_bytes,
                fuel_used: 0,
            });
        }
        let Some(Extern::Memory(mem)) = self.instance.get_export(&self.store, memory_name) else {
            return Err(WasmError::MissingExport {
                name: memory_name.to_owned(),
            });
        };
        let len_u32 = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let mem_len = mem.data(&self.store).len();
        let start = ptr as usize;
        let Some(end) = start.checked_add(bytes.len()).filter(|&e| e <= mem_len) else {
            return Err(WasmError::MemoryOutOfBounds {
                ptr,
                len: len_u32,
                memory_len: mem_len,
                fuel_used: 0,
            });
        };
        mem.data_mut(&mut self.store)[start..end].copy_from_slice(bytes);
        Ok(())
    }

    /// Whether this instance has been poisoned by a runtime trap or fuel
    /// exhaustion.
    #[must_use]
    pub const fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Fuel consumed during instantiation (including any `start` function).
    #[must_use]
    pub const fn instantiation_fuel_used(&self) -> u64 {
        self.instantiation_fuel_used
    }

    /// Owning pack identifier.
    #[must_use]
    pub fn owner(&self) -> &PackId {
        &self.store.data().owner
    }

    /// Load-order layer index.
    #[must_use]
    pub fn layer(&self) -> usize {
        self.store.data().layer
    }

    /// SHA-256 digest of the compiled module binary.
    #[must_use]
    pub const fn module_sha256(&self) -> &[u8; 32] {
        &self.module_sha256
    }

    /// Shared reference to the game's host state.
    #[must_use]
    pub fn user(&self) -> &S {
        &self.store.data().user
    }

    /// Mutable reference to the game's host state.
    pub fn user_mut(&mut self) -> &mut S {
        &mut self.store.data_mut().user
    }
}

fn classify_host_trap(trap: &WasmHostTrap, fuel_used: u64) -> WasmError {
    match trap {
        WasmHostTrap::OutOfFuel => WasmError::OutOfFuel { fuel_used },
        WasmHostTrap::MissingCapability { pack, capability } => WasmError::MissingCapability {
            pack: pack.clone(),
            capability: capability.clone(),
            fuel_used,
        },
        WasmHostTrap::MemoryOutOfBounds {
            ptr,
            len,
            memory_len,
        } => WasmError::MemoryOutOfBounds {
            ptr: *ptr,
            len: *len,
            memory_len: *memory_len,
            fuel_used,
        },
        WasmHostTrap::IoLimitExceeded { attempted, limit } => WasmError::IoLimitExceeded {
            attempted: *attempted,
            limit: *limit,
            fuel_used,
        },
        WasmHostTrap::InvalidUtf8 => WasmError::HostTrap {
            message: trap.to_string(),
            fuel_used,
        },
        WasmHostTrap::Message(message) => WasmError::HostTrap {
            message: message.clone(),
            fuel_used,
        },
    }
}

fn classify_call_error(err: wasmi::Error, fuel_used: u64) -> WasmError {
    if let Some(host_trap) = err.downcast_ref::<WasmHostTrap>() {
        return classify_host_trap(host_trap, fuel_used);
    }
    if let Some(code) = err.as_trap_code() {
        if code == TrapCode::OutOfFuel {
            return WasmError::OutOfFuel { fuel_used };
        }
        return WasmError::Trap {
            code: Some(format!("{code:?}")),
            message: err.to_string(),
            fuel_used,
        };
    }
    match err.kind() {
        wasmi::errors::ErrorKind::Fuel(wasmi::errors::FuelError::OutOfFuel { .. })
        | wasmi::errors::ErrorKind::Memory(wasmi::errors::MemoryError::OutOfFuel { .. })
        | wasmi::errors::ErrorKind::Table(wasmi::errors::TableError::OutOfFuel { .. }) => {
            WasmError::OutOfFuel { fuel_used }
        }
        _ => WasmError::Trap {
            code: None,
            message: err.to_string(),
            fuel_used,
        },
    }
}

fn classify_instantiation_error(err: wasmi::Error, fuel_used: u64) -> WasmError {
    if let Some(host_trap) = err.downcast_ref::<WasmHostTrap>() {
        return classify_host_trap(host_trap, fuel_used);
    }
    if err.as_trap_code() == Some(TrapCode::OutOfFuel) {
        return WasmError::OutOfFuel { fuel_used };
    }
    WasmError::InstantiationFailed {
        message: err.to_string(),
        fuel_used,
    }
}
