//! The partial file and its single writer thread.
//!
//! All connections hand their data to one thread that owns one file handle and
//! writes at explicit offsets. The queue between them is bounded in bytes (and in
//! messages), so a slow disk slows the sockets down instead of filling memory.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::ranges::RangeSet;

/// Messages queued for the writer; each holds at most one coalesced buffer.
const QUEUE_SLOTS: usize = 64;
/// Bytes that may wait for the disk. A piece larger than this waits until the queue is empty and
/// then goes alone.
pub const QUEUE_BYTES: usize = 64 << 20;

/// Bytes written between two flushes of a flushing writer.
const FLUSH_EVERY: u64 = 128 << 20;

enum Cmd {
    Write {
        offset: u64,
        data: Bytes,
    },
    /// Flush to stable storage and report which bytes are safely on disk.
    Sync(oneshot::Sender<io::Result<RangeSet>>),
    Truncate(oneshot::Sender<io::Result<()>>),
    /// Close the file and stop the thread.
    Close(oneshot::Sender<()>),
}

#[derive(Debug, Default)]
pub struct DiskStats {
    /// Bytes waiting in the queue.
    pub queued: AtomicU64,
    pub written: AtomicU64,
    /// Nanoseconds spent inside write calls.
    pub write_nanos: AtomicU64,
}

#[derive(Clone)]
pub struct DiskWriter {
    tx: mpsc::Sender<Cmd>,
    pub stats: Arc<DiskStats>,
    /// One permit for each byte that may still be queued.
    room: Arc<Semaphore>,
    done: Arc<Mutex<RangeSet>>,
    /// Why the writer thread stopped, kept so that every later caller is told the
    /// real cause (a full disk, say) and not just that the writer is gone.
    error: Arc<Mutex<Option<(io::ErrorKind, String)>>>,
}

/// What a write of this many bytes holds of the room: a piece larger than the room holds all of it.
fn permits(len: u64) -> usize {
    (len as usize).min(QUEUE_BYTES)
}

fn write_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Makes every write of the writers started on this thread take this much longer (a slow stick).
    pub static SLOW_WRITE: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
    /// The writers started on this thread fail every write after this many ("disk full").
    pub static FAIL_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

impl DiskWriter {
    /// Starts the writer thread. `done` is the set of bytes already on disk (from a journal).
    pub fn start(file: File, done: RangeSet) -> Self {
        Self::start_with(file, done, false)
    }

    /// As [`start`](Self::start), and a second thread flushes the file to the disk as bytes are
    /// written (every [`FLUSH_EVERY`] bytes), so that the flush at the end has little left to do.
    /// What counts as durable is still only what a `sync` says.
    pub fn start_flushing(file: File, done: RangeSet) -> Self {
        Self::start_with(file, done, true)
    }

