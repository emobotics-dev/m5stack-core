// SPDX-License-Identifier: MIT OR Apache-2.0
//! One owner per board, machine-wide: refused loudly, released always.
//!
//! Boundary: **an exclusive claim on a named board, and its release.** Reading
//! bytes fails that sentence ([`crate::serial`]).
//!
//! `conventions/testing.md` §8.1 asks for three things: acquire exclusively,
//! **refuse and report rather than reclaim** when someone else holds it, and
//! release on every exit path — *including a signal*. All three are the
//! kernel's here: the claim is an `flock(2)` on a lockfile, and the kernel
//! drops it when the descriptor closes, which happens however the process dies.
//! There is no liveness check, which is the entire point.
//!
//! Keyed to the **MAC, never the `ttyN` index**: enumeration indices renumber
//! on replug, so a lock keyed to one lets two runs claim the same board under
//! two names.
//!
//! # Why not a PID lockfile
//!
//! This module used to be one: create a file, write our pid, and treat a file
//! whose pid is gone as stale and takeable. That is correct in one container
//! and **actively dangerous across two**, which is how this bench is used.
//! `alive()` asked `/proc/<pid>`, which resolves in the *caller's* PID
//! namespace — so each container sees the other's genuinely-live holder as
//! absent, each declares the lock stale, each takes the board, and each prints
//! a reassuring "took over a stale lock". Two runs then proceed believing they
//! have exclusive access. That is strictly worse than no lock, because it
//! manufactures confidence rather than merely lacking reach.
//!
//! The takeover path existed to stop a `SIGTERM`ed run from wedging the rig
//! forever, since `Drop` does not run on a signal. `flock` removes the reason
//! for it: a killed holder's descriptor is closed by the kernel, so the lock is
//! already free and there is nothing stale to reason about.
//!
//! # Why not `flock` the tty itself
//!
//! Tempting, and it was the first design: `/dev` is the host's devtmpfs (the
//! tty inodes are identical from every container on this machine, measured),
//! so locking the board's own device node would be machine-scoped by
//! construction — no shared directory to agree on and nothing to go stale.
//!
//! It does not survive this harness. Two of its own paths destroy that
//! descriptor mid-run:
//!
//! - [`crate::flash`] **releases the port on purpose** — `espflash` opens it
//!   exclusively — so a lock living on that descriptor would be dropped for the
//!   ~40 s of the write. That is precisely the window the incident this module
//!   exists to prevent happened in.
//! - Those routes then **reopen** the port on the far side
//!   ([`crate::board::reset_and_reopen`]), so "the descriptor this run holds"
//!   is not one thing for the length of a run. A lock bound to it would have to
//!   be dropped and retaken, and the board belongs to nobody in between.
//!
//! A lock must outlive both, so it lives on a file of its own that nothing
//! re-enumerates and no subprocess wants.
//!
//! Measured on this bench 2026-08-25, because the repository asserts it both
//! ways: a `probe-rs` JTAG reset **with the port held** does *not* lose the
//! descriptor — a CoreS3's identity is captured straight through one. Whether
//! the endpoint also survives a reset with nobody holding it is untested and
//! does not matter here: either way the lock must not live on a descriptor the
//! run gives away.
//!
//! # Where the lockfile lives
//!
//! It protects a **board** and therefore has to be visible to everything that
//! can reach that board — which is not the same scope as a transcript. This is
//! why `--out` no longer decides: it is per-checkout, so two checkouts driving
//! one board each got their own `locks/` directory and never saw each other.
//! See [`resolve_dir`] for how the machine-wide directory is chosen and what is
//! said out loud when it cannot be one.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};

/// Where lockfiles go, and whether that path can be trusted to be shared.
#[derive(Debug, Clone)]
pub struct LockDir {
    pub path: PathBuf,
    /// Set when the directory is a fallback that is **not known** to be visible
    /// to every session reaching the bench. Printed, never swallowed: a lock in
    /// a private directory is the failure this module exists to prevent, and it
    /// looks exactly like a working one.
    pub caveat: Option<String>,
}

