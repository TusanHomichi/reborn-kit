//! Publish a complete file once, in a directory controlled by the caller.
//!
//! Use [`fresh_dir_path`] to separate an output directory from mounted
//! inputs. The caller must control the parent and prevent ancestor swaps.
//! These operations never create intermediate directories or replace a leaf.
//! A recording with several artifacts should publish its seal last.

#![forbid(unsafe_code)]

mod mounts;
pub mod paths;

pub use mounts::{MountedDir, fresh_dir_path};

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Reserved sibling names used while a capture is being written.
pub const STAGING_PREFIX: &str = ".kit-evidence-";

/// Case-insensitive even on case-sensitive hosts so a plan stays portable.
#[must_use]
pub fn is_staging_name(leaf: &OsStr) -> bool {
    leaf.as_encoded_bytes()
        .get(..STAGING_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(STAGING_PREFIX.as_bytes()))
}

/// Create one new directory inside a caller-controlled parent. Unix creation
/// grants no group or other access and restores mode 0700 before success.
/// Other systems inherit access control from the parent, which must be
/// private already. An occupied name fails without changing permissions.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)?;
        normalize_new_directory(path, &fs::symlink_metadata(path)?)
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
}

#[cfg(unix)]
fn private_mode(mode: u32) -> bool {
    mode & 0o7777 == 0o700
}

#[cfg(unix)]
fn same_directory(created: &fs::Metadata, other: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if !other.is_dir() || (other.dev(), other.ino()) != (created.dev(), created.ino()) {
        return Err(io::Error::other("capture directory was replaced"));
    }
    Ok(())
}

#[cfg(unix)]
fn normalize_new_directory(path: &Path, created: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !created.is_dir() {
        return Err(io::Error::other("expected the new capture directory"));
    }
    if private_mode(created.mode()) {
        return Ok(());
    }

    if created.mode() & 0o400 != 0 {
        // Pin a readable directory even if the mask removed write or search.
        let dir = File::open(path)?;
        same_directory(created, &dir.metadata()?)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    } else {
        restore_unreadable_directory(path, created)?;
    }

    let ready = fs::symlink_metadata(path)?;
    same_directory(created, &ready)?;
    if !private_mode(ready.mode()) {
        return Err(io::Error::other("capture directory is not private"));
    }
    Ok(())
}

// The mask can even prohibit opening the directory for reading. Linux lacks
// a portable no-follow chmodat, so address a pinned O_PATH handle via procfs.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn restore_unreadable_directory(path: &Path, created: &fs::Metadata) -> io::Result<()> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(open(path, flags, Mode::empty())?);
    same_directory(created, &dir.metadata()?)?;
    fs::set_permissions(
        format!("/proc/self/fd/{}", dir.as_raw_fd()),
        fs::Permissions::from_mode(0o700),
    )
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn restore_unreadable_directory(path: &Path, created: &fs::Metadata) -> io::Result<()> {
    use rustix::fs::{AtFlags, CWD, Mode, chmodat};

    // As with publication, the caller controls the parent and its entries.
    same_directory(created, &fs::symlink_metadata(path)?)?;
    chmodat(CWD, path, Mode::RWXU, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

/// Write all bytes to a private sibling, sync the file and publish it with
/// one no-replace hard link. A reader opening the final path can never see a
/// partial write. On Unix the new file's initial mode is at most 0600.
///
/// The filesystem must support hard links. A failed write or link leaves
/// any prior target intact. If removing the temporary link fails *after*
/// publication, the error explicitly reports that the target exists.
/// There is no guarantee of directory durability across a power loss.
pub fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_new_with(path, |file| file.write_all(bytes))
}

/// Publish a complete file at a new name using a caller-supplied writer,
/// without replacing anything. See [`publish_new`] for guarantees and limits.
pub fn publish_new_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    publish_with(path, write)
}

/// Sync a directory handle on platforms that support it; returns `Ok(())` on
/// platforms where directories cannot be opened for syncing.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// An exclusively created sibling temporary file (`<name>.<pid>-<seq>.tmp`)
/// that deletes itself on drop unless committed or disarmed with
/// [`Self::into_path`].
pub struct StagedFile {
    path: PathBuf,
    file: Option<File>,
}