    fn start_with(file: File, done: RangeSet, flushing: bool) -> Self {
        // The flusher holds its own handle; it ends when the writer thread drops its end of the channel.
        let flusher = if flushing {
            file.try_clone().ok().map(|f| {
                let (ftx, frx) = std::sync::mpsc::sync_channel::<()>(1);
                std::thread::Builder::new()
                    .name("confluo-flush".into())
                    .spawn(move || {
                        while frx.recv().is_ok() {
                            let _ = f.sync_data();
                        }
                    })
                    .ok()
                    .map(|_| ftx)
            })
        } else {
            None
        }
        .flatten();
        let (tx, mut rx) = mpsc::channel::<Cmd>(QUEUE_SLOTS);
        let stats = Arc::new(DiskStats::default());
        let done = Arc::new(Mutex::new(done));
        let error = Arc::new(Mutex::new(None));
        let room = Arc::new(Semaphore::new(QUEUE_BYTES));
        let (t_stats, t_done, t_error, t_room) = (stats.clone(), done.clone(), error.clone(), room.clone());
        #[cfg(test)]
        let slow = SLOW_WRITE.with(std::cell::Cell::get);
        #[cfg(test)]
        let mut fail_after = FAIL_AFTER.with(std::cell::Cell::get);
        std::thread::Builder::new()
            .name("confluo-disk".into())
            .spawn(move || {
                // Whoever waits for room when the thread ends must be told, not left waiting.
                struct CloseRoom(Arc<Semaphore>);
                impl Drop for CloseRoom {
                    fn drop(&mut self) {
                        self.0.close();
                    }
                }
                let _close = CloseRoom(t_room.clone());
                let mut since_flush = 0u64;
                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        Cmd::Write { offset, data } => {
                            let len = data.len() as u64;
                            let t = std::time::Instant::now();
                            #[cfg(test)]
                            std::thread::sleep(slow);
                            #[cfg(test)]
                            let res = match &mut fail_after {
                                Some(0) => Err(io::Error::from(io::ErrorKind::StorageFull)),
                                Some(n) => {
                                    *n -= 1;
                                    write_at(&file, &data, offset)
                                }
                                None => write_at(&file, &data, offset),
                            };
                            #[cfg(not(test))]
                            let res = write_at(&file, &data, offset);
                            t_stats.write_nanos.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            t_stats.queued.fetch_sub(len, Ordering::Relaxed);
                            t_room.add_permits(permits(len));
                            match res {
                                Ok(()) => {
                                    t_done.lock().unwrap().insert(offset, offset + len);
                                    t_stats.written.fetch_add(len, Ordering::Relaxed);
                                    since_flush += len;
                                    if since_flush >= FLUSH_EVERY {
                                        since_flush = 0;
                                        // A flush already under way is enough: this one is skipped.
                                        if let Some(f) = &flusher {
                                            let _ = f.try_send(());
                                        }
                                    }
                                }
                                Err(e) => {
                                    *t_error.lock().unwrap() = Some((e.kind(), e.to_string()));
                                    // Closing the queue makes every sender fail fast.
                                    return;
                                }
                            }
                        }
                        Cmd::Sync(reply) => {
                            // Everything queued before this command is written (single thread),
                            // so the snapshot taken here is exactly what the sync makes durable.
                            let snapshot = t_done.lock().unwrap().clone();
                            let _ = reply.send(file.sync_data().map(|()| snapshot));
                        }
                        Cmd::Truncate(reply) => {
                            t_done.lock().unwrap().remove(0, u64::MAX);
                            let _ = reply.send(file.set_len(0));
                        }
                        Cmd::Close(reply) => {
                            drop(file);
                            let _ = reply.send(());
                            return;
                        }
                    }
                }
            })
            .expect("spawn disk thread");
        Self { tx, stats, room, done, error }
    }

    fn failure(&self) -> io::Error {
        match &*self.error.lock().unwrap() {
            Some((kind, message)) => io::Error::new(*kind, message.clone()),
            None => io::Error::new(io::ErrorKind::BrokenPipe, "disk writer stopped"),
        }
    }

    /// Queues a write. Waits when the disk is behind.
    pub async fn write(&self, offset: u64, data: Bytes) -> io::Result<()> {
        let len = data.len() as u64;
        // Room in bytes first: the permits are given back by the writer thread once the bytes are on disk.
        let permit = self.room.acquire_many(permits(len) as u32).await.map_err(|_| self.failure())?;
        permit.forget();
        self.stats.queued.fetch_add(len, Ordering::Relaxed);
        self.tx.send(Cmd::Write { offset, data }).await.map_err(|_| self.failure())
    }

    /// Flushes to stable storage. Returns the bytes that are now durable.
    pub async fn sync(&self) -> io::Result<RangeSet> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Cmd::Sync(tx)).await.map_err(|_| self.failure())?;
        rx.await.map_err(|_| self.failure())?
    }

    /// Empties the file and forgets all progress (used when a server cannot resume).
    pub async fn truncate(&self) -> io::Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Cmd::Truncate(tx)).await.map_err(|_| self.failure())?;
        rx.await.map_err(|_| self.failure())?
    }

    /// Closes the file. Later writes fail. Returns once the handle is released.
    pub async fn close(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Cmd::Close(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Bytes written so far (not necessarily flushed).
    pub fn done(&self) -> RangeSet {
        self.done.lock().unwrap().clone()
    }

    pub fn done_bytes(&self) -> u64 {
        self.done.lock().unwrap().total()
    }

    /// Marks bytes as not present any more (they failed verification).
    pub fn forget(&self, start: u64, end: u64) {
        self.done.lock().unwrap().remove(start, end);
    }

    /// How full the queue is, 0.0..=1.0 (by messages or by bytes, whichever is fuller).
    pub fn pressure(&self) -> f64 {
        let slots = 1.0 - self.tx.capacity() as f64 / QUEUE_SLOTS as f64;
        let bytes = 1.0 - self.room.available_permits() as f64 / QUEUE_BYTES as f64;
        slots.max(bytes)
    }
}

/// Whether another program is in the way for now. Windows says "access denied" when the
/// file to be replaced is held open, and "sharing violation" (32) or "lock violation"
/// (33) when the file to be moved is.
fn held_by_another(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
}

/// How long a finished download waits for a program that still holds it open: a virus
/// scanner may need seconds for a large file that was just written.
const FINISH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Moves `from` over `to`, trying again for a moment when the move is refused.
///
/// On Windows a file cannot be replaced or renamed while another program holds it
/// open without allowing that: a virus scanner looking at a file that was just
/// written, an indexer, a backup tool, a script reading the list. Such holds last
/// milliseconds, so the move is repeated for up to about two seconds before the
/// error is passed on.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut wait = std::time::Duration::from_millis(2);
    let mut waited = std::time::Duration::ZERO;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if held_by_another(&e) && waited < std::time::Duration::from_secs(2) => {
                std::thread::sleep(wait);
                waited += wait;
                wait = (wait * 2).min(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Moves `from` to `to` only if nothing is at `to`, in one step the file system makes
/// atomic: a file that appears there a moment before is never overwritten.
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (a, b) = (wide(from), wide(to));
        // SAFETY: both buffers are NUL-terminated and live for the call; flag 0 means
        // "do not replace an existing file".
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        // A hard link fails when the name exists; the old name is dropped once it holds.
        match std::fs::hard_link(from, to) {
            Ok(()) => std::fs::remove_file(from),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            // A file system without hard links: the best that can be done is to look first.
            Err(_) if !to.exists() => std::fs::rename(from, to),
            Err(_) => Err(io::ErrorKind::AlreadyExists.into()),
        }
    }
}

/// Moves the finished part file into `dir` as `name`, or as `name (1)`, `name (2)`, ...
/// when the name is taken, also when it was taken a moment ago by someone else. Never
/// replaces a file. Returns where the file went. May wait, so not for an async task.
pub fn place_new(from: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let mut wait = std::time::Duration::from_millis(2);
    let mut waited = std::time::Duration::ZERO;
    let mut taken = 0u32;
    loop {
        let candidate = dir.join(crate::name::unique(dir, name, Path::exists));
        match move_no_replace(from, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && taken < 1000 => taken += 1,
            // Held open by a scanner, as in `replace_file`.
            Err(e) if held_by_another(&e) && waited < FINISH_PATIENCE => {
                std::thread::sleep(wait);
                waited += wait;
                wait = (wait * 2).min(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Reads `len` bytes of `path` from `offset`.
pub fn read_at(path: &Path, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut buf = vec![0u8; len as usize];
    let mut got = 0;
    while got < buf.len() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(&file, &mut buf[got..], offset + got as u64)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(&file, &mut buf[got..], offset + got as u64)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        got += n;
    }
    Ok(buf)
}

/// Marks a finished download as coming from the internet (the "Mark of the Web"),
/// so that Windows checks it on opening exactly as it checks a browser download.
/// File systems without alternate streams (FAT, exFAT) cannot hold the mark;
/// that is not an error. Credentials and the query of the link are never written.
pub fn mark_from_internet(path: &Path, from: &url::Url) {
    #[cfg(windows)]
    {
        let mut host = from.clone();
        let _ = host.set_username("");
        let _ = host.set_password(None);
        // Signed links carry their secret in the query; the address is enough here.
        host.set_query(None);
        host.set_fragment(None);
        let mark = format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={host}\r\n");
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, mark);
    }
    #[cfg(not(windows))]
    let _ = (path, from);
}

/// The same mark for a file that came from another PC, whose address is not written down.
pub fn mark_from_other_pc(path: &Path) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Whether the file carries the mark "from the Internet". Where there is no such mark, always true.
pub fn has_mark(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::metadata(stream).is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// Opens (or creates) the partial file and reserves space for it without zero-filling.
/// A `fresh` file must not exist yet: one that does belongs to another download.
pub fn open_part(path: &Path, size: Option<u64>, fresh: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if fresh {
        options.create_new(true);
    } else {
        options.create(true);
    }
    let file = options.open(path)?;
    if let Some(size) = size
        && file.metadata()?.len() != size
    {
        reserve(&file, size)?;
    }
    Ok(file)
}

#[cfg(windows)]
fn reserve(file: &File, size: u64) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    // Without the sparse flag NTFS zero-fills everything below an out-of-order
    // write, which stalls the download for seconds on large files. File systems
    // that cannot do sparse files (exFAT, FAT32) refuse the call; that is fine.
    let mut returned = 0u32;
    // SAFETY: valid handle, no input or output buffers.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        );
    }
    file.set_len(size)
}

#[cfg(unix)]
fn reserve(file: &File, size: u64) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        // Real block allocation: no fragmentation and no late "disk full".
        // SAFETY: valid file descriptor.
        let rc = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, size as libc::off_t) };
        if rc == 0 {
            return Ok(());
        }
    }
    file.set_len(size)
}

