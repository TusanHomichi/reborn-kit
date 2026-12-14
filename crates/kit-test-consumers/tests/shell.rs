//! Exercise the manifests as a desktop consumer and a portable consumer.
//! Run this here so a missing desktop workspace cannot hide its own tests.

use serde::Deserialize;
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
        for dep in &package.dependencies {
            assert!(
                !matches!(dep.name.as_str(), "kit-bevy-host" | "bevy" | "wgpu-types"),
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
