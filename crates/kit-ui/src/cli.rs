//! Unified, game-agnostic mod CLI reporting (`inspect`, `validate`, `scaffold`)
//! built on [`kit_pack::PackCatalog`], [`kit_pack::scaffold`], and
//! [`kit_pack::loader::Content::stack_fingerprint`].

use kit_diag::SourceMap;
use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::loader::LoadOptions;
use kit_pack::manifest::{GameExt, PackId, PackKind};
use kit_pack::report::{KitPackError, Report};
use kit_pack::resolver::{ModEntry, ModInfo, PlanStatus};
use kit_pack::saves::{PresentationPolicy, SaveScope, save_plan};
use kit_pack::scaffold::vscode_schema_settings;
use semver::VersionReq;
use serde::Serialize;
use serde_json::json;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

/// Summary of one discovered valid pack for CLI output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModPackSummary {
    /// Pack identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// SemVer version string.
    pub version: String,
    /// Pack kind (`base`, `sandbox`, `overlay`, `total_conversion`).
    pub kind: String,
    /// On-disk location, when backed by disk.
    pub path: Option<String>,
    /// Whether this pack is part of the active resolved load order.
    pub active: bool,
}

/// Summary of one invalid pack discovered during scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvalidPackSummary {
    /// Source label or path.
    pub label: String,
    /// Claimed pack id, if parseable.
    pub id: Option<String>,
    /// Human-readable error message.
    pub error: String,
}

/// Summary of one ignored directory/file encountered during scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IgnoredPackSummary {
    /// Entry label or path.
    pub label: String,
    /// Reason it was ignored.
    pub reason: String,
}

/// Structured report produced by [`inspect_catalog`] for both JSON and human
/// CLI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModInspectReport {
    /// Whether the resolved load plan is ready.
    pub ready: bool,
    /// Human-readable plan summary.
    pub plan_summary: String,
    /// Active load order of pack IDs (root first).
    pub load_order: Vec<String>,
    /// Save-isolation scope (`"vanilla"` or isolated slug), when ready.
    pub save_scope: Option<String>,
    /// SHA-256 stack fingerprint hex string when mounted and readable.
    pub stack_fingerprint: Option<String>,
    /// Explicit error when stack fingerprinting failed (never silently hidden).
    pub stack_fingerprint_error: Option<String>,
    /// Whether discovery was incomplete (unreadable folder/entry).
    pub incomplete_scan: bool,
    /// Every valid discovered pack.
    pub packs: Vec<ModPackSummary>,
    /// Every invalid pack candidate.
    pub invalid: Vec<InvalidPackSummary>,
    /// Every ignored entry.
    pub ignored: Vec<IgnoredPackSummary>,
    /// Individual located mount/validation errors, if mounting failed.
    pub mount_errors: Vec<String>,
}

impl ModInspectReport {
    /// Renders a clean, deterministic human-readable report for terminal output.
    #[must_use]
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Status: {} ({})",
            if self.ready && self.mount_errors.is_empty() {
                "ready"
            } else {
                "blocked"
            },
            self.plan_summary
        );
        if !self.load_order.is_empty() {
            let _ = writeln!(out, "Load order: {}", self.load_order.join(" -> "));
        }
        if let Some(scope) = &self.save_scope {
            let _ = writeln!(out, "Save scope: {scope}");
        }
        match (&self.stack_fingerprint, &self.stack_fingerprint_error) {
            (Some(fp), _) => {
                let _ = writeln!(out, "Stack fingerprint: {fp}");
            }
            (None, Some(err)) => {
                let _ = writeln!(out, "Stack fingerprint: unavailable ({err})");
            }
            (None, None) => {}
        }
        if self.incomplete_scan {
            let _ = writeln!(
                out,
                "Warning: scan was incomplete (unreadable entries present)"
            );
        }
        if !self.packs.is_empty() {
            let _ = writeln!(out, "Packs ({}):", self.packs.len());
            for p in &self.packs {
                let marker = if p.active { "*" } else { " " };
                let _ = writeln!(out, "  [{marker}] {} {} ({})", p.id, p.version, p.kind);
            }
        }
        if !self.invalid.is_empty() {
            let _ = writeln!(out, "Invalid ({}):", self.invalid.len());
            for inv in &self.invalid {
                let _ = writeln!(out, "  - {}: {}", inv.label, inv.error);
            }
        }
        if !self.mount_errors.is_empty() {
            let _ = writeln!(out, "Errors ({}):", self.mount_errors.len());
            for err in &self.mount_errors {
                let _ = writeln!(out, "  - {err}");
            }
        }
        out
    }
}

