//! Descriptor-relative I/O: no filesystem operation follows a supplied symlink.
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub(super) fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "unsafe account directory")
}

fn name(value: &OsStr) -> io::Result<CString> {
    if value.as_bytes().contains(&b'/') || value == "." || value == ".." {
        return Err(refused());
    }
    CString::new(value.as_bytes()).map_err(|_| refused())
}

fn file_from_fd(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    }
    // SAFETY: successful openat returns an owned, newly allocated descriptor.
    else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub(super) struct Directory(File);

impl Directory {
    /// App data must already exist. Every component, including ancestors, is opened no-follow.
    pub fn open_absolute(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(refused());
        }
        let mut dir = Self(File::open("/")?);
        for component in path.components() {
            match component {
                Component::RootDir => (),
                Component::Normal(n) => dir = dir.open_dir(n)?,
                _ => return Err(refused()),
            }
        }
        dir.check_owner()?;
        Ok(dir)
    }

    pub fn open_dir(&self, child: &OsStr) -> io::Result<Self> {
        let n = name(child)?;
        // SAFETY: live directory descriptor and NUL-terminated single component.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        Ok(Self(file_from_fd(fd)?))
    }

    fn check_owner(&self) -> io::Result<()> {
        // SAFETY: geteuid has no preconditions.
        if self.0.metadata()?.uid() != unsafe { libc::geteuid() } {
            return Err(refused());
        }
        Ok(())
    }

    pub fn private_child(&self, child: &str) -> io::Result<Self> {
        let n = name(OsStr::new(child))?;
        // SAFETY: valid directory descriptor and name; mkdirat never follows the final component.
        let result = unsafe { libc::mkdirat(self.0.as_raw_fd(), n.as_ptr(), 0o700) };
        if result < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let dir = self.open_dir(OsStr::new(child))?;
        dir.check_owner()?;
        dir.0.set_permissions(Permissions::from_mode(0o700))?;
        Ok(dir)
    }

    fn open_file(&self, child: &OsStr) -> io::Result<File> {
        let n = name(child)?;
        // NONBLOCK avoids hanging on an attacker-planted FIFO before its type can be checked.
        // SAFETY: valid directory descriptor and single-component name.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        let file = file_from_fd(fd)?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(refused());
        }
        Ok(file)
    }

    pub fn read_bounded(&self, child: &str, max: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_file(OsStr::new(child))?
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
        }
        Ok(bytes)
    }

    fn create_new(&self, child: &str) -> io::Result<File> {
        let n = name(OsStr::new(child))?;
        // SAFETY: O_EXCL prevents opening existing files, including symlinks and hardlinks.
        file_from_fd(unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600,
            )
        })
    }

    pub fn bind_identity(&self, id: &str) -> io::Result<()> {
        const MARKER: &str = ".account-id";
        match self.create_new(MARKER) {
            Ok(mut file) => {
                file.write_all(id.as_bytes())?;
                file.sync_all()?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if self.read_bounded(MARKER, 128)? != id.as_bytes() {
                    return Err(refused());
                }
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    pub fn write_atomic(&self, child: &str, bytes: &[u8]) -> io::Result<()> {
        let temp = format!(".template-{}", uuid::Uuid::new_v4());
        let result = (|| {
            let mut file = self.create_new(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            let from = name(OsStr::new(&temp))?;
            let to = name(OsStr::new(child))?;
            // SAFETY: both names are relative to the same live directory; rename replaces a
            // final symlink instead of following it, and never writes through a hardlink.
            if unsafe {
                libc::renameat(
                    self.0.as_raw_fd(),
                    from.as_ptr(),
                    self.0.as_raw_fd(),
                    to.as_ptr(),
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.unlink(OsStr::new(&temp), false);
        }
        result
    }

    pub fn entries(&self) -> io::Result<Vec<OsString>> {
        // Reopen rather than dup: a dup shares the directory offset between scans.
        // SAFETY: literal C string and live descriptor.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fdopendir takes ownership on success.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: fdopendir failed, so fd is still ours.
            unsafe {
                libc::close(fd);
            }
            return Err(error);
        }
        struct Stream(*mut libc::DIR);
        impl Drop for Stream {
            fn drop(&mut self) {
                // SAFETY: this guard owns the one live stream.
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let stream = Stream(stream);
        let mut names = Vec::new();
        loop {
            // readdir_r's explicit error result avoids platform-specific errno access.
            let mut entry = std::mem::MaybeUninit::<libc::dirent>::uninit();
            let mut result = std::ptr::null_mut();
            // SAFETY: a live stream, one dirent buffer, and writable result pointer. On the
            // supported macOS platform d_name is fixed-size and holds NAME_MAX plus NUL.
            let error = unsafe { libc::readdir_r(stream.0, entry.as_mut_ptr(), &mut result) };
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
            if result.is_null() {
                break;
            }
            // SAFETY: successful readdir_r initialized entry and its NUL-terminated d_name.
            let entry = unsafe { entry.assume_init() };
            let bytes = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) }.to_bytes();
            if bytes != b"." && bytes != b".." {
                names.push(OsString::from_vec(bytes.to_vec()));
            }
        }
        Ok(names)
    }

    /// Preflight all descendants, including opaque history: refuse links and special files.
    pub fn validate_tree(&self, depth: usize) -> io::Result<()> {
        if depth > 64 {
            return Err(refused());
        }
        self.check_owner()?;
        self.0.set_permissions(Permissions::from_mode(0o700))?;
        for entry in self.entries()? {
            match self.open_dir(&entry) {
                Ok(dir) => dir.validate_tree(depth + 1)?,
                Err(_) => {
                    let file = self.open_file(&entry)?;
                    file.set_permissions(Permissions::from_mode(0o600))?;
                }
            }
        }
        Ok(())
    }

    fn unlink(&self, child: &OsStr, directory: bool) -> io::Result<()> {
        let n = name(child)?;
        // SAFETY: live fd and single-component name. unlinkat never follows a final symlink.
        if unsafe {
            libc::unlinkat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                if directory { libc::AT_REMOVEDIR } else { 0 },
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn remove(&self, child: &OsStr) -> io::Result<()> {
        match self.open_dir(child) {
            Ok(dir) => {
                dir.retain(&[])?;
                self.unlink(child, true)
            }
            // A link, a special file or a file: unlinkat removes the name and never follows it,
            // so there is nothing to open first — and a link left by a CLI must not make the
            // account impossible to remove.
            Err(_) => self.unlink(child, false),
        }
    }

    /// Removes the directory `child` and everything in it, refusing a link or a file in its place.
    pub fn remove_dir(&self, child: &str) -> io::Result<()> {
        let dir = self.open_dir(OsStr::new(child)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => e,
            _ => refused(),
        })?;
        dir.check_owner()?;
        dir.retain(&[])?;
        self.unlink(OsStr::new(child), true)
    }

    pub fn retain(&self, keep: &[&str]) -> io::Result<()> {
        for child in self.entries()? {
            if !keep.iter().any(|name| child == *name) {
                self.remove(&child)?;
            }
        }
        Ok(())
    }

    /// Transcript subtrees are data, not an exception for memory, hooks or settings files.
    pub fn retain_transcripts(&self, child: &str) -> io::Result<()> {
        match self.open_dir(OsStr::new(child)) {
            Ok(dir) => dir.prune_transcripts(0),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn prune_transcripts(&self, depth: usize) -> io::Result<()> {
        if depth > 64 {
            return Err(refused());
        }
        for child in self.entries()? {
            match self.open_dir(&child) {
                Ok(dir) => dir.prune_transcripts(depth + 1)?,
                Err(_) => {
                    self.open_file(&child)?;
                    if Path::new(&child).extension() != Some(OsStr::new("jsonl")) {
                        self.unlink(&child, false)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Resolve a deny entry even when its final components do not exist; aliases are resolved.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(refused());
    }
    match path.canonicalize() {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or_else(refused)?;
            Ok(resolved(parent)?.join(path.file_name().ok_or_else(refused)?))
        }
        Err(e) => Err(e),
    }
}

pub(super) fn check_denied(path: &Path, deny: &[PathBuf]) -> io::Result<()> {
    let path = resolved(path)?;
    for forbidden in deny {
        let forbidden = resolved(forbidden)?;
        if path.starts_with(&forbidden) {
            return Err(refused());
        }
        // Existing aliases on case-insensitive volumes can have different spellings.
        if let Ok(blocked) = forbidden.metadata() {
            for ancestor in path.ancestors() {
                if let Ok(meta) = ancestor.metadata() {
                    if meta.dev() == blocked.dev() && meta.ino() == blocked.ino() {
                        return Err(refused());
                    }
                }
            }
        }
    }
    Ok(())
}