impl StagedFile {
    /// Creates a fresh private (mode `0o600` on Unix) sibling temporary file
    /// beside `target` using `OpenOptions::create_new(true)`. Never reuses or
    /// clobbers an existing sibling temporary file, and refuses reserved
    /// [`STAGING_PREFIX`] targets.
    pub fn create(target: &Path) -> io::Result<Self> {
        let name = target.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "target path has no file name")
        })?;
        if is_staging_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reserved staging name",
            ));
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let pid = std::process::id();
        for _ in 0..64 {
            let mut temp_name = name.to_os_string();
            let seq = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            temp_name.push(format!(".{pid}-{seq}.tmp"));
            let candidate = target.with_file_name(temp_name);
            match options.open(&candidate) {
                Ok(file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
                            file.set_permissions(fs::Permissions::from_mode(0o600))?;
                        }
                    }
                    return Ok(Self {
                        path: candidate,
                        file: Some(file),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free temporary name",
        ))
    }

    /// Path of the staged temporary file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Mutable reference to the open temporary file handle.
    pub fn file_mut(&mut self) -> &mut File {
        self.file
            .as_mut()
            .expect("StagedFile handle is open until commit or into_path")
    }

    /// Syncs the staged file, closes it, and atomically renames it over
    /// `target`. Refuses reserved [`STAGING_PREFIX`] targets. Does not sync
    /// the parent directory; call [`sync_dir`] if directory durability is
    /// required.
    pub fn commit_replace(mut self, target: &Path) -> io::Result<()> {
        let leaf = target.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "target path has no file name")
        })?;
        if is_staging_name(leaf) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reserved staging name",
            ));
        }
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        fs::rename(&self.path, target)?;
        self.path.clear();
        Ok(())
    }

    /// Syncs and closes the staged file, disarming drop cleanup and returning
    /// its path so the caller owns renaming or removing it.
    pub fn into_path(mut self) -> io::Result<PathBuf> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        Ok(std::mem::take(&mut self.path))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        self.file.take();
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Stages `bytes` in a unique, synced sibling temporary file beside `target`
/// and returns its path. On failure the temporary file is removed. The caller
/// owns renaming or removing the returned path.
pub fn stage_file(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut staged = StagedFile::create(target)?;
    staged.file_mut().write_all(bytes)?;
    staged.into_path()
}

/// Stages `bytes` into a private (mode `0o600` on Unix), exclusively created
/// sibling temporary file `<prefix>.<pid>.<seq>` inside `dir`, syncs it to
/// disk, and returns its path. Refuses reserved [`STAGING_PREFIX`] names.
pub fn stage_named_bytes(dir: &Path, prefix: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    if prefix.is_empty()
        || prefix.contains(['/', '\\', '\0'])
        || is_staging_name(OsStr::new(prefix))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid staging prefix",
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("{prefix}.{pid}.{seq}"));
        match options.open(&candidate) {
            Ok(mut file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                }
                let res = file.write_all(bytes).and_then(|()| file.sync_all());
                drop(file);
                if let Err(err) = res {
                    let _ = fs::remove_file(&candidate);
                    return Err(err);
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary name",
    ))
}

/// Checks that `path`, if it exists, is a plain regular file (refusing
/// symlinks, directories, FIFOs, sockets, and devices). Returns `Ok(true)` if
/// it exists as a regular file, `Ok(false)` if it does not exist.
pub fn check_regular_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is a symlink",
        )),
        Ok(meta) if meta.is_dir() => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "path is a directory",
        )),
        Ok(meta) if !meta.file_type().is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        )),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Why opening a plain regular file failed via [`open_regular_nonblocking`] or
/// [`open_regular_under_root`].
#[derive(Debug)]
pub enum RegularOpenError {
    /// The file (or a parent component) does not exist.
    NotFound,
    /// A symlink was encountered where symlinks are forbidden.
    Symlink,
    /// The entry exists but is not a plain regular file (e.g. FIFO, socket,
    /// device node, or directory).
    NotRegularFile,
    /// Any other operating-system I/O error.
    Io(io::Error),
}

impl std::fmt::Display for RegularOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("file not found"),
            Self::Symlink => f.write_str("symlink is not allowed"),
            Self::NotRegularFile => f.write_str("path is not a regular file"),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RegularOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// Opens an existing plain regular file for reading without blocking on FIFOs
