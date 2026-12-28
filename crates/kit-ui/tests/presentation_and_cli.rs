//! Integration tests for `kit-ui`: themes & `UiTrustZone` isolation, bounded
//! declarative UI layouts & template rendering, static WGSL validation &
//! fail-closed shader fallback, logical audio cue routing, and unified mod CLI
//! inspection/validation/scaffolding.

use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::ScanPath;
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{GameExt, PackId, PackKind};
use kit_pack::num::FloatPolicy;
use kit_pack::resolver::ModEntry;
use kit_pack::saves::PresentationPolicy;
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, Ty};
use kit_ui::{
    AudioBus, AudioCueError, AudioCueLimits, AudioCueSpec, AudioCueTable, Rgba8, ScaffoldOptions,
    ShaderError, ShaderLimits, ShaderRegistry, ShaderSlotSpec, ShaderStage, ThemeError,
    ThemeLimits, ThemeRegistry, ThemeSpec, UiLayoutError, UiLayoutLimits, UiNode, UiNodeKind,
    UiScreenSpec, UiStyle, UiTrustZone, inspect_catalog, render_template, scaffold_mod_dir,
    validate_catalog, validate_wgsl_source,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

fn id(raw: &str) -> PackId {
    PackId::new(raw).unwrap()
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DemoExt {}

impl GameExt for DemoExt {
    const NAMESPACE: &'static str = "demo";
}

fn minimal_spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "meta".to_owned(),
        DocSpec {
            root: Ty::Any,
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("meta", "meta.json")
    .build()
    .expect("valid spec")
}

#[test]
fn theme_registry_isolates_trusted_overlay_and_validates_tokens() {
    assert_eq!(
        Rgba8::parse_hex("#112233").unwrap(),
        Rgba8::new(0x11, 0x22, 0x33, 0xff)
    );
    assert_eq!(
        Rgba8::parse_hex("#11223380").unwrap(),
        Rgba8::new(0x11, 0x22, 0x33, 0x80)
    );
    assert!(Rgba8::parse_hex("#123").is_err());
    assert!(Rgba8::parse_hex("112233").is_err());
    assert!(Rgba8::parse_hex("#11223z").is_err());

    let mut trusted = ThemeSpec::default();
    trusted
        .colors
        .insert("bg".to_owned(), Rgba8::new(16, 16, 24, 255));
    trusted
        .colors
        .insert("fg".to_owned(), Rgba8::new(255, 255, 255, 255));

    let mut default_game = ThemeSpec::default();
    default_game
        .colors
        .insert("bg".to_owned(), Rgba8::new(0, 0, 64, 255));
    default_game
        .colors
        .insert("fg".to_owned(), Rgba8::new(240, 240, 240, 255));

    let mut registry = ThemeRegistry::new(trusted.clone(), default_game);

    // Mod overlay overrides Moddable colors completely (even transparent black),
    // but TrustedOverlay remains 100% immutable and readable!
    let mut mod_theme = ThemeSpec::default();
    mod_theme
        .colors
        .insert("bg".to_owned(), Rgba8::new(0, 0, 0, 0));
    mod_theme
        .colors
        .insert("fg".to_owned(), Rgba8::new(0, 0, 0, 0));
    mod_theme
        .fonts
        .insert("body".to_owned(), "assets/fonts/pixel".to_owned());
    registry
        .apply_mod_overlay(&mod_theme, &ThemeLimits::default())
        .unwrap();

    assert_eq!(
        registry.theme_for(UiTrustZone::Moddable).color("bg"),
        Some(Rgba8::new(0, 0, 0, 0))
    );
    assert_eq!(
        registry.theme_for(UiTrustZone::Moddable).font("body"),
        Some("assets/fonts/pixel")
    );
    assert_eq!(
        registry.theme_for(UiTrustZone::TrustedOverlay),
        &trusted,
        "TrustedOverlay must never be affected by mod theme overrides"
    );

    // Traversal font stem and out-of-range spacing fail validation without mutating active theme.
    let mut bad = ThemeSpec::default();
    bad.fonts
        .insert("evil".to_owned(), "../escape/font".to_owned());
    bad.spacing.insert("gap".to_owned(), 5000);
    let errs = registry
        .apply_mod_overlay(&bad, &ThemeLimits::default())
        .unwrap_err();
    assert!(
        errs.iter()
            .any(|e| matches!(e, ThemeError::InvalidFontStem { .. }))
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, ThemeError::MetricOutOfRange { .. }))
    );
}

