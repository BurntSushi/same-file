#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use same_file::Handle;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

fn std_handle(stream: usize) -> io::Result<Handle> {
    match stream {
        0 => Handle::stdin(),
        1 => Handle::stdout(),
        2 => Handle::stderr(),
        _ => unreachable!(),
    }
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> io::Result<Fixture> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        for _ in 0..100 {
            let path = std::env::temp_dir().join(format!(
                "same-file-owned-stdio-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    fs::write(path.join("input"), b"synthetic stdin\n")?;
                    fs::write(path.join("replacement"), b"replacement\n")?;
                    return Ok(Fixture(path));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "fixture collision"))
    }
    #[cfg(not(miri))]
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::os::unix::io::{AsRawFd, IntoRawFd, RawFd};

    pub type Raw = RawFd;
    extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        #[link_name = "close"]
        fn close_fd(fd: i32) -> i32;
    }
    // Test-only ABI constants, restricted to Linux and macOS by the crate cfg.
    const F_GETFD: i32 = 1;
    const FD_CLOEXEC: i32 = 1;

    pub fn standard(stream: usize) -> Raw {
        stream as Raw
    }
    pub fn raw(handle: &Handle) -> Raw {
        handle.as_raw_fd()
    }
    pub fn file_raw(file: &File) -> Raw {
        file.as_raw_fd()
    }
    pub fn into_raw(handle: Handle) -> Raw {
        handle.into_raw_fd()
    }
    pub fn owned_duplicate(raw: Raw, standard: Raw) -> bool {
        raw >= 3 && raw != standard
    }
    pub fn open(raw: Raw) -> bool {
        // SAFETY: F_GETFD accepts any integer and reports EBADF for a closed fd.
        unsafe { fcntl(raw, F_GETFD) != -1 }
    }
    pub fn noninheritable(raw: Raw) -> bool {
        // SAFETY: F_GETFD only queries flags; it does not acquire ownership.
        let flags = unsafe { fcntl(raw, F_GETFD) };
        flags >= 0 && flags & FD_CLOEXEC != 0
    }
    pub fn close_owned(raw: Raw) -> bool {
        // SAFETY: The caller only passes a just-transferred owned duplicate.
        unsafe { close_fd(raw) == 0 }
    }
    #[cfg(not(miri))]
    pub fn close_standard_for_child_fixture(stream: usize) -> bool {
        // SAFETY: Only called in a fresh, isolated child. No owning File wraps
        // this standard fd. This deliberately simulates foreign code closing
        // a process standard stream before the constructor is called.
        unsafe { close_fd(standard(stream)) == 0 }
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::io::{AsRawHandle, IntoRawHandle, RawHandle};

    pub type Raw = RawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetHandleInformation(handle: Raw, flags: *mut u32) -> i32;
        fn CloseHandle(handle: Raw) -> i32;
        #[cfg(not(miri))]
        fn SetStdHandle(which: u32, handle: Raw) -> i32;
    }
    pub fn standard(stream: usize) -> Raw {
        match stream {
            0 => io::stdin().as_raw_handle(),
            1 => io::stdout().as_raw_handle(),
            2 => io::stderr().as_raw_handle(),
            _ => unreachable!(),
        }
    }
    pub fn raw(handle: &Handle) -> Raw {
        handle.as_raw_handle()
    }
    pub fn file_raw(file: &File) -> Raw {
        file.as_raw_handle()
    }
    pub fn into_raw(handle: Handle) -> Raw {
        handle.into_raw_handle()
    }
    pub fn owned_duplicate(raw: Raw, standard: Raw) -> bool {
        !raw.is_null() && raw != standard
    }
    pub fn open(raw: Raw) -> bool {
        let mut flags = 0;
        // SAFETY: The output is writable; invalid handles are reported by API.
        unsafe { GetHandleInformation(raw, &mut flags) != 0 }
    }
    pub fn noninheritable(raw: Raw) -> bool {
        let mut flags = 0;
        // SAFETY: This only queries a live duplicate; output is writable.
        unsafe { GetHandleInformation(raw, &mut flags) != 0 && flags & 1 == 0 }
    }
    pub fn close_owned(raw: Raw) -> bool {
        // SAFETY: The caller only passes a just-transferred owned duplicate.
        unsafe { CloseHandle(raw) != 0 }
    }
    #[cfg(not(miri))]
    pub fn close_standard_for_child_fixture(stream: usize) -> bool {
        // SAFETY: Only a fresh isolated child's stdio resource is closed.
        unsafe { CloseHandle(standard(stream)) != 0 }
    }
    #[cfg(not(miri))]
    pub fn set_standard_for_child_fixture(stream: usize, raw: Raw) -> bool {
        let which = match stream {
            0 => -10i32,
            1 => -11i32,
            2 => -12i32,
            _ => unreachable!(),
        };
        // SAFETY: Only called in an isolated child. The original value is
        // restored before returning to the test harness.
        unsafe { SetStdHandle(which as u32, raw) != 0 }
    }
}

