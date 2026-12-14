//! Headless Bevy 0.20.1 app configuration and GPU adapter verification.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use bevy::app::PluginGroupBuilder;
use bevy::gilrs::GilrsPlugin;
use bevy::log::LogPlugin;
use bevy::prelude::*;
use bevy::render::RenderPlugin;
use bevy::render::pipelined_rendering::PipelinedRenderingPlugin;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::settings::{Backends, WgpuSettings};
use bevy::time::TimeUpdateStrategy;
use bevy::window::{ExitCondition, WindowPlugin};
use bevy::winit::WinitPlugin;
use serde::{Deserialize, Serialize};
use wgpu_types::{Backend as WgpuBackend, DeviceType as WgpuDeviceType};

use crate::HostError;
use crate::display::DisplayOutputTarget;
use crate::readback::{StagingLayout, checked_staging_layout};

/// Default fixed simulation rate (60 Hz) matching retro console timing.
///
/// Bevy defaults `Time::<Fixed>` to 64 Hz; headless hosts configure 60 Hz
/// explicitly so fixed-timestep consumers never drift +6.67%.
pub const DEFAULT_FIXED_HZ: f64 = 60.0;

/// Default wall-clock timeout bounding failed pipeline settling or GPU readback.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Typed wgpu graphics backend captured in an [`AdapterReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdapterBackend {
    /// Stub no-op backend (`wgpu_types::Backend::Noop`).
    Noop,
    /// Vulkan API (`wgpu_types::Backend::Vulkan`).
    Vulkan,
    /// Apple Metal API (`wgpu_types::Backend::Metal`).
    Metal,
    /// Direct3D 12 API (`wgpu_types::Backend::Dx12`).
    Dx12,
    /// OpenGL / OpenGL ES / WebGL2 API (`wgpu_types::Backend::Gl`).
    Gl,
    /// Browser WebGPU API (`wgpu_types::Backend::BrowserWebGpu`).
    BrowserWebGpu,
}

impl AdapterBackend {
    /// All known wgpu backend variants.
    pub const ALL: [Self; 6] = [
        Self::Noop,
        Self::Vulkan,
        Self::Metal,
        Self::Dx12,
        Self::Gl,
        Self::BrowserWebGpu,
    ];

    /// Returns the canonical PascalCase backend name for evidence and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Noop => "Noop",
            Self::Vulkan => "Vulkan",
            Self::Metal => "Metal",
            Self::Dx12 => "Dx12",
            Self::Gl => "Gl",
            Self::BrowserWebGpu => "BrowserWebGpu",
        }
    }
}

impl fmt::Display for AdapterBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<WgpuBackend> for AdapterBackend {
    fn from(backend: WgpuBackend) -> Self {
        match backend {
            WgpuBackend::Noop => Self::Noop,
            WgpuBackend::Vulkan => Self::Vulkan,
            WgpuBackend::Metal => Self::Metal,
            WgpuBackend::Dx12 => Self::Dx12,
            WgpuBackend::Gl => Self::Gl,
            WgpuBackend::BrowserWebGpu => Self::BrowserWebGpu,
        }
    }
}

impl From<AdapterBackend> for WgpuBackend {
    fn from(backend: AdapterBackend) -> Self {
        match backend {
            AdapterBackend::Noop => Self::Noop,
            AdapterBackend::Vulkan => Self::Vulkan,
            AdapterBackend::Metal => Self::Metal,
            AdapterBackend::Dx12 => Self::Dx12,
            AdapterBackend::Gl => Self::Gl,
            AdapterBackend::BrowserWebGpu => Self::BrowserWebGpu,
        }
    }
}

/// Typed wgpu physical device class captured in an [`AdapterReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdapterDeviceType {
    /// Other or unknown physical device class (`wgpu_types::DeviceType::Other`).
    Other,
    /// Integrated GPU with shared memory (`wgpu_types::DeviceType::IntegratedGpu`).
    IntegratedGpu,
    /// Discrete GPU with dedicated memory (`wgpu_types::DeviceType::DiscreteGpu`).
    DiscreteGpu,
    /// Virtual or hosted GPU (`wgpu_types::DeviceType::VirtualGpu`).
    VirtualGpu,
    /// CPU/software renderer (`wgpu_types::DeviceType::Cpu`).
    Cpu,
}