/// Structured validation report produced by [`validate_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModValidateReport {
    /// `true` iff the plan is ready, zero invalid packs exist, and content
    /// validation passed without error.
    pub ok: bool,
    /// Human-readable plan summary.
    pub plan_summary: String,
    /// Active load order of pack IDs.
    pub load_order: Vec<String>,
    /// Individual located validation, plan, and invalid-pack error messages.
    pub errors: Vec<String>,
}

impl ModValidateReport {
    /// Renders a concise terminal summary.
    #[must_use]
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Validation: {} ({})",
            if self.ok { "ok" } else { "failed" },
            self.plan_summary
        );
        if !self.load_order.is_empty() {
            let _ = writeln!(out, "Load order: {}", self.load_order.join(" -> "));
        }
        for err in &self.errors {
            let _ = writeln!(out, "  error: {err}");
        }
        out
    }
}

/// Renders one [`KitPackError`] with its `source/path:line:col` location when
/// present in `sources`.
fn render_single_error(error: &KitPackError, sources: &SourceMap) -> String {
    if let Some(at) = &error.at
        && let Some(file) = sources.file(at.file)
    {
        let (line, col) = kit_diag::line_col(&file.text, at.span.start);
        format!("{error} ({}/{}:{line}:{col})", file.source_label, file.path)
    } else {
        error.to_string()
    }
}

/// Renders each individual [`KitPackError`] in `report` with its
/// `source/path:line:col` location when present in `sources`, preserving one
/// entry per error for both JSON arrays and human lists.
fn render_report_errors(report: &Report, sources: &SourceMap) -> Vec<String> {
    report
        .errors
        .iter()
        .map(|error| render_single_error(error, sources))
        .collect()
}

