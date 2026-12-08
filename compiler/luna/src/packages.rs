//! Explicit source-package inputs for the driver. Dependency discovery and build
//! identities belong to the build tool; this API does not infer them from paths.
use crate::cli::Emit;
use crate::frontend::{Artifact, discover_sources_excluding};
use crate::package_cache::{
    ArtifactKind, CachedParsedFile, CachedParsedPackage, CachedUpstreamProtocols, DiskPackageCache,
    IncrementalConfig, PackageSnapshotKey, PreloadedPackageSources, ResolvedExportSnapshot, Sha256,
    Stage4AstCacheSnapshot, UpstreamKeyInputs, VerifiedCheckCertificate,
    VerifiedUpstreamCertificate, compute_parsed_package_key_from_hashes,
    compute_upstream_key_with_preloaded, compute_upstream_key_with_preloaded_digests,
    decode_parsed_package, decode_verified_check, decode_verified_upstream,
    derive_elaborated_base_key, derive_hir_base_key, derive_no_tests_upstream_key,
    derive_resolved_base_key, derive_resolved_export_key, derive_stage4_ast_key,
    derive_verified_check_key,
    encode_parsed_package, encode_resolved_export_snapshot, encode_selectors_tag,
    encode_stage4_ast_cache, encode_verified_check, encode_verified_upstream,
    global_elaborated_cache, global_hir_base_cache, global_parsed_cache,
    global_resolved_base_cache, global_resolved_export_cache, global_stage4_cache,
    global_verified_cache, global_verified_check_cache, parallel_map_ordered,
    partition_closed_upstream,
};
use diagnostic::FlurryError;
use interface::{CompilerConfig, CompilerInstance, Session};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

pub use pkg_manifest::SourcePackage;

/// Conventional root source file kind for a `package.fl` package layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageEntryKind {
    Library,
    Binary,
}

/// Evaluation boundary for `package.fl` manifests.
///
/// Full comptime evaluation of `build.{package,targets,tasks}` DAGs is deferred
/// until `08-library` lands the `library/build` package APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestEvaluation {
    DeferredAwaitingBuildLibrary { manifest_path: PathBuf },
}

/// Discovered `package.fl` manifest root and conventional source layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    pub root: PathBuf,
    pub manifest_path: PathBuf,
    pub entry: Option<(PackageEntryKind, PathBuf)>,
    pub scripts_dir: Option<PathBuf>,
    pub evaluation: ManifestEvaluation,
}

/// Discover the nearest ancestor `package.fl` manifest starting from `start`
/// (either a directory or a file inside a package) and probe conventional
/// `src/{lib,main}.fl` (or `{lib,main}.fl`) and `scripts/` layout without
/// evaluating `build.{package,targets,tasks}` yet.
pub fn discover_package_manifest(
    start: &std::path::Path,
) -> Result<Option<PackageManifest>, String> {
    if start.as_os_str().is_empty() {
        return Err("package manifest discovery path must not be empty".into());
    }
    let start_dir = if start.is_dir() {
        start
    } else {
        start
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
    };
    let mut cursor = Some(start_dir);
    let mut found_dir = None;
    while let Some(dir) = cursor {
        let candidate = dir.join("package.fl");
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "package manifest discovery does not support symlink '{}'",
                        candidate.display()
                    ));
                }
                if meta.is_file() {
                    found_dir = Some(dir.to_path_buf());
                    break;
                }
                return Err(format!(
                    "expected '{}' to be a regular package.fl manifest file",
                    candidate.display()
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "cannot inspect package manifest '{}': {err}",
                    candidate.display()
                ));
            }
        }
        cursor = dir.parent().filter(|p| !p.as_os_str().is_empty());
    }
    let Some(dir) = found_dir else {
        return Ok(None);
    };
    let root = std::fs::canonicalize(&dir)
        .map_err(|e| format!("cannot canonicalize package root '{}': {e}", dir.display()))?;
    let manifest_path = root.join("package.fl");
    let probe_pair = |lib: PathBuf,
                      main: PathBuf|
     -> Result<Option<(PackageEntryKind, PathBuf)>, String> {
        match (lib.is_file(), main.is_file()) {
            (true, true) => Err(format!(
                "package '{}' contains both {} and {}; explicit target selection awaits build.package evaluation",
                root.display(),
                lib.display(),
                main.display()
            )),
            (true, false) => Ok(Some((PackageEntryKind::Library, lib))),
            (false, true) => Ok(Some((PackageEntryKind::Binary, main))),
            (false, false) => Ok(None),
        }
    };
    let entry = match probe_pair(root.join("src/lib.fl"), root.join("src/main.fl"))? {
        Some(found) => Some(found),
        None => probe_pair(root.join("lib.fl"), root.join("main.fl"))?,
    };
    let scripts_candidate = root.join("scripts");
    let scripts_dir = scripts_candidate.is_dir().then_some(scripts_candidate);
    Ok(Some(PackageManifest {
        root,
        manifest_path: manifest_path.clone(),
        entry,
        scripts_dir,
        evaluation: ManifestEvaluation::DeferredAwaitingBuildLibrary { manifest_path },
    }))
}

/// Observed filesystem state of an external configuration file (such as `language-items.conf`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigFileState {
    Present([u8; 32]),
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFileInput {
    pub path: PathBuf,
    pub state: ConfigFileState,
}

/// Inputs observed by the frontend, not a cache key or a filesystem transaction.
#[derive(Debug, Default)]
pub struct CompilationInputs {
    pub sources: Vec<SourceInput>,
    /// Absolute directories whose entries participate in source discovery.
    /// Revalidate membership as well as file contents before reusing a result.
    pub directories: Vec<(u32, PathBuf)>,
    pub discovery: Vec<SourceDiscovery>,
    pub config_files: Vec<ConfigFileInput>,
    /// Stage 5 HIR semantic hashes observed during compilation.
    pub item_hashes: BTreeMap<nir::DeclarationId, hir::HirItemHash>,
    /// Fine-grained `build.*` configuration keys actually read during compilation.
    pub tracked_build_keys: BTreeSet<String>,
}