/// or other special files. Follows symlinks to a regular target (suitable for
/// top-level caller-selected files such as archive containers in `mods/`).
pub fn open_regular_nonblocking(path: &Path) -> Result<File, RegularOpenError> {
    #[cfg(unix)]
    {
        use rustix::fs::{FileType, Mode, OFlags, open, stat};
        use rustix::io::Errno;

        // Pre-validate with `stat` before calling `open` so known special files
        // (such as device nodes with open-time side effects, FIFOs, or sockets)
        // are rejected without ever opening them; re-check the opened fd below
        // to close replacement races.
        let pre = stat(path).map_err(|err| match err {
            Errno::NOENT => RegularOpenError::NotFound,
            other => RegularOpenError::Io(io::Error::from(other)),
        })?;
        if FileType::from_raw_mode(pre.st_mode) != FileType::RegularFile {
            return Err(RegularOpenError::NotRegularFile);
        }

        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = open(path, flags, Mode::empty()).map_err(|err| match err {
            Errno::NOENT => RegularOpenError::NotFound,
            Errno::ISDIR => RegularOpenError::NotRegularFile,
            Errno::NXIO | Errno::OPNOTSUPP => {
                if let Ok(st) = stat(path)
                    && FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
                {
                    RegularOpenError::NotRegularFile
                } else {
                    RegularOpenError::Io(io::Error::from(err))
                }
            }
            other => RegularOpenError::Io(io::Error::from(other)),
        })?;
        let file = File::from(fd);
        let meta = file.metadata().map_err(RegularOpenError::Io)?;
        if !meta.file_type().is_file() {
            return Err(RegularOpenError::NotRegularFile);
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let meta = fs::metadata(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                RegularOpenError::NotFound
            } else {
                RegularOpenError::Io(e)
            }
        })?;
        if !meta.file_type().is_file() {
            return Err(RegularOpenError::NotRegularFile);
        }
        let file = File::open(path).map_err(RegularOpenError::Io)?;
        let opened = file.metadata().map_err(RegularOpenError::Io)?;
        if !opened.file_type().is_file() {
            return Err(RegularOpenError::NotRegularFile);
        }
        Ok(file)
    }
}