#[test]
fn layout_validation_enforces_trust_zones_bounds_and_template_rendering() {
    let reserved: BTreeSet<String> = ["shell.recovery", "shell.mod_manager"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let limits = UiLayoutLimits {
        max_depth: 3,
        max_nodes: 8,
        max_text_bytes: 64,
        ..UiLayoutLimits::default()
    };

    let valid_hud = UiScreenSpec {
        id: "hud.main".to_owned(),
        trust_zone: UiTrustZone::Moddable,
        root: UiNode {
            id: Some("root".to_owned()),
            kind: UiNodeKind::Column,
            style: UiStyle {
                bg: Some("panel.bg".to_owned()),
                ..UiStyle::default()
            },
            children: vec![
                UiNode {
                    id: None,
                    kind: UiNodeKind::Text {
                        template: "HP: {hp}/{max_hp}".to_owned(),
                    },
                    style: UiStyle::default(),
                    children: vec![],
                },
                UiNode {
                    id: None,
                    kind: UiNodeKind::Bar {
                        value_key: "hp".to_owned(),
                        max_key: "max_hp".to_owned(),
                    },
                    style: UiStyle::default(),
                    children: vec![],
                },
            ],
        },
    };
    valid_hud.validate(&limits, true, &reserved).unwrap();

    // Mod attempting to override a reserved trusted overlay screen fails closed.
    let mut spoof_reserved = valid_hud.clone();
    spoof_reserved.id = "shell.recovery".to_owned();
    let errs = spoof_reserved
        .validate(&limits, true, &reserved)
        .unwrap_err();
    assert!(
        errs.iter()
            .any(|e| matches!(e, UiLayoutError::TrustedOverlayProtected { .. }))
    );

    // Mod claiming TrustedOverlay directly also fails closed.
    let mut claim_trusted = valid_hud.clone();
    claim_trusted.trust_zone = UiTrustZone::TrustedOverlay;
    let errs = claim_trusted
        .validate(&limits, true, &reserved)
        .unwrap_err();
    assert!(
        errs.iter()
            .any(|e| matches!(e, UiLayoutError::TrustedOverlayProtected { .. }))
    );

    // Excessive tree depth fails closed.
    let deep = UiScreenSpec {
        id: "hud.deep".to_owned(),
        trust_zone: UiTrustZone::Moddable,
        root: UiNode {
            id: None,
            kind: UiNodeKind::Panel,
            style: UiStyle::default(),
            children: vec![UiNode {
                id: None,
                kind: UiNodeKind::Panel,
                style: UiStyle::default(),
                children: vec![UiNode {
                    id: None,
                    kind: UiNodeKind::Panel,
                    style: UiStyle::default(),
                    children: vec![UiNode {
                        id: None,
                        kind: UiNodeKind::Spacer { size: 4 },
                        style: UiStyle::default(),
                        children: vec![],
                    }],
                }],
            }],
        },
    };
    let errs = deep.validate(&limits, true, &reserved).unwrap_err();
    assert!(errs.iter().any(|e| matches!(
        e,
        UiLayoutError::LimitExceeded {
            limit: "tree depth",
            ..
        }
    )));

    // Template rendering supports substitution, escaped braces, unknown keys, and UTF-8 truncation.
    let mut bindings = BTreeMap::new();
    bindings.insert("hp".to_owned(), "42".to_owned());
    bindings.insert("max_hp".to_owned(), "100".to_owned());
    assert_eq!(
        render_template("{{HP}}: {hp}/{max_hp} ({missing})", &bindings, 64),
        "{HP}: 42/100 ({missing})"
    );
    assert_eq!(render_template("héllo {hp}", &bindings, 5), "héll");
}

#[test]
fn wgsl_shader_validation_rejects_escapes_and_falls_back_fail_closed() {
    let builtin = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
    let spec = ShaderSlotSpec {
        slot_id: "post.crt".to_owned(),
        stage: ShaderStage::FragmentPostProcess,
        fragment_entry: "fs_main".to_owned(),
        vertex_entry: None,
        builtin_wgsl: builtin.to_owned(),
    };

    // Valid override (with nested comments mentioning @compute that should be ignored!).
    let good_mod = r#"
        /* outer /* @compute var<storage> */ still comment */
        // @compute workgroupBarrier()
        @fragment
        fn fs_main() -> @location(0) vec4<f32> {
            return vec4<f32>(0.2, 0.8, 0.4, 1.0);
        }
    "#;
    validate_wgsl_source(good_mod, &spec, &ShaderLimits::default()).unwrap();

    let mut reg = ShaderRegistry::new();
    reg.register_slot(spec);

    // Malicious override with compute & storage buffer is rejected and falls back cleanly.
    let bad_mod = r#"
        @group(0) @binding(0) var<storage, read_write> leak: array<u32>;
        @compute @workgroup_size(1) fn cs_main() { storageBarrier(); }
        @fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }
    "#;
    let accepted = reg
        .apply_override(
            "post.crt",
            id("bad-shader"),
            bad_mod.to_owned(),
            &ShaderLimits::default(),
        )
        .unwrap();
    assert!(!accepted);
    let resolved = reg.resolve("post.crt").unwrap();
    assert_eq!(resolved.wgsl, builtin);
    assert!(resolved.owner.is_none());
    assert!(resolved.used_fallback);
    assert_eq!(reg.diagnostics().len(), 1);
    assert!(reg.diagnostics()[0].errors.iter().any(|e| matches!(
        e,
        ShaderError::ForbiddenConstruct {
            construct: "@compute"
        }
    )));
    assert!(reg.diagnostics()[0].errors.iter().any(|e| matches!(
        e,
        ShaderError::ForbiddenConstruct {
            construct: "var<storage>"
        }
    )));

    // Valid override activates cleanly.
    let accepted2 = reg
        .apply_override(
            "post.crt",
            id("crt-mod"),
            good_mod.to_owned(),
            &ShaderLimits::default(),
        )
        .unwrap();
    assert!(accepted2);
    let resolved2 = reg.resolve("post.crt").unwrap();
    assert_eq!(resolved2.wgsl, good_mod);
    assert_eq!(resolved2.owner.map(PackId::as_str), Some("crt-mod"));
    assert!(!resolved2.used_fallback);
}

