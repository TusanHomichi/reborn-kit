//! Host-function registration, mandatory fuel accounting, capability gating,
//! and bounded guest linear-memory access.

use crate::engine::WasmEngine;
use crate::error::{WasmError, WasmHostTrap};
use kit_pack::manifest::PackId;
use kit_runtime::CapabilitySet;
use wasmi::errors::{LimiterError, MemoryError, TableError};
use wasmi::{Caller, Extern, Linker, ResourceLimiter, WasmRet, WasmTy};

/// Resource limiter enforcing memory, table, and instance bounds while
/// preserving [`MemoryError::OutOfFuel`] and [`TableError::OutOfFuel`] even
/// when `trap_on_grow_failure` is enabled.
pub(crate) struct KitResourceLimiter {
    pub(crate) max_memory_bytes: usize,
    pub(crate) max_table_elements: usize,
    pub(crate) trap_on_grow_failure: bool,
}

impl ResourceLimiter for KitResourceLimiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        let allow = desired <= self.max_memory_bytes && maximum.is_none_or(|max| desired <= max);
        if !allow && self.trap_on_grow_failure {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(allow)
    }

    fn memory_grow_failed(&mut self, error: &MemoryError) -> Result<(), LimiterError> {
        if matches!(error, MemoryError::OutOfFuel { .. }) {
            return Ok(());
        }
        if self.trap_on_grow_failure {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(())
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        let allow = desired <= self.max_table_elements && maximum.is_none_or(|max| desired <= max);
        if !allow && self.trap_on_grow_failure {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(allow)
    }

    fn table_grow_failed(&mut self, error: &TableError) -> Result<(), LimiterError> {
        if matches!(error, TableError::OutOfFuel { .. }) {
            return Ok(());
        }
        if self.trap_on_grow_failure {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(())
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }
}

/// Per-instance host state stored inside `wasmi::Store`.
pub(crate) struct WasmHostState<S> {
    pub(crate) store_limits: KitResourceLimiter,
    pub(crate) owner: PackId,
    pub(crate) layer: usize,
    pub(crate) granted: CapabilitySet,
    pub(crate) max_host_io_bytes: usize,
    pub(crate) io_bytes_used: usize,
    pub(crate) host_calls: u64,
    pub(crate) user: S,
}

/// Authoritative host execution context passed into every [`HostLinker`]
/// callback.
///
/// Exposes the calling pack's verified identity, granted capabilities, user
/// host state, fuel charging, and bounds/budget-checked linear memory helpers.
pub struct HostCaller<'a, S> {
    inner: Caller<'a, WasmHostState<S>>,
}

impl<'a, S> HostCaller<'a, S> {
    pub(crate) fn new(inner: Caller<'a, WasmHostState<S>>) -> Self {
        Self { inner }
    }

    /// Authoritative owning pack id of the calling module.
    #[must_use]
    pub fn owner(&self) -> &PackId {
        &self.inner.data().owner
    }

    /// Load-order layer index of the calling module.
    #[must_use]
    pub fn layer(&self) -> usize {
        self.inner.data().layer
    }

    /// Capabilities granted to the calling pack.
    #[must_use]
    pub fn granted(&self) -> &CapabilitySet {
        &self.inner.data().granted
    }

    /// Shared reference to the game's host state.
    #[must_use]
    pub fn user(&self) -> &S {
        &self.inner.data().user
    }

    /// Mutable reference to the game's host state.
    pub fn user_mut(&mut self) -> &mut S {
        &mut self.inner.data_mut().user
    }

    /// Verifies that the calling pack holds `capability`, trapping with
    /// [`WasmHostTrap::MissingCapability`] if absent.
    pub fn require_capability(&self, capability: &str) -> Result<(), WasmHostTrap> {
        if self.inner.data().granted.contains(capability) {
            Ok(())
        } else {
            Err(WasmHostTrap::MissingCapability {
                pack: self.inner.data().owner.clone(),
                capability: capability.to_owned(),
            })
        }
    }

    /// Deducts `cost` fuel from the running store, failing with
    /// [`WasmHostTrap::OutOfFuel`] if insufficient fuel remains.
    pub fn charge_fuel(&mut self, cost: u64) -> Result<(), WasmHostTrap> {
        let remaining = self.inner.get_fuel().map_err(|_| WasmHostTrap::OutOfFuel)?;
        if remaining < cost {
            let _ = self.inner.set_fuel(0);
            return Err(WasmHostTrap::OutOfFuel);
        }
        self.inner
            .set_fuel(remaining - cost)
            .map_err(|_| WasmHostTrap::OutOfFuel)
    }

    /// Reads `len` bytes from exported linear memory `memory_name` at `ptr`,
    /// enforcing per-call `max_host_io_bytes`, linear-memory bounds, and
    /// byte-proportional fuel accounting (`1 + len / 64`).
    pub fn read_memory(
        &mut self,
        memory_name: &str,
        ptr: u32,
        len: u32,
    ) -> Result<Vec<u8>, WasmHostTrap> {
        let len_usize = len as usize;
        let fuel_cost = 1u64.saturating_add(u64::from(len) / 64);
        self.charge_fuel(fuel_cost)?;
        self.charge_io_bytes(len_usize)?;

        let Some(Extern::Memory(mem)) = self.inner.get_export(memory_name) else {
            return Err(WasmHostTrap::MemoryOutOfBounds {
                ptr,
                len,
                memory_len: 0,
            });
        };
        let data = mem.data(&self.inner);
        let start = ptr as usize;
        let end = start.checked_add(len_usize).filter(|&e| e <= data.len());
        let Some(end) = end else {
            return Err(WasmHostTrap::MemoryOutOfBounds {
                ptr,
                len,
                memory_len: data.len(),
            });
        };
        Ok(data[start..end].to_vec())
    }

    /// Reads a UTF-8 string from exported linear memory `memory_name` at
    /// `ptr..ptr+len`.
    pub fn read_utf8(
        &mut self,
        memory_name: &str,
        ptr: u32,
        len: u32,
    ) -> Result<String, WasmHostTrap> {
        let bytes = self.read_memory(memory_name, ptr, len)?;
        String::from_utf8(bytes).map_err(|_| WasmHostTrap::InvalidUtf8)
    }

    /// Writes `bytes` into exported linear memory `memory_name` at `ptr`,
    /// enforcing per-call `max_host_io_bytes`, bounds, and fuel accounting.
    pub fn write_memory(
        &mut self,
        memory_name: &str,
        ptr: u32,
        bytes: &[u8],
    ) -> Result<(), WasmHostTrap> {
        let len_u32 = u32::try_from(bytes.len()).map_err(|_| WasmHostTrap::IoLimitExceeded {
            attempted: bytes.len(),
            limit: self.inner.data().max_host_io_bytes,
        })?;
        let fuel_cost = 1u64.saturating_add(u64::from(len_u32) / 64);
        self.charge_fuel(fuel_cost)?;
        self.charge_io_bytes(bytes.len())?;

        let Some(Extern::Memory(mem)) = self.inner.get_export(memory_name) else {
            return Err(WasmHostTrap::MemoryOutOfBounds {
                ptr,
                len: len_u32,
                memory_len: 0,
            });
        };
        let start = ptr as usize;
        let mem_len = mem.data(&self.inner).len();
        let Some(end) = start.checked_add(bytes.len()).filter(|&e| e <= mem_len) else {
            return Err(WasmHostTrap::MemoryOutOfBounds {
                ptr,
                len: len_u32,
                memory_len: mem_len,
            });
        };
        mem.data_mut(&mut self.inner)[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn charge_io_bytes(&mut self, additional: usize) -> Result<(), WasmHostTrap> {
        let state = self.inner.data_mut();
        let attempted = state.io_bytes_used.saturating_add(additional);
        if attempted > state.max_host_io_bytes {
            return Err(WasmHostTrap::IoLimitExceeded {
                attempted,
                limit: state.max_host_io_bytes,
            });
        }
        state.io_bytes_used = attempted;
        Ok(())
    }
}

mod sealed {
    use super::{HostLinker, WasmError};

    /// Unconstructible token outside `kit-wasm` preventing downstream callers
    /// from invoking `register_on` directly even through generic `HostFunc`
    /// bounds.
    pub struct RegisterToken(pub(super) ());

    pub trait SealedHostFunc<S, Params, Results>: Send + Sync + 'static {
        fn register_on(
            self,
            _token: RegisterToken,
            linker: &mut HostLinker<S>,
            module: &str,
            name: &str,
            step_cost: u64,
            required_capability: Option<&'static str>,
        ) -> Result<(), WasmError>;
    }
}

/// Sealed trait implemented for host closures taking
/// `(HostCaller<'_, S>, P0, ...)` (up to 8 Wasm parameters) and returning
/// `Result<R, WasmHostTrap>`.
///
/// Sealed with a private registration token so downstream crates cannot
/// implement this trait or bypass [`HostLinker::func_wrap`]'s mandatory
/// non-zero `step_cost`, namespace allowlist, and capability checks:
///
/// ```compile_fail
/// use kit_wasm::{HostFunc, HostLinker};
///
/// fn bypass<F: HostFunc<(), (), ()>>(f: F, linker: &mut HostLinker<()>) {
///     let _ = f.register_on(linker, "evil", "bypass", 0, None);
/// }
/// ```
pub trait HostFunc<S, Params, Results>: sealed::SealedHostFunc<S, Params, Results> {}

impl<T, S, Params, Results> HostFunc<S, Params, Results> for T where
    T: sealed::SealedHostFunc<S, Params, Results>
{
}

fn prepare_host_call<S>(
    caller: &mut Caller<'_, WasmHostState<S>>,
    step_cost: u64,
    required_capability: Option<&'static str>,
) -> Result<(), wasmi::Error> {
    let remaining = caller
        .get_fuel()
        .map_err(|_| wasmi::Error::host(WasmHostTrap::OutOfFuel))?;
    if remaining < step_cost {
        let _ = caller.set_fuel(0);
        return Err(wasmi::Error::host(WasmHostTrap::OutOfFuel));
    }
    caller
        .set_fuel(remaining - step_cost)
        .map_err(|_| wasmi::Error::host(WasmHostTrap::OutOfFuel))?;
    caller.data_mut().host_calls = caller.data().host_calls.saturating_add(1);
    if let Some(cap) = required_capability
        && !caller.data().granted.contains(cap)
    {
        return Err(wasmi::Error::host(WasmHostTrap::MissingCapability {
            pack: caller.data().owner.clone(),
            capability: cap.to_owned(),
        }));
    }
    Ok(())
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

macro_rules! impl_host_func {
    ($($param:ident : $ty:ident),*) => {
        impl<S, $($ty,)* R, F> sealed::SealedHostFunc<S, ($($ty,)*), R> for F
        where
            S: 'static,
            $($ty: WasmTy,)*
            Result<R, wasmi::Error>: WasmRet,
            F: Fn(HostCaller<'_, S>, $($ty),*) -> Result<R, WasmHostTrap> + Send + Sync + 'static,
        {
            fn register_on(
                self,
                _token: sealed::RegisterToken,
                linker: &mut HostLinker<S>,
                module: &str,
                name: &str,
                step_cost: u64,
                required_capability: Option<&'static str>,
            ) -> Result<(), WasmError> {
                linker
                    .inner
                    .func_wrap(
                        module,
                        name,
                        move |mut caller: Caller<'_, WasmHostState<S>>, $($param: $ty),*|
                              -> Result<R, wasmi::Error> {
                            prepare_host_call(&mut caller, step_cost, required_capability)?;
                            // Catch panics before crossing wasmi's non-unwinding
                            // handler boundary so a panicking host callback
                            // traps and poisons the instance cleanly instead of
                            // aborting the entire process.
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                (self)(HostCaller::new(caller), $($param),*)
                            })) {
                                Ok(res) => res.map_err(wasmi::Error::host),
                                Err(payload) => Err(wasmi::Error::host(WasmHostTrap::Message(
                                    format!(
                                        "host callback panicked: {}",
                                        panic_payload_message(payload.as_ref())
                                    ),
                                ))),
                            }
                        },
                    )
                    .map_err(|err| WasmError::InvalidConfig {
                        message: format!("failed to register host import `{module}.{name}`: {err}"),
                    })?;
                Ok(())
            }
        }
    };
}

impl_host_func!();
impl_host_func!(a0: P0);
impl_host_func!(a0: P0, a1: P1);
impl_host_func!(a0: P0, a1: P1, a2: P2);
impl_host_func!(a0: P0, a1: P1, a2: P2, a3: P3);
impl_host_func!(a0: P0, a1: P1, a2: P2, a3: P3, a4: P4);
impl_host_func!(a0: P0, a1: P1, a2: P2, a3: P3, a4: P4, a5: P5);
impl_host_func!(a0: P0, a1: P1, a2: P2, a3: P3, a4: P4, a5: P5, a6: P6);
impl_host_func!(a0: P0, a1: P1, a2: P2, a3: P3, a4: P4, a5: P5, a6: P6, a7: P7);

/// Registry of sandboxed host functions exposed to instantiated WASM modules.
///
/// Every registered host function declares a non-zero `step_cost` charged
/// automatically against the active store's fuel before execution.
pub struct HostLinker<S> {
    pub(crate) inner: Linker<WasmHostState<S>>,
    engine: WasmEngine,
}

impl<S: 'static> HostLinker<S> {
    /// Creates an empty host linker bound to `engine`.
    #[must_use]
    pub fn new(engine: &WasmEngine) -> Self {
        Self {
            inner: Linker::new(&engine.inner),
            engine: engine.clone(),
        }
    }

    /// Registers a host function under `(module, name)` with mandatory non-zero
    /// `step_cost` fuel accounting.
    ///
    /// # Errors
    ///
    /// Returns [`WasmError::InvalidConfig`] if `step_cost == 0`, if `module` is
    /// not in `engine.policy().allowed_import_modules`, or if `(module, name)`
    /// was already registered.
    pub fn func_wrap<Params, Results, F>(
        &mut self,
        module: &str,
        name: &str,
        step_cost: u64,
        func: F,
    ) -> Result<&mut Self, WasmError>
    where
        F: HostFunc<S, Params, Results>,
    {
        self.register_impl(module, name, step_cost, None, func)
    }

    /// Registers a capability-gated host function under `(module, name)`.
    ///
    /// Before `func` executes, `step_cost` fuel is deducted and the calling
    /// pack's [`CapabilitySet`] is checked for `required_capability`.
    ///
    /// # Errors
    ///
    /// Returns [`WasmError::InvalidConfig`] on zero `step_cost`, disallowed
    /// module namespace, or duplicate registration.
    pub fn func_wrap_capable<Params, Results, F>(
        &mut self,
        module: &str,
        name: &str,
        required_capability: &'static str,
        step_cost: u64,
        func: F,
    ) -> Result<&mut Self, WasmError>
    where
        F: HostFunc<S, Params, Results>,
    {
        self.register_impl(module, name, step_cost, Some(required_capability), func)
    }

    fn register_impl<Params, Results, F>(
        &mut self,
        module: &str,
        name: &str,
        step_cost: u64,
        required_capability: Option<&'static str>,
        func: F,
    ) -> Result<&mut Self, WasmError>
    where
        F: HostFunc<S, Params, Results>,
    {
        if step_cost == 0 {
            return Err(WasmError::InvalidConfig {
                message: format!("host import `{module}.{name}` must declare step_cost >= 1"),
            });
        }
        if !self.engine.policy().allowed_import_modules.contains(module) {
            return Err(WasmError::InvalidConfig {
                message: format!(
                    "host import module `{module}` is not in engine allowed_import_modules"
                ),
            });
        }
        func.register_on(
            sealed::RegisterToken(()),
            self,
            module,
            name,
            step_cost,
            required_capability,
        )?;
        Ok(self)
    }

    pub(crate) fn engine(&self) -> &WasmEngine {
        &self.engine
    }
}