/// Opens a plain regular file located at relative `segments` beneath `root`,
/// rejecting symlinks on any relative segment (intermediate directory or leaf)
/// and rejecting non-regular special files (FIFOs, sockets, device nodes,
/// directories) without blocking.
///
/// On Unix, traversal uses descriptor-relative `openat(..., O_NOFOLLOW)` from
/// an open handle on `root`, eliminating intermediate ancestor-swap races
/// beneath `root`. On non-Unix platforms, components are checked sequentially
/// with `symlink_metadata` (which assumes trusted ancestors during the call).
pub fn open_regular_under_root(root: &Path, segments: &[&str]) -> Result<File, RegularOpenError> {
    if segments.is_empty() || !segments.iter().all(|seg| paths::is_single_name(seg)) {
        return Err(RegularOpenError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid relative path segment",
        )));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags, open, openat, statat};
        use rustix::io::Errno;

        let mut dir_fd = open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| match err {
            Errno::NOENT => RegularOpenError::NotFound,
            Errno::NOTDIR => RegularOpenError::NotRegularFile,
            other => RegularOpenError::Io(io::Error::from(other)),
        })?;

        let (parents, leaf_slice) = segments.split_at(segments.len() - 1);
        let leaf = leaf_slice[0];

        for &seg in parents {
            let next = openat(
                &dir_fd,
                seg,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            );
            match next {
                Ok(fd) => dir_fd = fd,
                Err(Errno::NOENT) => return Err(RegularOpenError::NotFound),
                Err(Errno::LOOP) => return Err(RegularOpenError::Symlink),
                Err(Errno::NOTDIR) => {
                    if let Ok(st) = statat(&dir_fd, seg, AtFlags::SYMLINK_NOFOLLOW)
                        && FileType::from_raw_mode(st.st_mode) == FileType::Symlink
                    {
                        return Err(RegularOpenError::Symlink);
                    }
                    return Err(RegularOpenError::NotRegularFile);
                }
                Err(other) => return Err(RegularOpenError::Io(io::Error::from(other))),
            }
        }

        // Pre-validate the leaf with `statat(..., SYMLINK_NOFOLLOW)` before
        // calling `openat` so known symlinks and special files (including
        // device nodes with open-time side effects) are never opened; re-check
        // the opened descriptor below against replacement races.
        let pre = statat(&dir_fd, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|err| match err {
            Errno::NOENT => RegularOpenError::NotFound,
            other => RegularOpenError::Io(io::Error::from(other)),
        })?;
        match FileType::from_raw_mode(pre.st_mode) {
            FileType::RegularFile => {}
            FileType::Symlink => return Err(RegularOpenError::Symlink),
            _ => return Err(RegularOpenError::NotRegularFile),
        }

        let fd = openat(
            &dir_fd,
            leaf,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| match err {
            Errno::NOENT => RegularOpenError::NotFound,
            Errno::LOOP => RegularOpenError::Symlink,
            Errno::ISDIR => RegularOpenError::NotRegularFile,
            Errno::NXIO | Errno::OPNOTSUPP => {
                if let Ok(st) = statat(&dir_fd, leaf, AtFlags::SYMLINK_NOFOLLOW) {
                    match FileType::from_raw_mode(st.st_mode) {
                        FileType::Symlink => RegularOpenError::Symlink,
                        FileType::RegularFile => RegularOpenError::Io(io::Error::from(err)),
                        _ => RegularOpenError::NotRegularFile,
                    }
                } else {
                    RegularOpenError::Io(io::Error::from(err))
                }
            }
            other => RegularOpenError::Io(io::Error::from(other)),
        })?;
        let file = File::from(fd);
        let meta = file.metadata().map_err(RegularOpenError::Io)?;
        if !meta.file_type().is_file() {
            return Err(RegularOpenError::NotRegularFile);
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let mut full = root.to_path_buf();
        for (idx, seg) in segments.iter().enumerate() {
            full.push(seg);
            let meta = fs::symlink_metadata(&full).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    RegularOpenError::NotFound
                } else {
                    RegularOpenError::Io(e)
                }
            })?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(RegularOpenError::Symlink);
            }
            if idx + 1 == segments.len() {
                if !ft.is_file() {
                    return Err(RegularOpenError::NotRegularFile);
                }
            } else if !ft.is_dir() {
                return Err(RegularOpenError::NotRegularFile);
            }
        }
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_OPEN_REPARSE_POINT prevents following a leaf symlink
            // swapped in after `symlink_metadata`.
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&full)
                .map_err(RegularOpenError::Io)?
        };
        #[cfg(not(windows))]
        let file = File::open(&full).map_err(RegularOpenError::Io)?;
        let opened = file.metadata().map_err(RegularOpenError::Io)?.file_type();
        if opened.is_symlink() {
            return Err(RegularOpenError::Symlink);
        }
        if !opened.is_file() {
            return Err(RegularOpenError::NotRegularFile);
        }
        Ok(file)
    }
}

/// Opens an existing plain regular file for reading without following symlinks
/// and without blocking on FIFOs/special files.
pub fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = open(path, flags, Mode::empty()).map_err(io::Error::from)?;
        let file = File::from(fd);
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is not a regular file",
            ));
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        if !check_regular_or_missing(path)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "file does not exist",
            ));
        }
        File::open(path)
    }
}

/// Atomically replaces `target` with `bytes` inside an existing parent
/// directory: refuses reserved [`STAGING_PREFIX`] targets, symlinks,
/// directories, non-regular files (such as FIFOs or sockets), and read-only
/// targets; preserves existing permissions when `target` exists (mode `0o600`
/// on Unix for new files); writes and syncs a unique sibling temporary file,
/// renames it over `target`, and syncs the parent directory.
pub fn replace_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let leaf = target.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "target path has no file name")
    })?;
    if is_staging_name(leaf) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reserved staging name",
        ));
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let perms = match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target path is a symlink",
            ));
        }
        Ok(meta) if meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "target path is a directory",
            ));
        }
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target path is not a regular file",
            ));
        }
        Ok(meta) if meta.permissions().readonly() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "target file is read-only",
            ));
        }
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut staged = StagedFile::create(target)?;
    if let Some(perms) = perms {
        staged.file_mut().set_permissions(perms)?;
    }
    staged.file_mut().write_all(bytes)?;
    staged.commit_replace(target)?;
    sync_dir(parent)
}

fn publish_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let leaf = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected a file name"))?;
    if is_staging_name(leaf) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reserved staging name",
        ));
    }
    let parent = path.parent().expect("path has a file name");
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (staged, mut file) = Stage::create(parent, &NEXT)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    let result = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    result?;
    fs::hard_link(&staged.0, path)?;
    staged.unlink().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "published {} but could not remove the temporary link: {error}",
                path.display()
            ),
        )
    })
}