impl AdapterDeviceType {
    /// All known wgpu physical device type variants.
    pub const ALL: [Self; 5] = [
        Self::Other,
        Self::IntegratedGpu,
        Self::DiscreteGpu,
        Self::VirtualGpu,
        Self::Cpu,
    ];

    /// Returns the canonical PascalCase device type name for evidence and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Other => "Other",
            Self::IntegratedGpu => "IntegratedGpu",
            Self::DiscreteGpu => "DiscreteGpu",
            Self::VirtualGpu => "VirtualGpu",
            Self::Cpu => "Cpu",
        }
    }
}

impl fmt::Display for AdapterDeviceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<WgpuDeviceType> for AdapterDeviceType {
    fn from(device_type: WgpuDeviceType) -> Self {
        match device_type {
            WgpuDeviceType::Other => Self::Other,
            WgpuDeviceType::IntegratedGpu => Self::IntegratedGpu,
            WgpuDeviceType::DiscreteGpu => Self::DiscreteGpu,
            WgpuDeviceType::VirtualGpu => Self::VirtualGpu,
            WgpuDeviceType::Cpu => Self::Cpu,
        }
    }
}

impl From<AdapterDeviceType> for WgpuDeviceType {
    fn from(device_type: AdapterDeviceType) -> Self {
        match device_type {
            AdapterDeviceType::Other => Self::Other,
            AdapterDeviceType::IntegratedGpu => Self::IntegratedGpu,
            AdapterDeviceType::DiscreteGpu => Self::DiscreteGpu,
            AdapterDeviceType::VirtualGpu => Self::VirtualGpu,
            AdapterDeviceType::Cpu => Self::Cpu,
        }
    }
}

/// GPU adapter selection and verification policy for headless runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterPolicy {
    /// Require a Vulkan CPU/software fallback adapter (e.g. Mesa lavapipe).
    ///
    /// Used for deterministic Linux verification captures.
    SoftwareVulkan,
    /// Request the current platform's software fallback adapter via
    /// [`Self::wgpu_settings`] (DX12 WARP on Windows, Vulkan CPU elsewhere),
    /// and accept either `Vulkan` or `Dx12` CPU receipts cross-platform in
    /// [`Self::accepts`] and [`AdapterReceipt::verify`]. Rejects hardware GPUs,
    /// other backends, and `Noop`.
    PlatformFallback,
    /// Allow any real platform adapter (e.g. macOS Metal or interactive GPU).
    /// Still rejects the stub `Noop` backend.
    Auto,
}

impl AdapterPolicy {
    /// Produces the [`WgpuSettings`] matching this policy.
    #[must_use]
    pub fn wgpu_settings(self) -> WgpuSettings {
        match self {
            Self::SoftwareVulkan => WgpuSettings {
                backends: Some(Backends::VULKAN),
                force_fallback_adapter: true,
                ..default()
            },
            Self::PlatformFallback => {
                #[cfg(target_os = "windows")]
                let backends = Some(Backends::DX12);
                #[cfg(not(target_os = "windows"))]
                let backends = Some(Backends::VULKAN);
                WgpuSettings {
                    backends,
                    force_fallback_adapter: true,
                    ..default()
                }
            }
            Self::Auto => WgpuSettings {
                force_fallback_adapter: false,
                ..default()
            },
        }
    }

    /// Returns whether an adapter with typed `backend` and `device_type`
    /// satisfies this policy.
    #[must_use]
    pub const fn accepts(self, backend: AdapterBackend, device_type: AdapterDeviceType) -> bool {
        match self {
            Self::SoftwareVulkan => {
                matches!(backend, AdapterBackend::Vulkan)
                    && matches!(device_type, AdapterDeviceType::Cpu)
            }
            Self::PlatformFallback => {
                matches!(backend, AdapterBackend::Vulkan | AdapterBackend::Dx12)
                    && matches!(device_type, AdapterDeviceType::Cpu)
            }
            Self::Auto => match backend {
                AdapterBackend::Vulkan
                | AdapterBackend::Metal
                | AdapterBackend::Dx12
                | AdapterBackend::Gl
                | AdapterBackend::BrowserWebGpu => true,
                AdapterBackend::Noop => false,
            },
        }
    }
}

