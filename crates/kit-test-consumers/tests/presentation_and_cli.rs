//! Consumer integration tests proving `kit-ui` works across invented game
//! schemas without any game-specific logic in `kit-ui`.

use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::ScanPath;
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{GameExt, PackId, PackKind};
use kit_pack::num::FloatPolicy;
use kit_pack::resolver::ModEntry;
use kit_pack::saves::{AssetPattern, PresentationPolicy};
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, Ty};
use kit_ui::{
    AudioBus, AudioCueLimits, AudioCueSpec, AudioCueTable, Rgba8, ScaffoldOptions, ShaderLimits,
    ShaderRegistry, ShaderSlotSpec, ShaderStage, ThemeLimits, ThemeRegistry, ThemeSpec,
    UiLayoutLimits, UiNode, UiNodeKind, UiScreenSpec, UiStyle, UiTrustZone, inspect_catalog,
    render_template, scaffold_mod_dir, validate_catalog,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

fn id(raw: &str) -> PackId {
    PackId::new(raw).unwrap()
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StarlightExt {}

impl GameExt for StarlightExt {
    const NAMESPACE: &'static str = "starlight";
}

fn consumer_spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "theme".to_owned(),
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
    .file("theme", "theme.json")
    .build()
    .expect("valid spec")
}

#[test]
fn presentation_and_cli_work_end_to_end_for_an_invented_game() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("starlight-base");
    let mods_dir = tmp.path().join("mods");
    fs::create_dir_all(root_dir.join("audio/ui")).unwrap();
    fs::create_dir_all(&mods_dir).unwrap();

    fs::write(
        root_dir.join("mod.json"),
        r#"{"schema_version":1,"id":"starlight-base","name":"Starlight Base","version":"1.0.0","kind":"base"}"#,
    )
    .unwrap();
    fs::write(
        root_dir.join("theme.json"),
        r##"{"colors":{"bg":"#0a0e1a"}}"##,
    )
    .unwrap();
    fs::write(root_dir.join("audio/ui/chime.wav"), b"base-chime").unwrap();

    // Scaffold an art/presentation overlay.
    let mod_dir = mods_dir.join("neon-skin");
    scaffold_mod_dir(
        &mod_dir,
        &ScaffoldOptions {
            id: id("neon-skin"),
            name: "Neon Skin".to_owned(),
            game_namespace: Some("starlight".to_owned()),
            base_id: Some(id("starlight-base")),
            base_version_req: Some("^1.0.0".to_owned()),
            kind: PackKind::Overlay,
            schemas_rel_path: None,
            schema_mappings: vec![],
        },
    )
    .unwrap();
    fs::create_dir_all(mod_dir.join("assets/audio/ui")).unwrap();
    fs::write(mod_dir.join("assets/audio/ui/chime.ogg"), b"neon-chime").unwrap();

    let policy = PresentationPolicy {
        patterns: &[AssetPattern {
            dir: "audio/*",
            extensions: &["ogg", "wav"],
        }],
    };
    let spec = consumer_spec();
    let mut catalog = PackCatalog::<StarlightExt>::scan_with_roots(
        &[ScanPath::Pack(root_dir)],
        &[ScanPath::Folder(mods_dir)],
        &[],
    );
    let saved = [ModEntry {
        id: id("neon-skin"),
        enabled: true,
    }];

    let report = inspect_catalog(
        &mut catalog,
        &spec,
        &policy,
        &[],
        None,
        &saved,
        &LoadOptions::default(),
    );
    assert!(report.ready);
    assert_eq!(report.save_scope.as_deref(), Some("vanilla"));
    assert!(report.stack_fingerprint.is_some());

    let val = validate_catalog(
        &mut catalog,
        &spec,
        &[],
        None,
        &saved,
        &LoadOptions::default(),
    );
    assert!(val.ok, "{:?}", val.errors);

    // Trusted overlay theme stays untouched while moddable theme restyles.
    let mut trusted = ThemeSpec::default();
    trusted
        .colors
        .insert("bg".to_owned(), Rgba8::parse_hex("#101018").unwrap());
    let mut default_ui = ThemeSpec::default();
    default_ui
        .colors
        .insert("bg".to_owned(), Rgba8::parse_hex("#0a0e1a").unwrap());
    let mut themes = ThemeRegistry::new(trusted.clone(), default_ui);

    let mut skin = ThemeSpec::default();
    skin.colors
        .insert("bg".to_owned(), Rgba8::parse_hex("#ff00aa").unwrap());
    themes
        .apply_mod_overlay(&skin, &ThemeLimits::default())
        .unwrap();
    assert_eq!(
        themes.theme_for(UiTrustZone::Moddable).color("bg"),
        Some(Rgba8::new(0xff, 0x00, 0xaa, 0xff))
    );
    assert_eq!(themes.theme_for(UiTrustZone::TrustedOverlay), &trusted);

    // Layout validates and renders bindings while rejecting protected screen IDs.
    let reserved: BTreeSet<String> = ["recovery".to_owned()].into_iter().collect();
    let hud = UiScreenSpec {
        id: "hud.cockpit".to_owned(),
        trust_zone: UiTrustZone::Moddable,
        root: UiNode {
            id: Some("panel".to_owned()),
            kind: UiNodeKind::Text {
                template: "Shield: {shield}%".to_owned(),
            },
            style: UiStyle::default(),
            children: vec![],
        },
    };
    hud.validate(&UiLayoutLimits::default(), true, &reserved)
        .unwrap();
    let mut bindings = BTreeMap::new();
    bindings.insert("shield".to_owned(), "88".to_owned());
    assert_eq!(
        render_template("Shield: {shield}%", &bindings, 64),
        "Shield: 88%"
    );

    // Shader slot rejects whitespace-obfuscated @compute and falls back fail-closed.
    let mut shaders = ShaderRegistry::new();
    let builtin = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
    shaders.register_slot(ShaderSlotSpec {
        slot_id: "post.scanlines".to_owned(),
        stage: ShaderStage::FragmentPostProcess,
        fragment_entry: "fs_main".to_owned(),
        vertex_entry: None,
        builtin_wgsl: builtin.to_owned(),
    });
    assert!(
        !shaders
            .apply_override(
                "post.scanlines",
                id("neon-skin"),
                "@/*c*/compute fn cs() {} @fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }".to_owned(),
                &ShaderLimits::default(),
            )
            .unwrap()
    );
    assert_eq!(shaders.resolve("post.scanlines").unwrap().wgsl, builtin);

    // Logical audio cue routes to overlay `.ogg`.
    let plan = catalog.plan(&[], None, &saved);
    let content = catalog
        .load_plan(&spec, &plan, &LoadOptions::default())
        .unwrap();
    let mut cues = AudioCueTable::default();
    cues.cues.insert(
        "ui.chime".to_owned(),
        AudioCueSpec {
            bus: AudioBus::Ui,
            asset_stem: "audio/ui/chime".to_owned(),
            volume_pct: 100,
            pitch_cents: 0,
            looping: false,
            fallback_stem: None,
        },
    );
    cues.validate(&AudioCueLimits::default()).unwrap();
    let resolved = cues.resolve("ui.chime", &content, &["ogg", "wav"]).unwrap();
    assert_eq!(resolved.pack.as_str(), "neon-skin");
    assert_eq!(
        content.asset(&resolved.asset_path).unwrap().read().unwrap(),
        b"neon-chime"
    );
}
