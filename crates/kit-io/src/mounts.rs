//! Protect both the contents of an input and the links used to mount it.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// An existing directory and the locations of the symlinks used to reach it.
/// Mounts describe the namespace. Clients own file selection and hashing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountedDir {
    roots: Vec<PathBuf>,
}

impl MountedDir {
    /// Resolve a non-root directory. An intermediate link can itself reach
    /// the target through other links, including relative ones.
    pub fn open(path: &Path) -> io::Result<Self> {
        if path.as_os_str().is_empty() {
            return Err(invalid("an explicit input directory is required"));
        }
        let root = fs::canonicalize(path)?;
        if root.parent().is_none() {
            return Err(invalid("a mount must not be a filesystem root"));
        }
        if !fs::metadata(&root)?.is_dir() {
            return Err(invalid("a mount must be a directory"));
        }
        let mut roots = vec![root];
        let mut pending = vec![std::path::absolute(path)?];
        // canonicalize above rejects dangling links and cycles. Inspect each
        // symlink by its actual parent, including those in link targets.
        while let Some(route) = pending.pop() {
            // A trailing separator or "/." makes lstat follow the final link.
            // Rebuild the components before inspecting any prefix. Keep Unix
            // ".." segments, whose meaning can depend on previous symlinks.
            let route: PathBuf = route.components().collect();
            for part in route.ancestors() {
                let (Some(parent), Some(leaf)) = (part.parent(), part.file_name()) else {
                    continue;
                };
                if !fs::symlink_metadata(part)?.is_symlink() {
                    continue;
                }
                let parent = fs::canonicalize(parent)?;
                let link = parent.join(leaf);
                if roots.contains(&link) {
                    continue;
                }
                let target = resolve_link(&parent, &link, &fs::read_link(&link)?)?;
                pending.push(target);
                roots.push(link);
            }
        }
        if fs::canonicalize(path)? != roots[0] {
            return Err(invalid("mount changed during resolution"));
        }
        Ok(Self { roots })
    }

    /// The directory clients should open for reading.
    #[must_use]
    pub fn canonical(&self) -> &Path {
        &self.roots[0]
    }

    /// The canonical input followed by the distinct link locations.
    #[must_use]
    pub fn overlap_roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The protected root containing, equal to or inside an absolute,
    /// resolved candidate. Use [`fresh_dir_path`] for unresolved user input.
    #[must_use]
    pub fn overlap(&self, candidate: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .find(|root| root.starts_with(candidate) || candidate.starts_with(root))
            .map(PathBuf::as_path)
    }
}

// PathBuf::push normalizes a relative target's dots on a verbatim Windows
// parent. On Unix they must reach the filesystem unchanged.
fn resolve_link(parent: &Path, link: &Path, target: &Path) -> io::Result<PathBuf> {
    let path = parent.join(target);
    if fs::canonicalize(&path)? != fs::canonicalize(link)? {
        return Err(invalid("mount changed while resolving a symlink"));
    }
    Ok(path)
}

#[test]
fn relative_upward_target_resolves_from_a_canonical_parent() {
    // Includes verbatim paths on Windows without needing symlink privileges.
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let parent = base.join("launch");
    let inputs = base.join("inputs");
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&inputs).unwrap();
    let target = resolve_link(&parent, &inputs, Path::new("../inputs")).unwrap();
    assert_eq!(target.canonicalize().unwrap(), inputs);
    assert!(resolve_link(&parent, &parent, Path::new("../inputs")).is_err());
}

/// Validate a new, non-root directory directly below an existing parent.
/// Resolve parent aliases and return the physical path to use for creation.
/// An occupied leaf, even a dangling link, is never followed or reused.
///
/// This read-only preflight does not reserve the name. Use
/// [`crate::create_private_dir`] on the returned path in a controlled parent.
/// A competing creation then fails without overwriting anything.
pub fn fresh_dir_path(path: &Path, inputs: &[MountedDir]) -> io::Result<PathBuf> {
    let Some(leaf) = path.file_name() else {
        return Err(invalid("a new directory needs an explicit name"));
    };
    let raw = path.as_os_str().as_encoded_bytes();
    let last = raw
        .rsplit(|&b| b == b'/' || (cfg!(windows) && b == b'\\'))
        .find(|part| !part.is_empty());
    if last == Some(b".") {
        return Err(invalid("the output directory must end in a name"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)?;
    if !fs::metadata(&parent)?.is_dir() {
        return Err(invalid("output parent is not a directory"));
    }
    let output = parent.join(leaf);
    for input in inputs {
        if let Some(root) = input.overlap(&output) {
            return Err(invalid(format!(
                "{} overlaps input {}",
                output.display(),
                root.display()
            )));
        }
    }
    // A case-insensitive volume or a bind mount can give the same directory
    // two different canonical names. Check the physical ancestry as well.
    #[cfg(unix)]
    if !inputs.is_empty() {
        use std::os::unix::fs::MetadataExt;
        let identity = |dir: &Path| fs::metadata(dir).map(|m| (m.dev(), m.ino()));
        let roots = inputs
            .iter()
            .map(|input| identity(input.canonical()))
            .collect::<io::Result<Vec<_>>>()?;
        for dir in parent.ancestors() {
            if roots.contains(&identity(dir)?) {
                return Err(invalid(format!(
                    "{} overlaps a mounted input",
                    output.display()
                )));
            }
        }
    }
    match fs::symlink_metadata(&output) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", output.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(output),
        Err(error) => Err(error),
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