/// The machine-wide lock directory: `explicit`, else `$M5STACK_HIL_LOCK_DIR`,
/// else the first candidate below that exists.
///
/// Deliberately **not** a `hil.toml` key. That file describes a *rig* — which
/// boards, which ports, which reset — and one machine can host several rigs
/// whose runs must still exclude each other. A per-rig answer to a per-machine
/// question is how the scope bug this replaces was written in the first place.
///
/// The candidates, in order:
///
/// - `/worktrees` — in a clco container this is the host's `~/worktrees`
///   bind-mounted, and `conventions/worktrees.md` states it is shared with
///   other containers using the same root. Confirmed by looking: another
///   repository's container has its worktrees visible here.
/// - `$HOME/worktrees` — the same directory seen from the host side of that
///   mount, so a run outside a container agrees with the runs inside one.
/// - `/run/lock` — the FHS answer, correct on a plain machine and **private to
///   the container** when there is one, so it carries a caveat.
/// - `/tmp` — last resort, same caveat and for the same reason.
///
/// A fallback still returns a usable path rather than refusing to run: a lock
/// nobody else can see is worth having against a second run *here*, and the
/// caveat says plainly what it does not cover.
#[must_use]
pub fn resolve_dir(explicit: Option<PathBuf>) -> LockDir {
    // Both of these are somebody stating the answer, so neither is second-
    // guessed with a caveat.
    if let Some(path) = explicit {
        return LockDir { path, caveat: None };
    }
    if let Some(dir) = std::env::var_os("M5STACK_HIL_LOCK_DIR") {
        return LockDir { path: PathBuf::from(dir), caveat: None };
    }

    let shared = [
        PathBuf::from("/worktrees"),
        std::env::var_os("HOME").map_or_else(PathBuf::new, |h| PathBuf::from(h).join("worktrees")),
    ];
    for root in shared {
        if root.is_dir() {
            return LockDir { path: root.join(LOCK_SUBDIR), caveat: None };
        }
    }

    let fallback = if Path::new("/run/lock").is_dir() { PathBuf::from("/run/lock") } else { std::env::temp_dir() };
    let path = fallback.join(LOCK_SUBDIR);
    LockDir {
        caveat: Some(format!(
            "the board lock is in {}, which is not known to be shared by every session that can \
             reach this bench — inside a container it is usually private to it. If runs happen \
             from more than one container or machine, point --lock-dir (or \
             $M5STACK_HIL_LOCK_DIR) at a directory all of them see.",
            path.display()
        )),
        path,
    }
}

/// Named with the tool rather than `locks`, because the shared candidates are
/// directories other things own.
const LOCK_SUBDIR: &str = "m5stack-hil-locks";

/// An exclusive claim on one board, released by the kernel on any exit.
#[derive(Debug)]
pub struct BoardLock {
    path: PathBuf,
    /// Held open for the lock's whole lifetime, and that is the lock: `flock`
    /// belongs to the open file description, so closing this descriptor — by
    /// `Drop`, by `SIGKILL`, by the machine losing power — releases it.
    /// Never unlinked; see [`Drop`].
    #[allow(dead_code, reason = "the value IS the lock — held for its lifetime, not read")]
    file: File,
}