#[test]
fn audio_cue_routing_and_unified_cli_inspect_validate_and_scaffold() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("base");
    let mods = tmp.path().join("mods");
    fs::create_dir_all(base.join("sfx")).unwrap();
    fs::create_dir_all(&mods).unwrap();

    fs::write(
        base.join("mod.json"),
        r#"{"schema_version":1,"id":"base","name":"Base","version":"1.0.0","kind":"base"}"#,
    )
    .unwrap();
    fs::write(base.join("meta.json"), "{}").unwrap();
    fs::write(base.join("sfx/confirm.wav"), b"wav-base").unwrap();
    fs::write(base.join("sfx/fallback.wav"), b"wav-fb").unwrap();

    // 1. Scaffold a starter overlay mod into `mods/my-mod`.
    let mod_dir = mods.join("my-mod");
    let written = scaffold_mod_dir(
        &mod_dir,
        &ScaffoldOptions {
            id: id("my-mod"),
            name: "My Starter Mod".to_owned(),
            game_namespace: Some("demo".to_owned()),
            base_id: Some(id("base")),
            kind: PackKind::Overlay,
            schemas_rel_path: Some("../../schemas".to_owned()),
            schema_mappings: vec![("mod.schema.json".to_owned(), "mod.json".to_owned())],
        },
    )
    .unwrap();
    assert!(written.iter().any(|p| p == "mod.json"));
    assert!(written.iter().any(|p| p == ".vscode/settings.json"));
    // Refuses to overwrite an existing directory.
    assert!(
        scaffold_mod_dir(
            &mod_dir,
            &ScaffoldOptions {
                id: id("my-mod"),
                name: "Dup".to_owned(),
                game_namespace: Some("demo".to_owned()),
                base_id: Some(id("base")),
                kind: PackKind::Overlay,
                schemas_rel_path: None,
                schema_mappings: vec![],
            },
        )
        .is_err()
    );

    // Add an `.ogg` audio override in the scaffolded mod (under `assets/`).
    fs::create_dir_all(mod_dir.join("assets/sfx")).unwrap();
    fs::write(mod_dir.join("assets/sfx/confirm.ogg"), b"ogg-mod").unwrap();

    // 2. Unified CLI inspect & validate work cleanly on the scanned catalog.
    let mut cat = PackCatalog::<DemoExt>::scan_with_roots(
        &[ScanPath::Pack(base)],
        &[ScanPath::Folder(mods)],
        &[],
    );
    let saved = [ModEntry {
        id: id("my-mod"),
        enabled: true,
    }];
    let spec = minimal_spec();
    let policy = PresentationPolicy { patterns: &[] };
    let inspect = inspect_catalog(
        &mut cat,
        &spec,
        &policy,
        &[],
        None,
        &saved,
        &LoadOptions::default(),
    );
    assert!(inspect.ready);
    assert_eq!(inspect.load_order, vec!["base", "my-mod"]);
    assert!(inspect.stack_fingerprint.is_some());
    assert!(inspect.stack_fingerprint_error.is_none());
    assert!(inspect.mount_errors.is_empty());
    assert!(
        inspect
            .format_human()
            .contains("Load order: base -> my-mod")
    );
    assert!(
        serde_json::to_string(&inspect)
            .unwrap()
            .contains("stack_fingerprint")
    );

    let val = validate_catalog(&mut cat, &spec, &[], None, &saved, &LoadOptions::default());
    assert!(val.ok, "unexpected validation errors: {:?}", val.errors);

    // 3. Logical audio cue table resolves overlay `.ogg` over base `.wav`,
    //    and falls back cleanly when primary stem is missing.
    let plan = cat.plan(&[], None, &saved);
    let content = cat
        .load_plan(&spec, &plan, &LoadOptions::default())
        .unwrap();

    let mut table = AudioCueTable::default();
    table.cues.insert(
        "sfx.confirm".to_owned(),
        AudioCueSpec {
            bus: AudioBus::Ui,
            asset_stem: "sfx/confirm".to_owned(),
            volume_pct: 90,
            pitch_cents: 0,
            looping: false,
            fallback_stem: Some("sfx/fallback".to_owned()),
        },
    );
    table.cues.insert(
        "sfx.missing_primary".to_owned(),
        AudioCueSpec {
            bus: AudioBus::Sfx,
            asset_stem: "sfx/nope".to_owned(),
            volume_pct: 100,
            pitch_cents: -200,
            looping: false,
            fallback_stem: Some("sfx/fallback".to_owned()),
        },
    );
    table.validate(&AudioCueLimits::default()).unwrap();

    let confirm = table
        .resolve("sfx.confirm", &content, &["ogg", "wav"])
        .unwrap();
    assert_eq!(confirm.asset_path.as_str(), "sfx/confirm.ogg");
    assert_eq!(confirm.pack_file.as_str(), "assets/sfx/confirm.ogg");
    assert_eq!(confirm.pack.as_str(), "my-mod");
    assert_eq!(confirm.layer, 1);
    assert!(!confirm.used_fallback);
    assert_eq!(
        content.asset(&confirm.asset_path).unwrap().read().unwrap(),
        b"ogg-mod"
    );

    let fb = table
        .resolve("sfx.missing_primary", &content, &["ogg", "wav"])
        .unwrap();
    assert_eq!(fb.asset_path.as_str(), "sfx/fallback.wav");
    assert_eq!(fb.pack_file.as_str(), "sfx/fallback.wav");
    assert_eq!(fb.pack.as_str(), "base");
    assert_eq!(fb.layer, 0);
    assert!(fb.used_fallback);
    assert_eq!(
        content.asset(&fb.asset_path).unwrap().read().unwrap(),
        b"wav-fb"
    );

    // Bounds checks catch out-of-range volume/pitch.
    table.cues.get_mut("sfx.confirm").unwrap().volume_pct = 500;
    table.cues.get_mut("sfx.confirm").unwrap().pitch_cents = 9999;
    let errs = table.validate(&AudioCueLimits::default()).unwrap_err();
    assert!(
        errs.iter()
            .any(|e| matches!(e, AudioCueError::VolumeOutOfRange { .. }))
    );
    assert!(
        errs.iter()
            .any(|e| matches!(e, AudioCueError::PitchOutOfRange { .. }))
    );
}