/// Inspects a scanned [`PackCatalog`], resolves the load plan, mounts and
/// validates content against `spec`, computes save isolation and stack
/// fingerprint (surfacing fingerprint read errors explicitly), and returns a
/// structured [`ModInspectReport`].
#[must_use]
pub fn inspect_catalog<Ext: GameExt>(
    catalog: &mut PackCatalog<Ext>,
    spec: &ContentSpec,
    policy: &PresentationPolicy,
    reserved_roots: &[ModInfo],
    selected_root: Option<&PackId>,
    saved_entries: &[ModEntry],
    options: &LoadOptions,
) -> ModInspectReport {
    let plan = catalog.plan(reserved_roots, selected_root, saved_entries);
    let plan_summary = plan.describe_plan();
    let ready = plan.status == PlanStatus::Ready;
    let load_order: Vec<String> = plan
        .load_order
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let active_set: std::collections::BTreeSet<&str> =
        plan.load_order.iter().map(PackId::as_str).collect();

    let packs = catalog
        .found()
        .iter()
        .map(|fp| ModPackSummary {
            id: fp.pack.manifest.id.as_str().to_owned(),
            name: fp.pack.manifest.name.clone(),
            version: fp.pack.manifest.version.to_string(),
            kind: fp.pack.manifest.kind.as_str().to_owned(),
            path: fp.path.as_ref().map(|p| p.display().to_string()),
            active: active_set.contains(fp.pack.manifest.id.as_str()),
        })
        .collect();
    let invalid = catalog
        .invalid()
        .iter()
        .map(|inv| InvalidPackSummary {
            label: inv.source.clone(),
            id: inv.id.as_ref().map(|id| id.as_str().to_owned()),
            error: render_single_error(&inv.error, catalog.sources()),
        })
        .collect();
    let ignored = catalog
        .ignored()
        .iter()
        .map(|ign| IgnoredPackSummary {
            label: ign.label.clone(),
            reason: format!("{:?}", ign.reason),
        })
        .collect();
    let incomplete_scan = catalog.incomplete().is_some();

    let mut save_scope = None;
    let mut stack_fingerprint = None;
    let mut stack_fingerprint_error = None;
    let mut mount_errors = Vec::new();

    if ready {
        match catalog.load_plan(spec, &plan, options) {
            Ok(content) => {
                let sp = save_plan(&content, policy);
                save_scope = Some(match sp.scope {
                    SaveScope::Vanilla => "vanilla".to_owned(),
                    SaveScope::Profile { slug } => slug,
                });
                match content.stack_fingerprint() {
                    Ok(fp) => stack_fingerprint = Some(fp.sha256),
                    Err(err) => stack_fingerprint_error = Some(err.to_string()),
                }
            }
            Err(report) => {
                mount_errors = render_report_errors(&report, catalog.sources());
            }
        }
    }

    ModInspectReport {
        ready,
        plan_summary,
        load_order,
        save_scope,
        stack_fingerprint,
        stack_fingerprint_error,
        incomplete_scan,
        packs,
        invalid,
        ignored,
        mount_errors,
    }
}

/// Validates a scanned [`PackCatalog`] against `spec` using
/// [`PackCatalog::check_plan`] (strict validation, rejecting any invalid pack
/// candidate or mount error).
#[must_use]
pub fn validate_catalog<Ext: GameExt>(
    catalog: &mut PackCatalog<Ext>,
    spec: &ContentSpec,
    reserved_roots: &[ModInfo],
    selected_root: Option<&PackId>,
    saved_entries: &[ModEntry],
    options: &LoadOptions,
) -> ModValidateReport {
    let plan = catalog.plan(reserved_roots, selected_root, saved_entries);
    let plan_summary = plan.describe_plan();
    let load_order: Vec<String> = plan
        .load_order
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let mut errors: Vec<String> = catalog
        .invalid()
        .iter()
        .map(|inv| {
            format!(
                "{}: {}",
                inv.source,
                render_single_error(&inv.error, catalog.sources())
            )
        })
        .collect();

    if plan.status != PlanStatus::Ready {
        errors.push(plan_summary.clone());
    } else if let Err(report) = catalog.check_plan(spec, &plan, options) {
        errors.extend(render_report_errors(&report, catalog.sources()));
    }

    ModValidateReport {
        ok: errors.is_empty(),
        plan_summary,
        load_order,
        errors,
    }
}

/// Options for scaffolding a new starter mod directory on disk.
#[derive(Debug, Clone)]
pub struct ScaffoldOptions {
    /// New pack id.
    pub id: PackId,
    /// Human-readable display name.
    pub name: String,
    /// Optional game extension namespace (writes `"game": { "<ns>": {} }` when set).
    pub game_namespace: Option<String>,
    /// Optional target root id to declare in `requires` (for overlays).
    pub base_id: Option<PackId>,
    /// Optional SemVer requirement for `base_id` (defaults to `"*"` when `None`
    /// so 0.x, 1.x, and 2.x roots are all accepted unless constrained).
    pub base_version_req: Option<String>,
    /// Whether this starter mod is an overlay or total conversion.
    pub kind: PackKind,
    /// Optional relative POSIX path to schema directory for `.vscode/settings.json`.
    pub schemas_rel_path: Option<String>,
    /// Optional `(schema_file, glob_pattern)` mappings for `.vscode/settings.json`.
    pub schema_mappings: Vec<(String, String)>,
}

