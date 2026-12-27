use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, RawFd};
use std::path::Path;

#[derive(Debug)]
pub struct Handle {
    file: File,
    dev: u64,
    ino: u64,
}

impl Eq for Handle {}

impl PartialEq for Handle {
    fn eq(&self, other: &Handle) -> bool {
        (self.dev, self.ino) == (other.dev, other.ino)
    }
}

impl AsRawFd for crate::Handle {
    fn as_raw_fd(&self) -> RawFd {
        self.0.file.as_raw_fd()
    }
}

impl IntoRawFd for crate::Handle {
    fn into_raw_fd(self) -> RawFd {
        self.0.file.into_raw_fd()
    }
}

impl Hash for Handle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.dev.hash(state);
        self.ino.hash(state);
    }
}

impl Handle {
    pub fn from_path<P: AsRef<Path>>(p: P) -> io::Result<Handle> {
        Handle::from_file(OpenOptions::new().read(true).open(p)?)
    }

    pub fn from_file(file: File) -> io::Result<Handle> {
        let md = file.metadata()?;
        Ok(Handle { file, dev: md.dev(), ino: md.ino() })
    }

    fn from_std(fd: BorrowedFd<'_>) -> io::Result<Handle> {
        // Own a duplicate before exposing a mutable File. Rust 1.65 and later
        // avoid standard fd slots 0..=2 and set CLOEXEC atomically on
        // exec-capable Unix targets.
        Handle::from_file(File::from(fd.try_clone_to_owned()?))
    }

    pub fn stdin() -> io::Result<Handle> {
        Handle::from_std(io::stdin().as_fd())
    }

    pub fn stdout() -> io::Result<Handle> {
        Handle::from_std(io::stdout().as_fd())
    }

    pub fn stderr() -> io::Result<Handle> {
        Handle::from_std(io::stderr().as_fd())
    }

    pub fn as_file(&self) -> &File {
        &self.file
    }

    pub fn as_file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn dev(&self) -> u64 {
        self.dev
    }

    pub fn ino(&self) -> u64 {
        self.ino
    }
}
