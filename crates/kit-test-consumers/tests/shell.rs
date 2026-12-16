//! Exercise the manifests as a desktop consumer and a portable consumer.
//! Run this here so a missing desktop workspace cannot hide its own tests.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Deserialize)]
struct Workspace {
    workspace_root: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    uses_default_features: bool,
    features: Vec<String>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
}

fn workspace(dir: &Path) -> Workspace {
    // Let Cargo interpret inherited features, aliases and workspace membership.
    // No resolution of desktop dependencies in the portable environment.
    let output = Command::new(env!("CARGO"))
        .current_dir(dir)
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version=1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Cargo could not load {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn desktop_host_is_a_separately_consumable_library() {
    let portable = workspace(Path::new("."));
    for package in &portable.packages {
        assert_ne!(package.name, "kit-bevy-host");
        assert_ne!(package.name, "kit-audio");
        for dep in &package.dependencies {
            assert!(
                !matches!(
                    dep.name.as_str(),
                    "kit-bevy-host" | "kit-audio" | "bevy" | "wgpu-types" | "rodio" | "cpal"
                ),
                "portable crate {} directly depends on {}",
                package.name,
                dep.name
            );
        }
    }

    let shell = portable.workspace_root.join("shell");
    let desktop = workspace(&shell);
    assert_eq!(desktop.workspace_root, shell);
    let host = desktop
        .packages
        .iter()
        .find(|p| p.name == "kit-bevy-host")
        .expect("desktop host package");
    assert!(
        host.targets
            .iter()
            .any(|t| t.kind.iter().any(|k| k == "lib"))
    );
    let bevy = host
        .dependencies
        .iter()
        .find(|d| d.name == "bevy")
        .expect("Bevy dependency");
    assert!(!bevy.uses_default_features);
    assert!(bevy.features.iter().any(|f| f == "2d"));
    assert!(bevy.features.iter().any(|f| f == "ui"));
    assert!(!bevy.features.iter().any(|f| f == "bevy_audio"));
}

#[test]
fn desktop_audio_is_a_device_free_library_with_opt_in_flac() {
    // Read Cargo's resolved manifest from the portable suite. If the shell
    // drops this member, its own audio tests disappear from workspace runs.
    let shell = workspace(Path::new(".")).workspace_root.join("shell");
    let desktop = workspace(&shell);
    assert_eq!(desktop.workspace_root, shell);
    let audio = desktop
        .packages
        .iter()
        .find(|p| p.name == "kit-audio")
        .expect("desktop audio package");
    assert!(
        audio
            .targets
            .iter()
            .any(|t| t.kind.iter().any(|k| k == "lib"))
    );
    for dep in &audio.dependencies {
        assert!(
            !matches!(
                dep.name.as_str(),
                "bevy" | "bevy_audio" | "cpal" | "kit-bevy-host"
            ),
            "standalone audio pulls in {}",
            dep.name
        );
    }
    let rodio = audio
        .dependencies
        .iter()
        .find(|d| d.name == "rodio")
        .expect("stream adapter");
    assert!(!rodio.uses_default_features);
    let mut decoders = rodio.features.clone();
    decoders.sort();
    assert_eq!(decoders, ["hound", "lewton"]);
    assert!(audio.features.get("default").is_none_or(Vec::is_empty));
    assert_eq!(audio.features["flac"], ["rodio/claxon"]);
}