fn move_and_drop(stream: usize, dir: &Path) -> io::Result<bool> {
    let standard = os::standard(stream);
    let mut handle = std_handle(stream)?;
    let raw = os::raw(&handle);
    let duplicate = os::owned_duplicate(raw, standard);
    let noninheritable = os::noninheritable(raw);
    let moved = std::mem::replace(
        handle.as_file_mut(),
        File::open(dir.join("replacement"))?,
    );
    drop(moved);
    let duplicate_closed = !os::open(raw);
    drop(handle);
    let standard_survived = os::open(standard);

    let rebound_path = dir.join("rebound");
    let rebound = File::create(&rebound_path)?;
    let rebound_is_not_standard = os::file_raw(&rebound) != standard;
    const MARKER: &[u8] = b"SYNTHETIC_STDIO_OWNERSHIP_MARKER\n";
    match stream {
        1 => io::stdout().write_all(MARKER)?,
        2 => io::stderr().write_all(MARKER)?,
        _ => {}
    }
    drop(rebound);
    let rebound_empty = fs::read(rebound_path)?.is_empty();
    Ok(duplicate
        && noninheritable
        && duplicate_closed
        && standard_survived
        && rebound_is_not_standard
        && rebound_empty)
}

fn clone_and_drop(stream: usize) -> io::Result<bool> {
    let standard = os::standard(stream);
    let handle = std_handle(stream)?;
    let clone = handle.as_file().try_clone()?;
    let clone_raw = os::file_raw(&clone);
    drop(handle);
    let clone_survived = os::open(clone_raw);
    drop(clone);
    Ok(clone_survived && os::open(standard))
}

fn transfer_raw(stream: usize) -> io::Result<bool> {
    let standard = os::standard(stream);
    let raw = os::into_raw(std_handle(stream)?);
    if !os::owned_duplicate(raw, standard) {
        return Ok(false); // Never close a borrowed process-standard resource.
    }
    let noninheritable = os::noninheritable(raw);
    let closed = os::close_owned(raw);
    Ok(noninheritable && closed && !os::open(raw) && os::open(standard))
}

#[cfg(not(miri))]
fn run_child_case(case: &str, stream: usize, dir: &Path) -> io::Result<bool> {
    match case {
        "move" => move_and_drop(stream, dir),
        "clone" => clone_and_drop(stream),
        "raw" => transfer_raw(stream),
        "closed" => {
            if !os::close_standard_for_child_fixture(stream) {
                return Ok(false);
            }
            Ok(std_handle(stream).is_err())
        }
        #[cfg(unix)]
        "closed-other" => {
            let other = (stream + 1) % 3;
            if !os::close_standard_for_child_fixture(other) {
                return Ok(false);
            }
            let standard = os::standard(stream);
            let handle = std_handle(stream)?;
            let duplicate = os::owned_duplicate(os::raw(&handle), standard);
            let other_stayed_closed = !os::open(os::standard(other));
            drop(handle);
            Ok(duplicate && other_stayed_closed && os::open(standard))
        }
        #[cfg(windows)]
        "null" | "invalid" => {
            let original = os::standard(stream);
            let value = if case == "null" {
                std::ptr::null_mut()
            } else {
                -1isize as os::Raw
            };
            if !os::set_standard_for_child_fixture(stream, value) {
                return Ok(false);
            }
            let result = std_handle(stream);
            let correct = if case == "null" {
                result.as_ref().map(|h| os::raw(h).is_null()).unwrap_or(false)
            } else {
                result.is_err()
            };
            drop(result);
            let restored =
                os::set_standard_for_child_fixture(stream, original);
            Ok(correct && restored)
        }
        _ => unreachable!(),
    }
}