#[derive(Debug)]
pub struct SourceDiscovery {
    pub resolution_id: u32,
    pub root: PathBuf,
    pub canonical_root: PathBuf,
    pub exclusions: Vec<PathBuf>,
    /// Relative paths returned by the same scan used to compile this package.
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DiscoveryChange {
    pub resolution_id: u32,
    pub added_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub added_directories: Vec<PathBuf>,
    pub removed_directories: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct SourceInput {
    pub resolution_id: u32,
    pub identity: u64,
    pub path: PathBuf,
    /// The normalized text actually held by the compiler's source map.
    pub text: Arc<str>,
    /// Exact UTF-8 text returned by the file loader before normalization.
    pub raw_text: Arc<str>,
}

/// Compile an explicit package set and retain the source-map inputs used by
/// that same invocation. Protocol selection and package identities remain
/// explicit request inputs and must also participate in a build cache key.
pub fn compile_with_inputs(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<(Artifact, CompilationInputs), String> {
    compile_with_target_and_inputs(
        packages,
        dependencies,
        primary,
        builtin,
        protocols,
        selectors,
        None,
    )
}

/// Compile an explicit package set with explicit target data and retain
/// observed source-map inputs.
pub fn compile_with_target_and_inputs(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<(Artifact, CompilationInputs), String> {
    let mut inputs = CompilationInputs::default();
    let (artifact, _) = compile_observed_for_target(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        Some(&mut inputs),
        target,
    )?;
    Ok((artifact, inputs))
}

#[derive(Clone)]
struct ObservedLoader {
    root: PathBuf,
    preloaded: Arc<HashMap<PathBuf, Arc<str>>>,
    text: Arc<std::sync::Mutex<BTreeMap<PathBuf, Arc<str>>>>,
}

impl rustc_span::source_map::FileLoader for ObservedLoader {
    fn file_exists(&self, path: &std::path::Path) -> bool {
        self.preloaded.contains_key(&self.root.join(path)) || path.exists()
    }

    fn read_file(&self, path: &std::path::Path) -> std::io::Result<String> {
        let key = self.root.join(path);
        let mut text = self
            .text
            .lock()
            .map_err(|_| std::io::Error::other("source observation lock poisoned"))?;
        // SourceMap retains the first source for a filename. Match that rule
        // for raw observations even if an input is requested more than once.
        if let Some(value) = text.get(&key) {
            return Ok(value.to_string());
        }
        if let Some(preloaded) = self.preloaded.get(&key) {
            text.insert(key, Arc::clone(preloaded));
            return Ok(preloaded.to_string());
        }
        let value = std::fs::read_to_string(path)?;
        text.insert(key, Arc::from(value.as_str()));
        Ok(value)
    }
}

impl ObservedLoader {
    fn get(&self, path: &std::path::Path) -> Result<Arc<str>, String> {
        self.text
            .lock()
            .map_err(|_| "source observation lock poisoned")?
            .get(&self.root.join(path))
            .cloned()
            .ok_or_else(|| "missing loaded source observation".into())
    }
}

pub fn compile(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
) -> Result<Artifact, String> {
    compile_with_builtin(packages, dependencies, primary, None)
}

const DEFAULT_PRELUDE_PACKAGE_NAMES: [&str; 5] =
    ["builtin", "meta", "build", "attrs", "verification"];

/// Resolve the 5-prelude provider set (`builtin`, `meta`, `build`, `attrs`,
/// `verification`, excluding `std`) when a caller designates `builtin` without
/// supplying an explicit `preludes` slice.
pub(crate) fn default_preludes_for_builtin(
    packages: &[SourcePackage],
    builtin: Option<u32>,
) -> Vec<u32> {
    let Some(builtin_id) = builtin else {
        return Vec::new();
    };
    let mut preludes = Vec::new();
    if packages.iter().any(|pkg| pkg.resolution_id == builtin_id) {
        preludes.push(builtin_id);
    }
    for pkg in packages {
        if pkg.resolution_id != builtin_id
            && DEFAULT_PRELUDE_PACKAGE_NAMES.contains(&pkg.name.as_str())
            && !preludes.contains(&pkg.resolution_id)
        {
            preludes.push(pkg.resolution_id);
        }
    }
    preludes
}

/// The caller designates a supplied source package as builtin; when sysroot
/// sibling packages (`meta`, `build`, `attrs`, `verification`) are also
/// supplied, their preludes are injected per the 5-prelude rule (`std` excluded).
pub fn compile_with_builtin(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
) -> Result<Artifact, String> {
    compile_stage(packages, dependencies, primary, builtin, Emit::Nir, None)
}

/// Compile an explicit package set with explicit prelude provider IDs.
pub fn compile_with_preludes(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    preludes: &[u32],
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<Artifact, String> {
    compile_observed_with_preludes(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        None,
        target,
        preludes,
        None,
    )
    .map(|(artifact, _)| artifact)
}

pub(crate) fn compile_stage(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
) -> Result<Artifact, String> {
    compile_stage_with_protocols(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        &Default::default(),
        None,
    )
}

/// Explicit package-set entry with driver-bound language protocols.
pub fn compile_with_protocols(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
) -> Result<Artifact, String> {
    compile_stage_with_protocols(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        None,
    )
}

/// Resolve an explicitly designated source protocol in the same compilation.
/// Qualify with the supplied source package name when trait names collide.
pub fn compile_with_splice(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    selector: &str,
) -> Result<Artifact, String> {
    compile_stage_with_protocols(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        &Default::default(),
        Some(selector),
    )
}

pub(crate) fn compile_stage_with_protocols(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    splice_selector: Option<&str>,
) -> Result<Artifact, String> {
    compile_stage_with_selectors(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        crate::protocols::type_constructors::Selectors {
            splice: splice_selector,
            ..Default::default()
        },
    )
}

/// Bind driver-selected source protocols after resolution in this compilation.
/// Selectors are qualified by the supplied package names, not dependency aliases.
pub fn compile_with_source_protocols(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<Artifact, String> {
    compile_with_source_protocols_for_target(
        packages,
        dependencies,
        primary,
        builtin,
        protocols,
        selectors,
        None,
    )
}

/// Bind driver-selected source protocols after resolution with explicit target data.
pub fn compile_with_source_protocols_for_target(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
) -> Result<Artifact, String> {
    compile_observed_for_target(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        None,
        target,
    )
    .map(|(artifact, _)| artifact)
}

pub(crate) fn compile_stage_with_selectors(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<Artifact, String> {
    compile_bound(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
    )
    .map(|(artifact, _)| artifact)
}

pub(crate) fn compile_bound(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        None,
    )
}

pub(crate) fn compile_observed(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_for_target(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        observed,
        None,
    )
}

pub(crate) fn compile_observed_for_target(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_for_target_with_invocation(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        observed,
        target,
        None,
    )
}

pub(crate) fn compile_observed_for_target_with_invocation(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut BuilderInvocation<'_>>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_for_target_with_incremental(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        observed,
        target,
        invocation,
        &IncrementalConfig::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_for_target_with_incremental(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    incremental: &IncrementalConfig,
) -> Result<(), String> {
    let preludes = default_preludes_for_builtin(packages, builtin);
    check_packages_with_incremental(
        packages,
        dependencies,
        primary,
        builtin,
        output,
        protocols,
        selectors,
        None,
        target,
        &preludes,
        incremental,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_observed_for_target_with_incremental(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_for_target_with_incremental_and_catalog(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        observed,
        target,
        invocation,
        incremental,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_observed_for_target_with_incremental_and_catalog(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    if emit == Emit::Ast {
        return Err("package sets support HIR or NIR, not AST output".into());
    }
    let preludes = default_preludes_for_builtin(packages, builtin);
    compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        None,
        observed,
        target,
        &preludes,
        invocation,
        incremental,
        &[],
        reachable_upstream_only,
    )
}

pub(crate) fn compile_observed_with_preludes(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    invocation: Option<&mut BuilderInvocation<'_>>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    if emit == Emit::Ast {
        return Err("package sets support HIR or NIR, not AST output".into());
    }
    compile_observed_with_preludes_and_macro_selectors(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        None,
        observed,
        target,
        preludes,
        invocation,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_observed_with_preludes_and_macro_selectors(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    invocation: Option<&mut BuilderInvocation<'_>>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_with_preludes_and_macro_selectors_and_incremental(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        macro_selectors,
        observed,
        target,
        preludes,
        invocation,
        &IncrementalConfig::default(),
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_observed_with_preludes_and_macro_selectors_and_incremental(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        macro_selectors,
        observed,
        target,
        preludes,
        invocation,
        incremental,
        extra_config_files,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    compile_with_expansion_and_catalog(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        macro_selectors,
        observed,
        target,
        preludes,
        None,
        invocation,
        incremental,
        extra_config_files,
        reachable_upstream_only,
    )
}

/// Host-side definition assembly after source lowering and before ordinary
/// protocol binding/elaboration. This is not a source-language builder or VM
/// callback. The callback runs once and must account for its own work using the
/// shared fuel; it cannot mutate cached HIR. No partially checked NIR is returned.
/// The caller's callback inputs must participate in any external build cache key.
/// Every generated owner must have an explicit DefId in a supplied source package;
/// newly declared clause identities must belong to that same package.
pub fn compile_with_definitions(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    fuel: &mut usize,
    expand: &mut DefinitionExpander<'_>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    let preludes = default_preludes_for_builtin(packages, builtin);
    compile_with_definitions_and_preludes(
        packages,
        dependencies,
        primary,
        builtin,
        protocols,
        selectors,
        target,
        &preludes,
        fuel,
        expand,
    )
}

/// Assemble generated definitions with the same explicit prelude providers as
/// ordinary package compilation. Provider IDs refer to the supplied packages;
/// package names do not confer builtin privileges or automatic-import status.
/// Resolution and provider validation finish before the callback runs. Each
/// provider excludes its own prelude, and std is imported only when requested
/// by source. Callers should pass the configured builtin/meta/build/attrs/
/// verification providers, not std, in `preludes`.
pub fn compile_with_definitions_and_preludes(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    fuel: &mut usize,
    expand: &mut DefinitionExpander<'_>,
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_with_expansion(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        None,
        None,
        target,
        preludes,
        Some((fuel, expand)),
        None,
        &IncrementalConfig::default(),
        &[],
    )
}

/// Compile source packages, run one comptime entry with checked definition
/// builders, and return the latest checked package together with its value.
/// Earlier required invocations have already advanced the source identity frontier.
pub fn compile_and_invoke_with_struct_builders(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    entry: &str,
    structural_fuel: &mut usize,
    invocation_fuel: u64,
) -> Result<
    (
        Artifact,
        comptime_interpretor::Value,
        elaboration::program::Protocols,
    ),
    String,
> {
    let mut invocation = BuilderInvocation {
        entry,
        structural_fuel,
        invocation_fuel,
        value: None,
    };
    let (artifact, protocols) = compile_with_expansion(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        None,
        None,
        target,
        preludes,
        None,
        Some(&mut invocation),
        &IncrementalConfig::default(),
        &[],
    )?;
    Ok((
        artifact,
        invocation
            .value
            .ok_or("builder invocation produced no value")?,
        protocols,
    ))
}

pub(crate) struct BuilderInvocation<'a> {
    pub(crate) entry: &'a str,
    pub(crate) structural_fuel: &'a mut usize,
    pub(crate) invocation_fuel: u64,
    pub(crate) value: Option<comptime_interpretor::Value>,
}

impl BuilderInvocation<'_> {
    pub(crate) fn execute(
        &mut self,
        mut nir: nir::program::Package,
        identity: u64,
        source_frontier: u32,
        protocols: &elaboration::program::Protocols,
    ) -> Result<nir::program::Package, String> {
        elaboration::verification::flow::validate_machine_operations(&nir)
            .map_err(|failure| failure.to_string())?;
        elaboration::verification::optimization::elide_proven_checks(
            &mut nir,
            &mut elaboration::verification::Limits::default(),
        );
        let (value, definitions, next_identity) = crate::invocation::invoke_publishing(
            &nir,
            self.entry,
            identity,
            nir.definition_identity_cursor.max(source_frontier),
            self.structural_fuel,
            self.invocation_fuel,
        )?;
        self.value = Some(value);
        nir.definition_identity_cursor = next_identity;
        definitions.append_to(&mut nir);
        let completed = nir;
        crate::protocols::type_constructors::validate(&completed, protocols)?;
        Ok(completed)
    }
}

/// Generated names are not re-resolved into source AST. Callbacks connect
/// definitions using the ordinary resolved HIR identities and owner references.
pub type DefinitionExpander<'host> = dyn for<'hir> FnMut(
        &'hir hir::HirArena,
        &mut hir::definitions::DefinitionBatch<'_, 'hir>,
        &mut usize,
    ) -> Result<(), String>
    + 'host;

pub(crate) struct ProviderCompileOutput {
    pub(crate) nir: nir::program::Package,
    pub(crate) module_tree: Arc<resolve::ModuleTree>,
    pub(crate) package_scopes: std::collections::HashMap<u32, resolve::ScopeId>,
    pub(crate) package_identities: BTreeMap<u32, u64>,
}

enum CoreArtifact {
    Driver(
        Artifact,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    Provider(ProviderCompileOutput),
    Checked,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_packages_with_incremental(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
) -> Result<(), String> {
    let primary_identity = packages
        .iter()
        .find(|package| package.resolution_id == primary)
        .ok_or("primary source package is absent")?
        .identity;
    let empty_virtual = BTreeMap::new();
    let (artifact, _) = compile_packages_core(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        output,
        protocols,
        selectors,
        None,
        target,
        preludes,
        None,
        None,
        None,
        macro_selectors,
        &empty_virtual,
        false,
        false,
        incremental,
        extra_config_files,
        Some(primary_identity),
        true,
    )?;
    match artifact {
        CoreArtifact::Checked => Ok(()),
        CoreArtifact::Driver(..) | CoreArtifact::Provider(_) => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_for_macro_provider(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    macro_host: &mut crate::macro_host::MacroHost,
    virtual_sources: &BTreeMap<PathBuf, Arc<str>>,
    force_directory_discovery_for_primary: bool,
    incremental: &IncrementalConfig,
) -> Result<ProviderCompileOutput, String> {
    let (artifact, _) = compile_packages_core(
        packages,
        dependencies,
        primary,
        builtin,
        Emit::Nir,
        None,
        protocols,
        selectors,
        observed,
        target,
        preludes,
        None,
        None,
        Some(macro_host),
        None,
        virtual_sources,
        force_directory_discovery_for_primary,
        true,
        incremental,
        &[],
        None,
        false,
    )?;
    match artifact {
        CoreArtifact::Provider(out) => Ok(out),
        CoreArtifact::Driver(..) | CoreArtifact::Checked => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_with_expansion(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    expansion: Option<(&mut usize, &mut DefinitionExpander<'_>)>,
    builder_invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
) -> Result<(Artifact, elaboration::program::Protocols), String> {
    compile_with_expansion_and_catalog(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        macro_selectors,
        observed,
        target,
        preludes,
        expansion,
        builder_invocation,
        incremental,
        extra_config_files,
        false,
    )
    .map(|(artifact, protocols, _)| (artifact, protocols))
}

#[allow(clippy::too_many_arguments)]
fn compile_with_expansion_and_catalog(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    expansion: Option<(&mut usize, &mut DefinitionExpander<'_>)>,
    builder_invocation: Option<&mut BuilderInvocation<'_>>,
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
    reachable_upstream_only: bool,
) -> Result<
    (
        Artifact,
        elaboration::program::Protocols,
        Option<elaboration::materialization::PreparedCatalog>,
    ),
    String,
> {
    let empty_virtual = BTreeMap::new();
    let (artifact, protocols) = compile_packages_core(
        packages,
        dependencies,
        primary,
        builtin,
        emit,
        output,
        protocols,
        selectors,
        observed,
        target,
        preludes,
        expansion,
        builder_invocation,
        None,
        macro_selectors,
        &empty_virtual,
        false,
        false,
        incremental,
        extra_config_files,
        None,
        reachable_upstream_only,
    )?;
    match artifact {
        CoreArtifact::Driver(out, catalog) => Ok((out, protocols, catalog)),
        CoreArtifact::Provider(_) | CoreArtifact::Checked => unreachable!(),
    }
}

struct ParallelDiscoveredPackage {
    entry_read: Option<Result<Arc<str>, String>>,
    discovery: Option<ParallelPackageDiscovery>,
}

struct ParallelPackageDiscovery {
    canonical_root: PathBuf,
    exclusions: Vec<PathBuf>,
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    discovered_reads: Vec<(PathBuf, Result<Arc<str>, String>)>,
}

fn all_resolved_protocols_in(
    protocols: &elaboration::program::Protocols,
    upstream_identities: &BTreeSet<u64>,
) -> bool {
    let decl_ok = |decl: Option<nir::DeclarationId>| {
        decl.is_none_or(|d| upstream_identities.contains(&d.package))
    };
    let host_pair_ok = |item: &Option<(nir::DeclarationId, String)>| {
        item.as_ref()
            .is_none_or(|(d, _)| upstream_identities.contains(&d.package))
    };
    [
        protocols.clone,
        protocols.copy,
        protocols.default_trait,
        protocols.drop,
        protocols.index,
        protocols.index_mut,
        protocols.space_apply,
        protocols.comptime_index,
        protocols.iterator,
        protocols.into_iterator,
        protocols.variadic_collector,
        protocols.try_variadic_collector,
        protocols.extended_variadic_collector,
        protocols.ordering,
        protocols.equality,
        protocols.comptime_ordering,
        protocols.comptime_equality,
        protocols.list_pattern,
        protocols.comptime_list_pattern,
        protocols.stable_list_pattern,
        protocols.list_pattern_endless,
        protocols.stable_list_pattern_endless,
        protocols.range_full,
        protocols.range_from,
        protocols.range_to,
        protocols.range_to_inclusive,
        protocols.range,
        protocols.range_inclusive,
        protocols.range_end,
        protocols.range_pattern,
        protocols.stable_range_pattern,
        protocols.concat,
        protocols.comptime_concat,
        protocols.concat_pattern,
        protocols.stable_concat_pattern,
        protocols.map_pattern,
        protocols.stable_map_pattern,
        protocols.struct_pattern,
        protocols.stable_struct_pattern,
        protocols.type_pattern,
        protocols.literal_into,
        protocols.implies,
        protocols.comptime_implies,
        protocols.handle_error,
        protocols.handle_effect,
        protocols.handle_capturing_effect,
        protocols.async_handle,
        protocols.deref,
        protocols.deref_mut,
        protocols.reference,
        protocols.implicit_passing,
        protocols.call_context,
        protocols.call_description,
        protocols.source_span,
        protocols.splice,
        protocols.meta_list,
        protocols.tuple,
        protocols.array,
        protocols.maybe_uninit_storage,
        protocols.manually_drop_storage,
        protocols.as_cell,
    ]
    .into_iter()
    .all(decl_ok)
        && protocols.arithmetic.iter().copied().all(decl_ok)
        && protocols.compound_arithmetic.iter().copied().all(decl_ok)
        && protocols
            .comptime_compound_arithmetic
            .iter()
            .copied()
            .all(decl_ok)
        && protocols.comptime_arithmetic.iter().copied().all(decl_ok)
        && host_pair_ok(&protocols.host_fma)
        && host_pair_ok(&protocols.host_sqrt)
        && host_pair_ok(&protocols.host_copysign)
        && protocols
            .comptime_intrinsics
            .iter()
            .all(|((d, _), _)| upstream_identities.contains(&d.package))
        && protocols
            .host_intrinsics
            .iter()
            .all(|((d, _), _)| upstream_identities.contains(&d.package))
}

#[allow(clippy::too_many_arguments)]
fn compile_packages_core(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
    builtin: Option<u32>,
    emit: Emit,
    output: Option<&std::path::Path>,
    protocols: &elaboration::program::Protocols,
    selectors: crate::protocols::type_constructors::Selectors<'_>,
    mut observed: Option<&mut CompilationInputs>,
    target: Option<nir::target::TargetData>,
    preludes: &[u32],
    expansion: Option<(&mut usize, &mut DefinitionExpander<'_>)>,
    builder_invocation: Option<&mut BuilderInvocation<'_>>,
    macro_host: Option<&mut crate::macro_host::MacroHost>,
    macro_selectors: Option<crate::protocols::type_constructors::Selectors<'_>>,
    virtual_sources: &BTreeMap<PathBuf, Arc<str>>,
    force_directory_discovery_for_primary: bool,
    return_provider_output: bool,
    incremental: &IncrementalConfig,
    extra_config_files: &[PathBuf],
    check_primary_identity: Option<u64>,
    reachable_upstream_only: bool,
) -> Result<(CoreArtifact, elaboration::program::Protocols), String> {
    selectors.validate_stage(emit)?;
    if packages.is_empty() {
        return Err("at least one source package is required".into());
    }
    let target = match target {
        Some(target) => Some(target),
        None if builtin.is_some() => nir::target::TargetData::new(usize::BITS).ok(),
        None => None,
    };
    let jobs = incremental.effective_jobs();
    let single_shot = incremental.single_shot;
    let cache_enabled = incremental.cache_enabled();
    let disk_cache = if cache_enabled {
        incremental.disk_cache()
    } else {
        DiskPackageCache::disabled()
    };

    let mut resolution_ids = HashSet::new();
    let mut identities = HashSet::new();
    for package in packages {
        if !virtual_sources.contains_key(&package.entry) {
            protect_source_output(&package.entry, output)?;
        }
        if package.name.is_empty() {
            return Err(format!(
                "source package {} has an empty name",
                package.resolution_id
            ));
        }
        if !resolution_ids.insert(package.resolution_id) {
            return Err(format!(
                "duplicate source package resolution id {} for package {:?}",
                package.resolution_id, package.name
            ));
        }
        if !identities.insert(package.identity) {
            return Err(format!(
                "duplicate source package semantic identity {} for package {:?} (resolution id {})",
                package.identity, package.name, package.resolution_id
            ));
        }
    }
    if !resolution_ids.contains(&primary) {
        return Err(format!("primary source package {primary} is absent"));
    }
    resolve::validate_package_dependencies(
        packages.iter().map(|package| package.resolution_id),
        dependencies,
        builtin,
    )
    .map_err(|error| format!("invalid package graph: {}", error.message()))?;
    let caller_packages = packages;
    let partition = partition_closed_upstream(packages, dependencies, primary);
    let upstream_set: BTreeSet<u32> = partition.upstream.iter().copied().collect();
    let reordered_packages = !partition.upstream.is_empty() && emit != Emit::Ast;
    let ordered_packages: Vec<SourcePackage> = if reordered_packages {
        let mut upstream_pkgs: Vec<SourcePackage> = packages
            .iter()
            .filter(|pkg| upstream_set.contains(&pkg.resolution_id))
            .cloned()
            .collect();
        upstream_pkgs.sort_by_key(|pkg| pkg.resolution_id);
        upstream_pkgs.extend(
            packages
                .iter()
                .filter(|pkg| !upstream_set.contains(&pkg.resolution_id))
                .cloned(),
        );
        upstream_pkgs
    } else {
        packages.to_vec()
    };
    let packages: &[SourcePackage] = &ordered_packages;
    // Ownership comes from the explicit package inputs, not incidental root
    // filenames found while walking another package's directory.
    let boundaries_with_entries =
        parallel_map_ordered(packages, jobs, |package| -> Result<_, String> {
            let entry = if virtual_sources.contains_key(&package.entry) {
                let parent = package
                    .entry
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                let canon_dir = std::fs::canonicalize(parent)
                    .map_err(|e| format!("cannot read package {}: {e}", package.name))?;
                return Ok((package.resolution_id, canon_dir.clone(), canon_dir));
            } else {
                std::fs::canonicalize(&package.entry)
                    .map_err(|e| format!("cannot read package {}: {e}", package.name))?
            };
            let path = if matches!(
                package.entry.file_name().and_then(|n| n.to_str()),
                Some("lib.fl" | "main.fl")
            ) {
                entry
                    .parent()
                    .ok_or_else(|| "package entry has no parent".to_string())?
                    .to_path_buf()
            } else {
                entry.clone()
            };
            Ok((package.resolution_id, path, entry))
        })?;
    let boundaries: Vec<(u32, PathBuf)> = boundaries_with_entries
        .iter()
        .map(|(id, path, _)| (*id, path.clone()))
        .collect();
    let canonical_entries: HashMap<u32, PathBuf> = boundaries_with_entries
        .into_iter()
        .map(|(id, _, entry)| (id, entry))
        .collect();

    // Discover sources and read all package files in parallel before registering
    // them deterministically in SourceMap.
    let _t_source_io = crate::timings::phase("source_discover_read");
    let parallel_reads = parallel_map_ordered(packages, jobs, |package| -> Result<_, String> {
        let directory = package
            .entry
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let filename = package
            .entry
            .file_name()
            .ok_or("package entry has no filename")?;
        let is_virtual = virtual_sources.contains_key(&package.entry);
        let entry_read = if is_virtual {
            None
        } else {
            Some(
                std::fs::read_to_string(&package.entry)
                    .map(Arc::<str>::from)
                    .map_err(|e| format!("cannot read package {}: {e}", package.name)),
            )
        };
        let scan_dir = matches!(filename.to_str(), Some("lib.fl" | "main.fl"))
            || (force_directory_discovery_for_primary && package.resolution_id == primary);
        let discovery = if scan_dir {
            let mut exclusions: Vec<_> = boundaries
                .iter()
                .filter(|(id, _)| *id != package.resolution_id)
                .map(|(_, path)| path.clone())
                .collect();
            if !is_virtual
                && !(force_directory_discovery_for_primary && package.resolution_id == primary)
            {
                if let Some(scripts_dir) = crate::macro_host::scripts_exclusion(&package.entry) {
                    exclusions.push(scripts_dir);
                }
                if let Some(bin_dir) =
                    crate::pkg::manifest::package_bin_dir_exclusion(&package.entry)
                {
                    exclusions.push(bin_dir);
                }
            }
            let (files, directories) = discover_sources_excluding(directory, &exclusions)?;
            let canonical_root =
                std::fs::canonicalize(directory).map_err(|error| error.to_string())?;
            let discovered_reads = files
                .iter()
                .filter(|relative| *relative != std::path::Path::new(filename))
                .map(|relative| {
                    let full = directory.join(relative);
                    let read = std::fs::read_to_string(&full)
                        .map(Arc::<str>::from)
                        .map_err(|e| e.to_string());
                    (relative.clone(), read)
                })
                .collect();
            Some(ParallelPackageDiscovery {
                canonical_root,
                exclusions,
                files,
                directories,
                discovered_reads,
            })
        } else {
            None
        };
        Ok(ParallelDiscoveredPackage {
            entry_read,
            discovery,
        })
    })?;

    // Build preloaded source table for zero-duplicate-IO Merkle key hashing
    // across both Stage 1 full-check lookup and closed-upstream base lookup.
    let mut preloaded_for_key: HashMap<u32, PreloadedPackageSources> =
        HashMap::with_capacity(packages.len());
    for (package, read_pkg) in packages.iter().zip(&parallel_reads) {
        if virtual_sources.contains_key(&package.entry) {
            continue;
        }
        let Some(Ok(entry_text)) = &read_pkg.entry_read else {
            continue;
        };
        let Some(filename) = package.entry.file_name() else {
            continue;
        };
        let Some(canonical_entry) = canonical_entries.get(&package.resolution_id) else {
            continue;
        };
        let mut file_texts: HashMap<PathBuf, Arc<str>> = HashMap::new();
        file_texts.insert(PathBuf::from(filename), Arc::clone(entry_text));
        let (files, directories, canonical_root) = if let Some(disc) = &read_pkg.discovery {
            let mut all_ok = true;
            for (rel, read) in &disc.discovered_reads {
                if let Ok(text) = read {
                    file_texts.insert(rel.clone(), Arc::clone(text));
                } else {
                    all_ok = false;
                    break;
                }
            }
            if !all_ok {
                continue;
            }
            (
                disc.files.clone(),
                disc.directories.clone(),
                disc.canonical_root.clone(),
            )
        } else {
            let root = canonical_entry
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            (vec![PathBuf::from(filename)], Vec::new(), root)
        };
        preloaded_for_key.insert(
            package.resolution_id,
            PreloadedPackageSources {
                canonical_entry: canonical_entry.clone(),
                canonical_root,
                files,
                directories,
                file_texts,
            },
        );
    }

    let selector_tag = encode_selectors_tag(&selectors);
    drop(_t_source_io);

    // Stage 1 full-closure verified check certificate lookup (`luna check`).
    // When every package, file, directory, config file, target, build mode,
    // protocol, selector, and compiler fingerprint matches an already-verified
    // zero-warning check certificate (and no package uses scripts/macros),
    // skip frontend/elaboration/resource re-checking immediately.
    let mut verified_check_publish: Option<(PackageSnapshotKey, VerifiedCheckCertificate)> = None;
    let mut precomputed_package_macros: Option<Vec<(bool, bool)>> = None;
    let mut package_source_digests: HashMap<u32, [u8; 32]> = HashMap::new();
    if let Some(primary_identity) = check_primary_identity
        && cache_enabled
        && emit == Emit::Nir
        && expansion.is_none()
        && virtual_sources.is_empty()
        && observed.is_none()
        && builder_invocation.is_none()
        && preloaded_for_key.len() == packages.len()
    {
        let check_macro_scan =
            parallel_map_ordered(packages, jobs, |pkg| -> Result<(bool, bool), ()> {
                if crate::macro_host::find_package_scripts_dir(&pkg.entry).is_some() {
                    return Ok((true, false));
                }
                let Some(pre) = preloaded_for_key.get(&pkg.resolution_id) else {
                    return Ok((true, false));
                };
                let mut has_non_builtin = false;
                let mut has_impure_builtin = false;
                for text in pre.file_texts.values() {
                    let refs = macro_expander::scan_referenced_macro_roots(text);
                    has_non_builtin |= refs.has_non_builtin_macros;
                    has_impure_builtin |= refs.has_impure_builtin_macros;
                    if has_non_builtin && has_impure_builtin {
                        break;
                    }
                }
                Ok((has_non_builtin, has_impure_builtin))
            })
            .expect("check macro scan never returns Err");
        let any_package_macros = check_macro_scan.iter().any(|&(non_builtin, _)| non_builtin);
        precomputed_package_macros = Some(check_macro_scan);
        if !any_package_macros {
            let mut check_config_files: Vec<PathBuf> = extra_config_files.to_vec();
            for package in caller_packages {
                if (builtin == Some(package.resolution_id) || package.name == "builtin")
                    && package.entry.file_name().and_then(|n| n.to_str()) == Some("lib.fl")
                    && let Some(pkg_dir) = package.entry.parent()
                    && pkg_dir.file_name().and_then(|n| n.to_str()) == Some("builtin")
                    && let Some(sysroot_dir) = pkg_dir.parent()
                {
                    let conf = sysroot_dir.join("language-items.conf");
                    if !check_config_files.contains(&conf) {
                        check_config_files.push(conf);
                    }
                }
            }
            let all_res_ids: Vec<u32> = packages.iter().map(|p| p.resolution_id).collect();
            let mut all_identities: Vec<u64> = packages.iter().map(|p| p.identity).collect();
            all_identities.sort_unstable();
            let closure_key = compute_upstream_key_with_preloaded_digests(
                &UpstreamKeyInputs {
                    all_packages: packages,
                    upstream_ids: &all_res_ids,
                    upstream_edges: dependencies,
                    builtin,
                    preludes,
                    extra_config_files: &check_config_files,
                    target: target.clone(),
                    protocols,
                    selector_tag: &selector_tag,
                    compiler_override: None,
                },
                jobs,
                Some(&boundaries),
                Some(&preloaded_for_key),
                &mut package_source_digests,
            )?;
            let check_key = derive_verified_check_key(
                closure_key,
                primary,
                primary_identity,
                builtin,
                preludes,
                force_directory_discovery_for_primary,
            );
            let expected_cert = VerifiedCheckCertificate {
                primary,
                primary_identity,
                package_identities: all_identities,
                observed_macro_inputs: macro_expander::ObservedMacroInputs::default(),
            };
            let cached_check = if single_shot {
                None
            } else {
                global_verified_check_cache().get(check_key, ArtifactKind::VerifiedCheck)
            }
            .or_else(|| {
                let decoded =
                    disk_cache.load_with(&check_key, ArtifactKind::VerifiedCheck, |bytes| {
                        decode_verified_check(bytes).ok().map(Arc::new)
                    })?;
                if !single_shot {
                    global_verified_check_cache().insert(
                        check_key,
                        ArtifactKind::VerifiedCheck,
                        Arc::clone(&decoded),
                    );
                }
                Some(decoded)
            });
            if cached_check
                .as_deref()
                .is_some_and(|cached| cached.matches_and_valid(&expected_cert))
            {
                return Ok((CoreArtifact::Checked, protocols.clone()));
            }
            verified_check_publish = Some((check_key, expected_cert));
        }
    }

    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;

    // Launch closed-upstream background decode threads (HirBase + FLUB/world
    // prebake) immediately after Stage 1 misses so they overlap completely with
    // SourceMap + VFS construction on the main thread.
    let upstream_count = if reordered_packages {
        partition.upstream.len()
    } else {
        0
    };
    let strip_upstream_tests = emit == Emit::Nir
        && reordered_packages
        && upstream_count > 0
        && (reachable_upstream_only || check_primary_identity.is_some());
    let mut pre_scanned_upstream_macros = false;
    let mut early_upstream_key: Option<PackageSnapshotKey> = None;
    let mut preloaded_resolved_base: Option<resolve::PackageSetBase> = None;
    let mut preloaded_resolved_handle: Option<
        std::thread::JoinHandle<Option<resolve::PackageSetBase>>,
    > = None;
    let mut preloaded_hir_base: Option<Arc<[u8]>> = None;
    let mut predecoded_hir_handle: Option<
        std::thread::JoinHandle<Option<(Arc<[u8]>, u32, Option<middle::HirPackageBox>)>>,
    > = None;
    let mut hir_peek_rx: Option<std::sync::mpsc::Receiver<Option<u32>>> = None;
    let mut prefetched_elab_handle: Option<
        std::thread::JoinHandle<(
            Option<Arc<VerifiedUpstreamCertificate>>,
            Option<Arc<elaboration::program::CachedUpstreamBodies>>,
        )>,
    > = None;
    if cache_enabled
        && reordered_packages
        && upstream_count > 0
        && virtual_sources.is_empty()
        && preludes.iter().all(|p| upstream_set.contains(p))
    {
        let any_upstream_macro = if let Some(ref flags) = precomputed_package_macros
            && flags.len() >= upstream_count
        {
            flags[..upstream_count]
                .iter()
                .any(|&(non_builtin, impure_builtin)| non_builtin || impure_builtin)
        } else {
            let upstream_macro_flags = parallel_map_ordered(
                &packages[..upstream_count],
                jobs,
                |pkg| -> Result<bool, ()> {
                    if crate::macro_host::find_package_scripts_dir(&pkg.entry).is_some() {
                        return Ok(true);
                    }
                    let Some(pre) = preloaded_for_key.get(&pkg.resolution_id) else {
                        return Ok(true);
                    };
                    for text in pre.file_texts.values() {
                        let refs = macro_expander::scan_referenced_macro_roots(text);
                        if refs.has_non_builtin_macros || refs.has_impure_builtin_macros {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                },
            )
            .expect("upstream macro scan never returns Err");
            upstream_macro_flags.into_iter().any(|b| b)
        };
        if any_upstream_macro {
            pre_scanned_upstream_macros = true;
        } else {
            let base_key = compute_upstream_key_with_preloaded_digests(
                &UpstreamKeyInputs {
                    all_packages: packages,
                    upstream_ids: &partition.upstream,
                    upstream_edges: &partition.upstream_edges,
                    builtin,
                    preludes,
                    extra_config_files,
                    target: target.clone(),
                    protocols,
                    selector_tag: &selector_tag,
                    compiler_override: None,
                },
                jobs,
                Some(&boundaries),
                Some(&preloaded_for_key),
                &mut package_source_digests,
            )?;
            let key = if strip_upstream_tests {
                derive_no_tests_upstream_key(base_key)
            } else {
                base_key
            };
            early_upstream_key = Some(key);
            if jobs > 1 {
                let resolved_key = derive_resolved_base_key(key);
                let disk_for_res = disk_cache.clone();
                preloaded_resolved_handle = Some(std::thread::spawn(move || {
                    if single_shot {
                        None
                    } else {
                        global_resolved_base_cache()
                            .get(key, ArtifactKind::ResolvedBase)
                            .map(|cached| (*cached).clone())
                    }
                    .or_else(|| {
                        disk_for_res.load_with(&resolved_key, ArtifactKind::ResolvedBase, |bytes| {
                            resolve::decode_package_set_base(bytes).ok()
                        })
                    })
                }));

                let hir_key = derive_hir_base_key(key);
                let materialize_hir_bodies = emit == Emit::Hir;
                let (tx, rx) = std::sync::mpsc::sync_channel::<Option<u32>>(1);
                hir_peek_rx = Some(rx);
                let disk_for_hir = disk_cache.clone();
                predecoded_hir_handle = Some(std::thread::spawn(move || {
                    let loaded = if single_shot {
                        None
                    } else {
                        global_hir_base_cache()
                            .get(key, ArtifactKind::HirBase)
                            .and_then(|cached| {
                                let end_pos =
                                    hir::codec::peek_hir_base_source_end_pos(&*cached).ok()?;
                                Some((Arc::clone(&*cached), end_pos))
                            })
                    }
                    .or_else(|| {
                        disk_for_hir.load_with(&hir_key, ArtifactKind::HirBase, |bytes| {
                            let end_pos = hir::codec::peek_hir_base_source_end_pos(bytes).ok()?;
                            Some((Arc::<[u8]>::from(bytes), end_pos))
                        })
                    });
                    let Some((bytes, peeked_end_pos)) = loaded else {
                        let _ = tx.send(None);
                        return None;
                    };
                    let _ = tx.send(Some(peeked_end_pos));
                    let mut decode_ok = false;
                    let decoded_box = middle::HirPackageBox::new(|arena| {
                        match hir::codec::decode_hir_base(
                            Arc::clone(&bytes),
                            arena,
                            None,
                            materialize_hir_bodies,
                        ) {
                            Ok(pkg) => {
                                decode_ok = true;
                                pkg
                            }
                            Err(_) => hir::Package::new(),
                        }
                    });
                    Some((bytes, peeked_end_pos, decode_ok.then_some(decoded_box)))
                }));

                if emit == Emit::Nir && expansion.is_none() {
                    let prefetch_reachable_only = (check_primary_identity.is_some()
                        || reachable_upstream_only)
                        && expansion.is_none()
                        && builder_invocation.is_none()
                        && observed.is_none()
                        && !return_provider_output;
                    let disk_for_elab = disk_cache.clone();
                    let expected_sorted: Vec<u64> = {
                        let mut v: Vec<u64> = packages[..upstream_count]
                            .iter()
                            .map(|p| p.identity)
                            .collect();
                        v.sort_unstable();
                        v.dedup();
                        v
                    };
                    prefetched_elab_handle = Some(std::thread::spawn(move || {
                        let cached_cert = if single_shot {
                            None
                        } else {
                            global_verified_cache().get(key, ArtifactKind::VerifiedUpstream)
                        }
                        .or_else(|| {
                            let decoded = disk_for_elab.load_with(
                                &key,
                                ArtifactKind::VerifiedUpstream,
                                |bytes| decode_verified_upstream(bytes).ok().map(Arc::new),
                            )?;
                            if !single_shot {
                                global_verified_cache().insert(
                                    key,
                                    ArtifactKind::VerifiedUpstream,
                                    Arc::clone(&decoded),
                                );
                            }
                            Some(decoded)
                        });
                        if !cached_cert
                            .as_ref()
                            .is_some_and(|cert| cert.upstream_identities == expected_sorted)
                        {
                            return (cached_cert, None);
                        }
                        let bodies = if single_shot {
                            None
                        } else {
                            global_elaborated_cache()
                                .get(key, ArtifactKind::ElaboratedBase)
                                .and_then(|cached| {
                                    if !prefetch_reachable_only
                                        && !cached.has_all_functions_materialized()
                                    {
                                        let materialized =
                                            Arc::new(cached.with_materialized_functions(jobs).ok()?);
                                        global_elaborated_cache().insert(
                                            key,
                                            ArtifactKind::ElaboratedBase,
                                            Arc::clone(&materialized),
                                        );
                                        Some(materialized)
                                    } else {
                                        Some(cached)
                                    }
                                })
                        }
                        .or_else(|| {
                            let elaborated_key = derive_elaborated_base_key(key);
                            let decoded = disk_for_elab.load_with(
                                &elaborated_key,
                                ArtifactKind::ElaboratedBase,
                                |bytes| {
                                    elaboration::program::decode_cached_upstream_bodies_lazy_with_options(
                                        Arc::from(bytes),
                                        !prefetch_reachable_only,
                                        jobs,
                                        true,
                                        single_shot,
                                    )
                                    .ok()
                                    .map(Arc::new)
                                },
                            )?;
                            if !single_shot {
                                global_elaborated_cache().insert(
                                    key,
                                    ArtifactKind::ElaboratedBase,
                                    Arc::clone(&decoded),
                                );
                            }
                            Some(decoded)
                        });
                        (cached_cert, bodies)
                    }));
                }
            }
        }
    }
    let mut preloaded_texts: HashMap<PathBuf, Arc<str>> = HashMap::new();
    for (package, read_pkg) in packages.iter().zip(&parallel_reads) {
        if let Some(Ok(text)) = &read_pkg.entry_read {
            preloaded_texts
                .entry(cwd.join(&package.entry))
                .or_insert_with(|| Arc::clone(text));
        }
        if let Some(disc) = &read_pkg.discovery {
            let directory = package
                .entry
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            for (relative, read) in &disc.discovered_reads {
                if let Ok(text) = read {
                    preloaded_texts
                        .entry(cwd.join(directory).join(relative))
                        .or_insert_with(|| Arc::clone(text));
                }
            }
        }
    }

    let mut session = Session::new(CompilerConfig::new("package-set", cwd.clone()));
    let loader = ObservedLoader {
        root: cwd.clone(),
        preloaded: Arc::new(preloaded_texts),
        text: Default::default(),
    };
    session.source_map = rustc_span::source_map::SourceMap::with_file_loader_and_hash_kind(
        Box::new(loader.clone()),
        rustc_span::source_map::FilePathMapping::empty(),
        rustc_span::SourceFileHashAlgorithm::Md5,
    );
    let mut instance = CompilerInstance::new(&session);
    let mut inputs = Vec::with_capacity(packages.len());
    #[derive(Default)]
    struct PackageObserved {
        sources: Vec<SourceInput>,
        discovery: Option<SourceDiscovery>,
        directories: Vec<(u32, PathBuf)>,
    }
    let mut observed_by_package: HashMap<u32, PackageObserved> = HashMap::new();
    let mut upstream_source_end_pos = 0u32;
    for (package, read_pkg) in packages.iter().zip(parallel_reads) {
        let directory = package
            .entry
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let filename = package
            .entry
            .file_name()
            .ok_or("package entry has no filename")?;
        let mut vfs = vfs::Vfs::new(&package.name, directory.to_path_buf());
        let is_virtual = virtual_sources.get(&package.entry);
        let source = if let Some(text) = is_virtual {
            session.source_map.new_source_file(
                rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(
                    package.entry.clone(),
                )),
                text.to_string(),
            )
        } else {
            if let Some(Err(err)) = read_pkg.entry_read {
                return Err(err);
            }
            session
                .source_map
                .load_file(&package.entry)
                .map_err(|e| format!("cannot read package {}: {e}", package.name))?
        };
        let mut pkg_obs = observed.is_some().then(PackageObserved::default);
        if let Some(obs) = pkg_obs.as_mut() {
            if is_virtual.is_none() {
                obs.sources.push(SourceInput {
                    resolution_id: package.resolution_id,
                    identity: package.identity,
                    path: cwd.join(&package.entry),
                    raw_text: loader.get(&package.entry)?,
                    text: Arc::from(
                        source
                            .src
                            .as_ref()
                            .ok_or("source text is unavailable")?
                            .as_str(),
                    ),
                });
            }
        }
        let root = vfs.add_file(filename.into(), source);
        vfs.selected_root = Some(root);
        if let Some(disc) = read_pkg.discovery {
            if let Some(obs) = pkg_obs.as_mut() {
                obs.discovery = Some(SourceDiscovery {
                    resolution_id: package.resolution_id,
                    root: cwd.join(directory),
                    canonical_root: disc.canonical_root,
                    exclusions: disc.exclusions,
                    files: disc.files,
                    directories: disc.directories.clone(),
                });
                obs.directories
                    .push((package.resolution_id, cwd.join(directory)));
                obs.directories.extend(
                    disc.directories.iter().map(|relative| {
                        (package.resolution_id, cwd.join(directory).join(relative))
                    }),
                );
            }
            vfs.source_directories = disc.directories;
            for (relative, read) in disc.discovered_reads {
                protect_source_output(&directory.join(&relative), output)?;
                if let Err(err) = read {
                    return Err(err);
                }
                let source = session
                    .source_map
                    .load_file(&directory.join(&relative))
                    .map_err(|e| e.to_string())?;
                if let Some(obs) = pkg_obs.as_mut() {
                    obs.sources.push(SourceInput {
                        resolution_id: package.resolution_id,
                        identity: package.identity,
                        path: cwd.join(directory).join(&relative),
                        raw_text: loader.get(&directory.join(&relative))?,
                        text: Arc::from(
                            source
                                .src
                                .as_ref()
                                .ok_or("source text is unavailable")?
                                .as_str(),
                        ),
                    });
                }
                vfs.add_file(relative, source);
            }
        }
        if let Some(obs) = pkg_obs {
            observed_by_package.insert(package.resolution_id, obs);
        }
        if upstream_set.contains(&package.resolution_id) {
            upstream_source_end_pos = session.source_map.files().last().map_or(0, |f| {
                f.start_pos
                    .0
                    .saturating_add(f.src.as_deref().map_or(0, |s| s.len() as u32))
            });
        }
        inputs.push((package.resolution_id, vfs));
    }
    if let Some(inputs) = observed.as_deref_mut() {
        for package in caller_packages {
            if let Some(obs) = observed_by_package.remove(&package.resolution_id) {
                inputs.sources.extend(obs.sources);
                if let Some(discovery) = obs.discovery {
                    inputs.discovery.push(discovery);
                }
                inputs.directories.extend(obs.directories);
            }
        }
        let mut config_paths: Vec<PathBuf> = extra_config_files
            .iter()
            .map(|p| crate::package_cache::normalize_config_path(p))
            .collect();
        for package in caller_packages {
            if (builtin == Some(package.resolution_id) || package.name == "builtin")
                && package.entry.file_name().and_then(|n| n.to_str()) == Some("lib.fl")
            {
                if let Some(pkg_dir) = package.entry.parent()
                    && pkg_dir.file_name().and_then(|n| n.to_str()) == Some("builtin")
                    && let Some(sysroot_dir) = pkg_dir.parent()
                {
                    config_paths.push(crate::package_cache::normalize_config_path(
                        &sysroot_dir.join("language-items.conf"),
                    ));
                }
            }
        }
        config_paths.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        config_paths.dedup();
        inputs.observe_config_files(&config_paths)?;
    }

    // Early closed-upstream ResolvedBase + HirBase lookup. When both hit on a
    // macro-free upstream prefix, skip upstream ParsedPackage AST decoding,
    // upstream VfsScanner/resolve, and upstream AST->HIR lowering completely.
    let mut hir_base_available = false;
    if let Some(key) = early_upstream_key {
        let expected_upstream_ids: Vec<u32> = packages[..upstream_count]
            .iter()
            .map(|p| p.resolution_id)
            .collect();
        let resolved_key = derive_resolved_base_key(key);
        preloaded_resolved_base = if let Some(handle) = preloaded_resolved_handle.take() {
            handle.join().ok().flatten().filter(|base| {
                base.source_end_pos == upstream_source_end_pos
                    && base.upstream_ids == expected_upstream_ids
            })
        } else if single_shot {
            disk_cache
                .load_with(&resolved_key, ArtifactKind::ResolvedBase, |bytes| {
                    resolve::decode_package_set_base(bytes).ok()
                })
                .filter(|base| {
                    base.source_end_pos == upstream_source_end_pos
                        && base.upstream_ids == expected_upstream_ids
                })
        } else {
            global_resolved_base_cache()
                .get(key, ArtifactKind::ResolvedBase)
                .filter(|base| {
                    base.source_end_pos == upstream_source_end_pos
                        && base.upstream_ids == expected_upstream_ids
                })
                .map(|cached| (*cached).clone())
                .or_else(|| {
                    disk_cache
                        .load_with(&resolved_key, ArtifactKind::ResolvedBase, |bytes| {
                            resolve::decode_package_set_base(bytes).ok()
                        })
                        .filter(|base| {
                            base.source_end_pos == upstream_source_end_pos
                                && base.upstream_ids == expected_upstream_ids
                        })
                })
        };
        if let Some(rx) = hir_peek_rx.take() {
            hir_base_available = rx.recv().ok().flatten() == Some(upstream_source_end_pos);
        } else {
            let hir_key = derive_hir_base_key(key);
            preloaded_hir_base = if single_shot {
                None
            } else {
                global_hir_base_cache()
                    .get(key, ArtifactKind::HirBase)
                    .filter(|arc| {
                        hir::codec::peek_hir_base_source_end_pos(arc).ok()
                            == Some(upstream_source_end_pos)
                    })
                    .map(|cached| Arc::clone(&*cached))
            }
            .or_else(|| {
                disk_cache.load_with(&hir_key, ArtifactKind::HirBase, |bytes| {
                    if hir::codec::peek_hir_base_source_end_pos(bytes).ok()
                        == Some(upstream_source_end_pos)
                    {
                        Some(Arc::<[u8]>::from(bytes))
                    } else {
                        None
                    }
                })
            });
            hir_base_available = preloaded_hir_base.is_some();
        }
    }
    let skip_upstream_parse = preloaded_resolved_base.is_some() && hir_base_available;

    // Closed-upstream ParsedPackage AST cache lookup (memory LRU + `.flpkg`).
    struct PendingParsedCache {
        pkg_idx: usize,
        key: PackageSnapshotKey,
        file_meta: Vec<(String, [u8; 32])>,
    }
    let mut pending_parsed_stores = Vec::new();

    if cache_enabled && !upstream_set.is_empty() && !skip_upstream_parse {
        struct PkgScanInput {
            pkg_idx: usize,
            pkg_name: String,
            directories: Vec<PathBuf>,
            files: Vec<(vfs::FileId, PathBuf, rustc_span::BytePos, Option<Arc<str>>)>,
        }
        struct PkgScanOutput {
            pkg_idx: usize,
            has_macro_refs: bool,
            pkg_key: Option<PackageSnapshotKey>,
            file_meta: Vec<(String, [u8; 32])>,
            hit_asts: Option<Vec<(vfs::FileId, parse::ast::Ast)>>,
        }
        let mut scan_inputs = Vec::new();
        for (pkg_idx, pkg) in packages.iter().enumerate() {
            if !upstream_set.contains(&pkg.resolution_id) {
                continue;
            }
            if virtual_sources.contains_key(&pkg.entry) {
                continue;
            }
            if crate::macro_host::find_package_scripts_dir(&pkg.entry).is_some() {
                pre_scanned_upstream_macros = true;
                continue;
            }
            let (_, vfs) = &inputs[pkg_idx];
            let files = vfs
                .files()
                .map(|(fid, entry)| {
                    (
                        fid,
                        entry.rel_path.clone(),
                        entry.source_file.start_pos,
                        entry
                            .source_file
                            .src
                            .as_deref()
                            .map(|src| Arc::from(src.as_str())),
                    )
                })
                .collect();
            scan_inputs.push(PkgScanInput {
                pkg_idx,
                pkg_name: pkg.name.clone(),
                directories: vfs.source_directories.clone(),
                files,
            });
        }

        let scan_outputs = parallel_map_ordered(&scan_inputs, jobs, |item| -> Result<_, ()> {
            let mut has_macro_refs = false;
            let mut key_files: Vec<(&std::path::Path, [u8; 32])> =
                Vec::with_capacity(item.files.len());
            let mut file_meta: Vec<(String, [u8; 32])> = Vec::with_capacity(item.files.len());
            for (_, rel_path, _, src_opt) in &item.files {
                let Some(src) = src_opt.as_deref() else {
                    has_macro_refs = true;
                    break;
                };
                let refs = macro_expander::scan_referenced_macro_roots(src);
                if refs.has_non_builtin_macros || refs.has_impure_builtin_macros {
                    has_macro_refs = true;
                    break;
                }
                let Some(rel_str) = rel_path.to_str() else {
                    has_macro_refs = true;
                    break;
                };
                let hash = Sha256::hash(src.as_bytes());
                key_files.push((rel_path.as_path(), hash));
                file_meta.push((rel_str.to_owned(), hash));
            }
            if has_macro_refs {
                return Ok(PkgScanOutput {
                    pkg_idx: item.pkg_idx,
                    has_macro_refs: true,
                    pkg_key: None,
                    file_meta: Vec::new(),
                    hit_asts: None,
                });
            }

            let pkg_key = compute_parsed_package_key_from_hashes(
                &item.pkg_name,
                &key_files,
                &item.directories,
            );
            let cached = global_parsed_cache()
                .get(pkg_key, ArtifactKind::ParsedPackage)
                .or_else(|| {
                    let decoded =
                        disk_cache.load_with(&pkg_key, ArtifactKind::ParsedPackage, |bytes| {
                            decode_parsed_package(bytes).ok().map(Arc::new)
                        })?;
                    global_parsed_cache().insert(
                        pkg_key,
                        ArtifactKind::ParsedPackage,
                        Arc::clone(&decoded),
                    );
                    Some(decoded)
                });
            let mut hit_asts = None;
            if let Some(cached_pkg) = cached {
                if cached_pkg.files.len() == item.files.len()
                    && cached_pkg
                        .files
                        .iter()
                        .zip(&file_meta)
                        .all(|(cf, (rel, hash))| {
                            cf.rel_path == *rel && cf.content_hash == *hash && cf.ast.is_some()
                        })
                {
                    let targets = item
                        .files
                        .iter()
                        .zip(&cached_pkg.files)
                        .map(|((fid, _, start_pos, _), cf)| {
                            let mut ast = cf.ast.as_ref().expect("verified cached AST").clone();
                            ast.rebase(*start_pos);
                            (*fid, ast)
                        })
                        .collect();
                    hit_asts = Some(targets);
                }
            }
            Ok(PkgScanOutput {
                pkg_idx: item.pkg_idx,
                has_macro_refs: false,
                pkg_key: Some(pkg_key),
                file_meta,
                hit_asts,
            })
        })
        .expect("parsed cache lookups never return Err");

        for out in scan_outputs {
            if out.has_macro_refs {
                pre_scanned_upstream_macros = true;
                continue;
            }
            if let Some(targets) = out.hit_asts {
                let (_, vfs) = &mut inputs[out.pkg_idx];
                for (fid, ast) in targets {
                    vfs.set_ast(fid, ast);
                }
            } else if let Some(pkg_key) = out.pkg_key {
                pending_parsed_stores.push(PendingParsedCache {
                    pkg_idx: out.pkg_idx,
                    key: pkg_key,
                    file_meta: out.file_meta,
                });
            }
        }
    } else if !upstream_set.is_empty() {
        for pkg in packages {
            if upstream_set.contains(&pkg.resolution_id)
                && crate::macro_host::find_package_scripts_dir(&pkg.entry).is_some()
            {
                pre_scanned_upstream_macros = true;
                break;
            }
        }
    }

    let downstream_has_macros = if skip_upstream_parse && macro_host.is_none() {
        inputs[upstream_count..].iter().any(|(_, vfs)| {
            vfs.files().any(|(_, entry)| {
                entry.source_file.src.as_deref().is_some_and(|src| {
                    let refs = macro_expander::scan_referenced_macro_roots(src);
                    refs.has_non_builtin_macros || refs.has_impure_builtin_macros
                })
            })
        })
    } else {
        true
    };
    let mut owned_host;
    let mut expanded_upstream_via_host = false;
    let mut collected_observed_macro_inputs = macro_expander::ObservedMacroInputs::default();
    if downstream_has_macros || macro_host.is_some() {
        let active_host = match macro_host {
            Some(existing) => existing,
            None => {
                owned_host = crate::macro_host::MacroHost::new(
                    packages,
                    dependencies,
                    builtin,
                    protocols,
                    macro_selectors.unwrap_or(selectors),
                    target.clone(),
                    preludes,
                )
                .with_incremental(incremental.clone());
                &mut owned_host
            }
        };
        active_host.expand_and_parse_packages(
            &session.source_map,
            &instance.diag_ctx,
            packages,
            dependencies,
            &mut inputs,
            observed.as_deref_mut(),
        )?;
        collected_observed_macro_inputs.merge(active_host.observed_macro_inputs());
        expanded_upstream_via_host = packages.iter().any(|pkg| {
            upstream_set.contains(&pkg.resolution_id)
                && active_host.expanded_package(pkg.resolution_id)
        });
    }

    let any_upstream_used_macros = pre_scanned_upstream_macros
        || expanded_upstream_via_host
        || (!skip_upstream_parse
            && packages.iter().any(|pkg| {
                upstream_set.contains(&pkg.resolution_id)
                    && crate::macro_host::find_package_scripts_dir(&pkg.entry).is_some()
            }));

    // Parallel per-file builtin-macro expansion & parsing for any remaining unparsed
    // files (skips when emitting single-file AST or already populated by cache/macro_host).
    if emit != Emit::Ast {
        struct ParseWorkItem {
            pkg_idx: usize,
            file_id: vfs::FileId,
            file_name: rustc_span::FileName,
            src: Arc<str>,
            target_start_pos: rustc_span::BytePos,
        }
        let mut parse_work = Vec::new();
        for (pkg_idx, (res_id, vfs)) in inputs.iter().enumerate() {
            if skip_upstream_parse && upstream_set.contains(res_id) {
                continue;
            }
            for (file_id, entry) in vfs.files() {
                if vfs.get_ast(file_id).is_some() {
                    continue;
                }
                let Some(src) = entry.source_file.src.as_deref() else {
                    continue;
                };
                parse_work.push(ParseWorkItem {
                    pkg_idx,
                    file_id,
                    file_name: entry.source_file.name.clone(),
                    src: Arc::from(src.as_str()),
                    target_start_pos: entry.source_file.start_pos,
                });
            }
        }
        if !parse_work.is_empty() {
            let _t_parse = crate::timings::phase("lex_parse_parallel");
            let parsed_asts = parallel_map_ordered(&parse_work, jobs, |item| -> Result<_, ()> {
                let local_sm = rustc_span::source_map::SourceMap::new(
                    rustc_span::source_map::FilePathMapping::empty(),
                );
                // Reserve BytePos(0)..BytePos(1) so zero-width spans at byte 0 of the
                // real file sit at BytePos(1) and never collide with rustc_span::DUMMY_SP.
                let _ = local_sm
                    .new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
                let local_sf =
                    local_sm.new_source_file(item.file_name.clone(), item.src.to_string());
                let local_diag = diagnostic::DiagnosticContext::new(&local_sm);
                let mut budget = macro_expander::MacroBudget::default();
                let Ok((expanded, lex_errors)) =
                    macro_expander::expand_source_file(&local_sm, &local_sf, &mut budget)
                else {
                    return Ok(None);
                };
                if expanded.expanded || !lex_errors.is_empty() {
                    return Ok(None);
                }
                let mut parser = parse::parser::Parser::new(
                    &local_sm,
                    expanded.tokens,
                    expanded.symbols,
                    expanded.start_pos,
                );
                let parsed = parser.parse(&local_diag);
                if !parsed || !parser.warnings().is_empty() || local_diag.has_errors() {
                    return Ok(None);
                }
                let ast = parser.finalize();
                if ast.validate_structure().is_err() {
                    return Ok(None);
                }
                Ok(Some(ast))
            })
            .expect("parallel parser workers never return Err");

            let store_indices: HashMap<usize, usize> = pending_parsed_stores
                .iter()
                .enumerate()
                .map(|(i, p)| (p.pkg_idx, i))
                .collect();
            let mut relative_asts_by_pkg: HashMap<
                usize,
                Vec<(vfs::FileId, Option<parse::ast::Ast>)>,
            > = HashMap::new();

            for (item, maybe_ast) in parse_work.into_iter().zip(parsed_asts) {
                let Some(mut ast) = maybe_ast else {
                    continue;
                };
                if store_indices.contains_key(&item.pkg_idx) {
                    relative_asts_by_pkg
                        .entry(item.pkg_idx)
                        .or_default()
                        .push((item.file_id, Some(ast.clone())));
                }
                ast.rebase(item.target_start_pos);
                inputs[item.pkg_idx].1.set_ast(item.file_id, ast);
            }

            for pending in pending_parsed_stores {
                let Some(rel_entries) = relative_asts_by_pkg.remove(&pending.pkg_idx) else {
                    continue;
                };
                if rel_entries.len() != pending.file_meta.len() {
                    continue;
                }
                let mut files = Vec::with_capacity(pending.file_meta.len());
                let mut by_file: HashMap<vfs::FileId, Option<parse::ast::Ast>> =
                    rel_entries.into_iter().collect();
                let mut complete = true;
                for (raw_idx, (rel_path, content_hash)) in pending.file_meta.into_iter().enumerate()
                {
                    let fid = vfs::FileId::from_raw(raw_idx as u32);
                    match by_file.remove(&fid).flatten() {
                        Some(ast) => files.push(CachedParsedFile {
                            rel_path,
                            content_hash,
                            ast: Some(ast),
                        }),
                        None => {
                            complete = false;
                            break;
                        }
                    }
                }
                if !complete {
                    continue;
                }
                let mut stage4_entries = Vec::with_capacity(files.len());
                for (raw_idx, cf) in files.iter().enumerate() {
                    let fid = vfs::FileId::from_raw(raw_idx as u32);
                    if let (Some(ast), Some(src)) = (
                        cf.ast.as_ref(),
                        inputs[pending.pkg_idx]
                            .1
                            .file(fid)
                            .source_file
                            .src
                            .as_deref(),
                    ) {
                        let hashes = parse::hash_file_ast(ast, src);
                        let span_table = parse::TopLevelSpanTable::from_ast(ast, src);
                        stage4_entries.push((
                            cf.rel_path.clone(),
                            cf.content_hash,
                            hashes,
                            span_table,
                        ));
                    }
                }
                let stage4_snapshot = Stage4AstCacheSnapshot::from_file_hashes(
                    stage4_entries
                        .iter()
                        .map(|(p, h, ast_h, tbl)| (p.clone(), *h, ast_h, tbl)),
                );
                let stage4_key = derive_stage4_ast_key(pending.key);
                if let Ok(stage4_encoded) = encode_stage4_ast_cache(&stage4_snapshot) {
                    global_stage4_cache().insert(
                        stage4_key,
                        ArtifactKind::Stage4AstCache,
                        Arc::new(stage4_snapshot),
                    );
                    if let Err(err) =
                        disk_cache.store(&stage4_key, ArtifactKind::Stage4AstCache, &stage4_encoded)
                    {
                        if incremental.cache_dir.is_some() {
                            return Err(err);
                        }
                    }
                }
                let cached_pkg = CachedParsedPackage { files };
                let Ok(encoded) = encode_parsed_package(&cached_pkg) else {
                    continue;
                };
                global_parsed_cache().insert(
                    pending.key,
                    ArtifactKind::ParsedPackage,
                    Arc::new(cached_pkg),
                );
                if let Err(err) =
                    disk_cache.store(&pending.key, ArtifactKind::ParsedPackage, &encoded)
                {
                    if incremental.cache_dir.is_some() {
                        return Err(err);
                    }
                }
            }
        }
    }

    if emit == Emit::Ast {
        let (_, selected) = inputs.iter().find(|(id, _)| *id == primary).unwrap();
        let selected_file = selected.selected_root.unwrap();
        let ast = match selected.get_ast(selected_file) {
            Some(ast) => ast.clone(),
            None => {
                let source_file = selected.file(selected_file).source_file.clone();
                let mut macro_budget = macro_expander::MacroBudget::default();
                let (expanded, lex_errors) = match macro_expander::expand_source_file(
                    &session.source_map,
                    &source_file,
                    &mut macro_budget,
                ) {
                    Ok(res) => res,
                    Err(err) => {
                        err.emit(&instance.diag_ctx, source_file.start_pos);
                        return Err(crate::diagnostic_render::failure_summary(
                            &instance.diag_ctx,
                            "macro expansion",
                        ));
                    }
                };
                for err in lex_errors {
                    err.emit(&instance.diag_ctx, source_file.start_pos);
                }
                if instance.diag_ctx.has_errors() {
                    return Err(crate::diagnostic_render::failure_summary(
                        &instance.diag_ctx,
                        "lexing",
                    ));
                }
                let mut parser = parse::parser::Parser::new(
                    &session.source_map,
                    expanded.tokens,
                    expanded.symbols,
                    expanded.start_pos,
                );
                if !parser.parse(&instance.diag_ctx) {
                    return Err(crate::diagnostic_render::failure_summary(
                        &instance.diag_ctx,
                        "parsing",
                    ));
                }
                let ast = parser.finalize();
                ast.validate_structure().map_err(|e| e.to_string())?;
                ast
            }
        };
        let dump = ast.dump_to_s_expression(ast.root, &session.source_map);
        if single_shot {
            std::mem::forget(ast);
            std::mem::forget(instance);
            std::mem::forget((session, inputs, preloaded_for_key, loader));
        }
        return Ok((
            CoreArtifact::Driver(Artifact::Ast(dump), None),
            protocols.clone(),
        ));
    }

    if strip_upstream_tests && !skip_upstream_parse {
        for (_, vfs) in &mut inputs[..upstream_count] {
            let file_ids: Vec<vfs::FileId> = vfs.files().map(|(id, _)| id).collect();
            for file_id in file_ids {
                if vfs.get_ast(file_id).is_none() {
                    let source_file = vfs.file(file_id).source_file.clone();
                    if source_file
                        .src
                        .as_deref()
                        .is_some_and(|src| src.contains("test"))
                    {
                        let mut macro_budget = macro_expander::MacroBudget::default();
                        if let Ok((expanded, lex_errors)) = macro_expander::expand_source_file(
                            &session.source_map,
                            &source_file,
                            &mut macro_budget,
                        ) && lex_errors.is_empty()
                        {
                            let mut parser = parse::parser::Parser::new(
                                &session.source_map,
                                expanded.tokens,
                                expanded.symbols,
                                expanded.start_pos,
                            );
                            if parser.parse(&instance.diag_ctx) && !instance.diag_ctx.has_errors() {
                                let ast = parser.finalize();
                                if ast.validate_structure().is_ok() {
                                    vfs.set_ast(file_id, ast);
                                }
                            }
                        }
                    }
                }
                if let Some(ast) = vfs.get_ast_mut(file_id) {
                    strip_test_items_from_ast(ast);
                }
            }
        }
    }

    let mut references: Vec<_> = inputs.iter_mut().map(|(id, vfs)| (*id, vfs)).collect();
    let mut upstream_def_count = None;
    let _t_resolve = crate::timings::phase("resolve");
    let resolved = if let Some(upstream_key) = early_upstream_key
        && !any_upstream_used_macros
    {
        let resolved_key = derive_resolved_base_key(upstream_key);
        let base = if let Some(cached) = preloaded_resolved_base.take() {
            cached
        } else {
            let base = resolve::build_package_set_base(
                &session.source_map,
                &instance.diag_ctx,
                &mut references[..upstream_count],
                &partition.upstream_edges,
                builtin,
                preludes,
                upstream_source_end_pos,
            )
            .map_err(|e| {
                e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
                crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
            })?;
            if base.tree.errors.is_empty() && !instance.diag_ctx.has_errors() {
                let encoded = resolve::encode_package_set_base(&base);
                global_resolved_base_cache().insert(
                    upstream_key,
                    ArtifactKind::ResolvedBase,
                    Arc::new(base.clone()),
                );
                if let Err(err) =
                    disk_cache.store(&resolved_key, ArtifactKind::ResolvedBase, &encoded)
                    && incremental.cache_dir.is_some()
                {
                    return Err(err);
                }
            }
            base
        };
        upstream_def_count = Some(base.tree.def_count);
        resolve::extend_package_set_with_downstream(
            base,
            &session.source_map,
            &instance.diag_ctx,
            &mut references[upstream_count..],
            dependencies,
            builtin,
            preludes,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?
    } else {
        resolve::build_package_set_with_preludes(
            &session.source_map,
            &instance.diag_ctx,
            &mut references,
            dependencies,
            builtin,
            preludes,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?
    };
    drop(_t_resolve);
    for error in &resolved.tree.errors {
        error.emit(&instance.diag_ctx, rustc_span::BytePos(0));
    }
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "package resolution",
        ));
    }
    let (_, selected) = inputs.iter().find(|(id, _)| *id == primary).unwrap();
    let selected_file = selected.selected_root.unwrap();
    let file_id = vfs::FileId::from_raw(selected_file.raw() + resolved.file_offsets[&primary]);
    let scope = resolved.tree.file_scopes[&file_id];
    let ast = Arc::new(
        selected
            .get_ast(selected_file)
            .ok_or("primary AST was not parsed")?
            .clone(),
    );
    let mut input = middle::HirQueryInput::new(
        ast,
        file_id,
        Arc::new(resolved.tree),
        scope,
        &session.source_map,
        Arc::clone(&instance.diag_ctx),
    );
    let mut predecoded_hir_box = None;
    if let Some(handle) = predecoded_hir_handle.take()
        && let Ok(Some((bytes, peeked_end_pos, decoded_box))) = handle.join()
        && peeked_end_pos == upstream_source_end_pos
    {
        preloaded_hir_base = Some(bytes);
        predecoded_hir_box = decoded_box;
    }
    let hir_base_capture_slot = if preloaded_hir_base.is_none()
        && early_upstream_key.is_some()
        && !any_upstream_used_macros
    {
        let slot = Arc::new(std::sync::Mutex::new(None));
        input.captured_hir_base = Some(Arc::clone(&slot));
        Some(slot)
    } else {
        None
    };
    if reordered_packages && upstream_count > 0 {
        input.upstream_source_end_pos = upstream_source_end_pos;
        input.upstream_def_count = upstream_def_count;
        input.upstream_package_ids = partition.upstream.clone();
    }
    let upstream_derive_error = Arc::clone(&input.upstream_derive_error);
    let using_hir_base = if let Some(hir_bytes) = preloaded_hir_base.take()
        && !any_upstream_used_macros
    {
        input.upstream_hir_base = Some(hir_bytes);
        input.materialize_hir_base_bodies = emit == Emit::Hir;
        if let Some(decoded_box) = predecoded_hir_box.take() {
            *input
                .predecoded_hir_base
                .lock()
                .expect("predecoded_hir_base lock") = Some(decoded_box);
        }
        true
    } else {
        false
    };
    if reordered_packages && upstream_count > 0 && !using_hir_base && emit != Emit::Hir {
        let up_pkg_meta: Vec<(u32, u64, String)> = packages
            .iter()
            .filter(|p| upstream_set.contains(&p.resolution_id))
            .map(|p| (p.resolution_id, p.identity, p.name.clone()))
            .collect();
        let up_identities: BTreeMap<u32, u64> = up_pkg_meta
            .iter()
            .map(|(res_id, ident, _)| (*res_id, *ident))
            .collect();
        let up_selectors = selectors;
        let up_base_protocols = protocols.clone();
        let up_target = target.clone();
        let up_builtin_identity = builtin.and_then(|selected| {
            up_pkg_meta
                .iter()
                .find(|(res_id, _, _)| *res_id == selected)
                .map(|(_, ident, _)| *ident)
        });
        input.upstream_derive_expander = Some(Arc::new(move |upstream_pkg, arena| {
            let has_derive = upstream_pkg
                .owners()
                .any(|(_, info)| matches!(info.node.expect_item().kind, hir::ItemKind::Derive(_)));
            if !has_derive {
                return Ok(None);
            }
            let pkg_refs: Vec<(u32, u64, &str)> = up_pkg_meta
                .iter()
                .map(|(res_id, ident, name)| (*res_id, *ident, name.as_str()))
                .collect();
            let mut up_protocols = crate::protocols::type_constructors::resolve_source(
                upstream_pkg,
                &pkg_refs,
                up_selectors,
                &up_base_protocols,
            )?;
            for (_, ident, name) in &up_pkg_meta {
                up_protocols
                    .package_names
                    .entry(*ident)
                    .or_insert_with(|| name.clone());
            }
            if let Some(ident) = up_builtin_identity {
                up_protocols.builtin_implementation_packages.insert(ident);
            }
            elaboration::program::expand_upstream_derivations(
                upstream_pkg,
                arena,
                &up_identities,
                &up_protocols,
                up_target.clone(),
            )
            .map_err(|error| format!("upstream derivation expansion failed: {error}"))
        }));
    }
    for (id, vfs) in &inputs {
        if using_hir_base && upstream_set.contains(id) {
            continue;
        }
        for (local_file, _) in vfs.files() {
            let combined = vfs::FileId::from_raw(local_file.raw() + resolved.file_offsets[id]);
            if combined == file_id {
                continue;
            }
            let ast = vfs
                .get_ast(local_file)
                .ok_or("dependency AST was not parsed")?;
            let scope = input.module_tree.file_scopes[&combined];
            if upstream_set.contains(id) {
                input
                    .prefix_files
                    .push((combined, Arc::new(ast.clone()), scope));
            } else {
                input
                    .additional_files
                    .push((combined, Arc::new(ast.clone()), scope));
            }
        }
    }
    ast_lowering::set_providers(&mut instance.db.providers);
    let module_tree_arc = Arc::clone(&input.module_tree);
    instance.set_hir_input(Arc::new(input));
    let _t_hir = crate::timings::phase("hir_lowering");
    let hir = instance
        .enter(|compiler| compiler.try_hir_package())
        .map_err(|err| format!("HIR lowering query failed: {err}"))?;
    drop(_t_hir);
    if let Some(err) = upstream_derive_error
        .lock()
        .expect("upstream_derive_error lock")
        .take()
    {
        return Err(err);
    }
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "multi-package HIR lowering",
        ));
    }
    if let (Some(upstream_key), Some(slot)) = (early_upstream_key, hir_base_capture_slot)
        && let Some(encoded) = slot.lock().expect("hir_base capture lock").take()
    {
        let hir_key = derive_hir_base_key(upstream_key);
        let shared: Arc<[u8]> = encoded.as_slice().into();
        global_hir_base_cache().insert(upstream_key, ArtifactKind::HirBase, Arc::new(shared));
        if let Err(err) = disk_cache.store(&hir_key, ArtifactKind::HirBase, &encoded)
            && incremental.cache_dir.is_some()
        {
            return Err(err);
        }
    }
    let has_expansion = expansion.is_some();
    let expanded;
    let package = if let Some((fuel, expand)) = expansion {
        expanded = {
            let mut candidate = hir::definitions::fork_package(hir.package(), fuel)
                .map_err(|error| format!("definition expansion preparation failed: {error}"))?;
            let mut batch = hir::definitions::DefinitionBatch::new(&mut candidate);
            expand(hir.arena(), &mut batch, fuel)?;
            batch
                .publish(fuel)
                .map_err(|error| format!("definition expansion publication failed: {error}"))?;
            for index in hir.package().num_defs()..candidate.num_defs() {
                let charge = |fuel: &mut usize| -> Result<(), String> {
                    *fuel = fuel
                        .checked_sub(1)
                        .ok_or("generated package identity budget exhausted")?;
                    Ok(())
                };
                charge(fuel)?;
                let owner = hir::OwnerId::new(hir::LocalDefId::new(index as u32));
                let identity = candidate
                    .owner_definition(owner)
                    .ok_or("generated definition requires an explicit package identity")?;
                if !resolution_ids.contains(&identity.pkg) {
                    return Err(format!(
                        "generated definition uses unknown source package {}",
                        identity.pkg
                    ));
                }
                let item = candidate
                    .item(owner)
                    .ok_or("generated definition is missing")?;
                for parameter in hir::definitions::declared_clause_parameters(item) {
                    charge(fuel)?;
                    if parameter
                        .definition
                        .is_some_and(|id| id.pkg != identity.pkg)
                    {
                        return Err(
                            "generated clause parameter belongs to a different package".into()
                        );
                    }
                }
            }
            candidate
        };
        &expanded
    } else {
        hir.package()
    };
    if emit == Emit::Hir {
        let dump = package.dump_to_lisp();
        if single_shot {
            std::mem::forget(hir);
            std::mem::forget(instance);
            std::mem::forget((session, inputs, module_tree_arc, preloaded_for_key, loader));
        }
        return Ok((
            CoreArtifact::Driver(Artifact::Hir(dump), None),
            protocols.clone(),
        ));
    }
    let identities: BTreeMap<_, _> = packages
        .iter()
        .map(|p| (p.resolution_id, p.identity))
        .collect();
    let upstream_identities: BTreeSet<u64> = packages
        .iter()
        .filter(|pkg| upstream_set.contains(&pkg.resolution_id))
        .map(|pkg| pkg.identity)
        .collect();
    let downstream_identities: BTreeSet<u64> = packages
        .iter()
        .filter(|pkg| !upstream_set.contains(&pkg.resolution_id))
        .map(|pkg| pkg.identity)
        .collect();
    let expected_upstream_sorted: Vec<u64> = upstream_identities.iter().copied().collect();

    let mut early_prefetched_elab: Option<(
        Option<Arc<VerifiedUpstreamCertificate>>,
        Option<Arc<elaboration::program::CachedUpstreamBodies>>,
    )> = None;
    let initial_protocols = protocols;
    let mut cached_protocols_restored = None;
    if cache_enabled
        && emit == Emit::Nir
        && !has_expansion
        && virtual_sources.is_empty()
        && !partition.upstream.is_empty()
        && !any_upstream_used_macros
        && let Some(upstream_key) = early_upstream_key
    {
        let prefetched = prefetched_elab_handle.take().and_then(|h| h.join().ok());
        let (prefetched_cert, prefetched_bodies) = match prefetched {
            Some((cert, bodies)) => (cert, bodies),
            None => {
                let cert = if single_shot {
                    None
                } else {
                    global_verified_cache().get(upstream_key, ArtifactKind::VerifiedUpstream)
                }
                .or_else(|| {
                    let decoded = disk_cache.load_with(
                        &upstream_key,
                        ArtifactKind::VerifiedUpstream,
                        |bytes| decode_verified_upstream(bytes).ok().map(Arc::new),
                    )?;
                    if !single_shot {
                        global_verified_cache().insert(
                            upstream_key,
                            ArtifactKind::VerifiedUpstream,
                            Arc::clone(&decoded),
                        );
                    }
                    Some(decoded)
                });
                (cert, None)
            }
        };
        let upstream_names: HashSet<&str> = packages
            .iter()
            .filter(|p| upstream_set.contains(&p.resolution_id))
            .map(|p| p.name.as_str())
            .collect();
        let downstream_collides_upstream_name = packages
            .iter()
            .filter(|p| !upstream_set.contains(&p.resolution_id))
            .any(|p| upstream_names.contains(p.name.as_str()));
        if !downstream_collides_upstream_name
            && let Some(ref cert) = prefetched_cert
            && cert.upstream_identities == expected_upstream_sorted
            && let Some(ref cached_protos) = cert.resolved_protocols
        {
            let mut restored = initial_protocols.clone();
            if cached_protos.apply_to(&mut restored) {
                cached_protocols_restored = Some(restored);
            }
        }
        early_prefetched_elab = Some((prefetched_cert, prefetched_bodies));
    }
    let mut protocols = match cached_protocols_restored {
        Some(restored) => restored,
        None => crate::protocols::type_constructors::resolve_source(
            package,
            &packages
                .iter()
                .map(|p| (p.resolution_id, p.identity, p.name.as_str()))
                .collect::<Vec<_>>(),
            selectors,
            initial_protocols,
        )?,
    };
    for pkg in packages {
        protocols
            .package_names
            .entry(pkg.identity)
            .or_insert_with(|| pkg.name.clone());
    }
    if protocols.source_locator.is_none() {
        protocols.source_locator = Some(std::sync::Arc::new(
            crate::frontend::source_locator_from_map_with_preloaded(
                &session.source_map,
                Some(&cwd),
                Some(&loader.preloaded),
            ),
        ));
    }
    if let Some(selected) = builtin {
        if let Some(package) = packages
            .iter()
            .find(|package| package.resolution_id == selected)
        {
            protocols
                .builtin_implementation_packages
                .insert(package.identity);
        }
    }
    if matches!(emit, Emit::Attributes | Emit::MergedAttributes) {
        let attributes =
            elaboration::program::attributes::inspect(package, &identities, &protocols, target)
                .map_err(|error| format!("multi-package attribute inspection failed: {error}"))?;
        let artifact = crate::frontend::attribute_artifact(package, attributes, emit)?;
        if single_shot {
            std::mem::forget(hir);
            std::mem::forget(instance);
            std::mem::forget((session, inputs, module_tree_arc, preloaded_for_key, loader));
        }
        return Ok((CoreArtifact::Driver(artifact, None), protocols));
    }

    let upstream_verification_eligible = emit == Emit::Nir
        && !has_expansion
        && virtual_sources.is_empty()
        && !partition.upstream.is_empty()
        && !any_upstream_used_macros
        && downstream_identities.is_disjoint(&protocols.builtin_implementation_packages)
        && all_resolved_protocols_in(&protocols, &upstream_identities);
    let stratified_upstream_packages = if reordered_packages && upstream_verification_eligible {
        upstream_identities.clone()
    } else {
        BTreeSet::new()
    };

    let check_only_reachable_upstream = (check_primary_identity.is_some()
        || reachable_upstream_only)
        && emit == Emit::Nir
        && !has_expansion
        && builder_invocation.is_none()
        && observed.is_none()
        && !return_provider_output;

    let mut upstream_cache_key: Option<PackageSnapshotKey> = None;
    let mut verified_publish_target: Option<(PackageSnapshotKey, Vec<u64>)> = None;
    let mut cached_upstream_bodies = None;
    let mut record_upstream_packages = BTreeSet::new();
    let verified_upstream_packages = if cache_enabled && upstream_verification_eligible {
        let upstream_key = match early_upstream_key {
            Some(key) => key,
            None => {
                let (base_key, _) = compute_upstream_key_with_preloaded(
                    &UpstreamKeyInputs {
                        all_packages: packages,
                        upstream_ids: &partition.upstream,
                        upstream_edges: &partition.upstream_edges,
                        builtin,
                        preludes,
                        extra_config_files,
                        target: target.clone(),
                        protocols: initial_protocols,
                        selector_tag: &selector_tag,
                        compiler_override: None,
                    },
                    jobs,
                    Some(&boundaries),
                    Some(&preloaded_for_key),
                )?;
                if strip_upstream_tests {
                    derive_no_tests_upstream_key(base_key)
                } else {
                    base_key
                }
            }
        };
        upstream_cache_key = Some(upstream_key);
        let expected_sorted = expected_upstream_sorted;
        let prefetched = if early_upstream_key == Some(upstream_key) {
            early_prefetched_elab
                .take()
                .or_else(|| prefetched_elab_handle.take().and_then(|h| h.join().ok()))
        } else {
            None
        };
        let (prefetched_cert, prefetched_bodies) = match prefetched {
            Some((cert, bodies)) => (cert, bodies),
            None => (None, None),
        };
        let cached_cert = prefetched_cert.or_else(|| {
            if single_shot {
                None
            } else {
                global_verified_cache().get(upstream_key, ArtifactKind::VerifiedUpstream)
            }
            .or_else(|| {
                let decoded = disk_cache.load_with(
                    &upstream_key,
                    ArtifactKind::VerifiedUpstream,
                    |bytes| decode_verified_upstream(bytes).ok().map(Arc::new),
                )?;
                if !single_shot {
                    global_verified_cache().insert(
                        upstream_key,
                        ArtifactKind::VerifiedUpstream,
                        Arc::clone(&decoded),
                    );
                }
                Some(decoded)
            })
        });
        if cached_cert
            .as_ref()
            .is_some_and(|cert| cert.upstream_identities == expected_sorted)
        {
            cached_upstream_bodies = prefetched_bodies
                .and_then(|cached| {
                    if !check_only_reachable_upstream && !cached.has_all_functions_materialized() {
                        let materialized = Arc::new(cached.with_materialized_functions(jobs).ok()?);
                        if !single_shot {
                            global_elaborated_cache().insert(
                                upstream_key,
                                ArtifactKind::ElaboratedBase,
                                Arc::clone(&materialized),
                            );
                        }
                        Some(materialized)
                    } else {
                        Some(cached)
                    }
                })
                .or_else(|| {
                    if single_shot {
                        return None;
                    }
                    global_elaborated_cache()
                        .get(upstream_key, ArtifactKind::ElaboratedBase)
                        .and_then(|cached| {
                            if !check_only_reachable_upstream
                                && !cached.has_all_functions_materialized()
                            {
                                let materialized =
                                    Arc::new(cached.with_materialized_functions(jobs).ok()?);
                                global_elaborated_cache().insert(
                                    upstream_key,
                                    ArtifactKind::ElaboratedBase,
                                    Arc::clone(&materialized),
                                );
                                Some(materialized)
                            } else {
                                Some(cached)
                            }
                        })
                })
                .or_else(|| {
                    let elaborated_key = derive_elaborated_base_key(upstream_key);
                    let decoded = disk_cache.load_with(
                        &elaborated_key,
                        ArtifactKind::ElaboratedBase,
                        |bytes| {
                            elaboration::program::decode_cached_upstream_bodies_lazy_with_options(
                                Arc::from(bytes),
                                !check_only_reachable_upstream,
                                jobs,
                                true,
                                single_shot,
                            )
                            .ok()
                            .map(Arc::new)
                        },
                    )?;
                    if !single_shot {
                        global_elaborated_cache().insert(
                            upstream_key,
                            ArtifactKind::ElaboratedBase,
                            Arc::clone(&decoded),
                        );
                    }
                    Some(decoded)
                });
            if cached_upstream_bodies.is_none() {
                record_upstream_packages = upstream_identities.clone();
            }
            upstream_identities
        } else {
            verified_publish_target = Some((upstream_key, expected_sorted));
            record_upstream_packages = upstream_identities.clone();
            BTreeSet::new()
        }
    } else {
        BTreeSet::new()
    };

    let (prev_item_hashes, prev_tracked_build_keys) = (BTreeMap::new(), BTreeSet::new());

    let check_only_reachable_upstream = check_only_reachable_upstream
        && record_upstream_packages.is_empty()
        && cached_upstream_bodies.is_some();
    let _t_elab = crate::timings::phase("elaboration");
    let (mut nir, recorded_bodies, warnings, prepared_catalog) =
        elaboration::program::elaborate_packages_incremental_with_catalog(
            package,
            &identities,
            &protocols,
            target,
            &elaboration::program::IncrementalOptions {
                verified_upstream_packages,
                upstream_packages: stratified_upstream_packages,
                cached_upstream_bodies,
                record_upstream_packages,
                jobs: Some(jobs),
                item_hashes: prev_item_hashes,
                tracked_build_keys: prev_tracked_build_keys,
                check_only_reachable_upstream,
                single_shot,
            },
        )
        .map_err(|e| {
            crate::diagnostic_render::emit_and_format_elaboration_error(
                &instance.diag_ctx,
                "multi-package elaboration failed",
                &e,
                &[],
            )
        })?;
    drop(_t_elab);
    crate::frontend::emit_elaboration_warnings(&instance.diag_ctx, &warnings);
    if reordered_packages {
        reorder_nir_by_package_rank(&mut nir, caller_packages);
    }
    crate::protocols::type_constructors::validate(&nir, &protocols)?;
    if let Some(obs) = observed.as_deref_mut() {
        if let Some(ref bodies) = recorded_bodies {
            obs.item_hashes = bodies.item_hashes.clone();
            obs.tracked_build_keys = bodies.tracked_build_keys.clone();
        } else {
            obs.item_hashes =
                elaboration::program::compute_package_item_hashes(package, &identities);
        }
    }
    if let Some(upstream_key) = upstream_cache_key
        && let Some(bodies) = recorded_bodies
    {
        let export_snapshot = ResolvedExportSnapshot::from_compile_artifacts(
            module_tree_arc.export_slots(),
            module_tree_arc.negative_export_deps(),
            &bodies.item_hashes,
            &bodies.tracked_build_keys,
        );
        let export_key = derive_resolved_export_key(upstream_key);
        if let Ok(encoded) = encode_resolved_export_snapshot(&export_snapshot) {
            global_resolved_export_cache().insert(
                export_key,
                ArtifactKind::ResolvedExportSnapshot,
                Arc::new(export_snapshot),
            );
            if let Err(err) =
                disk_cache.store(&export_key, ArtifactKind::ResolvedExportSnapshot, &encoded)
            {
                if incremental.cache_dir.is_some() {
                    return Err(err);
                }
            }
        }
        if !bodies.is_empty() {
            let elaborated_key = derive_elaborated_base_key(upstream_key);
            if let Ok(encoded) = elaboration::program::encode_cached_upstream_bodies(&bodies)
                && let Err(err) =
                    disk_cache.store(&elaborated_key, ArtifactKind::ElaboratedBase, &encoded)
                && incremental.cache_dir.is_some()
            {
                return Err(err);
            }
            global_elaborated_cache().insert(
                upstream_key,
                ArtifactKind::ElaboratedBase,
                Arc::new(bodies),
            );
        }
    }
    if let Some((upstream_key, upstream_sorted)) = verified_publish_target {
        let cert = VerifiedUpstreamCertificate {
            upstream_identities: upstream_sorted,
            resolved_protocols: Some(CachedUpstreamProtocols::from_protocols(&protocols)),
        };
        let encoded = encode_verified_upstream(&cert);
        if !single_shot {
            global_verified_cache().insert(
                upstream_key,
                ArtifactKind::VerifiedUpstream,
                Arc::new(cert),
            );
        }
        if let Err(err) = disk_cache.store(&upstream_key, ArtifactKind::VerifiedUpstream, &encoded)
        {
            if incremental.cache_dir.is_some() {
                return Err(err);
            }
        }
    }
    let (nir, driver_catalog) = if let Some(invocation) = builder_invocation {
        (
            invocation.execute(
                nir,
                identities[&primary],
                package.next_definition_index(),
                &protocols,
            )?,
            None,
        )
    } else {
        (nir, Some(prepared_catalog))
    };
    if return_provider_output {
        return Ok((
            CoreArtifact::Provider(ProviderCompileOutput {
                nir,
                module_tree: module_tree_arc,
                package_scopes: resolved.package_scopes,
                package_identities: identities,
            }),
            protocols,
        ));
    }
    if let Some(primary_identity) = check_primary_identity {
        let _t_res_verif = crate::timings::phase("resource_verification");
        crate::frontend::check_nir_package_owned_with_catalog(
            nir,
            &protocols,
            primary_identity,
            jobs,
            driver_catalog,
            single_shot,
        )?;
        drop(_t_res_verif);
        if let Some((check_key, mut cert)) = verified_check_publish
            && warnings.is_empty()
            && !instance.diag_ctx.has_warnings()
            && !instance.diag_ctx.has_errors()
        {
            cert.observed_macro_inputs = collected_observed_macro_inputs;
            let encoded = encode_verified_check(&cert);
            if !single_shot {
                global_verified_check_cache().insert(
                    check_key,
                    ArtifactKind::VerifiedCheck,
                    Arc::new(cert),
                );
            }
            if let Err(err) = disk_cache.store(&check_key, ArtifactKind::VerifiedCheck, &encoded)
                && incremental.cache_dir.is_some()
            {
                return Err(err);
            }
        }
        if single_shot {
            std::mem::forget(hir);
            std::mem::forget(instance);
            std::mem::forget((session, inputs, module_tree_arc, preloaded_for_key, loader));
        }
        return Ok((CoreArtifact::Checked, protocols));
    }
    if single_shot {
        std::mem::forget(hir);
        std::mem::forget(instance);
        std::mem::forget((session, inputs, module_tree_arc, preloaded_for_key, loader));
    }
    Ok((
        CoreArtifact::Driver(Artifact::Nir(nir), driver_catalog),
        protocols,
    ))
}

/// Strip `test { ... }` (`TestDef`) and `test use ...` (`TestTemplateInstance`)
/// items in-place from an upstream package AST while leaving `template test`
/// (`TestTemplateDef`) and all other items intact.
fn strip_test_items_from_ast(ast: &mut parse::ast::Ast) {
    use parse::ast::{NodeIndex, NodeKind};

    fn unwrap_item(ast: &parse::ast::Ast, mut item: NodeIndex) -> NodeIndex {
        loop {
            match ast.get_node_kind(item) {
                Some(NodeKind::Pub | NodeKind::Private) => {
                    let Some(&inner) = ast.get_children(item).first() else {
                        return item;
                    };
                    item = inner;
                }
                Some(NodeKind::Attribute | NodeKind::AttributeSetTrue) => {
                    let Some(&inner) = ast.get_children(item).get(1) else {
                        return item;
                    };
                    item = inner;
                }
                _ => return item,
            }
        }
    }

    fn push_block_list(ast: &parse::ast::Ast, node: NodeIndex, slot: usize, out: &mut Vec<NodeIndex>) {
        if let Some(&body) = ast.get_children(node).get(slot)
            && ast.get_node_kind(body) == Some(NodeKind::Block)
            && let Some(&items_handle) = ast.get_children(body).first()
        {
            out.push(items_handle);
        }
    }

    fn strip_item_list(ast: &mut parse::ast::Ast, list_handle: NodeIndex) {
        let Some(slice) = ast.get_multi_child_slice(list_handle) else {
            return;
        };
        let count = slice.len();
        if count == 0 {
            return;
        }
        let mut kept: Vec<NodeIndex> = Vec::with_capacity(count);
        let mut nested_lists: Vec<NodeIndex> = Vec::new();
        let mut removed_any = false;
        for &item in slice {
            let inner = unwrap_item(ast, item);
            match ast.get_node_kind(inner) {
                Some(NodeKind::TestDef | NodeKind::TestTemplateInstance) => {
                    removed_any = true;
                    continue;
                }
                Some(NodeKind::ModuleDef) => push_block_list(ast, inner, 1, &mut nested_lists),
                Some(
                    NodeKind::StructDef
                    | NodeKind::EnumDef
                    | NodeKind::EffectEnumDef
                    | NodeKind::UnionDef
                    | NodeKind::ImplDef,
                ) => push_block_list(ast, inner, 2, &mut nested_lists),
                Some(NodeKind::TraitDef | NodeKind::NamedImplDef | NodeKind::ImplTraitDef) => {
                    push_block_list(ast, inner, 3, &mut nested_lists);
                }
                Some(NodeKind::NamedImplTraitDef) => {
                    push_block_list(ast, inner, 4, &mut nested_lists);
                }
                _ => {}
            }
            kept.push(item);
        }
        if removed_any {
            let start = list_handle as usize;
            ast.children[start] = kept.len() as NodeIndex;
            ast.children[start + 1..start + 1 + kept.len()].copy_from_slice(&kept);
        }
        for nested in nested_lists {
            strip_item_list(ast, nested);
        }
    }

    if let Some(&root_items) = ast.get_children(ast.root).first() {
        strip_item_list(ast, root_items);
    }
}

/// Restores caller-specified package order across NIR item vectors after
/// canonical upstream-first resolution/elaboration, without disturbing
/// intra-package item order or `expansion_sources` indices.
fn reorder_nir_by_package_rank(nir: &mut nir::program::Package, caller_packages: &[SourcePackage]) {
    let rank: BTreeMap<u64, usize> = caller_packages
        .iter()
        .enumerate()
        .map(|(index, pkg)| (pkg.identity, index))
        .collect();
    let pkg_rank = |pkg: u64| rank.get(&pkg).copied().unwrap_or(usize::MAX);
    nir.tests.sort_by_key(|id| pkg_rank(id.package));
    nir.functions
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.structs
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.enums
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.newtypes
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.traits
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.implementations
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.effects
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.normal_forms
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.quote_templates
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.runtime_function_identities
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.open_function_identities
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.function_parameters
        .sort_by_key(|item| pkg_rank(item.declaration.package));
    nir.alias_contracts
        .sort_by_key(|item| pkg_rank(item.declaration.package));
}

pub(crate) fn protect_source_output(
    source: &std::path::Path,
    output: Option<&std::path::Path>,
) -> Result<(), String> {
    let Some(output) = output else { return Ok(()) };
    let (Ok(source_metadata), Ok(output_metadata)) =
        (std::fs::metadata(source), std::fs::metadata(output))
    else {
        return Ok(());
    };
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        source_metadata.dev() == output_metadata.dev()
            && source_metadata.ino() == output_metadata.ino()
    };
    #[cfg(not(unix))]
    let same = source.canonicalize().ok() == output.canonicalize().ok();
    if same {
        Err(format!(
            "output must not refer to source file '{}'",
            source.display()
        ))
    } else {
        Ok(())
    }
}

impl CompilationInputs {
    /// Rescan using the recorded package boundaries, without parsing or
    /// executing source. I/O failures and unsupported symlinks are errors.
    /// A missing scan root reports its recorded members as removed.
    pub fn changed_discovery(&self) -> Result<Vec<DiscoveryChange>, String> {
        use std::collections::BTreeSet;
        let mut changes = Vec::new();
        for scan in &self.discovery {
            let (files, directories) = match std::fs::canonicalize(&scan.root) {
                Ok(root) if root == scan.canonical_root => {
                    discover_sources_excluding(&scan.root, &scan.exclusions)?
                }
                Ok(_) => {
                    return Err(format!(
                        "source discovery root changed identity: '{}'",
                        scan.root.display()
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    (Vec::new(), Vec::new())
                }
                Err(error) => {
                    return Err(format!(
                        "cannot revalidate discovery root '{}': {error}",
                        scan.root.display()
                    ));
                }
            };
            let differences = |before: &[PathBuf], after: &[PathBuf]| {
                let before: BTreeSet<_> = before.iter().collect();
                let after: BTreeSet<_> = after.iter().collect();
                (
                    after
                        .difference(&before)
                        .map(|path| scan.root.join(path))
                        .collect::<Vec<_>>(),
                    before
                        .difference(&after)
                        .map(|path| scan.root.join(path))
                        .collect::<Vec<_>>(),
                )
            };
            let (added_files, removed_files) = differences(&scan.files, &files);
            let (added_directories, removed_directories) =
                differences(&scan.directories, &directories);
            if !added_files.is_empty()
                || !removed_files.is_empty()
                || !added_directories.is_empty()
                || !removed_directories.is_empty()
            {
                changes.push(DiscoveryChange {
                    resolution_id: scan.resolution_id,
                    added_files,
                    removed_files,
                    added_directories,
                    removed_directories,
                });
            }
        }
        Ok(changes)
    }

    /// Record external configuration file states (such as `language-items.conf`)
    /// so resident caches invalidate when any config file is created, edited, or deleted.
    pub fn observe_config_files(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        for path in paths {
            let normalized = crate::package_cache::normalize_config_path(path);
            if self.config_files.iter().any(|cfg| cfg.path == normalized) {
                continue;
            }
            let state = match std::fs::read(&normalized) {
                Ok(bytes) => ConfigFileState::Present(Sha256::hash(&bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ConfigFileState::Missing
                }
                Err(error) => {
                    return Err(format!(
                        "cannot inspect config file '{}': {error}",
                        normalized.display()
                    ));
                }
            };
            self.config_files.push(ConfigFileInput {
                path: normalized,
                state,
            });
        }
        Ok(())
    }

    /// Compare external configuration files with the observed states recorded during compilation.
    pub fn changed_config_files(&self) -> Result<Vec<&ConfigFileInput>, String> {
        let mut changed = Vec::new();
        for cfg in &self.config_files {
            let matches = match (&cfg.state, std::fs::read(&cfg.path)) {
                (ConfigFileState::Present(expected), Ok(bytes)) => {
                    Sha256::hash(&bytes) == *expected
                }
                (ConfigFileState::Present(_), Err(error))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    false
                }
                (ConfigFileState::Missing, Err(error))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    true
                }
                (ConfigFileState::Missing, Ok(_)) => false,
                (_, Err(error)) => {
                    return Err(format!(
                        "cannot revalidate config file '{}': {error}",
                        cfg.path.display()
                    ));
                }
            };
            if !matches {
                changed.push(cfg);
            }
        }
        Ok(changed)
    }

    /// Compare current file bytes with the exact inputs originally loaded.
    /// Missing files are changes; other I/O failures remain errors. This does
    /// not validate directory membership, request options or atomicity.
    pub fn changed_sources(&self) -> Result<Vec<&SourceInput>, String> {
        let mut changed = Vec::new();
        for input in &self.sources {
            match std::fs::read(&input.path) {
                Ok(bytes) if bytes == input.raw_text.as_bytes() => {}
                Ok(_) => changed.push(input),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => changed.push(input),
                Err(error) => {
                    return Err(format!(
                        "cannot revalidate source '{}': {error}",
                        input.path.display()
                    ));
                }
            }
        }
        Ok(changed)
    }
}

fn write_input_path(f: &mut std::fmt::Formatter<'_>, path: &std::path::Path) -> std::fmt::Result {
    f.write_str("(path-bytes \"")?;
    for byte in path.as_os_str().as_encoded_bytes() {
        write!(f, "{byte:02x}")?;
    }
    f.write_str("\")")
}

impl std::fmt::Display for CompilationInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Native path bytes are lossless on the producing platform. They are
        // opaque to other platforms, just like the OS-native CLI path inputs.
        f.write_str("(compilation-inputs (version 1) (sources")?;
        for input in &self.sources {
            write!(
                f,
                " (source (resolution-id {}) (identity {}) ",
                input.resolution_id, input.identity
            )?;
            write_input_path(f, &input.path)?;
            write!(
                f,
                " (text (string {}))",
                nir::QuotedDisplay(input.text.as_ref())
            )?;
            if input.raw_text != input.text {
                write!(
                    f,
                    " (raw-text (string {}))",
                    nir::QuotedDisplay(input.raw_text.as_ref())
                )?;
            }
            f.write_str(")")?;
        }
        f.write_str(") (directories")?;
        for (owner, directory) in &self.directories {
            write!(f, " (directory (resolution-id {owner}) ")?;
            write_input_path(f, directory)?;
            f.write_str(")")?;
        }
        f.write_str(") (discovery")?;
        for scan in &self.discovery {
            write!(f, " (scan (resolution-id {}) (root ", scan.resolution_id)?;
            write_input_path(f, &scan.root)?;
            f.write_str(") (canonical-root ")?;
            write_input_path(f, &scan.canonical_root)?;
            f.write_str(")")?;
            for (label, paths) in [
                ("exclusions", &scan.exclusions),
                ("files", &scan.files),
                ("directories", &scan.directories),
            ] {
                write!(f, " ({label}")?;
                for value in paths {
                    f.write_str(" ")?;
                    write_input_path(f, value)?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")?;
        }
        if !self.config_files.is_empty() {
            f.write_str(") (config-files")?;
            for cfg in &self.config_files {
                f.write_str(" (config-file ")?;
                write_input_path(f, &cfg.path)?;
                match &cfg.state {
                    ConfigFileState::Present(hash) => {
                        write!(
                            f,
                            " (present \"{}\"))",
                            crate::package_cache::PackageSnapshotKey(*hash).to_hex()
                        )?;
                    }
                    ConfigFileState::Missing => {
                        f.write_str(" (missing))")?;
                    }
                }
            }
        }
        f.write_str("))")
    }
}

impl std::fmt::Display for DiscoveryChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(discovery-change (resolution-id {})",
            self.resolution_id
        )?;
        for (label, paths) in [
            ("added-files", &self.added_files),
            ("removed-files", &self.removed_files),
            ("added-directories", &self.added_directories),
            ("removed-directories", &self.removed_directories),
        ] {
            write!(f, " ({label}")?;
            for path in paths {
                f.write_str(" ")?;
                write_input_path(f, path)?;
            }
            f.write_str(")")?;
        }
        f.write_str(")")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_test_blocks_are_skipped_while_primary_tests_remain() {
        let dir = std::env::temp_dir().join(format!(
            "luna-upstream-tests-skip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let up_dir = dir.join("up");
        let app_dir = dir.join("app");
        std::fs::create_dir_all(&up_dir).unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();
        let up_lib = up_dir.join("lib.fl");
        let app_main = app_dir.join("main.fl");

        // Upstream defines an ordinary helper plus top-level and nested-module
        // `test` blocks whose bodies would fail elaboration if not stripped.
        std::fs::write(
            &up_lib,
            r#"
            typealias bool = .bool'builtin;
            pub fn answer() -> bool { true }
            test upstream_top_level { let bad: bool = 123; }
            mod nested {
                test upstream_nested { let bad2: bool = 456; }
            }
            "#,
        )
        .unwrap();
        std::fs::write(
            &app_main,
            r#"
            typealias bool = .bool'builtin;
            pub fn main() -> bool { up.answer() }
            test primary_kept { let _ = up.answer(); }
            "#,
        )
        .unwrap();

        let packages = vec![
            SourcePackage {
                resolution_id: 0,
                identity: 0,
                name: "app".into(),
                entry: app_main,
            },
            SourcePackage {
                resolution_id: 1,
                identity: 1,
                name: "up".into(),
                entry: up_lib,
            },
        ];
        let deps = vec![resolve::DependencyEdge {
            requester: 0,
            alias: "up".into(),
            provider: 1,
        }];
        let mut inc = IncrementalConfig::default();
        inc.no_cache = true;
        let (artifact, _, _) =
            compile_observed_with_preludes_and_macro_selectors_and_incremental_with_catalog(
                &packages,
                &deps,
                0,
                None,
                Emit::Nir,
                None,
                &Default::default(),
                Default::default(),
                None,
                None,
                None,
                &[],
                None,
                &inc,
                &[],
                true,
            )
            .expect("upstream tests should be skipped when reachable_upstream_only=true");
        let _ = std::fs::remove_dir_all(&dir);

        let Artifact::Nir(nir) = artifact else {
            panic!("expected NIR artifact");
        };
        assert_eq!(nir.tests.len(), 1, "only primary package test should remain");
        assert_eq!(nir.tests[0].package, 0);
        assert!(
            nir.functions
                .iter()
                .all(|f| !f.name.contains("upstream_top_level")
                    && !f.name.contains("upstream_nested"))
        );
    }
}