impl BoardLock {
    /// Claim `board_id` (a MAC — never a tty index) under `dir`.
    ///
    /// # Panics
    /// If `board_id` looks like a tty path or index rather than a stable
    /// identity. That is a programming error, not a runtime condition: a lock
    /// keyed to `ttyACM0` would let two runs claim one board under two names,
    /// which is the failure the lock exists to prevent.
    ///
    /// # Errors
    /// [`io::ErrorKind::AddrInUse`] if another run holds it, with a message
    /// carrying whatever the holder recorded about itself and how to free it.
    /// Any other error is a filesystem problem creating or opening the file.
    pub fn acquire(dir: &Path, board_id: &str) -> io::Result<Self> {
        assert!(
            !board_id.starts_with("/dev/") && !board_id.starts_with("tty"),
            "lock must be keyed to a stable board identity (MAC), not a tty index: {board_id}"
        );
        // Only widened when we are the one creating it: a shared bench may have
        // the directory already, owned by another user, and its permissions are
        // then that user's business. `1777` so a second user can add their own
        // lockfile without being able to remove ours.
        if !dir.exists() {
            fs::create_dir_all(dir)?;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o1777));
        }
        let path = dir.join(format!("{}.lock", board_id.replace(':', "-")));

        // `truncate(false)` is load-bearing, not a default spelled out: opening
        // truncates before `flock` can refuse, so truncating here would wipe the
        // live holder's note on the way to being told we cannot have the lock —
        // destroying the very thing the refusal is supposed to quote.
        let mut file =
            OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o666).open(&path)?;
        // `mode` above is masked by the umask, which is typically `022` — so
        // without this a second user on the bench cannot open our lockfile to
        // contend for it, and would fail with EACCES instead of being refused
        // with a name. Best-effort: it only succeeds for the file's owner.
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o666));

        // SAFETY: the descriptor is borrowed from `file`, which is alive across
        // the call and outlives it; `flock` takes no pointer and only acts on
        // the descriptor.
        #[allow(unsafe_code, reason = "std exposes no advisory file lock; see the manifest")]
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            // The one errno that means "someone else has it" rather than
            // "something is broken". EWOULDBLOCK and EAGAIN are the same value
            // on Linux; naming both would be one constant twice.
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, Self::refusal(board_id, &path)));
            }
            return Err(err);
        }

        // Only now, holding it, describe ourselves for whoever is refused next.
        // A challenger reads this *while* we hold the lock, so it can only ever
        // read the current holder's note — which is why this is the file we
        // locked and not a sidecar with a staleness problem of its own.
        file.set_len(0)?;
        file.write_all(Self::note(board_id).as_bytes())?;
        file.flush()?;

        Ok(Self { path, file })
    }

    /// What this run records about itself for a later challenger to read.
    ///
    /// The pid is the least useful line and is last: across containers it names
    /// nothing the reader can act on. The **working directory** is the useful
    /// one — the shared root that makes this lock possible also makes another
    /// checkout's path meaningful to whoever reads it.
    fn note(board_id: &str) -> String {
        let cwd = std::env::current_dir().map_or_else(|_| "unknown".into(), |p| p.display().to_string());
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        format!(
            "board {board_id}\ncwd   {cwd}\ncmd   {}\nsince {secs}  (date -d @{secs})\npid   {} (in the holder's own PID namespace)\n",
            std::env::args().collect::<Vec<_>>().join(" "),
            process::id(),
        )
    }

    /// The refusal a challenger gets: everything known about the holder, and
    /// no offer to remove it. §8.1 — surface the fact, let a human decide.
    fn refusal(board_id: &str, path: &Path) -> String {
        let note = fs::read_to_string(path).unwrap_or_default();
        let note = if note.trim().is_empty() {
            "  (the holder left no note — it had only just taken the lock)".to_string()
        } else {
            note.lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
        };
        format!(
            "board {board_id} is already held by another run.\n\
             NOT reclaiming it — it may be another run, a live capture, or your own work.\n\
             The holder recorded:\n{note}\n{}\n\
             The lock is released when that run exits, however it exits — there is no stale \
             lockfile to remove, and removing {} would break the lock rather than free it.",
            Self::local_holder(path),
            path.display()
        )
    }

    /// The holder's pid *as this container can see it*, from `/proc/locks`.
    ///
    /// The kernel translates that pid into the reader's PID namespace and
    /// reports `0` when the holder is not visible in it — which is the honest
    /// answer across containers, and far better than a number that names an
    /// unrelated local process. Diagnostic only: the authority on whether the
    /// lock is held is `flock` having refused.
    fn local_holder(path: &Path) -> String {
        let Some(pid) = Self::flock_pid(path) else {
            return "This container cannot see which process holds it (/proc/locks unreadable).".to_string();
        };
        if pid == 0 {
            return "The holder is not visible in this container's PID namespace, so it is \
                    another container's run — /proc/locks reports pid 0 for it."
                .to_string();
        }
        let cmd = Self::cmdline(pid).unwrap_or_else(|| "command line unavailable".into());
        format!("Locally that is pid {pid} ({cmd}); to free it deliberately:  kill {pid}")
    }

    /// Match `path`'s device and inode against `/proc/locks`.
    ///
    /// Format is `id: FLOCK ADVISORY WRITE <pid> <maj>:<min>:<ino> <start>
    /// <end>`, with the device in hex and the inode in decimal. Both halves
    /// are compared: an inode number alone repeats across filesystems.
    fn flock_pid(path: &Path) -> Option<u32> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        let (want_ino, dev) = (meta.ino(), meta.dev());
        // `major`/`minor` rather than comparing the raw dev_t: /proc/locks
        // prints the two halves, and their packing is not the kernel's dev_t.
        let (want_maj, want_min) = (libc::major(dev), libc::minor(dev));
        for line in fs::read_to_string("/proc/locks").ok()?.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            // Indices from the end: the leading `id:` column is padded and some
            // kernels add a `->` marker for blocked waiters, so counting from
            // the front is fragile where counting back is not.
            let [pid, place] = [f.len().checked_sub(4)?, f.len().checked_sub(3)?].map(|i| f[i]);
            let mut parts = place.split(':');
            let maj = u32::from_str_radix(parts.next()?, 16).ok()?;
            let min = u32::from_str_radix(parts.next()?, 16).ok()?;
            let ino: u64 = parts.next()?.parse().ok()?;
            if ino == want_ino && maj == want_maj && min == want_min {
                return pid.parse().ok();
            }
        }
        None
    }

    /// The holder's command line, so a local refusal names what to look at
    /// rather than leaving a bare number.
    fn cmdline(pid: u32) -> Option<String> {
        let raw = fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
        let joined = raw.split('\0').filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        if joined.is_empty() { None } else { Some(joined) }
    }

    /// Where the claim is recorded — for reporting it, not for reopening it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BoardLock {
    /// Closing the descriptor releases the lock, so this is deliberately empty
    /// of file removal.
    ///
    /// **Never unlink the lockfile.** `flock` is held on an *inode*, not a
    /// name: unlinking one that another process has open lets the next run
    /// create a fresh file at the same path and lock that instead, so two runs
    /// hold two locks on two inodes and both believe they own the board. The
    /// file staying behind costs one empty inode per board and is the price of
    /// the guarantee. This is also why nothing here needs to run on a signal —
    /// the kernel closes descriptors for us.
    fn drop(&mut self) {
        // The `File` field is dropped after this, which is the release.
    }
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    /// Held by whoever forks, and by whoever asserts a lock was released.
    ///
    /// `fork` duplicates the fd table and `flock` lives on the open file
    /// description, so until the child `exec`s a released lock still reads as
    /// held. `O_CLOEXEC` cannot close that window.
    static NO_FORK_WHILE_ASSERTING_RELEASE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Poisoning is irrelevant here: the guarded data is `()`.
    fn no_fork_guard() -> std::sync::MutexGuard<'static, ()> {
        NO_FORK_WHILE_ASSERTING_RELEASE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Unique by creation, not by name: a pid is namespace-local, so two
    /// containers sharing `/tmp` can both be pid N.
    fn tmp(name: &str) -> PathBuf {
        let base = std::env::temp_dir();
        for n in 0u32.. {
            let d = base.join(format!("hil-lock-test-{}-{}-{}", process::id(), name, n));
            match fs::create_dir(&d) {
                Ok(()) => return d,
                // Taken by another test in this process: try the next index.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("cannot create scratch dir {}: {e}", d.display()),
            }
        }
        unreachable!("u32 exhausted while finding a free scratch directory")
    }

    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn a_claim_records_who_holds_it() {
        let d = tmp("basic");
        let l = BoardLock::acquire(&d, "1C:DB:D4:BA:83:38").expect("fresh rig");
        let note = fs::read_to_string(l.path()).expect("lockfile readable");
        assert!(note.contains("1C:DB:D4:BA:83:38"), "must name the board: {note}");
        assert!(note.contains(&process::id().to_string()), "must record the pid: {note}");
        assert!(note.contains("cwd"), "must record the checkout, the line that travels: {note}");
    }

    /// A second claim is refused whoever makes it — `flock` belongs to the open
    /// file description, so even the same process contends with itself. That is
    /// what lets the refusal path be tested without a second process at all.
    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn a_second_claim_is_refused_and_reports_the_holder() {
        let d = tmp("live");
        let id = "DE:AD:BE:EF:00:01";
        let _held = BoardLock::acquire(&d, id).expect("first claim");
        let e = BoardLock::acquire(&d, id).expect_err("second claim must be refused");
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        let m = e.to_string();
        assert!(m.contains("NOT reclaiming it"), "must say it is not reclaiming: {m}");
        assert!(m.contains("The holder recorded"), "must carry the holder's note: {m}");
        assert!(
            m.contains(&std::env::current_dir().expect("cwd").display().to_string()),
            "the note must reach the reader: {m}"
        );
        // Asserts the `/proc/locks` parse end-to-end rather than the message
        // template: a parser that matched nothing would degrade quietly to
        // "cannot see which process holds it", which reads like a limitation
        // instead of a bug. Here the holder IS us, so it must be named.
        assert!(
            m.contains(&format!("Locally that is pid {}", process::id())),
            "/proc/locks must name a holder in our own namespace: {m}"
        );
    }

    /// The refusal must never suggest deleting the lockfile: doing so is how
    /// two runs end up holding two locks on two inodes.
    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn the_refusal_does_not_offer_to_remove_the_lockfile() {
        let d = tmp("advice");
        let id = "DE:AD:BE:EF:00:05";
        let _held = BoardLock::acquire(&d, id).expect("first claim");
        let m = BoardLock::acquire(&d, id).expect_err("refused").to_string();
        assert!(!m.contains("rm "), "must not tell anyone to rm the lockfile: {m}");
        assert!(m.contains("would break the lock rather than free it"), "must say why not: {m}");
    }

    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn dropping_the_lock_frees_the_board() {
        let _no_fork = no_fork_guard();
        let d = tmp("drop");
        let id = "AA:BB:CC:DD:EE:FF";
        drop(BoardLock::acquire(&d, id).expect("fresh"));
        let _again = BoardLock::acquire(&d, id).expect("the board must be free once the lock is dropped");
    }

    /// And on panic — the path a `trap`-less script misses entirely.
    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn a_panic_still_frees_the_board() {
        let _no_fork = no_fork_guard();
        let d = tmp("panic");
        let id = "11:22:33:44:55:66";
        let r = std::panic::catch_unwind(|| {
            let _l = BoardLock::acquire(&d, id).expect("fresh");
            panic!("simulated mid-run failure");
        });
        assert!(r.is_err(), "the panic must propagate");
        let _again = BoardLock::acquire(&d, id).expect("Drop must still have released the board");
    }

    /// The lockfile is a name for an inode, and the lock is on the inode. If a
    /// release ever unlinks it, two runs can hold two locks on two inodes and
    /// both believe they own the board.
    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: a real flock(2) on a real file")]
    fn releasing_leaves_the_lockfile_in_place() {
        let d = tmp("unlink");
        let path = {
            let l = BoardLock::acquire(&d, "77:88:99:AA:BB:CC").expect("fresh");
            l.path().to_path_buf()
        };
        assert!(path.exists(), "the lockfile must survive release — unlinking it breaks flock");
    }

    /// The headline difference from the PID lockfile this replaces: a holder
    /// that dies **without unwinding** still releases the board, because the
    /// kernel closes its descriptors. `Drop` never runs here, and no takeover
    /// path is involved — there is nothing stale to detect.
    #[test]
    #[cfg_attr(miri, ignore = "needs the kernel: spawns a holder process and SIGKILLs it")]
    fn a_sigkilled_holder_releases_the_board() {
        let _no_fork = no_fork_guard();
        let d = tmp("sigkill");
        let id = "DE:AD:BE:EF:00:02";
        fs::create_dir_all(&d).expect("mkdir");
        let ready = d.join("ready");

        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "lock::tests::hold_until_killed", "--ignored", "--nocapture"])
            .env("M5STACK_HIL_TEST_HOLD", format!("{}|{id}", d.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the holder");

        let t0 = Instant::now();
        while !ready.exists() {
            assert!(t0.elapsed() < Duration::from_secs(20), "the child never took the lock");
            thread::sleep(Duration::from_millis(20));
        }
        BoardLock::acquire(&d, id).expect_err("a live holder in another process must be refused");

        child.kill().expect("SIGKILL the holder");
        child.wait().expect("reap it");
        let _mine = BoardLock::acquire(&d, id)
            .expect("a SIGKILLed holder must leave the board free — the kernel closed its fd");
    }

    /// The child half of the test above. `#[ignore]` so it never runs on its
    /// own, and a no-op without the variable so an `--ignored` sweep is safe.
    #[test]
    #[ignore = "helper: the holder process spawned by a_sigkilled_holder_releases_the_board"]
    fn hold_until_killed() {
        let Ok(spec) = std::env::var("M5STACK_HIL_TEST_HOLD") else { return };
        let (dir, id) = spec.split_once('|').expect("dir|id");
        let dir = PathBuf::from(dir);
        let _l = BoardLock::acquire(&dir, id).expect("the child must get the lock");
        fs::write(dir.join("ready"), "held").expect("signal readiness");
        // Outlives the parent's use of it; the parent kills this process.
        thread::sleep(Duration::from_secs(120));
    }

    /// Keying the lock to a tty index would let two runs claim one board under
    /// two names — the exact failure the lock exists to prevent, since ttyACM
    /// numbers renumber on replug.
    #[test]
    #[should_panic(expected = "stable board identity")]
    fn keying_the_lock_to_a_tty_is_refused() {
        let d = tmp("tty");
        let _ = BoardLock::acquire(&d, "/dev/ttyACM0");
    }

    /// An explicit directory is taken at its word: someone who names a path has
    /// answered the question the caveat asks.
    #[test]
    fn an_explicit_directory_is_used_without_complaint() {
        let r = resolve_dir(Some(PathBuf::from("/somewhere/shared")));
        assert_eq!(r.path, PathBuf::from("/somewhere/shared"));
        assert!(r.caveat.is_none(), "an explicit path must not be second-guessed");
    }

    /// The default must never be silently per-container. Either it lands in a
    /// root known to be shared, or it says so.
    #[test]
    fn the_default_directory_is_either_shared_or_says_it_may_not_be() {
        let r = resolve_dir(None);
        let shared = r.path.starts_with("/worktrees")
            || std::env::var_os("HOME").is_some_and(|h| r.path.starts_with(PathBuf::from(h).join("worktrees")));
        assert!(
            shared || r.caveat.is_some(),
            "a fallback directory must carry the caveat, or the scope bug is back and silent: {r:?}"
        );
    }
}