/// Only constructed after exclusive creation. Never remove a colliding
/// sibling, even if a different process died while publishing it.
struct Stage(PathBuf);

impl Stage {
    fn create(parent: &Path, next: &AtomicU64) -> io::Result<(Self, File)> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = next.fetch_add(1, Ordering::Relaxed);
            let name = parent.join(format!("{STAGING_PREFIX}{pid}-{seq}.tmp"));
            match options.open(&name) {
                Ok(file) => return Ok((Self(name), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no unused capture staging name",
        ))
    }

    fn unlink(mut self) -> io::Result<()> {
        fs::remove_file(std::mem::take(&mut self.0))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn special_bits_are_removed_even_in_a_sandbox_that_forbids_setgid() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        // Some build sandboxes deny chmod with either set-ID bit. Exercise
        // every mode decision there and the same correction on a real sticky
        // directory. Also exercise inherited setgid wherever it can be set.
        for bits in 1..=7 {
            assert!(!private_mode(0o700 | (bits << 9)));
        }
        let root = tempfile::tempdir().unwrap();
        let sticky = root.path().join("sticky");
        fs::DirBuilder::new().mode(0o1700).create(&sticky).unwrap();
        let created = fs::symlink_metadata(&sticky).unwrap();
        assert_eq!(created.mode() & 0o1000, 0o1000);
        normalize_new_directory(&sticky, &created).unwrap();
        assert_eq!(fs::metadata(&sticky).unwrap().mode() & 0o7777, 0o700);

        // Linux ignores setgid in mkdir's mode. Establish inheritance with
        // chmod and prove it on an ordinary sibling before testing the API.
        // On systems forbidding set-ID changes, exercise a real mode repair
        // through create_private_dir in the mask integration test.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().mode() & 0o7777;
            let before = mode(root.path());
            match fs::set_permissions(root.path(), fs::Permissions::from_mode(0o2700)) {
                Ok(()) => {
                    assert_eq!(mode(root.path()), 0o2700);
                    let sibling = root.path().join("control");
                    fs::DirBuilder::new().mode(0o700).create(&sibling).unwrap();
                    assert_eq!(mode(&sibling), 0o2700);
                    let child = root.path().join("capture");
                    create_private_dir(&child).unwrap();
                    assert_eq!(mode(&child), 0o700);
                    assert_eq!(mode(&sibling), 0o2700);
                    assert_eq!(mode(root.path()), 0o2700);
                }
                Err(error) => {
                    assert_eq!(
                        error.raw_os_error(),
                        Some(rustix::io::Errno::PERM.raw_os_error())
                    );
                    assert_eq!(mode(root.path()), before);
                    eprintln!("kernel denied the setgid fixture: {error}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_directory_cannot_receive_the_originals_permissions() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        for mode in [0o500, 0o300] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("capture");
            fs::DirBuilder::new().mode(mode).create(&dir).unwrap();
            let created = fs::symlink_metadata(&dir).unwrap();
            fs::rename(&dir, root.path().join("old")).unwrap();
            fs::DirBuilder::new().mode(0o500).create(&dir).unwrap();
            let before = fs::metadata(&dir).unwrap().mode();
            assert!(normalize_new_directory(&dir, &created).is_err());
            assert_eq!(fs::metadata(&dir).unwrap().mode(), before);
        }
    }

    #[test]
    fn a_staging_collision_is_skipped_and_never_owned() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir
            .path()
            .join(format!("{STAGING_PREFIX}{}-0.tmp", std::process::id()));
        fs::write(&other, b"still in use").unwrap();
        let (stage, file) = Stage::create(dir.path(), &AtomicU64::new(0)).unwrap();
        assert_ne!(stage.0, other);
        drop(file);
        drop(stage);
        assert_eq!(fs::read(other).unwrap(), b"still in use");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn incomplete_bytes_never_reach_the_output_name() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame");
        let err = publish_with(&target, |file| {
            file.write_all(b"prefix")?;
            assert!(!target.try_exists()?);
            Err(io::Error::other("injected write failure"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "injected write failure");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        publish_with(&target, |file| {
            file.write_all(b"complete")?;
            assert!(!target.try_exists()?);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"complete");
    }

    #[test]
    fn a_file_created_during_staging_wins_without_any_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame");
        let error = publish_with(&target, |file| {
            file.write_all(b"ours")?;
            fs::write(&target, b"peer")
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), b"peer");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
