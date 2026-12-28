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
    // Signed hex digits must be rejected (P3 #8).
    assert!(Rgba8::parse_hex("#+12233").is_err());
    assert!(Rgba8::parse_hex("#-12233").is_err());
    assert!(Rgba8::parse_hex("#11+233").is_err());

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

    // Trusted overlay fonts are cleared on construction so mods cannot hijack
    // trusted typography via Content asset lookup (P2 #6).
    let mut trusted_with_font = trusted.clone();
    trusted_with_font
        .fonts
        .insert("body".to_owned(), "fonts/base".to_owned());
    let mut registry = ThemeRegistry::new(trusted_with_font, default_game);
    assert!(
        registry
            .theme_for(UiTrustZone::TrustedOverlay)
            .font("body")
            .is_none()
    );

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

    // Oversized JSON payload and oversized collections fail fast with bounded diagnostics (P2 #4).
    let tiny = ThemeLimits {
        max_colors: 1,
        max_json_bytes: 16,
        max_diagnostics: 2,
        ..ThemeLimits::default()
    };
    let json_err =
        ThemeSpec::from_json_bounded(br##"{"colors":{"a":"#112233","b":"#445566"}}"##, &tiny)
            .unwrap_err();
    assert!(matches!(
        json_err.as_slice(),
        [ThemeError::LimitExceeded {
            limit: "json input bytes",
            ..
        }]
    ));
    let mut oversized = ThemeSpec::default();
    for i in 0..10 {
        oversized
            .colors
            .insert(format!("bad key {i}"), Rgba8::new(1, 2, 3, 255));
    }
    let count_errs = oversized.validate(&tiny).unwrap_err();
    assert_eq!(count_errs.len(), 1);
    assert!(matches!(
        count_errs[0],
        ThemeError::LimitExceeded {
            limit: "color count",
            ..
        }
    ));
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

    // Strict JSON deserialization & round-trip work for minimal and nested screens,
    // while unknown fields on UiNode are rejected (P1 #1).
    let minimal_json = br#"{"id":"hud","root":{"kind":"panel"}}"#;
    let parsed =
        UiScreenSpec::from_json_bounded(minimal_json, &UiLayoutLimits::default(), true, &reserved)
            .expect("minimal declarative screen must deserialize");
    assert_eq!(parsed.id, "hud");
    assert_eq!(parsed.root.kind, UiNodeKind::Panel);

    let rt_json = serde_json::to_vec(&valid_hud).unwrap();
    let rt_parsed =
        UiScreenSpec::from_json_bounded(&rt_json, &UiLayoutLimits::default(), true, &reserved)
            .expect("round-tripped screen must deserialize");
    assert_eq!(rt_parsed, valid_hud);

    let unknown_field_json = br#"{"id":"hud","root":{"kind":"panel","bogus":123}}"#;
    let unknown_errs = UiScreenSpec::from_json_bounded(
        unknown_field_json,
        &UiLayoutLimits::default(),
        true,
        &reserved,
    )
    .unwrap_err();
    assert!(matches!(
        unknown_errs.as_slice(),
        [UiLayoutError::InvalidJson { .. }]
    ));

    // Template placeholders are validated with the shared parser (P2 #7),
    // while escaped braces {{bad key}} remain literal text.
    let bad_placeholder = UiScreenSpec {
        id: "hud.bad_tpl".to_owned(),
        trust_zone: UiTrustZone::Moddable,
        root: UiNode {
            id: None,
            kind: UiNodeKind::Text {
                template: "HP: {bad key}".to_owned(),
            },
            style: UiStyle::default(),
            children: vec![],
        },
    };
    let tpl_errs = bad_placeholder
        .validate(&UiLayoutLimits::default(), true, &reserved)
        .unwrap_err();
    assert!(tpl_errs.iter().any(|e| matches!(
        e,
        UiLayoutError::InvalidReference {
            field: "template_placeholder",
            ..
        }
    )));
    let escaped_ok = UiScreenSpec {
        id: "hud.esc_ok".to_owned(),
        trust_zone: UiTrustZone::Moddable,
        root: UiNode {
            id: None,
            kind: UiNodeKind::Text {
                template: "{{not a placeholder}}: {hp}".to_owned(),
            },
            style: UiStyle::default(),
            children: vec![],
        },
    };
    escaped_ok
        .validate(&UiLayoutLimits::default(), true, &reserved)
        .unwrap();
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

    // WGSL Section 4.1 line breaks (\r, \u{2028}, \u{0085}) terminate `//`
    // comments and count toward `max_lines`, and WGSL blankspace (\u{200E})
    // cannot hide `@compute` (P1 #2).
    for hidden in [
        "// comment\r@compute fn cs() {}\n@fragment fn fs_main() {}",
        "// comment\u{2028}var<storage> s: u32;\n@fragment fn fs_main() {}",
        "// comment\u{0085}workgroupBarrier();\n@fragment fn fs_main() {}",
        "@\u{200E}compute fn cs() {} @fragment fn fs_main() {}",
    ] {
        assert!(
            validate_wgsl_source(
                hidden,
                &ShaderSlotSpec {
                    slot_id: "post.crt".to_owned(),
                    stage: ShaderStage::FragmentPostProcess,
                    fragment_entry: "fs_main".to_owned(),
                    vertex_entry: None,
                    builtin_wgsl: builtin.to_owned(),
                },
                &ShaderLimits::default()
            )
            .is_err(),
            "must reject WGSL lexer escape: {hidden:?}"
        );
    }
    let cr_lines = "// a\r// b\r// c\r@fragment fn fs_main() {}";
    let line_errs = validate_wgsl_source(
        cr_lines,
        &ShaderSlotSpec {
            slot_id: "post.crt".to_owned(),
            stage: ShaderStage::FragmentPostProcess,
            fragment_entry: "fs_main".to_owned(),
            vertex_entry: None,
            builtin_wgsl: builtin.to_owned(),
        },
        &ShaderLimits {
            max_lines: 3,
            ..ShaderLimits::default()
        },
    )
    .unwrap_err();
    assert!(line_errs.iter().any(|e| matches!(
        e,
        ShaderError::LimitExceeded {
            limit: "line count",
            found: 4,
            max: 3
        }
    )));

    // Truncated / bodyless / missing-return-type / unbalanced shaders cannot activate (P2 #3, R2 #1, R3 #1).
    for malformed in [
        "@fragment fn fs_main(",
        "@fragment fn fs_main() fn helper() {}",
        "@fragment fn fs_main() -> fn helper() {}",
        "@fragment fn fs_main() -> @location(0) {}",
        "@fragment fn fs_main() -> 123 {}",
    ] {
        assert!(
            !reg.apply_override(
                "post.crt",
                id("malformed"),
                malformed.to_owned(),
                &ShaderLimits::default(),
            )
            .unwrap(),
            "must reject malformed shader: {malformed}"
        );
        assert_eq!(reg.resolve("post.crt").unwrap().wgsl, builtin);
        assert!(reg.resolve("post.crt").unwrap().used_fallback);
    }

    // Unicode XID identifiers (e.g. combining accent `cafe\u{0301}`) match Naga's lexer (R3 P3).
    let unicode_spec = ShaderSlotSpec {
        slot_id: "post.unicode".to_owned(),
        stage: ShaderStage::FragmentPostProcess,
        fragment_entry: "cafe\u{0301}".to_owned(),
        vertex_entry: None,
        builtin_wgsl:
            "@fragment fn cafe\u{0301}() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
                .to_owned(),
    };
    validate_wgsl_source(
        "@fragment fn cafe\u{0301}() -> @location(0) vec4<f32> { return vec4<f32>(0.5); }",
        &unicode_spec,
        &ShaderLimits::default(),
    )
    .expect("Unicode XID entry point must be accepted");

    // Backend compile failure on a statically accepted override reverts fail-closed (P2 #3).
    assert!(
        reg.apply_override(
            "post.crt",
            id("runtime-err"),
            good_mod.to_owned(),
            &ShaderLimits::default(),
        )
        .unwrap()
    );
    assert!(
        reg.mark_compile_failed("post.crt", "naga validation error")
            .unwrap()
    );
    let after_fail = reg.resolve("post.crt").unwrap();
    assert_eq!(after_fail.wgsl, builtin);
    assert!(after_fail.owner.is_none());
    assert!(after_fail.used_fallback);
    assert!(matches!(
        reg.diagnostics().last().unwrap().errors.as_slice(),
        [ShaderError::CompileFailed { .. }]
    ));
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
        r#"{"schema_version":1,"id":"base","name":"Base","version":"0.2.0","kind":"base"}"#,
    )
    .unwrap();
    fs::write(base.join("meta.json"), "{}").unwrap();
    fs::write(base.join("sfx/confirm.wav"), b"wav-base").unwrap();
    fs::write(base.join("sfx/fallback.wav"), b"wav-fb").unwrap();

    // 1. Scaffolding rejects self-dependency and bad version reqs before creating dir (P2 #5).
    let self_dep_dir = mods.join("self-dep");
    assert!(
        scaffold_mod_dir(
            &self_dep_dir,
            &ScaffoldOptions {
                id: id("self-dep"),
                name: "Self Dep".to_owned(),
                game_namespace: None,
                base_id: Some(id("self-dep")),
                base_version_req: None,
                kind: PackKind::Overlay,
                schemas_rel_path: None,
                schema_mappings: vec![],
            },
        )
        .is_err()
    );
    assert!(!self_dep_dir.exists());

    let bad_req_dir = mods.join("bad-req");
    assert!(
        scaffold_mod_dir(
            &bad_req_dir,
            &ScaffoldOptions {
                id: id("bad-req"),
                name: "Bad Req".to_owned(),
                game_namespace: None,
                base_id: Some(id("base")),
                base_version_req: Some("not-a-semver".to_owned()),
                kind: PackKind::Overlay,
                schemas_rel_path: None,
                schema_mappings: vec![],
            },
        )
        .is_err()
    );
    assert!(!bad_req_dir.exists());

    // Orphaned base_version_req without base_id must also fail before creating dir (R2 #3).
    let orphan_req_dir = mods.join("orphan-req");
    assert!(
        scaffold_mod_dir(
            &orphan_req_dir,
            &ScaffoldOptions {
                id: id("orphan-req"),
                name: "Orphan Req".to_owned(),
                game_namespace: None,
                base_id: None,
                base_version_req: Some("not-a-semver".to_owned()),
                kind: PackKind::Overlay,
                schemas_rel_path: None,
                schema_mappings: vec![],
            },
        )
        .is_err()
    );
    assert!(!orphan_req_dir.exists());

    // Scaffold a starter overlay mod into `mods/my-mod` targeting the 0.2.0 base (default `*`).
    let mod_dir = mods.join("my-mod");
    let written = scaffold_mod_dir(
        &mod_dir,
        &ScaffoldOptions {
            id: id("my-mod"),
            name: "My Starter Mod".to_owned(),
            game_namespace: Some("demo".to_owned()),
            base_id: Some(id("base")),
            base_version_req: None,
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
                base_version_req: None,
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
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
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

    // 4. Moddable font lookup works via ThemeRegistry without exposing TrustedOverlay fonts.
    fs::create_dir_all(mod_dir.join("assets/fonts")).unwrap();
    fs::write(mod_dir.join("assets/fonts/pixel.ttf"), b"ttf-bytes").unwrap();
    let mut cat2 = PackCatalog::<DemoExt>::scan_with_roots(
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
        &[],
    );
    let plan2 = cat2.plan(&[], None, &saved);
    let content2 = cat2
        .load_plan(&spec, &plan2, &LoadOptions::default())
        .unwrap();
    let mut mod_theme = ThemeSpec::default();
    mod_theme
        .fonts
        .insert("body".to_owned(), "fonts/pixel".to_owned());
    let mut themes = ThemeRegistry::new(ThemeSpec::default(), ThemeSpec::default());
    themes
        .apply_mod_overlay(&mod_theme, &ThemeLimits::default())
        .unwrap();
    let font_file = themes
        .resolve_moddable_font_asset("body", &content2, &["ttf", "otf"])
        .expect("moddable font should resolve");
    assert_eq!(font_file.read().unwrap(), b"ttf-bytes");

    // 5. CLI reports preserve individual located mount/validation errors (P3 #9).
    let mut multi_docs = BTreeMap::new();
    for doc_name in ["meta_a", "meta_b"] {
        multi_docs.insert(
            doc_name.to_owned(),
            kit_pack::ty::DocSpec {
                root: kit_pack::ty::Ty::Struct(kit_pack::ty::StructTy::of(vec![(
                    "val",
                    kit_pack::ty::FieldDef::req(kit_pack::ty::Ty::Int { min: 1, max: 10 }),
                )])),
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        );
    }
    let strict_spec = ContentSpec::builder(PackSpec {
        docs: multi_docs,
        budgets: Vec::new(),
    })
    .file("meta_a", "meta_a.json")
    .file("meta_b", "meta_b.json")
    .build()
    .unwrap();
    fs::write(base.join("meta_a.json"), "{\n  \"val\": 99\n}\n").unwrap();
    fs::write(base.join("meta_b.json"), "{\n  \"val\": 99\n}\n").unwrap();
    let mut bad_cat = PackCatalog::<DemoExt>::scan_with_roots(
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
        &[],
    );
    let bad_inspect = inspect_catalog(
        &mut bad_cat,
        &strict_spec,
        &policy,
        &[],
        None,
        &saved,
        &LoadOptions::default(),
    );
    assert_eq!(
        bad_inspect.mount_errors.len(),
        2,
        "each error must stay a separate entry: {:?}",
        bad_inspect.mount_errors
    );
    assert!(
        bad_inspect
            .mount_errors
            .iter()
            .any(|e| e.contains("meta_a.json:2:")),
        "first error should carry file:line:col location: {:?}",
        bad_inspect.mount_errors
    );
    assert!(
        bad_inspect
            .mount_errors
            .iter()
            .any(|e| e.contains("meta_b.json:2:")),
        "second error should carry file:line:col location: {:?}",
        bad_inspect.mount_errors
    );

    // Discovery errors for invalid manifests also carry file:line:col locations (R2 #2).
    let bad_mod_dir = mods.join("bad-schema-mod");
    fs::create_dir_all(&bad_mod_dir).unwrap();
    fs::write(
        bad_mod_dir.join("mod.json"),
        "{\n  \"schema_version\": 99,\n  \"id\": \"bad-schema-mod\",\n  \"name\": \"Bad\",\n  \"version\": \"1.0.0\",\n  \"kind\": \"overlay\"\n}\n",
    )
    .unwrap();
    let mut disc_cat = PackCatalog::<DemoExt>::scan_with_roots(
        &[ScanPath::Pack(base)],
        &[ScanPath::Folder(mods)],
        &[],
    );
    let disc_inspect = inspect_catalog(
        &mut disc_cat,
        &spec,
        &policy,
        &[],
        None,
        &saved,
        &LoadOptions::default(),
    );
    assert!(
        disc_inspect
            .invalid
            .iter()
            .any(|inv| inv.error.contains("mod.json:2:")),
        "invalid manifest discovery error should carry mod.json line/col: {:?}",
        disc_inspect.invalid
    );

    // Truncated diagnostic snippet stays within 128 bytes total including `...` (R2 #4).
    let long_raw = format!("#{}", "z".repeat(200));
    let Err(ThemeError::InvalidColor { raw }) = Rgba8::parse_hex(&long_raw) else {
        panic!("expected InvalidColor");
    };
    assert!(
        raw.len() <= 128,
        "snippet exceeded 128 bytes: {}",
        raw.len()
    );
    assert!(raw.ends_with("..."));
}