/// Creates a new starter mod directory at `target_dir` containing a valid
/// `schema_version: 1` `mod.json` (and `.vscode/settings.json` when
/// `schemas_rel_path` and `schema_mappings` are supplied), refusing to
/// overwrite any existing directory or file.
///
/// # Errors
///
/// Returns an [`std::io::Error`] if `target_dir` already exists, if `opts.kind`
/// is not an authorable mod kind (`overlay` or `total_conversion`), if an
/// overlay declares itself as its own `base_id`, if `base_version_req` is not
/// a valid SemVer requirement, or if creating any starter file fails.
pub fn scaffold_mod_dir(target_dir: &Path, opts: &ScaffoldOptions) -> std::io::Result<Vec<String>> {
    if !matches!(opts.kind, PackKind::Overlay | PackKind::TotalConversion) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "scaffold kind must be overlay or total_conversion, got {}",
                opts.kind.as_str()
            ),
        ));
    }
    if opts.name.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "scaffold pack name must not be empty",
        ));
    }
    if let Some(ns) = &opts.game_namespace
        && ns.trim().is_empty()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "scaffold game_namespace must not be empty when set",
        ));
    }
    if opts.kind == PackKind::Overlay && opts.base_id.as_ref() == Some(&opts.id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "overlay `{}` cannot require itself as `base_id`",
                opts.id.as_str()
            ),
        ));
    }
    if opts.base_version_req.is_some() && (opts.kind != PackKind::Overlay || opts.base_id.is_none())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "base_version_req requires kind == overlay and a base_id",
        ));
    }
    let validated_req = if opts.kind == PackKind::Overlay && opts.base_id.is_some() {
        let raw = opts.base_version_req.as_deref().unwrap_or("*");
        VersionReq::parse(raw).map_err(|err| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid base_version_req `{raw}`: {err}"),
            )
        })?;
        Some(raw.to_owned())
    } else {
        None
    };

    // Create parent chain, then atomically create `target_dir` itself so
    // concurrent or pre-existing directories fail closed with AlreadyExists.
    if let Some(parent) = target_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(target_dir)?;

    let mut manifest = json!({
        "schema_version": 1,
        "id": opts.id.as_str(),
        "name": opts.name,
        "version": "0.1.0",
        "kind": opts.kind.as_str(),
    });
    if opts.kind == PackKind::Overlay
        && let (Some(base_id), Some(req)) = (&opts.base_id, &validated_req)
    {
        let mut req_map = serde_json::Map::new();
        req_map.insert(base_id.as_str().to_owned(), json!(req));
        if let Some(obj) = manifest.as_object_mut() {
            obj.insert("requires".to_owned(), serde_json::Value::Object(req_map));
        }
    }
    if let Some(ns) = &opts.game_namespace {
        let mut game_block = serde_json::Map::new();
        game_block.insert(ns.clone(), json!({}));
        if let Some(obj) = manifest.as_object_mut() {
            obj.insert("game".to_owned(), serde_json::Value::Object(game_block));
        }
    }
    let mut manifest_text =
        serde_json::to_string_pretty(&manifest).map_err(std::io::Error::other)?;
    manifest_text.push('\n');

    let mut written = Vec::new();
    write_new_file(&target_dir.join("mod.json"), manifest_text.as_bytes())?;
    written.push("mod.json".to_owned());

    if let Some(rel) = &opts.schemas_rel_path
        && !opts.schema_mappings.is_empty()
    {
        let vscode_dir = target_dir.join(".vscode");
        fs::create_dir_all(&vscode_dir)?;
        let settings = vscode_schema_settings(rel, &opts.schema_mappings);
        write_new_file(&vscode_dir.join("settings.json"), settings.as_bytes())?;
        written.push(".vscode/settings.json".to_owned());
    }

    Ok(written)
}

fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    Ok(())
}