/// Whether a failed attempt to make the file this long means the file system cannot
/// hold a file that size (FAT32 below 4 GiB), as opposed to a full or broken disk.
pub fn too_large_for_drive(e: &io::Error, size: u64) -> bool {
    // FAT32 on Windows answers ERROR_INVALID_PARAMETER (87), which has other causes too,
    // so it counts only for a size FAT32 cannot hold.
    e.kind() == io::ErrorKind::FileTooLarge
        || (cfg!(windows)
            && (e.raw_os_error() == Some(223)
                || (e.raw_os_error() == Some(87) && size >= u64::from(u32::MAX))))
}

/// Free bytes on the volume holding `path`, when the OS can tell.
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // SAFETY: `wide` is NUL-terminated and `free` is a valid out pointer.
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &raw mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is NUL-terminated and `s` is a valid out pointer.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            (libc::statvfs(c.as_ptr(), &raw mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working_set_mib() -> f64 {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", std::process::id()), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let kib: String =
            text.trim().rsplit("\",\"").next().unwrap_or("").chars().filter(char::is_ascii_digit).collect();
        kib.parse::<f64>().unwrap_or(0.0) / 1024.0
    }

    /// A slow disk and 16 MiB pieces: what waits for the disk is counted in bytes, not in slots.
    #[tokio::test]
    async fn a_slow_disk_holds_at_most_64_mib_of_big_pieces() {
        let dir = tempfile::tempdir().unwrap();
        let file = open_part(&dir.path().join("a.part"), Some(32 << 20), true).unwrap();
        SLOW_WRITE.with(|s| s.set(std::time::Duration::from_millis(25)));
        let w = DiskWriter::start(file, RangeSet::new());
        SLOW_WRITE.with(|s| s.set(std::time::Duration::ZERO));
        let before = working_set_mib();
        // The memory is read by another thread: asking the system takes long enough to let the disk catch up.
        let (stop, peak_ws) =
            (Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let sampler = {
            let (stop, peak) = (stop.clone(), peak_ws.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    peak.fetch_max(working_set_mib() as u64, Ordering::Relaxed);
                }
            })
        };
        let mut peak_queued = 0u64;
        for i in 0..80u64 {
            w.write((i % 2) << 24, Bytes::from(vec![7u8; 16 << 20])).await.unwrap();
            peak_queued = peak_queued.max(w.stats.queued.load(Ordering::Relaxed));
        }
        stop.store(true, Ordering::Relaxed);
        sampler.join().unwrap();
        let peak_ws = peak_ws.load(Ordering::Relaxed) as f64;
        w.sync().await.unwrap();
        println!(
            "slow disk, 80 pieces of 16 MiB: {before:.0} MiB before, {peak_ws:.0} MiB at most, {} MiB queued at most",
            peak_queued >> 20
        );
        assert!(peak_queued <= QUEUE_BYTES as u64, "{} MiB queued", peak_queued >> 20);
        assert!(peak_ws - before < 200.0, "{:.0} MiB more", peak_ws - before);
    }

    #[tokio::test]
    async fn a_piece_larger_than_the_queue_goes_through_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = open_part(&dir.path().join("a.part"), Some(100 << 20), true).unwrap();
        let w = DiskWriter::start(file, RangeSet::new());
        w.write(0, Bytes::from(vec![1u8; 10 << 20])).await.unwrap();
        w.write(0, Bytes::from(vec![2u8; 100 << 20])).await.unwrap();
        w.write(0, Bytes::from(vec![3u8; 1 << 20])).await.unwrap();
        assert_eq!(w.sync().await.unwrap().total(), 100 << 20);
    }

    #[tokio::test]
    async fn out_of_order_writes_land_and_sync_reports_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.part");
        let file = open_part(&path, Some(1 << 20), true).unwrap();
        let w = DiskWriter::start(file, RangeSet::new());
        w.write(1000, Bytes::from_static(b"world")).await.unwrap();
        w.write(0, Bytes::from_static(b"hello")).await.unwrap();
        let durable = w.sync().await.unwrap();
        assert_eq!(durable.spans(), &[(0, 5), (1000, 1005)]);
        let data = std::fs::read(&path).unwrap();
        assert_eq!(data.len(), 1 << 20);
        assert_eq!(&data[0..5], b"hello");
        assert_eq!(&data[1000..1005], b"world");
        assert!(free_space(dir.path()).unwrap() > 0);
    }

    #[tokio::test]
    async fn every_caller_hears_the_real_cause_of_a_disk_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.part");
        std::fs::write(&path, b"x").unwrap();
        // Opened for reading only: the first write fails, as on a full or vanished disk.
        let w = DiskWriter::start(File::open(&path).unwrap(), RangeSet::new());
        let _ = w.write(0, Bytes::from_static(b"hello")).await;
        for _ in 0..3 {
            let e = w.sync().await.unwrap_err();
            assert_ne!(e.kind(), io::ErrorKind::BrokenPipe, "the cause was lost: {e}");
        }
    }

    #[test]
    fn a_name_taken_a_moment_ago_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.part"), dir.path().join("b.part"));
        std::fs::write(&a, b"first").unwrap();
        std::fs::write(&b, b"second").unwrap();
        std::fs::write(dir.path().join("f.bin"), b"someone else's").unwrap();
        let one = place_new(&a, dir.path(), "f.bin").unwrap();
        let two = place_new(&b, dir.path(), "f.bin").unwrap();
        assert_eq!(std::fs::read(dir.path().join("f.bin")).unwrap(), b"someone else's");
        assert_eq!(std::fs::read(one).unwrap(), b"first");
        assert_eq!(std::fs::read(two).unwrap(), b"second");
        assert!(!a.exists() && !b.exists());
    }

    #[test]
    fn many_downloads_finishing_together_each_get_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let d = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let part = d.join(format!("p{i}.part"));
                    std::fs::write(&part, format!("{i}")).unwrap();
                    place_new(&part, &d, "same.bin").unwrap()
                })
            })
            .collect();
        let mut got: Vec<String> =
            handles.into_iter().map(|h| std::fs::read_to_string(h.join().unwrap()).unwrap()).collect();
        got.sort();
        let mut want: Vec<String> = (0..16).map(|i| i.to_string()).collect();
        want.sort();
        assert_eq!(got, want, "a file was overwritten");
    }
}

#[cfg(all(test, windows))]
mod replace_tests {
    use super::replace_file;
    use std::os::windows::fs::OpenOptionsExt;

    /// Another program reads the destination without allowing it to be replaced
    /// (the way most programs open files). The move has to wait for it, not give up.
    #[test]
    fn a_reader_holding_the_file_delays_the_move_but_does_not_lose_it() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("list.tmp"), dir.path().join("list.json"));
        std::fs::write(&to, b"old").unwrap();
        std::fs::write(&from, b"new").unwrap();
        // Share mode 1: others may read, nobody may delete or replace.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&to).unwrap();
        assert!(
            std::fs::rename(&from, &to).is_err(),
            "the hold does not block a plain rename on this system"
        );
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(held);
        });
        replace_file(&from, &to).unwrap();
        release.join().unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
    }
}