#[test]
#[cfg(not(miri))]
fn stdio_child() {
    let case = match std::env::var("SAME_FILE_STDIO_CASE") {
        Ok(value) => value,
        Err(_) => return,
    };
    let stream: usize =
        std::env::var("SAME_FILE_STDIO_STREAM").unwrap().parse().unwrap();
    let dir = PathBuf::from(std::env::var_os("SAME_FILE_STDIO_DIR").unwrap());
    // Open reporting storage before closing any standard descriptor.
    let mut record = File::create(dir.join("record")).unwrap();
    let result =
        std::panic::catch_unwind(|| run_child_case(&case, stream, &dir));
    let success = matches!(result, Ok(Ok(true)));
    writeln!(record, "case={case} stream={stream} result={result:?}").unwrap();
    drop(record);
    // A closed-stdio fixture must not return to libtest's stdio reporting.
    std::process::exit(if success { 0 } else { 1 });
}

#[cfg(not(miri))]
fn check_all_streams(case: &str) {
    use std::process::{Command, Stdio};
    let mut failures = Vec::new();
    for stream in 0..3 {
        let dir = Fixture::new().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "stdio_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SAME_FILE_STDIO_CASE", case)
            .env("SAME_FILE_STDIO_STREAM", stream.to_string())
            .env("SAME_FILE_STDIO_DIR", &dir.0)
            .stdin(Stdio::from(File::open(dir.join("input")).unwrap()))
            .stdout(Stdio::from(File::create(dir.join("stdout")).unwrap()))
            .stderr(Stdio::from(File::create(dir.join("stderr")).unwrap()));
        let output = command.output().unwrap();
        drop(command);
        if !output.status.success() {
            failures.push(format!(
                "stream={stream} status={} record={} stderr={}",
                output.status,
                fs::read_to_string(dir.join("record")).unwrap_or_default(),
                fs::read_to_string(dir.join("stderr")).unwrap_or_default(),
            ));
        }
    }
    assert!(failures.is_empty(), "{case}: {failures:#?}");
}

#[test]
#[cfg(not(miri))]
fn moving_and_dropping_stdio_files_preserves_standard_streams() {
    check_all_streams("move");
}
#[test]
#[cfg(not(miri))]
fn cloned_stdio_files_survive_handle_drop() {
    check_all_streams("clone");
}
#[test]
#[cfg(not(miri))]
fn stdio_raw_transfer_owns_a_noninheritable_duplicate() {
    check_all_streams("raw");
}
#[test]
#[cfg(not(miri))]
fn closed_standard_streams_report_errors() {
    check_all_streams("closed");
}
#[test]
#[cfg(all(unix, not(miri)))]
fn duplicates_do_not_fill_closed_standard_slots() {
    check_all_streams("closed-other");
}
#[test]
#[cfg(all(windows, not(miri)))]
fn detached_console_null_handles_remain_supported() {
    check_all_streams("null");
}
#[test]
#[cfg(all(windows, not(miri)))]
fn invalid_standard_handles_are_not_process_pseudo_handles() {
    check_all_streams("invalid");
}

#[test]
#[cfg(miri)]
#[cfg_attr(windows, ignore = "Windows Miri stdio is not file-backed")]
fn in_process_stdio_ownership_controls() {
    for stream in 0..3 {
        let dir = Fixture::new().unwrap();
        assert!(move_and_drop(stream, &dir.0).unwrap(), "stream {stream}");
        assert!(clone_and_drop(stream).unwrap(), "stream {stream}");
        assert!(transfer_raw(stream).unwrap(), "stream {stream}");
    }
}

#[test]
#[cfg(not(miri))]
fn owned_file_raw_transfer_still_transfers_ownership() {
    let dir = Fixture::new().unwrap();
    let handle =
        Handle::from_file(File::create(dir.join("owned")).unwrap()).unwrap();
    let raw = os::into_raw(handle);
    assert!(os::open(raw));
    assert!(os::close_owned(raw));
}