/// Captured provenance of the GPU adapter chosen by wgpu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterReceipt {
    /// Adapter name reported by the driver.
    pub name: String,
    /// Typed wgpu graphics backend.
    pub backend: AdapterBackend,
    /// Typed wgpu physical device class.
    pub device_type: AdapterDeviceType,
    /// Driver name reported by wgpu.
    #[serde(default)]
    pub driver: String,
    /// Driver info string reported by wgpu.
    #[serde(default)]
    pub driver_info: String,
}

impl AdapterReceipt {
    /// Captures provenance fields from Bevy's [`RenderAdapterInfo`].
    #[must_use]
    pub fn from_adapter_info(info: &RenderAdapterInfo) -> Self {
        Self {
            name: info.name.clone(),
            backend: AdapterBackend::from(info.backend),
            device_type: AdapterDeviceType::from(info.device_type),
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
        }
    }

    /// Verifies that the selected adapter satisfies `policy`, failing closed on
    /// silent fallback to hardware GPUs, wrong backends, or `Noop`.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::AdapterMismatch`] when the adapter does not match `policy`.
    pub fn verify(&self, policy: AdapterPolicy) -> Result<(), HostError> {
        if policy.accepts(self.backend, self.device_type) {
            Ok(())
        } else {
            Err(HostError::AdapterMismatch {
                policy,
                name: self.name.clone(),
                backend: self.backend.as_str().to_owned(),
                device_type: self.device_type.as_str().to_owned(),
            })
        }
    }
}

/// Configuration for a headless offscreen Bevy 0.20.1 host.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct HeadlessConfig {
    /// Offscreen display width in pixels (non-zero).
    pub width: NonZeroU32,
    /// Offscreen display height in pixels (non-zero).
    pub height: NonZeroU32,
    /// Fixed update frequency in Hertz. Each tick must fit one virtual time update.
    pub fixed_hz: f64,
    /// GPU adapter selection and verification policy.
    pub adapter: AdapterPolicy,
    /// Wall-clock timeout for pipeline preparation and readback polling.
    pub timeout: Duration,
}

impl HeadlessConfig {
    /// Creates a deterministic 60 Hz software-Vulkan configuration with the
    /// default 30-second timeout.
    #[must_use]
    pub const fn software_vulkan(width: NonZeroU32, height: NonZeroU32) -> Self {
        Self {
            width,
            height,
            fixed_hz: DEFAULT_FIXED_HZ,
            adapter: AdapterPolicy::SoftwareVulkan,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Creates and validates an explicit [`HeadlessConfig`].
    ///
    /// # Errors
    ///
    /// Returns [`HostError::InvalidConfig`] if a tick cannot fit one Bevy time update,
    /// `timeout` is zero, or the dimensions overflow RGBA8/staging
    /// buffer byte counts.
    pub fn new(
        width: NonZeroU32,
        height: NonZeroU32,
        fixed_hz: f64,
        adapter: AdapterPolicy,
        timeout: Duration,
    ) -> Result<Self, HostError> {
        let cfg = Self {
            width,
            height,
            fixed_hz,
            adapter,
            timeout,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates frequency, timeout, and texture/staging byte arithmetic.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::InvalidConfig`] if any parameter is out of range.
    pub fn validate(&self) -> Result<(), HostError> {
        self.validate_layout().map(|_| ())
    }

    pub(crate) fn validate_layout(&self) -> Result<StagingLayout, HostError> {
        // A zero-duration step cannot advance, and Bevy clamps each
        // virtual update before trying to run a fixed schedule.
        if !Duration::try_from_secs_f64(self.fixed_hz.recip())
            .is_ok_and(|step| !step.is_zero() && step <= Time::<Virtual>::default().max_delta())
        {
            return Err(HostError::InvalidConfig(format!(
                "fixed_hz must yield a nonzero step within the virtual clock limit, got {}",
                self.fixed_hz
            )));
        }
        if self.timeout.is_zero() {
            return Err(HostError::InvalidConfig(
                "timeout must be non-zero".to_owned(),
            ));
        }
        checked_staging_layout(self.width, self.height)
    }
}

/// Builds Bevy's `DefaultPlugins` configured for synchronous headless offscreen
/// rendering while preserving `UiPlugin`, `TextPlugin`, `InputPlugin`,
/// `AssetPlugin`, and all Bevy `Messages`.
///
/// Disables `LogPlugin`, `WinitPlugin`, `PipelinedRenderingPlugin`, and
/// `GilrsPlugin`; sets `WindowPlugin { primary_window: None, exit_condition: DontExit }`
/// and `RenderPlugin { synchronous_pipeline_compilation: true, .. }`.
///
/// Consumers whose workspace enables `bevy_audio` should also disable
/// `bevy::audio::AudioPlugin` via [`configure_headless_app_with`].
#[must_use]
pub fn headless_plugins(config: &HeadlessConfig) -> PluginGroupBuilder {
    DefaultPlugins
        .build()
        .disable::<LogPlugin>()
        .disable::<WinitPlugin>()
        .disable::<PipelinedRenderingPlugin>()
        .disable::<GilrsPlugin>()
        .set(WindowPlugin {
            primary_window: None,
            exit_condition: ExitCondition::DontExit,
            ..default()
        })
        .set(RenderPlugin {
            render_creation: config.adapter.wgpu_settings().into(),
            synchronous_pipeline_compilation: true,
            ..default()
        })
}

/// Configures `app` as a headless offscreen Bevy 0.20.1 host using
/// [`headless_plugins`], `Time::<Fixed>::from_hz(config.fixed_hz)`,
/// `TimeUpdateStrategy::FixedTimesteps(0)`, and [`DisplayOutputTarget`].
///
/// Consumers whose Cargo workspace enables `bevy_audio` must use
/// [`configure_headless_app_with`] to disable `bevy::audio::AudioPlugin`.
///
/// # Errors
///
/// Returns [`HostError::InvalidConfig`] if `config` is invalid.
pub fn configure_headless_app(app: &mut App, config: HeadlessConfig) -> Result<(), HostError> {
    configure_headless_app_with(app, config, |plugins| plugins)
}

/// Configures `app` as a headless offscreen Bevy 0.20.1 host, allowing the
/// caller to customize the [`PluginGroupBuilder`] (for example disabling
/// `bevy::audio::AudioPlugin` in workspaces that compile `bevy_audio`) before
/// plugins are built.
///
/// # Errors
///
/// Returns [`HostError::InvalidConfig`] if `config` is invalid, or
/// [`HostError::MissingResource`] if `customize_plugins` disabled either
/// `AssetPlugin` or `ImagePlugin` required for `Assets<Image>`.
pub fn configure_headless_app_with<F>(
    app: &mut App,
    config: HeadlessConfig,
    customize_plugins: F,
) -> Result<(), HostError>
where
    F: FnOnce(PluginGroupBuilder) -> PluginGroupBuilder,
{
    config.validate()?;
    let plugins = customize_plugins(headless_plugins(&config));
    // Bevy builds the core pipeline before we install our target. Its
    // tonemapping plugin accesses the image assets during construction.
    if !plugins.enabled::<bevy::asset::AssetPlugin>()
        || !plugins.enabled::<bevy::image::ImagePlugin>()
    {
        return Err(HostError::MissingResource("Assets<Image>"));
    }
    app.add_plugins(plugins);

    app.insert_resource(config);
    app.insert_resource(Time::<Fixed>::from_hz(config.fixed_hz));
    app.insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    DisplayOutputTarget::insert_into(app.world_mut(), config.width, config.height)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::AssetPlugin;
    use bevy::ecs::message::Messages;
    use bevy::input::InputPlugin;
    use bevy::input::keyboard::KeyboardInput;
    use bevy::text::TextPlugin;
    use bevy::ui::UiPlugin;

    fn nz(v: u32) -> NonZeroU32 {
        NonZeroU32::new(v).expect("non-zero test dimension")
    }

    #[test]
    fn headless_config_rejects_invalid_frequency_timeout_and_overflow() {
        for bad_hz in [
            0.0,
            -60.0,
            1.0,
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let err = HeadlessConfig::new(
                nz(320),
                nz(224),
                bad_hz,
                AdapterPolicy::SoftwareVulkan,
                DEFAULT_TIMEOUT,
            )
            .unwrap_err();
            assert!(matches!(err, HostError::InvalidConfig(_)));
        }
        let zero_timeout = HeadlessConfig::new(
            nz(320),
            nz(224),
            60.0,
            AdapterPolicy::SoftwareVulkan,
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(matches!(zero_timeout, HostError::InvalidConfig(_)));

        let overflow = HeadlessConfig::new(
            nz(u32::MAX),
            nz(u32::MAX),
            60.0,
            AdapterPolicy::SoftwareVulkan,
            DEFAULT_TIMEOUT,
        )
        .unwrap_err();
        assert!(matches!(overflow, HostError::InvalidConfig(_)));
    }

    #[test]
    fn wgpu_backend_and_device_type_roundtrip_and_canonical_names() {
        let expected_backends = [
            (WgpuBackend::Noop, AdapterBackend::Noop, "Noop"),
            (WgpuBackend::Vulkan, AdapterBackend::Vulkan, "Vulkan"),
            (WgpuBackend::Metal, AdapterBackend::Metal, "Metal"),
            (WgpuBackend::Dx12, AdapterBackend::Dx12, "Dx12"),
            (WgpuBackend::Gl, AdapterBackend::Gl, "Gl"),
            (
                WgpuBackend::BrowserWebGpu,
                AdapterBackend::BrowserWebGpu,
                "BrowserWebGpu",
            ),
        ];
        assert_eq!(expected_backends.len(), WgpuBackend::ALL.len());
        assert_eq!(expected_backends.len(), AdapterBackend::ALL.len());
        for (raw, typed, canonical) in expected_backends {
            assert_eq!(AdapterBackend::from(raw), typed);
            assert_eq!(WgpuBackend::from(typed), raw);
            assert_eq!(typed.as_str(), canonical);
            assert_eq!(typed.to_string(), canonical);
        }

        let expected_devices = [
            (WgpuDeviceType::Other, AdapterDeviceType::Other, "Other"),
            (
                WgpuDeviceType::IntegratedGpu,
                AdapterDeviceType::IntegratedGpu,
                "IntegratedGpu",
            ),
            (
                WgpuDeviceType::DiscreteGpu,
                AdapterDeviceType::DiscreteGpu,
                "DiscreteGpu",
            ),
            (
                WgpuDeviceType::VirtualGpu,
                AdapterDeviceType::VirtualGpu,
                "VirtualGpu",
            ),
            (WgpuDeviceType::Cpu, AdapterDeviceType::Cpu, "Cpu"),
        ];
        assert_eq!(expected_devices.len(), AdapterDeviceType::ALL.len());
        for (raw, typed, canonical) in expected_devices {
            assert_eq!(AdapterDeviceType::from(raw), typed);
            assert_eq!(WgpuDeviceType::from(typed), raw);
            assert_eq!(typed.as_str(), canonical);
            assert_eq!(typed.to_string(), canonical);
        }

        let mut info = wgpu_types::AdapterInfo::new(WgpuDeviceType::Cpu, WgpuBackend::Vulkan);
        info.name = "llvmpipe".into();
        info.driver = "llvmpipe".into();
        info.driver_info = "Mesa".into();
        let receipt = AdapterReceipt::from_adapter_info(&RenderAdapterInfo::new(info));
        assert_eq!(receipt.backend, AdapterBackend::Vulkan);
        assert_eq!(receipt.device_type, AdapterDeviceType::Cpu);
        assert_eq!(receipt.name, "llvmpipe");
        assert_eq!(receipt.driver, "llvmpipe");
        assert_eq!(receipt.driver_info, "Mesa");
        assert!(receipt.verify(AdapterPolicy::SoftwareVulkan).is_ok());
    }

    #[test]
    fn adapter_policy_verification_rejects_wrong_backend_and_hardware() {
        let lavapipe = AdapterReceipt {
            name: "llvmpipe".into(),
            backend: AdapterBackend::Vulkan,
            device_type: AdapterDeviceType::Cpu,
            driver: "llvmpipe".into(),
            driver_info: "Mesa".into(),
        };
        let warp = AdapterReceipt {
            name: "Microsoft Basic Render Driver".into(),
            backend: AdapterBackend::Dx12,
            device_type: AdapterDeviceType::Cpu,
            driver: "WARP".into(),
            driver_info: "10.0".into(),
        };
        let discrete_vk = AdapterReceipt {
            name: "Discrete GPU".into(),
            backend: AdapterBackend::Vulkan,
            device_type: AdapterDeviceType::DiscreteGpu,
            driver: "radv".into(),
            driver_info: "Mesa".into(),
        };
        let virtual_vk = AdapterReceipt {
            name: "Virtual GPU".into(),
            backend: AdapterBackend::Vulkan,
            device_type: AdapterDeviceType::VirtualGpu,
            driver: "virtio".into(),
            driver_info: String::new(),
        };
        let metal = AdapterReceipt {
            name: "Apple GPU".into(),
            backend: AdapterBackend::Metal,
            device_type: AdapterDeviceType::IntegratedGpu,
            driver: "Metal".into(),
            driver_info: String::new(),
        };
        let gl_cpu = AdapterReceipt {
            name: "GL Software".into(),
            backend: AdapterBackend::Gl,
            device_type: AdapterDeviceType::Cpu,
            driver: "llvmpipe".into(),
            driver_info: String::new(),
        };
        let webgpu_other = AdapterReceipt {
            name: "Browser WebGPU".into(),
            backend: AdapterBackend::BrowserWebGpu,
            device_type: AdapterDeviceType::Other,
            driver: String::new(),
            driver_info: String::new(),
        };
        let noop = AdapterReceipt {
            name: "Noop".into(),
            backend: AdapterBackend::Noop,
            device_type: AdapterDeviceType::Cpu,
            driver: String::new(),
            driver_info: String::new(),
        };

        assert!(lavapipe.verify(AdapterPolicy::SoftwareVulkan).is_ok());
        assert!(lavapipe.verify(AdapterPolicy::PlatformFallback).is_ok());
        assert!(lavapipe.verify(AdapterPolicy::Auto).is_ok());

        // Negative controls under SoftwareVulkan: non-CPU Vulkan, DX12 WARP, Metal, GL, WebGPU, and Noop must fail.
        for bad in [
            &discrete_vk,
            &virtual_vk,
            &warp,
            &metal,
            &gl_cpu,
            &webgpu_other,
            &noop,
        ] {
            assert!(
                matches!(
                    bad.verify(AdapterPolicy::SoftwareVulkan),
                    Err(HostError::AdapterMismatch {
                        policy: AdapterPolicy::SoftwareVulkan,
                        ..
                    })
                ),
                "expected SoftwareVulkan to reject {bad:?}"
            );
        }

        // PlatformFallback accepts WARP and lavapipe, rejects hardware/virtual/GL/WebGPU/Noop.
        assert!(warp.verify(AdapterPolicy::PlatformFallback).is_ok());
        for bad in [
            &discrete_vk,
            &virtual_vk,
            &metal,
            &gl_cpu,
            &webgpu_other,
            &noop,
        ] {
            assert!(
                bad.verify(AdapterPolicy::PlatformFallback).is_err(),
                "expected PlatformFallback to reject {bad:?}"
            );
        }

        // Auto accepts real backends including Metal/GL/WebGPU/hardware, still rejects Noop.
        for ok in [
            &metal,
            &discrete_vk,
            &virtual_vk,
            &gl_cpu,
            &webgpu_other,
            &warp,
        ] {
            assert!(
                ok.verify(AdapterPolicy::Auto).is_ok(),
                "expected Auto to accept {ok:?}"
            );
        }
        assert!(noop.verify(AdapterPolicy::Auto).is_err());
    }

    #[test]
    fn deserialized_adapter_receipt_enforces_typed_policy_and_rejects_invalid_variants() {
        use serde::de::value::{Error as DeError, MapDeserializer, StrDeserializer};

        for backend in AdapterBackend::ALL {
            let decoded =
                AdapterBackend::deserialize(StrDeserializer::<DeError>::new(backend.as_str()))
                    .expect("canonical backend name must deserialize");
            assert_eq!(decoded, backend);
        }
        for bad_backend in ["", "vulkan", "VULKAN", "dx12", "Unknown", "Vulkan "] {
            assert!(
                AdapterBackend::deserialize(StrDeserializer::<DeError>::new(bad_backend)).is_err(),
                "expected invalid backend {bad_backend:?} to fail deserialization"
            );
        }

        for device_type in AdapterDeviceType::ALL {
            let decoded = AdapterDeviceType::deserialize(StrDeserializer::<DeError>::new(
                device_type.as_str(),
            ))
            .expect("canonical device_type name must deserialize");
            assert_eq!(decoded, device_type);
        }
        for bad_device in ["", "cpu", "CPU", "Discrete", "Gpu", "Cpu "] {
            assert!(
                AdapterDeviceType::deserialize(StrDeserializer::<DeError>::new(bad_device))
                    .is_err(),
                "expected invalid device_type {bad_device:?} to fail deserialization"
            );
        }

        fn decode_receipt(fields: &[(&str, &str)]) -> Result<AdapterReceipt, DeError> {
            let de: MapDeserializer<'_, _, DeError> = MapDeserializer::new(fields.iter().copied());
            AdapterReceipt::deserialize(de)
        }

        let lavapipe = decode_receipt(&[
            ("name", "llvmpipe"),
            ("backend", "Vulkan"),
            ("device_type", "Cpu"),
            ("driver", "llvmpipe"),
            ("driver_info", "Mesa"),
        ])
        .expect("deserialize lavapipe receipt");
        assert_eq!(lavapipe.backend, AdapterBackend::Vulkan);
        assert_eq!(lavapipe.device_type, AdapterDeviceType::Cpu);
        assert!(lavapipe.verify(AdapterPolicy::SoftwareVulkan).is_ok());

        // Minimal receipts omitting optional driver fields still deserialize and enforce typed policy.
        let minimal_warp = decode_receipt(&[
            ("name", "WARP"),
            ("backend", "Dx12"),
            ("device_type", "Cpu"),
        ])
        .expect("deserialize minimal WARP receipt");
        assert!(minimal_warp.driver.is_empty());
        assert!(minimal_warp.driver_info.is_empty());
        assert!(minimal_warp.verify(AdapterPolicy::PlatformFallback).is_ok());
        assert!(minimal_warp.verify(AdapterPolicy::SoftwareVulkan).is_err());

        // Deserialized hardware/Noop receipts still fail closed under typed policy.
        let discrete = decode_receipt(&[
            ("name", "RADV"),
            ("backend", "Vulkan"),
            ("device_type", "DiscreteGpu"),
        ])
        .expect("deserialize hardware Vulkan receipt");
        assert!(discrete.verify(AdapterPolicy::SoftwareVulkan).is_err());
        assert!(discrete.verify(AdapterPolicy::PlatformFallback).is_err());
        assert!(discrete.verify(AdapterPolicy::Auto).is_ok());

        let noop = decode_receipt(&[
            ("name", "Noop"),
            ("backend", "Noop"),
            ("device_type", "Cpu"),
        ])
        .expect("deserialize Noop receipt");
        assert!(noop.verify(AdapterPolicy::Auto).is_err());

        // Negative controls: malformed backend/device strings and unknown fields fail at deserialization.
        assert!(
            decode_receipt(&[
                ("name", "spoof"),
                ("backend", "vulkan"),
                ("device_type", "Cpu"),
            ])
            .is_err()
        );
        assert!(
            decode_receipt(&[
                ("name", "spoof"),
                ("backend", "Vulkan"),
                ("device_type", "Software"),
            ])
            .is_err()
        );
        assert!(
            decode_receipt(&[
                ("name", "spoof"),
                ("backend", "Vulkan"),
                ("device_type", "Cpu"),
                ("unexpected", "field"),
            ])
            .is_err()
        );
    }

    #[test]
    fn adapter_policy_wgpu_settings_match_contract() {
        let vk = AdapterPolicy::SoftwareVulkan.wgpu_settings();
        assert_eq!(vk.backends, Some(Backends::VULKAN));
        assert!(vk.force_fallback_adapter);

        let fallback = AdapterPolicy::PlatformFallback.wgpu_settings();
        assert!(fallback.force_fallback_adapter);
        #[cfg(target_os = "windows")]
        assert_eq!(fallback.backends, Some(Backends::DX12));
        #[cfg(not(target_os = "windows"))]
        assert_eq!(fallback.backends, Some(Backends::VULKAN));

        let auto = AdapterPolicy::Auto.wgpu_settings();
        assert!(!auto.force_fallback_adapter);
    }

    #[test]
    fn headless_plugins_disable_window_and_devices_and_keep_ui_and_input() {
        let cfg = HeadlessConfig::software_vulkan(nz(256), nz(224));
        let group = headless_plugins(&cfg);

        assert!(!group.enabled::<LogPlugin>());
        assert!(!group.enabled::<WinitPlugin>());
        assert!(!group.enabled::<PipelinedRenderingPlugin>());
        assert!(!group.enabled::<GilrsPlugin>());

        assert!(group.enabled::<WindowPlugin>());
        assert!(group.enabled::<RenderPlugin>());
        assert!(group.enabled::<AssetPlugin>());
        assert!(group.enabled::<InputPlugin>());
        assert!(group.enabled::<TextPlugin>());
        assert!(group.enabled::<UiPlugin>());
    }

    #[test]
    fn configure_headless_app_sets_60hz_fixed_clock_display_target_and_plugins_without_gpu() {
        let cfg = HeadlessConfig::software_vulkan(nz(320), nz(224));
        let mut app = App::new();
        configure_headless_app_with(&mut app, cfg, |plugins| {
            // Override only RenderPlugin backend to `None` so this unit test runs
            // everywhere without requiring a GPU or Vulkan ICD.
            plugins.set(RenderPlugin {
                render_creation: WgpuSettings {
                    backends: None,
                    ..default()
                }
                .into(),
                synchronous_pipeline_compilation: true,
                ..default()
            })
        })
        .expect("configure headless app without GPU backend");

        // Positive control: fixed clock is configured to exact 60 Hz.
        let fixed = app.world().resource::<Time<Fixed>>();
        let expected_60hz = Time::<Fixed>::from_hz(60.0).timestep();
        assert_eq!(fixed.timestep(), expected_60hz);

        // Negative control: Bevy's unconfigured default is 64 Hz (15625 us), not 60 Hz.
        let bevy_default = Time::<Fixed>::default().timestep();
        assert_ne!(fixed.timestep(), bevy_default);
        assert_eq!(bevy_default, Duration::from_micros(15_625));

        assert!(matches!(
            *app.world().resource::<TimeUpdateStrategy>(),
            TimeUpdateStrategy::FixedTimesteps(0)
        ));

        let target = app.world().resource::<DisplayOutputTarget>();
        assert_eq!(target.size(), (320, 224));
        assert!(app.world().contains_resource::<Messages<KeyboardInput>>());
        assert!(app.is_plugin_added::<UiPlugin>());
        assert!(app.is_plugin_added::<TextPlugin>());
        assert!(app.is_plugin_added::<InputPlugin>());
        assert!(app.is_plugin_added::<AssetPlugin>());
        assert!(!app.is_plugin_added::<LogPlugin>());
        assert!(!app.is_plugin_added::<WinitPlugin>());
        assert!(!app.is_plugin_added::<PipelinedRenderingPlugin>());
        assert!(!app.is_plugin_added::<GilrsPlugin>());
    }

    #[test]
    fn missing_image_asset_plugins_are_rejected_before_app_mutation() {
        let cfg = HeadlessConfig::software_vulkan(nz(320), nz(224));
        for disable_images in [true, false] {
            let mut app = App::new();
            let err = configure_headless_app_with(&mut app, cfg, |plugins| {
                if disable_images {
                    plugins.disable::<bevy::image::ImagePlugin>()
                } else {
                    plugins.disable::<AssetPlugin>()
                }
            })
            .unwrap_err();
            assert_eq!(err, HostError::MissingResource("Assets<Image>"));
            assert!(!app.is_plugin_added::<bevy::time::TimePlugin>());
            assert!(!app.world().contains_resource::<DisplayOutputTarget>());
        }
    }
}
