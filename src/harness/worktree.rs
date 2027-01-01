//! Git worktree isolation: nocap worktrees live in `<repo_root>/.nocap-worktrees/<slug>`
//! on `nocap/<slug>` branches; this module only ever deletes from that directory.
//! Everything here blocks on `git`; call from `spawn_blocking`.

use chat_protocol::{GitStatusInfo, GitWorktreeInfo};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const WORKTREES_DIR: &str = ".nocap-worktrees";
const BRANCH_PREFIX: &str = "nocap/";
/// Generous, because a machine busy with many bots can keep even a trivial git waiting for seconds.
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
/// Status is polled and can say "unknown", so it gives up sooner.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(180);
/// A merge that is killed halfway leaves a half-written checkout that `merge --abort` cannot undo, so this
/// only ends one that hangs.
const MERGE_TIMEOUT: Duration = Duration::from_secs(600);
const STATUS_PARALLELISM: usize = 4;
const SLUG_MAX: usize = 32;
const SUFFIX_LEN: usize = 8;
const STDERR_TAIL: usize = 8 * 1024;
const STDERR_TICK: Duration = Duration::from_millis(10);
const CONTENDED_RETRIES: usize = 7;
const QUICK_FAILURE: Duration = Duration::from_secs(1);
const QUICK_WAITS_MS: [u64; 4] = [10, 30, 90, 270];
const RETRY_BUDGET: Duration = Duration::from_secs(3);
/// Git gave no answer, which says nothing about the folder.
const GIT_UNAVAILABLE: &str = "git_unavailable";
const LOCAL_SETTINGS: &str = ".claude/settings.local.json";
const LOCAL_SETTINGS_MAX: u64 = 256 * 1024;
/// Names, one per line, the ignored files that every new worktree should get a copy of.
const INCLUDE_FILE: &str = ".worktreeinclude";
const INCLUDE_FILE_MAX: u64 = 32 * 1024;
const INCLUDED_MAX: u64 = 1024 * 1024;
const INCLUDED_COUNT: usize = 32;

type Result<T> = std::result::Result<T, String>;
type GitResult<T> = std::result::Result<T, GitFail>;

#[derive(Debug)]
enum GitFail {
    /// Another git process was in the way, or the system had no room for a new one; the same command can
    /// succeed a moment later.
    Contended,
    /// Git could not be started, ran out of time, or its output could not be read.
    Unavailable,
    /// Git ran and said no.
    Failed,
}

type StatSig = Option<(u64, u128)>;

#[cfg(target_os = "macos")]
const DIRECTORY_NOFOLLOW: i32 = 0x100000 | 0x100;
#[cfg(all(not(target_os = "macos"), any(target_arch = "arm", target_arch = "aarch64")))]
const DIRECTORY_NOFOLLOW: i32 = 0o40000 | 0o100000;
#[cfg(all(not(target_os = "macos"), not(any(target_arch = "arm", target_arch = "aarch64"))))]
const DIRECTORY_NOFOLLOW: i32 = 0o200000 | 0o400000;

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(not(target_os = "macos"))]
type Mode = u32;
#[cfg(target_os = "macos")]
const AT_REMOVEDIR: i32 = 0x80;
#[cfg(not(target_os = "macos"))]
const AT_REMOVEDIR: i32 = 0x200;
#[cfg(target_os = "macos")]
type Nfds = u32;
#[cfg(not(target_os = "macos"))]
type Nfds = usize;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 0x0001;

unsafe extern "C" {
    fn mkdirat(dir: i32, path: *const std::ffi::c_char, mode: Mode) -> i32;
    fn unlinkat(dir: i32, path: *const std::ffi::c_char, flags: i32) -> i32;
    fn fchdir(dir: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: Nfds, timeout: i32) -> i32;
}

fn stat_sig(path: &Path) -> StatSig {
    let m = fs::symlink_metadata(path).ok()?;
    let ns = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some((m.len(), ns))
}

/// Reject bare repositories (including planted HEAD+objects+refs layouts) before spawning `git`.
fn is_git_dir_layout(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

fn find_non_bare_dot_git(canonical_dir: &Path) -> Option<PathBuf> {
    for ancestor in canonical_dir.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_file() || (dot_git.is_dir() && is_git_dir_layout(&dot_git)) {
            return Some(dot_git);
        }
        if is_git_dir_layout(ancestor) {
            return None;
        }
    }
    None
}

/// Determine the shared files, not the common Git directory. Checking the marker also
/// works for linked worktrees and submodules and does not execute repository commands.
/// Return only a prefix of the already visible path, never a symlink target.
pub(super) fn checkout_root(cwd: &str) -> Option<String> {
    let path = Path::new(cwd);
    if !path.is_absolute() || !path.is_dir() { return None; }
    let root = find_non_bare_dot_git(path)?;
    root.parent()?.to_str().map(str::to_owned)
}

fn git_bin() -> &'static str {
    static BIN: OnceLock<&'static str> = OnceLock::new();
    BIN.get_or_init(|| if Path::new("/usr/bin/git").exists() { "/usr/bin/git" } else { "git" })
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_GIT_CONFIG_GLOBAL: std::cell::RefCell<PathBuf> = std::cell::RefCell::new("/dev/null".into());
}

/// Git for queries and status checks: keeps `clean` intact so checked-out LFS files never appear dirty,
/// while skipping smudge downloads via `filter.lfs.smudge=cat` and `GIT_LFS_SKIP_SMUDGE=1`.
fn git_command() -> Command {
    let mut cmd = git_command_with_lfs();
    cmd.args(["-c", "filter.lfs.smudge=cat"]).env("GIT_LFS_SKIP_SMUDGE", "1");
    cmd
}

/// Git that writes LFS files with their real content, for the user's own checkout. The filter is still not
/// `required`: a failed download then leaves a pointer instead of stopping a merge halfway.
fn git_command_with_lfs() -> Command {
    let mut cmd = Command::new(git_bin());
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut paths: Vec<_> = std::env::split_paths(&path).collect();
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from) {
        if !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    if let Ok(path) = std::env::join_paths(paths) {
        cmd.env("PATH", path);
    }
    #[cfg(test)]
    TEST_GIT_CONFIG_GLOBAL.with_borrow(|file| {
        cmd.env("GIT_CONFIG_GLOBAL", file).env("GIT_CONFIG_NOSYSTEM", "1");
    });
    cmd.args([
        "-c", "core.fsmonitor=false",
        "-c", "core.hooksPath=/dev/null",
        "-c", "safe.bareRepository=explicit",
        "-c", "checkout.workers=0",
        "-c", "checkout.thresholdForParallelism=100",
        "-c", "filter.lfs.required=false",
    ])
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("LC_ALL", "C")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_EXEC_PATH"] {
        cmd.env_remove(var);
    }
    cmd
}

fn git_try(dir: &Path, args: &[&str], limit: Duration) -> GitResult<String> {
    let mut cmd = git_command();
    cmd.arg("-C").arg(dir).args(args);
    run_git(cmd, limit)
}

fn git(dir: &Path, args: &[&str], limit: Duration) -> Option<String> {
    git_try(dir, args, limit).ok()
}

/// `git_try`, tried again while another process holds a lock it needs.
fn git_answer(dir: &Path, args: &[&str], limit: Duration) -> GitResult<String> {
    retry_contended(|| git_try(dir, args, limit), |e| matches!(e, GitFail::Contended))
}

fn git_retry(dir: &Path, args: &[&str], limit: Duration) -> Option<String> {
    git_answer(dir, args, limit).ok()
}

/// Repeats `run` while it fails for a reason `contended` accepts, and returns its last error otherwise.
pub(crate) fn retry_contended<T, E>(
    mut run: impl FnMut() -> std::result::Result<T, E>,
    contended: impl Fn(&E) -> bool,
) -> std::result::Result<T, E> {
    let mut last = None;
    let done = retry_with(false, thread::sleep, || {
        run().map_err(|e| {
            let fail = if contended(&e) { GitFail::Contended } else { GitFail::Failed };
            last = Some(e);
            fail
        })
    });
    done.map_err(|_| last.expect("a failed run leaves its error"))
}

/// Whether a process could not be started only because the system is out of processes or file
/// descriptors. Nothing ran, so trying again is always safe.
pub(crate) fn spawn_contended(e: &io::Error) -> bool {
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    e.kind() == io::ErrorKind::WouldBlock || matches!(e.raw_os_error(), Some(ENFILE | EMFILE))
}

/// For the `git worktree` commands: they read the metadata of every checkout and die on one that is just
/// being added, so parallel bots can fail each other. `is_transient` knows the usual message, but nothing
/// proves it knows every such race, so any other failure that comes at once is tried again as well.
fn retry_quick_failure<T>(run: impl FnMut() -> GitResult<T>) -> GitResult<T> {
    retry_with(true, thread::sleep, run)
}

/// Waits a held lock out with jittered backoff. Lock files themselves are never touched.
fn retry_with<T>(quick: bool, mut sleep: impl FnMut(Duration), mut run: impl FnMut() -> GitResult<T>) -> GitResult<T> {
    let started = Instant::now();
    let mut retries = 0usize;
    loop {
        let began = Instant::now();
        let fail = match run() {
            Ok(done) => return Ok(done),
            Err(fail) => fail,
        };
        let wait = match fail {
            GitFail::Contended => (retries < CONTENDED_RETRIES).then(|| {
                let half = Duration::from_millis((10u64 << retries).min(400)) / 2;
                half + half.mul_f64(rand::random::<f64>())
            }),
            GitFail::Failed if quick && began.elapsed() <= QUICK_FAILURE => {
                QUICK_WAITS_MS.get(retries).copied().map(Duration::from_millis)
            }
            GitFail::Failed | GitFail::Unavailable => None,
        };
        // On a busy Mac the first run alone can use up the budget. Its lock may be free by now.
        let Some(wait) = wait.filter(|w| retries == 0 || started.elapsed() + *w <= RETRY_BUDGET) else { return Err(fail) };
        sleep(wait);
        retries += 1;
    }
}

/// Whether a failed git only met another git process at work. "cannot lock ref" alone does not count:
/// it also reports name conflicts and stale expected values, which no retry can fix.
pub(crate) fn is_transient(stderr: &str) -> bool {
    stderr.lines().any(|l| {
        (l.contains("Unable to create '") && l.contains(".lock': File exists"))
            || (l.contains("could not lock config file ") && l.ends_with(": File exists"))
            // Not a lock: a checkout that is being added has no `commondir` for a moment.
            || (l.contains("failed to read ") && l.contains("worktrees/") && l.contains("/commondir"))
    })
}

fn run_git_output(mut cmd: Command, limit: Duration) -> GitResult<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let deadline = Instant::now() + limit;
    let mut child = cmd
        .spawn()
        .map_err(|e| if spawn_contended(&e) { GitFail::Contended } else { GitFail::Unavailable })?;
    let Some((status, out, err)) = collect_output_capped(&mut child, deadline, usize::MAX) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitFail::Unavailable);
    };
    Ok((status, out, err))
}

fn run_git(cmd: Command, limit: Duration) -> GitResult<String> {
    let (status, out, err) = run_git_output(cmd, limit)?;
    if status.success() {
        Ok(String::from_utf8_lossy(&out).trim_end_matches(['\n', '\r']).to_owned())
    } else if is_transient(&String::from_utf8_lossy(&err)) {
        Err(GitFail::Contended)
    } else {
        Err(GitFail::Failed)
    }
}

/// Exit status, the first `cap` bytes of stdout and the tail of stderr, or `None` past the deadline or on
/// an I/O error. Stdout is read to its end either way, so a full pipe never blocks the child.
pub(crate) fn collect_output_capped(
    child: &mut Child,
    deadline: Instant,
    cap: usize,
) -> Option<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut stdout, mut stderr) = (child.stdout.take()?, child.stderr.take()?);
    let mut fds = [stdout.as_raw_fd(), stderr.as_raw_fd()].map(|fd| PollFd { fd, events: POLLIN, revents: 0 });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut buf = [0u8; 8192];
    let mut status = None;
    // More than a full pipe, so a helper that keeps writing cannot hold up a git that is done.
    let mut reads_after_exit = 16u8;
    while fds.iter().any(|p| p.fd >= 0) && reads_after_exit > 0 {
        let rem = deadline.saturating_duration_since(Instant::now());
        let mut wait = rem;
        if fds[0].fd < 0 {
            // A detached helper can keep stderr open for good, so its EOF is not worth waiting for.
            if status.is_none() {
                status = child.try_wait().ok()?;
            }
            wait = if status.is_some() { Duration::ZERO } else { rem.min(STDERR_TICK) };
        }
        if status.is_some() {
            reads_after_exit -= 1;
        } else if rem.is_zero() {
            return None;
        }
        if !wait_readable(&mut fds, wait)? {
            if status.is_some() {
                break;
            }
            continue;
        }
        if fds[0].revents != 0 {
            if !read_some(&mut stdout, &mut buf, &mut out)? {
                fds[0].fd = -1;
            }
            out.truncate(cap);
        }
        if fds[1].revents != 0 {
            if !read_some(&mut stderr, &mut buf, &mut err)? {
                fds[1].fd = -1;
            }
            err.drain(..err.len().saturating_sub(STDERR_TAIL));
        }
    }
    let mut spins = 0u8;
    loop {
        if let Some(status) = status {
            return Some((status, out, err));
        }
        status = child.try_wait().ok()?;
        if status.is_none() {
            if Instant::now() >= deadline {
                return None;
            }
            if spins < 4 {
                spins += 1;
                thread::yield_now();
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// `Some(false)` when nothing became readable in time, `None` when polling failed.
fn wait_readable(fds: &mut [PollFd; 2], wait: Duration) -> Option<bool> {
    let ms = i32::try_from(wait.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    match unsafe { poll(fds.as_mut_ptr(), 2, ms) } {
        rc if rc >= 0 => Some(rc > 0),
        _ => (io::Error::last_os_error().kind() == io::ErrorKind::Interrupted).then_some(false),
    }
}

/// `Some(false)` at the end of the pipe, `None` when reading failed.
fn read_some(pipe: &mut impl Read, buf: &mut [u8], into: &mut Vec<u8>) -> Option<bool> {
    match pipe.read(buf) {
        Ok(n) => {
            into.extend_from_slice(&buf[..n]);
            Some(n > 0)
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Some(true),
        Err(_) => None,
    }
}

fn expand(path: &str) -> PathBuf {
    match (Path::new(path).strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}
fn canonical(path: &Path) -> PathBuf { path.canonicalize().unwrap_or_else(|_| path.to_owned()) }
fn text(path: &Path) -> String { path.to_string_lossy().into_owned() }

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) && path.canonicalize().is_ok_and(|p| p == path)
}

#[derive(Clone)]
struct Repo {
    root: PathBuf,
    common_dir: PathBuf,
    toplevel: PathBuf,
    worktrees: Vec<GitWorktreeInfo>,
}

#[derive(Clone, PartialEq, Eq)]
struct RepoSig {
    dot_git: PathBuf,
    dot_git_sig: StatSig,
    config_sig: StatSig,
    head_sig: StatSig,
    parent_sig: StatSig,
    wt_dir_sig: StatSig,
    wt_entries: Vec<(String, StatSig, StatSig)>,
}

fn repo_cache() -> &'static Mutex<HashMap<PathBuf, (RepoSig, Repo)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (RepoSig, Repo)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn invalidate_cache(common_dir: &Path) {
    let mut cache = repo_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (_, r)| r.common_dir != common_dir);
}

#[allow(dead_code)]
pub(crate) fn invalidate_repo_cache_for_root(base_repo: &Path) {
    let canon = canonical(base_repo);
    let mut cache = repo_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|k, (_, r)| r.root != canon && !k.starts_with(&canon));
}

#[cfg(unix)]
fn unix_open_nofollow_nonblock_flags() -> i32 {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        0x0100 | 0x0004
    }
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    {
        0o100000 | 0o4000
    }
    #[cfg(all(
        target_os = "linux",
        not(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        ))
    ))]
    {
        0o400000 | 0o4000
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux"
    )))]
    {
        0
    }
}

/// Before running host `git` inside any path under `.nocap-worktrees/<slug>`, verify `<wt>/.git`
/// is a regular file (never a symlink or directory) whose `gitdir:` target resolves outside `<wt>`.
fn ensure_unforged_worktree_entry(canon_path: &Path) -> Result<()> {
    let Some(wt_entry) = canon_path
        .ancestors()
        .find(|anc| anc.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) == Some(WORKTREES_DIR))
    else {
        return Ok(());
    };
    let dot_git = wt_entry.join(".git");
    let meta = fs::symlink_metadata(&dot_git).map_err(|_| "not_a_nocap_worktree")?;
    if !meta.file_type().is_file() || meta.len() > 4096 {
        return Err("not_a_nocap_worktree".into());
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(unix_open_nofollow_nonblock_flags());
    let file = opts.open(&dot_git).map_err(|_| "not_a_nocap_worktree")?;
    let fmeta = file.metadata().map_err(|_| "not_a_nocap_worktree")?;
    if !fmeta.file_type().is_file() || (fmeta.dev(), fmeta.ino()) != (meta.dev(), meta.ino()) {
        return Err("not_a_nocap_worktree".into());
    }
    let mut raw = String::new();
    file.take(4097).read_to_string(&mut raw).map_err(|_| "not_a_nocap_worktree")?;
    if raw.len() > 4096 {
        return Err("not_a_nocap_worktree".into());
    }
    let target_raw = raw
        .strip_prefix("gitdir: ")
        .map(|s| s.trim_end_matches(['\n', '\r']))
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
        .ok_or("not_a_nocap_worktree")?;
    let resolved = wt_entry.join(target_raw).canonicalize().map_err(|_| "not_a_nocap_worktree")?;
    if resolved.starts_with(wt_entry) {
        return Err("not_a_nocap_worktree".into());
    }
    Ok(())
}

fn compute_repo_sig(dot_git: PathBuf, common_dir: &Path, root: &Path) -> RepoSig {
    let wt_dir = common_dir.join("worktrees");
    let mut wt_entries = Vec::new();
    if let Ok(rd) = fs::read_dir(&wt_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            wt_entries.push((name, stat_sig(&p.join("gitdir")), stat_sig(&p.join("HEAD"))));
        }
        wt_entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
    RepoSig {
        dot_git_sig: stat_sig(&dot_git),
        dot_git,
        config_sig: stat_sig(&common_dir.join("config")),
        head_sig: stat_sig(&common_dir.join("HEAD")),
        parent_sig: stat_sig(&root.join(WORKTREES_DIR)),
        wt_dir_sig: stat_sig(&wt_dir),
        wt_entries,
    }
}

fn git_path(cwd: &Path, flag: &str) -> Option<PathBuf> {
    cwd.join(git(cwd, &["rev-parse", flag], QUERY_TIMEOUT)?).canonicalize().ok()
}

fn head_branch_from_file(git_dir: &Path) -> Option<String> {
    fs::read_to_string(git_dir.join("HEAD"))
        .ok()?
        .trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}

/// The repository around `cwd`. `GIT_UNAVAILABLE` means git could not tell, not that there is none.
fn repo(cwd: &Path) -> Result<Repo> {
    repo_within(cwd, QUERY_TIMEOUT)
}

fn repo_within(cwd: &Path, limit: Duration) -> Result<Repo> {
    let unsure = Cell::new(false);
    find_repo(cwd, limit, &unsure).ok_or_else(|| {
        let why = if unsure.get() { GIT_UNAVAILABLE } else { "not_a_git_repo" };
        why.to_owned()
    })
}

/// Sets `unsure` when a query got no answer, so that `None` does not prove there is no repository.
fn find_repo(cwd: &Path, limit: Duration, unsure: &Cell<bool>) -> Option<Repo> {
    let ask = |dir: &Path, args: &[&str]| -> Option<String> {
        let answer = git_answer(dir, args, limit);
        if matches!(answer, Err(GitFail::Contended | GitFail::Unavailable)) {
            unsure.set(true);
        }
        answer.ok()
    };
    let ask_path = |dir: &Path, flag: &str| -> Option<PathBuf> {
        dir.join(ask(dir, &["rev-parse", flag])?).canonicalize().ok()
    };

    let canon_cwd = cwd.canonicalize().ok()?;
    let dot_git = find_non_bare_dot_git(&canon_cwd)?;
    if let Some(hit) = {
        let cache = repo_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.get(&canon_cwd).cloned()
    } && hit.0.dot_git == dot_git
        && compute_repo_sig(dot_git.clone(), &hit.1.common_dir, &hit.1.root) == hit.0
    {
        return Some(hit.1);
    }

    let info = ask(
        &canon_cwd,
        &["rev-parse", "--show-toplevel", "--git-common-dir", "--git-dir", "--is-bare-repository"],
    )?;
    let mut lines = info.lines();
    let toplevel = canon_cwd.join(lines.next()?).canonicalize().ok()?;
    let common_dir = canon_cwd.join(lines.next()?).canonicalize().ok()?;
    let git_dir = canon_cwd.join(lines.next()?).canonicalize().ok()?;
    if lines.next()? == "true" {
        return None;
    }

    let wt_dir = common_dir.join("worktrees");
    // Only a missing folder proves there are none; for any other error, ask git.
    let has_linked = match fs::read_dir(&wt_dir) {
        Ok(mut rd) => rd.next().is_some(),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    };
    let (root, worktrees) = if git_dir == common_dir && !has_linked {
        let path = text(&toplevel);
        let wt = GitWorktreeInfo {
            path: path.clone(),
            worktree_root: Some(path),
            branch: head_branch_from_file(&common_dir),
            is_nocap_managed: false,
        };
        (toplevel.clone(), vec![wt])
    } else {
        // This is a repository, git just said so. No failure from here on can mean otherwise.
        let listing = retry_quick_failure(|| git_try(&canon_cwd, &["worktree", "list", "--porcelain", "-z"], limit))
            .inspect_err(|_| unsure.set(true))
            .ok()?;
        let mut entries = listing.split("\0\0").filter(|r| !r.is_empty());
        let main = entries.next()?;
        if main.split('\0').any(|f| f == "bare") {
            return None;
        }
        let listed = Path::new(main.split('\0').next()?.strip_prefix("worktree ")?);
        let root = if git_dir == common_dir {
            toplevel.clone()
        } else {
            let primary = |cand: &Path| -> Option<PathBuf> {
                let p = cand.canonicalize().ok()?;
                (p.join(".git").exists()
                    && ask_path(&p, "--git-dir")? == common_dir
                    && ask_path(&p, "--show-toplevel")? == p)
                    .then_some(p)
            };
            primary(listed)
                .or_else(|| {
                    let cfg = ask(&canon_cwd, &["config", "--path", "--get", "core.worktree"])?;
                    primary(&common_dir.join(cfg))
                })
                .or_else(|| toplevel.ancestors().skip(1).find_map(primary))?
        };
        let parent = root.join(WORKTREES_DIR);
        let valid_parent = real_directory(&parent);
        let mut worktrees = Vec::new();
        for (i, entry) in std::iter::once(main).chain(entries).enumerate() {
            let mut fields = entry.split('\0');
            let listed = Path::new(fields.next()?.strip_prefix("worktree ")?);
            let path = if i == 0 { root.clone() } else { canonical(listed) };
            let branch = fields.find_map(|f| f.strip_prefix("branch refs/heads/")).map(str::to_owned);
            let is_nocap_managed = i != 0
                && valid_parent
                && listed.parent() == Some(&parent)
                && real_directory(listed)
                && path.parent() == Some(&parent)
                && branch
                    .as_deref()
                    .and_then(|b| b.strip_prefix(BRANCH_PREFIX))
                    .is_some_and(|s| Some(s) == path.file_name().and_then(|n| n.to_str()));
            let p_str = text(&path);
            worktrees.push(GitWorktreeInfo {
                path: p_str.clone(),
                worktree_root: Some(p_str),
                branch,
                is_nocap_managed,
            });
        }
        (root, worktrees)
    };

    let result = Repo { root, common_dir, toplevel, worktrees };
    let sig = compute_repo_sig(dot_git, &result.common_dir, &result.root);
    let mut cache = repo_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(canon_cwd, (sig, result.clone()));
    Some(result)
}

fn not_a_repo() -> GitStatusInfo {
    GitStatusInfo {
        is_git_repo: false,
        repo_root: None,
        branch: None,
        is_worktree: false,
        dirty_files: 0,
        dirty_files_known: None,
        has_commits: None,
        worktrees: Vec::new(),
    }
}

#[optimize(size)]
pub fn git_status(cwd: &str) -> GitStatusInfo {
    let cwd = expand(cwd);
    let repo = match repo(&cwd) {
        Ok(repo) => repo,
        // There is a `.git` here; only its state is unknown.
        Err(e) if e == GIT_UNAVAILABLE => {
            return GitStatusInfo { is_git_repo: true, dirty_files_known: Some(false), ..not_a_repo() };
        }
        Err(_) => return not_a_repo(),
    };
    let (branch, has_commits, dirty_files, dirty_files_known) = match git(
        &cwd,
        &["status", "--porcelain=v2", "--branch", "--untracked-files=all"],
        STATUS_TIMEOUT,
    ) {
        Some(out) => {
            let (mut branch, mut has_commits, mut dirty) = (None, false, 0usize);
            for line in out.lines().filter(|l| !l.is_empty()) {
                if let Some(oid) = line.strip_prefix("# branch.oid ") {
                    has_commits = oid != "(initial)";
                } else if let Some(head) = line.strip_prefix("# branch.head ") {
                    if !head.is_empty() && head != "(detached)" {
                        branch = Some(head.to_owned());
                    }
                } else if !line.starts_with('#') {
                    dirty += 1;
                }
            }
            (branch, has_commits, dirty, true)
        }
        None => {
            let branch = git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"], STATUS_TIMEOUT)
                .or_else(|| git(&cwd, &["symbolic-ref", "--short", "HEAD"], STATUS_TIMEOUT))
                .filter(|b| !b.is_empty() && b != "HEAD");
            let has_commits = git(&cwd, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], STATUS_TIMEOUT).is_some();
            (branch, has_commits, 0, false)
        }
    };
    GitStatusInfo {
        is_git_repo: true,
        worktrees: repo.worktrees,
        repo_root: Some(text(&repo.root)),
        branch,
        is_worktree: repo.toplevel != repo.root,
        dirty_files: u32::try_from(dirty_files).unwrap_or(u32::MAX),
        dirty_files_known: Some(dirty_files_known),
        has_commits: Some(has_commits),
    }
}

fn slug_base(hint: Option<&str>) -> String {
    let mut base = String::new();
    for c in hint.unwrap_or_default().chars() {
        if base.len() == SLUG_MAX - SUFFIX_LEN - 1 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    if base.ends_with('-') { base.pop(); }
    if base.is_empty() { "session".into() } else { base }
}

fn slug(hint: Option<&str>) -> String {
    format!("{}-{:08x}", slug_base(hint), rand::random::<u32>())
}

/// In-flight bots expose the creation hint but not the randomly assigned suffix.
#[allow(dead_code)]
pub(crate) fn worktrees_for_hint(cwd: &str, hint: &str) -> Vec<PathBuf> {
    let Ok(repo) = repo(&expand(cwd.trim())) else { return Vec::new() };
    let parent = repo.root.join(WORKTREES_DIR);
    let base = slug_base(Some(hint));
    repo.worktrees.into_iter().map(|w| PathBuf::from(w.path)).filter(|path| {
        path.parent() == Some(&parent) && path.file_name().and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once('-')).is_some_and(|(name, suffix)| {
                name == base && suffix.len() == SUFFIX_LEN && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }).collect()
}

fn exclude(common_dir: &Path) -> Result<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    const RULE: &str = "/.nocap-worktrees/";
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let info = common_dir.join("info");
    let failed = "worktree_create_failed";
    ensure_directory(&info)?;
    let path = info.join("exclude");
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(failed.into()),
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true).append(true).create(true);
    #[cfg(target_os = "macos")]
    opts.custom_flags(0x0100); // Darwin O_NOFOLLOW
    let mut file = opts.open(&path).map_err(|_| failed)?;
    let (opened, named) = (file.metadata().map_err(|_| failed)?, fs::symlink_metadata(&path).map_err(|_| failed)?);
    if (opened.dev(), opened.ino()) != (named.dev(), named.ino())
        || !real_directory(&info)
        || !named.is_file()
        || !opened.is_file()
    {
        return Err(failed.into());
    }
    let mut current = String::new();
    file.read_to_string(&mut current).map_err(|_| failed)?;
    if current.lines().rev().find(|&l| l == RULE || l.starts_with('!')) != Some(RULE) {
        let nl = if current.is_empty() || current.ends_with('\n') { "" } else { "\n" };
        writeln!(file, "{nl}{RULE}").map_err(|_| failed)?;
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("worktree_create_failed".into()),
    }
    real_directory(path).then_some(()).ok_or_else(|| "worktree_create_failed".into())
}

fn same_directory(dir: &fs::File, path: &Path) -> bool {
    let Ok(opened) = dir.metadata() else { return false };
    fs::symlink_metadata(path)
        .is_ok_and(|n| n.is_dir() && (n.dev(), n.ino()) == (opened.dev(), opened.ino()))
        && path.canonicalize().is_ok_and(|c| c == path)
}

fn add_in_parent(parent: &fs::File, common_dir: &Path, slug: &str, branch: &str) -> GitResult<String> {
    let mut cmd = git_command();
    cmd.args(["-c", "filter.lfs.process="])
        .arg("--git-dir")
        .arg(common_dir)
        .arg("--work-tree=.")
        .args(["worktree", "add", "--quiet", &format!("./{slug}"), branch]);
    let fd = parent.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || if fchdir(fd) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) });
    }
    run_git(cmd, CHECKOUT_TIMEOUT)
}

fn session_path(root: &Path, prefix: &str) -> Result<PathBuf> {
    if prefix.is_empty() {
        return Ok(root.to_owned());
    }
    match root.join(prefix).canonicalize() {
        Ok(p) if p == root || !p.starts_with(root) => Err("worktree_create_failed".into()),
        Ok(p) if p.is_dir() => Ok(p),
        Ok(_) => Ok(root.to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(root.to_owned()),
        Err(_) => Err("worktree_create_failed".into()),
    }
}

/// Brings local settings that git does not track into a new checkout: Claude's own, and the files the user
/// lists in `.worktreeinclude`. Best effort, because a worktree without them still works.
fn copy_local_files(root: &Path, worktree: &Path) {
    copy_ignored_file(root, worktree, Path::new(LOCAL_SETTINGS), LOCAL_SETTINGS_MAX);
    let Some(list) = read_plain_file(root, Path::new(INCLUDE_FILE), INCLUDE_FILE_MAX)
        .and_then(|(bytes, _)| String::from_utf8(bytes).ok())
    else {
        return;
    };
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(['#', '!']))
        .map(Path::new)
        .filter(|rel| is_plain_relative(rel) && open_plain_file(root, rel, INCLUDED_MAX).is_some())
        .take(INCLUDED_COUNT)
        .for_each(|rel| copy_ignored_file(root, worktree, rel, INCLUDED_MAX));
}

fn is_plain_relative(rel: &Path) -> bool {
    rel.components().all(|c| {
        matches!(c, Component::Normal(n) if !n.eq_ignore_ascii_case(".git") && !n.eq_ignore_ascii_case(WORKTREES_DIR))
    })
}

/// A regular file of at most `max` bytes below `root`, reached without following any symlink.
fn open_plain_file(root: &Path, rel: &Path, max: u64) -> Option<(fs::File, fs::Metadata)> {
    let mut dir = root.to_owned();
    for part in rel.parent()?.components() {
        dir.push(part);
        if !fs::symlink_metadata(&dir).ok()?.is_dir() {
            return None;
        }
    }
    let path = root.join(rel);
    if !fs::symlink_metadata(&path).ok()?.file_type().is_file() {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(unix_open_nofollow_nonblock_flags())
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= max).then_some((file, meta))
}

/// The content of such a file and its permission bits.
fn read_plain_file(root: &Path, rel: &Path, max: u64) -> Option<(Vec<u8>, u32)> {
    let (file, meta) = open_plain_file(root, rel, max)?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some((bytes, meta.mode() & 0o777))
}

/// Copies one file unless the checkout has it already. Only a file git ignores in both places qualifies:
/// any other would make the new worktree look changed, which blocks its merge and its cleanup.
fn copy_ignored_file(root: &Path, worktree: &Path, rel: &Path, max: u64) {
    let (Some(name), Some((bytes, mode))) = (rel.to_str(), read_plain_file(root, rel, max)) else { return };
    let ignored = |dir: &Path| git(dir, &["check-ignore", "--quiet", "--", name], QUERY_TIMEOUT).is_some();
    if !ignored(root) || !ignored(worktree) {
        return;
    }
    let mut dir = worktree.to_owned();
    for part in rel.parent().into_iter().flat_map(Path::components) {
        dir.push(part);
        let _ = fs::create_dir(&dir);
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return;
        }
    }
    let target = worktree.join(rel);
    // `create_new` neither replaces a file nor follows a symlink.
    if let Ok(mut file) = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&target)
        && file.write_all(&bytes).is_err()
    {
        let _ = fs::remove_file(&target);
    }
}

pub fn create_worktree(cwd: &str, hint: Option<&str>) -> Result<GitWorktreeInfo> {
    create_with_slugs(cwd, std::iter::repeat_with(|| slug(hint)))
}

#[optimize(size)]
fn create_with_slugs(cwd: &str, slugs: impl Iterator<Item = String>) -> Result<GitWorktreeInfo> {
    let cwd = expand(cwd);
    if !cwd.is_dir() {
        return Err("cwd_not_found".into());
    }
    let repo = repo(&cwd)?;
    let head = match git_answer(&cwd, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], QUERY_TIMEOUT) {
        Ok(head) if !head.is_empty() => head,
        Err(GitFail::Contended | GitFail::Unavailable) => return Err(GIT_UNAVAILABLE.into()),
        _ => return Err("git_repo_has_no_commits".into()),
    };
    let failed = "worktree_create_failed";
    let prefix = git_answer(&cwd, &["rev-parse", "--show-prefix"], QUERY_TIMEOUT).map_err(|e| match e {
        GitFail::Contended | GitFail::Unavailable => GIT_UNAVAILABLE,
        GitFail::Failed => failed,
    })?;
    let parent = repo.root.join(WORKTREES_DIR);
    ensure_directory(&parent)?;
    let parent_dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY_NOFOLLOW)
        .open(&parent)
        .map_err(|_| failed)?;
    if !same_directory(&parent_dir, &parent) {
        return Err(failed.into());
    }
    exclude(&repo.common_dir)?;
    for slug in slugs.take(8) {
        let name = CString::new(slug.as_str()).map_err(|_| failed)?;
        let path = parent.join(&slug);
        let branch = format!("{BRANCH_PREFIX}{slug}");
        if repo.worktrees.iter().any(|w| Path::new(&w.path) == path) || fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        if git_retry(&repo.root, &["branch", "--no-track", &branch, &head], QUERY_TIMEOUT).is_none() {
            let ref_path = format!("refs/heads/{branch}");
            if repo.common_dir.join(format!("{ref_path}.lock")).exists()
                || git(&repo.root, &["show-ref", "--verify", "--quiet", &ref_path], QUERY_TIMEOUT).is_some()
            {
                continue;
            }
            return Err(failed.into());
        }
        if let Some(base) = repo.worktrees.iter().find(|w| Path::new(&w.path) == repo.toplevel).and_then(|w| w.branch.as_deref()) {
            let _ = git_retry(&cwd, &["config", &format!("branch.{branch}.nocap-merge-base"), base], QUERY_TIMEOUT);
        }
        let release_branch = || git_retry(&cwd, &["branch", "-d", &branch], QUERY_TIMEOUT);
        if unsafe { mkdirat(parent_dir.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
            let err = io::Error::last_os_error();
            release_branch();
            if err.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(failed.into());
        }
        let remove_res = || unsafe { unlinkat(parent_dir.as_raw_fd(), name.as_ptr(), AT_REMOVEDIR) };
        let added = retry_quick_failure(|| {
            // A failed attempt cleans up after itself, which can include the directory made above.
            unsafe { mkdirat(parent_dir.as_raw_fd(), name.as_ptr(), 0o777) };
            if !same_directory(&parent_dir, &parent) || !real_directory(&path) {
                // Someone replaced a directory. That is no git failure, so it ends the retries.
                return Ok(None);
            }
            add_in_parent(&parent_dir, &repo.common_dir, &slug, &branch).map(Some)
        });
        if !matches!(added, Ok(Some(_))) {
            // A checkout stopped halfway is already registered, and locked while it is being made.
            if same_directory(&parent_dir, &parent) && real_directory(&path) {
                git_retry(&repo.root, &["worktree", "remove", "--force", "--force", &format!("{WORKTREES_DIR}/{slug}")], CHECKOUT_TIMEOUT);
            }
            remove_res();
            release_branch();
            return Err(failed.into());
        }
        invalidate_cache(&repo.common_dir);
        if !same_directory(&parent_dir, &parent) || !real_directory(&path) {
            return Err(failed.into());
        }
        let final_path = session_path(&path, &prefix).inspect_err(|_| {
            let _ = remove_worktree(&text(&path));
        })?;
        copy_local_files(&repo.root, &path);
        return Ok(GitWorktreeInfo {
            path: text(&final_path),
            worktree_root: Some(text(&path)),
            branch: Some(branch),
            is_nocap_managed: true,
        });
    }
    Err(failed.into())
}

pub fn remove_worktree(path: &str) -> Result<()> {
    remove_worktree_with(path, "-d", &["--force"])
}

pub(super) fn remove_unprotected_worktree(path: &str, protected: &HashSet<PathBuf>) -> Result<()> {
    let path = expand(path).canonicalize().map_err(|_| "worktree_not_found")?;
    if let Some(root) = path.ancestors().find(|p| p.parent().and_then(Path::file_name).is_some_and(|s| s == WORKTREES_DIR))
        && protected.iter().any(|p| canonical(p).starts_with(root))
    {
        return Err("worktree_protected".into());
    }
    remove_worktree(&text(&path))
}

/// Force-removes a nocap-managed worktree AND force-deletes its `nocap/<slug>` branch (`git branch -D`),
/// used when explicitly discarding, dismissing, expiring, or deleting unmerged bot worktrees.
#[allow(dead_code)]
pub fn remove_worktree_force(path: &str) -> Result<()> {
    remove_worktree_with(path, "-D", &["--force"])
}

/// An agent may have switched branches. Only reattach a verified checkout when its
/// original branch can follow HEAD without dropping commits or touching local files.
#[optimize(size)]
fn managed_checkout(path: &Path, restore: bool) -> Result<(Repo, String)> {
    const INVALID: &str = "not_a_nocap_worktree";
    ensure_unforged_worktree_entry(path)?;
    let mut repo = repo(path).map_err(|e| if e == GIT_UNAVAILABLE { e } else { INVALID.into() })?;
    let root = &repo.toplevel;
    let slug = root.file_name().and_then(|s| s.to_str()).ok_or(INVALID)?;
    let branch = format!("{BRANCH_PREFIX}{slug}");
    let index = repo.worktrees.iter().position(|w| Path::new(&w.path) == root).ok_or(INVALID)?;
    if !repo.worktrees[index].is_nocap_managed {
        if !restore || index == 0 || root.parent() != Some(&repo.root.join(WORKTREES_DIR))
            || !real_directory(root) || !real_directory(&repo.root.join(WORKTREES_DIR))
            || git_path(root, "--git-dir") != Some(repo.common_dir.join("worktrees").join(slug))
            || repo.worktrees.iter().any(|w| w.branch.as_ref() == Some(&branch))
        {
            return Err(INVALID.into());
        }
        // A matching ref alone does not prove this was ever a nocap checkout.
        let switched = format!("checkout: moving from {branch} to ");
        if !git(root, &["reflog", "show", "--format=%gs", "HEAD"], QUERY_TIMEOUT)
            .is_some_and(|log| log.lines().any(|s| s.starts_with(&switched)))
        {
            return Err(INVALID.into());
        }
        let reference = format!("refs/heads/{branch}");
        let old = git(root, &["rev-parse", "--verify", &reference], QUERY_TIMEOUT).ok_or(INVALID)?;
        let head = git(root, &["rev-parse", "--verify", "HEAD"], QUERY_TIMEOUT).ok_or(INVALID)?;
        if old != head {
            git(root, &["merge-base", "--is-ancestor", &old, &head], QUERY_TIMEOUT).ok_or(INVALID)?;
            git_retry(root, &["update-ref", &reference, &head, &old], QUERY_TIMEOUT).ok_or(INVALID)?;
        }
        git_retry(root, &["symbolic-ref", "HEAD", &reference], QUERY_TIMEOUT).ok_or(INVALID)?;
        invalidate_cache(&repo.common_dir);
        repo.worktrees[index].branch = Some(branch.clone());
        repo.worktrees[index].is_nocap_managed = true;
    }
    Ok((repo, branch))
}

#[optimize(size)]
fn remove_worktree_with(path: &str, branch_delete_flag: &str, force: &[&str]) -> Result<()> {
    let path = expand(path).canonicalize().map_err(|_| "worktree_not_found")?;
    // Automatic pruning must never repair or change a checkout that switched branches.
    let (repo, branch) = managed_checkout(&path, !force.is_empty())?;
    let slug = &branch[BRANCH_PREFIX.len()..];
    // Git on macOS may precompose an absolute worktree path differently from realpath.
    let relative = format!("{WORKTREES_DIR}/{slug}");
    let args = [&["worktree", "remove"][..], force, &[relative.as_str()]].concat();
    retry_quick_failure(|| git_try(&repo.root, &args, CHECKOUT_TIMEOUT))
        .map_err(|_| "worktree_remove_failed")?;
    let _ = git_retry(&repo.root, &["branch", "--quiet", branch_delete_flag, &branch], QUERY_TIMEOUT);
    invalidate_cache(&repo.common_dir);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ManagedWorktreeInfo {
    pub path: String,
    pub branch: String,
    pub dirty_files: usize,
    pub orphan: bool,
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WorktreeMergeOutcome {
    pub merged_branch: String,
    pub base_branch: String,
    pub message: String,
}

/// Changed + untracked entries, or `None` when git cannot tell (treated as dirty by callers).
fn dirty_count(dir: &Path) -> Option<usize> {
    git(dir, &["status", "--porcelain", "--untracked-files=all"], QUERY_TIMEOUT).map(|s| s.lines().filter(|l| !l.is_empty()).count())
}

/// Every nocap-managed checkout of the repository containing `cwd`; `active` maps live thread cwds to thread ids.
pub fn list_managed_worktrees(cwd: &Path, active: &HashMap<PathBuf, String>) -> Result<Vec<ManagedWorktreeInfo>> {
    let mut listed = managed_worktrees(cwd, active)?;
    for batch in listed.chunks_mut(STATUS_PARALLELISM) {
        thread::scope(|s| {
            for w in batch {
                s.spawn(move || {
                    w.dirty_files = dirty_count(Path::new(&w.path)).unwrap_or(usize::MAX);
                });
            }
        });
    }
    Ok(listed)
}

/// The listing without per-checkout `git status`; `dirty_files` stays at the unknown marker `usize::MAX`.
fn managed_worktrees(cwd: &Path, active: &HashMap<PathBuf, String>) -> Result<Vec<ManagedWorktreeInfo>> {
    let repo = repo(&expand(&text(cwd)))?;
    let active: Vec<_> = active.iter().map(|(p, id)| (canonical(p), id)).collect();
    Ok(repo.worktrees.iter().filter(|w| w.is_nocap_managed).map(|w| {
        let path = Path::new(&w.path);
        let mut owners = active.iter().filter(|(p, _)| p.starts_with(path)).peekable();
        let orphan = owners.peek().is_none();
        let thread_id = owners.find(|(_, id)| !id.is_empty()).map(|(_, id)| (*id).clone());
        ManagedWorktreeInfo {
            path: w.path.clone(),
            branch: w.branch.clone().unwrap_or_default(),
            dirty_files: usize::MAX,
            orphan,
            thread_id,
        }
    }).collect())
}

fn default_merge_base(repo: &Repo, branch: &str) -> Result<String> {
    // Only exit 1 means a missing key/ref. A failed query must not redirect a merge.
    let lookup = |args: &[&str]| -> Result<Option<String>> {
        let mut cmd = git_command();
        cmd.arg("-C").arg(&repo.root).args(args);
        let (status, out, _) = run_git_output(cmd, QUERY_TIMEOUT).map_err(|_| GIT_UNAVAILABLE)?;
        match status.code() {
            Some(0) => Ok(Some(String::from_utf8(out).map_err(|_| "base_branch_unknown")?.trim_end_matches(['\n', '\r']).to_owned())),
            Some(1) => Ok(None),
            _ => Err(GIT_UNAVAILABLE.into()),
        }
    };
    if let Some(base) = lookup(&["config", "--local", "--get", &format!("branch.{branch}.nocap-merge-base")])?
        && lookup(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{base}")])?.is_some()
    {
        return Ok(base);
    }
    let base = repo.worktrees.first().and_then(|w| w.branch.clone()).ok_or("base_branch_unknown")?;
    let log = git(&repo.root, &["reflog", "show", "--format=%H", &format!("refs/heads/{branch}")], QUERY_TIMEOUT)
        .ok_or("base_branch_unknown")?;
    if let Some(start) = log.lines().next_back() {
        git(&repo.root, &["merge-base", "--is-ancestor", start, &format!("refs/heads/{base}")], QUERY_TIMEOUT)
            .ok_or("base_branch_unknown")?;
    }
    Ok(base)
}

fn checkout_required(base: &str) -> String {
    format!("base_branch_not_checked_out: check out {base} first")
}

fn merge_target(repo: &Repo, branch: &str, base: Option<&str>) -> Result<(String, PathBuf)> {
    let base = match base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => b.to_owned(),
        None => default_merge_base(repo, branch)?,
    };
    if base == branch || base.starts_with('-') || git(&repo.root, &["check-ref-format", "--branch", &base], QUERY_TIMEOUT).is_none() {
        return Err("invalid_base_branch".into());
    }
    // Git goes on listing a checkout whose folder was deleted by hand.
    let target = repo.worktrees.iter().find(|w| w.branch.as_deref() == Some(base.as_str()))
        .map(|w| PathBuf::from(&w.path)).filter(|p| p.is_dir()).ok_or_else(|| checkout_required(&base))?;
    Ok((base, target))
}

pub(crate) fn worktree_merge_target(path: &Path) -> Result<(String, PathBuf)> {
    let (repo, branch) = managed_checkout(path, false)?;
    merge_target(&repo, &branch, None)
}

pub(crate) fn display_git_path(path: &str) -> String {
    path.replace(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'), "�")
}

fn check_ignored_overwrites(target: &Path, base: &str, branch: &str) -> Result<()> {
    // Lossy UTF-8 conversion before the filesystem check could miss the file at risk.
    fn paths(out: &[u8]) -> impl Iterator<Item = &Path> {
        use std::os::unix::ffi::OsStrExt;
        out.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| Path::new(std::ffi::OsStr::from_bytes(p)))
    }
    let diff = |args: &[&str]| -> Result<Vec<u8>> {
        let mut cmd = git_command();
        cmd.arg("-C").arg(target).args(["diff", "--name-only", "-z", "--no-renames"]).args(args).arg("--");
        let (status, out, _) = run_git_output(cmd, QUERY_TIMEOUT).map_err(|_| "merge_failed")?;
        if !status.success() { return Err("merge_failed".into()); }
        Ok(out)
    };
    let changed = diff(&["--diff-filter=d", &format!("{base}...{branch}")])?;
    let added = diff(&["--diff-filter=A", base, branch])?;
    // Where the base has renamed a folder, git moves the files along that the branch added to it. Only the
    // merged tree tells (git 2.38 and later); a merge with conflicts prints one as well and exits with 1.
    let mut cmd = git_command();
    cmd.arg("-C").arg(target).args(["merge-tree", "--write-tree", "--no-messages", base, branch]);
    let (status, out, _) = run_git_output(cmd, CHECKOUT_TIMEOUT).map_err(|_| "merge_failed")?;
    let moved = match String::from_utf8_lossy(&out).lines().next() {
        Some(tree) if matches!(status.code(), Some(0 | 1)) => diff(&["--diff-filter=A", base, tree])?,
        _ => Vec::new(),
    };
    let changed: HashSet<_> = paths(&changed).collect();
    let mut checked = HashSet::new();
    let mut blocked = Vec::new();
    for name in paths(&added).filter(|name| changed.contains(name)).chain(paths(&moved)) {
        // Walk from the root so a symlink in a parent is itself checked, never followed.
        let mut rel = PathBuf::new();
        for part in name.components() {
            rel.push(part);
            let folder = match fs::symlink_metadata(target.join(&rel)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(_) => return Err("merge_failed".into()),
                Ok(m) if m.is_dir() && rel != name => continue,
                Ok(m) => m.is_dir(),
            };
            if checked.insert(rel.clone()) {
                let mut spec = std::ffi::OsString::from(":(top,icase,literal)");
                spec.push(&rel);
                let mut cmd = git_command();
                cmd.arg("-C").arg(target).args(["ls-files", "-z"]);
                // A folder that becomes a file can hold ignored files next to tracked ones, so ask for those.
                if folder { cmd.arg("--others"); }
                cmd.arg("--").arg(spec);
                let listed = !run_git(cmd, QUERY_TIMEOUT).map_err(|_| "merge_failed")?.is_empty();
                if listed == folder {
                    blocked.push(display_git_path(&text(&rel)));
                }
            }
            break;
        }
    }
    if !blocked.is_empty() {
        let mut names = blocked[..blocked.len().min(5)].join(", ");
        if blocked.len() > 5 {
            names.push_str(&format!(" (+{})", blocked.len() - 5));
        }
        return Err(format!("would_overwrite_ignored: {names}; nothing was merged"));
    }
    Ok(())
}

/// Merge where the requested branch (by default the worktree's starting branch) is checked out.
#[optimize(size)]
pub fn merge_worktree_into_base(worktree_path: &Path, base: Option<&str>) -> Result<WorktreeMergeOutcome> {
    merge_worktree_with_check(worktree_path, base, |_, _, _| Ok(()))
}

#[optimize(size)]
pub(crate) fn merge_worktree_with_check(
    worktree_path: &Path,
    base: Option<&str>,
    check_incoming: fn(&Path, &str, &str) -> Result<()>,
) -> Result<WorktreeMergeOutcome> {
    let path = worktree_path.canonicalize().map_err(|_| "worktree_not_found")?;
    let (repo, branch) = managed_checkout(&path, true)?;
    let (base, target) = merge_target(&repo, &branch, base)?;
    // Two different inbox items can merge into the same checkout. Keep the
    // clean checks, merge and possible abort exclusive to one of them.
    let destination = fs::File::open(&target).map_err(|_| GIT_UNAVAILABLE)?;
    destination.try_lock().map_err(|_| "merge_failed")?;
    for (dir, what) in [(&repo.toplevel, "worktree_dirty"), (&target, "base_dirty")] {
        match dirty_count(dir) {
            Some(0) => {}
            Some(n) => return Err(format!("{what}: commit or stash {n} change(s) in {} first", text(dir))),
            None => return Err(format!("{what}: git status failed in {}", text(dir))),
        }
    }
    let ahead = git(&target, &["rev-list", "--count", &format!("{base}..{branch}")], QUERY_TIMEOUT).ok_or("merge_failed")?;
    let outcome = |message: String| WorktreeMergeOutcome { merged_branch: branch.clone(), base_branch: base.clone(), message };
    if ahead == "0" {
        return Ok(outcome(format!("{base} already contains {branch}")));
    }
    check_incoming(&target, &base, &branch)?;
    check_ignored_overwrites(&target, &base, &branch)?;
    let mut args = vec!["merge", "--no-ff", "--no-edit"];
    let anonymous = git(&target, &["config", "user.email"], QUERY_TIMEOUT).is_none();
    if anonymous { args.splice(0..0, ["-c", "user.name=nocap", "-c", "user.email=nocap@localhost"]); }
    let message = format!("Merge {branch} into {base}");
    args.extend(["-m", &message, &branch]);
    // A merge resolved in favour of HEAD can have a clean index. Never abort that merge for the user.
    let merge_head = git_path(&target, "--git-dir").ok_or(GIT_UNAVAILABLE)?.join("MERGE_HEAD");
    if merge_head.try_exists().map_err(|_| GIT_UNAVAILABLE)? { return Err("merge_failed".into()); }
    // The checkout may have switched branches while Git was inspecting the incoming paths.
    match git_answer(&target, &["symbolic-ref", "--quiet", "HEAD"], QUERY_TIMEOUT) {
        Ok(head) if head == format!("refs/heads/{base}") => {}
        Err(GitFail::Contended | GitFail::Unavailable) => return Err(GIT_UNAVAILABLE.into()),
        _ => return Err(checkout_required(&base)),
    }
    // Not retried: a merge that failed partway may not be safe to repeat.
    let mut cmd = git_command_with_lfs();
    cmd.arg("-C").arg(&target).args(args);
    let merged = run_git_output(cmd, MERGE_TIMEOUT);
    invalidate_cache(&repo.common_dir);
    if !matches!(&merged, Ok((status, _, _)) if status.success()) {
        // Git can also refuse to start a merge, in which case there is nothing to abort.
        let pending = merge_head.try_exists().map_err(|_| "merge_abort_failed")?;
        let conflicts = git(&target, &["diff", "--name-only", "-z", "--diff-filter=U"], QUERY_TIMEOUT).unwrap_or_default();
        // Aborting writes the user's files back, so it needs their real LFS content as well.
        let abort = || {
            let mut cmd = git_command_with_lfs();
            cmd.arg("-C").arg(&target).args(["merge", "--abort"]);
            run_git(cmd, MERGE_TIMEOUT)
        };
        if pending && retry_contended(abort, |e| matches!(e, GitFail::Contended)).is_err() {
            return Err("merge_abort_failed".into());
        }
        if let Ok((_, _, stderr)) = merged {
            let err = String::from_utf8_lossy(&stderr);
            if ["cannot run gpg", "gpg failed to sign", "failed to write commit object"].into_iter().any(|s| err.contains(s)) {
                return Err("merge_signing_failed: could not sign the merge commit".into());
            }
        }
        if !pending { return Err("merge_failed".into()); }
        return Err(match conflicts.split_terminator('\0').map(display_git_path).collect::<Vec<_>>().join(", ") {
            c if c.is_empty() => format!("merge_failed: could not merge {branch} into {base}; merge aborted"),
            c => format!("merge_conflict: {c}; merge aborted, {base} is unchanged"),
        });
    }
    let head = git(&target, &["rev-parse", "--short", "HEAD"], QUERY_TIMEOUT).unwrap_or_default();
    Ok(outcome(format!("{message} ({head})")))
}

/// Removes clean nocap worktrees no live thread uses; dirty or unknown-status ones are kept, as are unmerged branches.
#[optimize(size)]
pub fn prune_orphan_worktrees(cwd: &Path, active: &HashMap<PathBuf, String>) -> Result<Vec<String>> {
    let repo = repo(&expand(&text(cwd)))?;
    let _ = git_retry(&repo.root, &["worktree", "prune"], QUERY_TIMEOUT);
    invalidate_cache(&repo.common_dir);
    Ok(managed_worktrees(&repo.root, active)?.into_iter()
        // Not forced: git checks again and keeps a checkout that someone wrote into since.
        .filter(|w| w.orphan && dirty_count(Path::new(&w.path)) == Some(0))
        .filter(|w| git(&repo.root, &["rev-list", "--count", &format!("HEAD..{}", w.branch)], QUERY_TIMEOUT).as_deref() == Some("0"))
        .filter(|w| remove_worktree_with(&w.path, "-d", &[]).is_ok())
        .map(|w| w.path)
        .collect())
}

/// Seed a temporary repository directly from its staged fixture, without porcelain or hooks.
#[cfg(test)]
pub(crate) fn fixture_snapshot(dir: &Path, message: &str) {
    let tree = git(dir, &["write-tree"], QUERY_TIMEOUT).unwrap();
    let mut args = vec!["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid", "commit-tree", &tree, "-m", message];
    if git(dir, &["rev-parse", "--verify", "HEAD"], QUERY_TIMEOUT).is_some() {
        args.extend(["-p", "HEAD"]);
    }
    let oid = git(dir, &args, QUERY_TIMEOUT).unwrap();
    git(dir, &["update-ref", "HEAD", &oid], QUERY_TIMEOUT).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nocap-worktree-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
        fn repo() -> Self {
            let t = Self::new();
            t.git(&["init", "--quiet"]);
            fs::write(t.0.join("README.md"), "hello\n").unwrap();
            t.git(&["add", "."]);
            t.commit("init");
            t
        }
        fn git(&self, args: &[&str]) -> String {
            git(&self.0, args, CHECKOUT_TIMEOUT).unwrap_or_else(|| panic!("git {args:?}"))
        }
        fn commit(&self, msg: &str) {
            fixture_snapshot(&self.0, msg);
        }
        fn path(&self) -> &str { self.0.to_str().unwrap() }
        fn exclude_count(&self) -> usize {
            fs::read_to_string(self.0.join(".git/info/exclude"))
                .unwrap()
                .lines()
                .filter(|l| *l == "/.nocap-worktrees/")
                .count()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd
    }

    #[test]
    fn only_passing_contention_counts_as_transient() {
        for stderr in [
            "fatal: Unable to create '/r/.git/index.lock': File exists.\n\nAnother git process seems to be running",
            "fatal: cannot lock ref 'refs/heads/a': Unable to create '/r/.git/refs/heads/a.lock': File exists.",
            "warning: x\nerror: could not lock config file .git/config: File exists\n",
            "fatal: failed to read .git/worktrees/fix-1/commondir: No such file or directory",
        ] {
            assert!(is_transient(stderr), "{stderr}");
        }
        for stderr in [
            "",
            "fatal: Unable to create '/r/.git/index.lock': Permission denied",
            "error: could not lock config file .git/config: Permission denied",
            "fatal: cannot lock ref 'refs/heads/a': is at 1111 but expected 2222",
            "fatal: cannot lock ref 'refs/heads/a': 'refs/heads/a/b' exists; cannot create 'refs/heads/a'",
            "CONFLICT (content): Merge conflict in README.md\nAutomatic merge failed; fix conflicts and then commit the result.",
        ] {
            assert!(!is_transient(stderr), "{stderr}");
        }
    }

    #[test]
    fn retries_depend_on_the_kind_of_failure() {
        let failing = |quick: bool, fail: fn() -> GitFail| {
            let (mut runs, mut waits) = (0, Vec::new());
            let done: GitResult<()> = retry_with(quick, |d| waits.push(d), || {
                runs += 1;
                Err(fail())
            });
            assert!(done.is_err());
            (runs, waits)
        };
        assert_eq!(failing(false, || GitFail::Failed), (1, vec![]));
        assert_eq!(failing(true, || GitFail::Failed), (5, QUICK_WAITS_MS.map(Duration::from_millis).to_vec()));
        for quick in [false, true] {
            let (runs, waits) = failing(quick, || GitFail::Contended);
            assert_eq!((runs, waits.len()), (8, 7));
            for (n, wait) in waits.into_iter().enumerate() {
                let most = Duration::from_millis((10u64 << n).min(400));
                assert!(wait >= most / 2 && wait <= most, "retry {n}: {wait:?}");
            }
        }

        let mut contended = 3;
        let done = retry_with(false, |_| {}, || {
            if contended == 0 {
                return Ok("value");
            }
            contended -= 1;
            Err(GitFail::Contended)
        });
        assert_eq!(done.unwrap(), "value");

        let mut slow = true;
        let done = retry_with(false, |_| {}, || {
            if !std::mem::take(&mut slow) { return Ok("value"); }
            thread::sleep(RETRY_BUDGET);
            Err(GitFail::Contended)
        });
        assert_eq!(done.unwrap(), "value", "a slow first run is repeated once");
    }

    #[test]
    fn stderr_neither_blocks_git_nor_outgrows_its_tail() {
        const NOISE: &str = r"head -c 1048576 /dev/zero | tr '\0' e >&2;";
        const LOCKED: &str = r#"echo "fatal: Unable to create '/r/.git/index.lock': File exists." >&2; exit 128"#;
        let limit = Duration::from_secs(20);
        assert_eq!(run_git(sh(&format!("{NOISE} echo done")), limit).unwrap(), "done");
        assert!(matches!(run_git(sh(&format!("{NOISE} {LOCKED}")), limit), Err(GitFail::Contended)));

        // A helper that outlives git and keeps its stderr.
        let started = Instant::now();
        assert_eq!(run_git(sh("sleep 15 >/dev/null & echo done"), limit).unwrap(), "done");
        assert!(matches!(run_git(sh(&format!("sleep 15 >/dev/null & {LOCKED}")), limit), Err(GitFail::Contended)));
        assert!(matches!(run_git(sh("exec sleep 15"), Duration::from_millis(100)), Err(GitFail::Unavailable)));
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn capped_output_keeps_its_head_and_never_blocks_the_child() {
        let mut child = sh(r"head -c 1048576 /dev/zero | tr '\0' x; echo done >&2").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let (status, out, err) = collect_output_capped(&mut child, deadline, 10).unwrap();
        assert!(status.success());
        assert_eq!((out.as_slice(), err.as_slice()), (&b"xxxxxxxxxx"[..], &b"done\n"[..]));
    }

    #[test]
    fn contention_is_retried_and_the_last_error_survives() {
        let mut runs = 0;
        let done: std::result::Result<(), i32> = retry_contended(
            || {
                runs += 1;
                Err(runs)
            },
            |n| *n < 3,
        );
        assert_eq!(done, Err(3));
        for (errno, contended) in [(23, true), (24, true), (2, false), (13, false)] {
            assert_eq!(spawn_contended(&io::Error::from_raw_os_error(errno)), contended, "{errno}");
        }
        assert!(spawn_contended(&io::ErrorKind::WouldBlock.into()));
        assert!(matches!(run_git(Command::new("/nonexistent/git"), QUERY_TIMEOUT), Err(GitFail::Unavailable)));
    }

    #[test]
    fn checkout_conflicts_follow_the_working_files_not_the_common_git_dir() {
        let t = Temp::repo();
        let subdir = t.0.join("subfolder");
        fs::create_dir(&subdir).unwrap();
        assert_eq!(checkout_root(&text(&subdir)).as_deref(), Some(t.path()));
        let wt = create_worktree(t.path(), Some("separate checkout")).unwrap();
        let sub = Path::new(&wt.path).join("subfolder");
        fs::create_dir(&sub).unwrap();
        assert_eq!(checkout_root(&text(&sub)).as_deref(), Some(wt.path.as_str()));
        assert_ne!(checkout_root(&wt.path), checkout_root(t.path()));
        assert_eq!(checkout_root("."), None);
        assert_eq!(checkout_root(&text(&sub.join("missing"))), None);
    }

    #[test]
    fn a_git_without_an_answer_does_not_disprove_the_repo() {
        let (t, plain) = (Temp::repo(), Temp::new());
        assert_eq!(repo_within(&t.0, Duration::ZERO).err().as_deref(), Some(GIT_UNAVAILABLE));
        assert_eq!(repo_within(&plain.0, Duration::ZERO).err().as_deref(), Some("not_a_git_repo"));
        assert!(repo_within(&t.0, QUERY_TIMEOUT).is_ok());
    }

    #[test]
    fn a_held_lock_is_waited_out_and_never_deleted() {
        let t = Temp::repo();
        let release = |lock: &Path| {
            thread::sleep(Duration::from_millis(150));
            fs::remove_file(lock).unwrap();
        };
        fs::write(t.0.join("new.txt"), "").unwrap();
        let index = t.0.join(".git/index.lock");
        fs::write(&index, "").unwrap();
        assert!(matches!(git_try(&t.0, &["add", "new.txt"], QUERY_TIMEOUT), Err(GitFail::Contended)));
        let added = thread::scope(|s| {
            s.spawn(|| release(&index));
            git_retry(&t.0, &["add", "new.txt"], QUERY_TIMEOUT)
        });
        assert!(added.is_some());
        assert_eq!(t.git(&["diff", "--cached", "--name-only"]), "new.txt");

        let refs = t.0.join(".git/refs/heads/nocap");
        fs::create_dir_all(&refs).unwrap();
        let (late, stuck) = (refs.join("late.lock"), refs.join("stuck.lock"));
        fs::write(&late, "").unwrap();
        fs::write(&stuck, "").unwrap();
        let wt = thread::scope(|s| {
            s.spawn(|| release(&late));
            create_with_slugs(t.path(), std::iter::once("late".to_owned()))
        });
        assert_eq!(wt.unwrap().branch.as_deref(), Some("nocap/late"));

        let started = Instant::now();
        assert!(create_with_slugs(t.path(), std::iter::once("stuck".to_owned())).is_err());
        assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
        assert!(stuck.is_file() && !t.0.join(WORKTREES_DIR).join("stuck").exists());
    }

    #[test]
    fn a_folder_outside_git_is_not_a_repo() {
        let t = Temp::new();
        assert_eq!(git_status(t.path()), not_a_repo());
        assert_eq!(git_status(&format!("{}/missing", t.path())), not_a_repo());
        assert_eq!(create_worktree(t.path(), None).unwrap_err(), "not_a_git_repo");
        assert_eq!(create_worktree(&format!("{}/missing", t.path()), None).unwrap_err(), "cwd_not_found");
    }

    #[test]
    fn a_repo_without_a_commit_has_nothing_to_branch_from() {
        let t = Temp::new();
        t.git(&["init", "--quiet"]);
        let s = git_status(t.path());
        assert!(s.is_git_repo && s.branch.is_some() && !s.is_worktree);
        assert_eq!((s.has_commits, s.dirty_files_known), (Some(false), Some(true)));
        assert_eq!(create_worktree(t.path(), None).unwrap_err(), "git_repo_has_no_commits");
        assert!(!t.0.join(WORKTREES_DIR).exists());
    }

    #[test]
    fn slugs_are_safe_bounded_and_distinct() {
        for hint in [None, Some(""), Some("../../etc"), Some("--force"), Some("한글 only")] {
            let s = slug(hint);
            assert!(["session-", "etc-", "force-", "only-"].iter().any(|p| s.starts_with(p)), "{s}");
        }
        let s = slug(Some("Fix the LOGIN bug!!  (again) and then some more words"));
        assert!(s.starts_with("fix-the-login-bug-again") && s.len() <= SLUG_MAX, "{s}");
        assert!(s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        assert!(!s.contains("--") && !s.starts_with('-'));
    }

    #[test]
    fn a_worktree_is_created_isolated_and_removed() {
        let t = Temp::repo();
        let before = t.git(&["rev-parse", "HEAD"]);
        let wt = create_worktree(t.path(), Some("Fix Login")).unwrap();
        let sl = Path::new(&wt.path).file_name().unwrap().to_str().unwrap().to_owned();
        assert!(sl.starts_with("fix-login-") && wt.is_nocap_managed);
        assert_eq!(wt.branch.as_deref(), Some(format!("nocap/{sl}").as_str()));
        assert_eq!(Path::new(&wt.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
        assert!(Path::new(&wt.path).join("README.md").is_file());
        assert_eq!((t.git(&["rev-parse", "HEAD"]), t.git(&["status", "--porcelain"])), (before, String::new()));
        assert_eq!(t.exclude_count(), 1);

        let main = git_status(t.path());
        assert!(main.is_git_repo && !main.is_worktree && main.dirty_files == 0);
        assert_eq!(main.repo_root.as_deref(), Some(t.path()));
        assert_eq!(main.worktrees.len(), 2);
        assert!(!main.worktrees[0].is_nocap_managed && main.worktrees[1] == wt);

        fs::write(Path::new(&wt.path).join("scratch.txt"), "wip").unwrap();
        let inside = git_status(&wt.path);
        assert!(inside.is_worktree && inside.repo_root == main.repo_root && inside.branch == wt.branch && inside.dirty_files == 1);
        assert_eq!(git_status(t.path()).dirty_files, 0);

        let second = create_worktree(&wt.path, Some("Fix Login")).unwrap();
        assert_ne!(second.path, wt.path);
        assert_eq!(Path::new(&second.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
        assert_eq!(t.exclude_count(), 1);

        remove_worktree(&wt.path).unwrap();
        remove_worktree(&second.path).unwrap();
        assert!(!Path::new(&wt.path).exists() && !Path::new(&second.path).exists());
        assert_eq!((t.git(&["branch", "--list", "nocap/*"]), t.git(&["status", "--porcelain"])), (String::new(), String::new()));
        assert_eq!(git_status(t.path()).worktrees.len(), 1);
        assert_eq!(remove_worktree(&wt.path).unwrap_err(), "worktree_not_found");
    }

    /// A repository that ignores `rules`, whatever the ignore file of the person running the test says.
    fn repo_ignoring(rules: &str) -> Temp {
        let t = Temp::repo();
        t.git(&["config", "core.excludesFile", "/dev/null"]);
        fs::write(t.0.join(".gitignore"), rules).unwrap();
        t.git(&["add", "."]);
        t.commit("ignore local files");
        fs::create_dir(t.0.join(".claude")).unwrap();
        t
    }

    #[test]
    fn local_claude_settings_reach_a_new_worktree_but_symlinks_do_not() {
        let (t, outside) = (repo_ignoring("settings.local.json\n"), Temp::new());
        let settings = t.0.join(LOCAL_SETTINGS);
        let copy = |t: &Temp| {
            let wt = create_worktree(t.path(), None).unwrap();
            assert_eq!(git_status(&wt.path).dirty_files, 0);
            let copied = Path::new(&wt.path).join(LOCAL_SETTINGS);
            let content = fs::symlink_metadata(&copied).is_ok().then(|| fs::read_to_string(&copied).unwrap());
            remove_worktree(&wt.path).unwrap();
            content
        };
        assert_eq!(copy(&t), None);
        fs::write(&settings, r#"{"permissions":{}}"#).unwrap();
        assert_eq!(copy(&t).as_deref(), Some(r#"{"permissions":{}}"#));
        fs::write(&settings, vec![b' '; LOCAL_SETTINGS_MAX as usize + 1]).unwrap();
        assert_eq!(copy(&t), None);

        let secret = outside.0.join("settings.local.json");
        fs::write(&secret, "secret").unwrap();
        fs::remove_file(&settings).unwrap();
        symlink(&secret, &settings).unwrap();
        assert_eq!(copy(&t), None);
        fs::remove_dir_all(t.0.join(".claude")).unwrap();
        symlink(&outside.0, t.0.join(".claude")).unwrap();
        assert_eq!(copy(&t), None);

        // A copy git does not ignore would make every new worktree look changed.
        let t = repo_ignoring("");
        fs::write(t.0.join(LOCAL_SETTINGS), "{}").unwrap();
        assert_eq!(copy(&t), None);
    }

    #[test]
    fn worktreeinclude_copies_only_plain_ignored_files_inside_the_repository() {
        use std::os::unix::fs::PermissionsExt;
        let (mut t, outside) = (repo_ignoring("*.env\n"), Temp::new());
        // One level down, so that `..` leads to a file that exists.
        let nested = outside.0.join("repo");
        fs::rename(&t.0, &nested).unwrap();
        t.0 = nested;
        fs::write(outside.0.join("up.env"), "outside").unwrap();
        fs::create_dir_all(t.0.join("app/config")).unwrap();
        for name in ["a.env", "app/config/b.env", "unlisted.env", "plain.txt", ".git/c.env"] {
            fs::write(t.0.join(name), name).unwrap();
        }
        fs::set_permissions(t.0.join("a.env"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(t.0.join("big.env"), vec![0; INCLUDED_MAX as usize + 1]).unwrap();
        symlink(outside.0.join("up.env"), t.0.join("link.env")).unwrap();
        symlink(&outside.0, t.0.join("linked")).unwrap();
        let absolute = t.0.join("unlisted.env");
        fs::write(t.0.join(INCLUDE_FILE), format!(
            "# local files\r\n\na.env\r\napp/config/b.env\nREADME.md\nplain.txt\nbig.env\nlink.env\nlinked/up.env\n../up.env\n.git/c.env\napp\nmissing.env\n{}\n",
            absolute.display(),
        )).unwrap();

        let wt = PathBuf::from(create_worktree(t.path(), None).unwrap().path);
        assert_eq!(fs::read_to_string(wt.join("a.env")).unwrap(), "a.env");
        assert_eq!(fs::metadata(wt.join("a.env")).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(wt.join("app/config/b.env")).unwrap(), "app/config/b.env");
        for name in ["unlisted.env", "plain.txt", "big.env", "link.env", "linked", "missing.env"] {
            assert!(fs::symlink_metadata(wt.join(name)).is_err(), "{name}");
        }
        assert!(!t.0.join(WORKTREES_DIR).join("up.env").exists());
        assert_eq!(git_status(&text(&wt)).dirty_files, 0);
        for bad in ["../a", "a/../b", "/a", "./a", ".git/config", "a/.GIT/config", ".nocap-worktrees/x/a"] {
            assert!(!is_plain_relative(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn a_merge_writes_real_lfs_content_while_a_new_worktree_keeps_pointers() {
        let t = Temp::repo();
        // Stands in for git-lfs: "pointer" is stored, "CONTENT" belongs in a checkout.
        t.git(&["config", "filter.lfs.clean", "sed s/CONTENT/pointer/"]);
        t.git(&["config", "filter.lfs.smudge", "sed s/pointer/CONTENT/"]);
        t.git(&["config", "filter.lfs.required", "true"]);
        fs::write(t.0.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        t.git(&["add", "."]);
        t.commit("track binaries with lfs");
        let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
        fs::write(inside.0.join("data.bin"), "CONTENT\n").unwrap();
        inside.git(&["add", "."]);
        inside.commit("data");
        assert_eq!(inside.git(&["cat-file", "blob", "HEAD:data.bin"]), "pointer");
        merge_worktree_into_base(&inside.0, None).unwrap();
        let data = t.0.join("data.bin");
        assert_eq!(fs::read_to_string(&data).unwrap(), "CONTENT\n");
        assert!(t.git(&["status", "--porcelain"]).is_empty());
        let fresh = create_worktree(t.path(), None).unwrap();
        assert_eq!(fs::read_to_string(Path::new(&fresh.path).join("data.bin")).unwrap(), "pointer\n");

        // An aborted merge puts the real content back too.
        fs::write(inside.0.join("data.bin"), "CONTENT two\n").unwrap();
        for (repo, side) in [(&t, "ours\n"), (&inside, "theirs\n")] {
            fs::write(repo.0.join("README.md"), side).unwrap();
            repo.git(&["add", "."]);
            repo.commit(side.trim());
        }
        let err = merge_worktree_into_base(&inside.0, None).unwrap_err();
        assert!(err.starts_with("merge_conflict: README.md;"), "{err}");
        assert_eq!(fs::read_to_string(&data).unwrap(), "CONTENT\n");
    }

    #[test]
    fn remove_works_under_a_korean_repository_path() {
        let mut t = Temp::repo();
        let parent = Temp::new();
        let nfd = icu_normalizer::DecomposingNormalizer::new_nfd().normalize("샘플 폴더");
        let korean = parent.0.join(nfd.as_ref());
        fs::rename(&t.0, &korean).unwrap();
        t.0 = korean;
        let wt = create_worktree(t.path(), None).unwrap();
        remove_worktree(&wt.path).unwrap();
        assert!(!Path::new(&wt.path).exists());
        assert!(t.git(&["branch", "--list", "nocap/*"]).is_empty());
    }

    #[test]
    fn switched_agent_branch_is_reattached_for_merge_and_discard() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), Some("agent")).unwrap();
        let inside = Temp(PathBuf::from(&wt.path));
        inside.git(&["switch", "-c", "agent-topic"]);
        fs::write(inside.0.join("feature.txt"), "feature\n").unwrap();
        inside.git(&["add", "."]);
        inside.commit("agent work");
        let tip = inside.git(&["rev-parse", "HEAD"]);
        let merged = merge_worktree_into_base(&inside.0, None).unwrap();
        assert_eq!(merged.merged_branch, wt.branch.unwrap());
        assert_eq!(inside.git(&["branch", "--show-current"]), merged.merged_branch);
        assert_eq!(inside.git(&["rev-parse", "HEAD"]), tip);
        assert!(t.0.join("feature.txt").is_file());
        inside.git(&["switch", "agent-topic"]);
        remove_worktree_force(&wt.path).unwrap();
        assert!(!inside.0.exists());
        assert_eq!(t.git(&["rev-parse", "agent-topic"]), tip);
    }

    #[test]
    fn switched_branch_cannot_overwrite_divergent_work() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        let inside = Temp(PathBuf::from(&wt.path));
        inside.commit("nocap work");
        let tip = inside.git(&["rev-parse", "HEAD"]);
        inside.git(&["switch", "-c", "unrelated", "HEAD~1"]);
        inside.commit("other work");
        assert!(merge_worktree_into_base(&inside.0, None).is_err());
        assert!(remove_worktree_force(&wt.path).is_err());
        assert_eq!(inside.git(&["branch", "--show-current"]), "unrelated");
        assert_eq!(inside.git(&["rev-parse", &wt.branch.unwrap()]), tip);
    }

    #[tokio::test]
    async fn protected_bot_paths_are_neither_orphans_nor_deletable() {
        let t = Temp::repo();
        let live = create_worktree(t.path(), Some("Running bot")).unwrap();
        let pending = create_worktree(t.path(), Some("Review")).unwrap();
        let orphan = create_worktree(t.path(), Some("Orphan")).unwrap();
        let manager = super::super::HarnessManager::with_binaries("unused", "unused", "unused");
        let (cwd, review) = (t.path().to_owned(), PathBuf::from(&pending.path));
        manager.set_protected_worktrees_provider(std::sync::Arc::new(move || {
            worktrees_for_hint(&cwd, "Running bot").into_iter().chain([review.clone()]).collect()
        }));
        let listed = manager.clone().list_managed_worktrees(&t.0).await.unwrap();
        for wt in [live, pending] {
            let entry = listed.iter().find(|w| w.path == wt.path).unwrap();
            assert!(!entry.orphan && entry.thread_id.is_none());
            let sub = Path::new(&wt.path).join("nested");
            fs::create_dir(&sub).unwrap();
            assert_eq!(manager.remove_unprotected_worktree(sub.to_str().unwrap()).unwrap_err(), "worktree_protected");
            assert!(sub.is_dir());
        }
        assert_eq!(manager.prune_orphan_worktrees(&t.0).await.unwrap(), [orphan.path]);
    }

    #[test]
    fn prune_keeps_clean_unmerged_work_until_merged() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        let inside = Temp(PathBuf::from(&wt.path));
        inside.commit("unmerged");
        assert!(prune_orphan_worktrees(&t.0, &HashMap::new()).unwrap().is_empty());
        assert!(inside.0.is_dir());
        merge_worktree_into_base(&inside.0, None).unwrap();
        assert_eq!(prune_orphan_worktrees(&t.0, &HashMap::new()).unwrap(), [wt.path]);
    }

    #[test]
    fn a_branch_with_commits_outlives_its_worktree() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        let inside = Temp(PathBuf::from(&wt.path));
        fs::write(inside.0.join("work.txt"), "done").unwrap();
        inside.git(&["add", "."]);
        inside.commit("work");
        let branch = wt.branch.clone().unwrap();
        std::mem::forget(inside);
        remove_worktree(&wt.path).unwrap();
        assert!(!Path::new(&wt.path).exists());
        assert!(t.git(&["branch", "--list", &branch]).contains(&branch));
    }

    #[test]
    fn checkout_uses_the_open_parent_after_a_rename() {
        let t = Temp::repo();
        let parent = t.0.join(WORKTREES_DIR);
        ensure_directory(&parent).unwrap();
        let dir = fs::OpenOptions::new().read(true).custom_flags(DIRECTORY_NOFOLLOW).open(&parent).unwrap();
        t.git(&["branch", "nocap/fixture"]);
        let moved = t.0.join("moved");
        fs::rename(&parent, &moved).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(!same_directory(&dir, &parent));
        add_in_parent(&dir, &t.0.join(".git"), "fixture", "nocap/fixture").unwrap();
        assert!(moved.join("fixture/README.md").is_file());
        assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
    }

    #[test]
    fn parallel_creations_never_collide() {
        let t = Temp::repo();
        let start = std::sync::Barrier::new(6);
        let made: Vec<_> = thread::scope(|s| {
            let jobs: Vec<_> = (0..6)
                .map(|_| s.spawn(|| {
                    start.wait();
                    let names = std::iter::once("same-name-00000000".into())
                        .chain(std::iter::repeat_with(|| slug(Some("same name"))));
                    create_with_slugs(t.path(), names).unwrap()
                }))
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let live = git_status(t.path()).worktrees;
        assert_eq!(live.len(), made.len() + 1);
        for wt in made {
            assert!(live.contains(&wt) && Path::new(&wt.path).join("README.md").is_file());
            assert_eq!(git(Path::new(&wt.path), &["branch", "--show-current"], QUERY_TIMEOUT), wt.branch);
        }
        assert_eq!(t.exclude_count(), 1);
    }

    #[test]
    fn status_counts_untracked_files_and_reports_an_unreadable_index() {
        let t = Temp::repo();
        fs::create_dir(t.0.join("untracked")).unwrap();
        for name in ["a", "b"] {
            fs::write(t.0.join("untracked").join(name), "").unwrap();
        }
        let s = git_status(t.path());
        assert_eq!((s.dirty_files, s.dirty_files_known, s.has_commits), (2, Some(true), Some(true)));
        fs::write(t.0.join(".git/index"), b"corrupt index").unwrap();
        let s = git_status(t.path());
        assert!(s.is_git_repo && s.dirty_files_known == Some(false) && s.has_commits == Some(true));
    }

    #[test]
    fn checkout_root_and_session_subdirectory_both_resolve_for_removal() {
        let t = Temp::repo();
        let sub = t.0.join("src/nested");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("tracked"), "").unwrap();
        t.git(&["add", "src"]);
        t.commit("add subdirectory");
        for by_root in [true, false] {
            let wt = create_worktree(sub.to_str().unwrap(), None).unwrap();
            let root = Path::new(wt.worktree_root.as_deref().unwrap());
            assert_eq!(root.parent().unwrap(), t.0.join(WORKTREES_DIR));
            assert_eq!(Path::new(&wt.path), root.join("src/nested"));
            assert!(Path::new(&wt.path).join("tracked").is_file());
            remove_worktree(if by_root { root.to_str().unwrap() } else { &wt.path }).unwrap();
            assert!(!root.exists() && t.git(&["branch", "--list", "nocap/*"]).is_empty());
        }
    }

    #[test]
    fn occupied_names_survive_retry() {
        let t = Temp::repo();
        let occupied = t.0.join(WORKTREES_DIR).join("occupied-path");
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("keep"), "mine").unwrap();
        t.git(&["branch", "nocap/occupied-branch"]);
        let names = ["occupied-path", "occupied-branch", "available"].into_iter().map(str::to_owned);
        let wt = create_with_slugs(t.path(), names).unwrap();
        assert_eq!(wt.branch.as_deref(), Some("nocap/available"));
        assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"mine");
        assert_eq!(t.git(&["rev-parse", "nocap/occupied-branch"]), t.git(&["rev-parse", "HEAD"]));
        assert!(!t.0.join(WORKTREES_DIR).join("occupied-branch").exists());
    }

    #[test]
    fn symlinked_parent_or_exclude_is_refused() {
        let (t, outside) = (Temp::repo(), Temp::new());
        let target = outside.0.join("exclude");
        fs::write(&target, "preserve me").unwrap();
        let parent = t.0.join(WORKTREES_DIR);
        symlink(&outside.0, &parent).unwrap();
        assert!(create_worktree(t.path(), None).is_err());
        assert_eq!(fs::read_dir(&outside.0).unwrap().count(), 1);
        fs::remove_file(parent).unwrap();

        let info = t.0.join(".git/info");
        fs::rename(&info, t.0.join(".git/original-info")).unwrap();
        symlink(&outside.0, &info).unwrap();
        assert!(create_worktree(t.path(), None).is_err());
        fs::remove_file(&info).unwrap();
        fs::create_dir(&info).unwrap();
        symlink(&target, info.join("exclude")).unwrap();
        assert!(create_worktree(t.path(), None).is_err());
        assert_eq!(fs::read(target).unwrap(), b"preserve me");
        assert!(t.git(&["branch", "--list", "nocap/*"]).is_empty());
    }

    #[test]
    fn exclude_appends_an_exact_effective_root_rule() {
        let t = Temp::repo();
        let file = t.0.join(".git/info/exclude");
        for prev in [" /.nocap-worktrees/", ".nocap-worktrees/", "/.nocap-worktrees/\n!/.nocap-worktrees/"] {
            fs::write(&file, prev).unwrap();
            exclude(&t.0.join(".git")).unwrap();
            exclude(&t.0.join(".git")).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("{prev}\n/.nocap-worktrees/\n"));
        }
    }

    #[test]
    fn escaping_tracked_prefix_rolls_back_only_the_new_checkout() {
        let (t, outside) = (Temp::repo(), Temp::new());
        let sub = t.0.join("src");
        symlink(&outside.0, &sub).unwrap();
        t.git(&["add", "src"]);
        t.commit("track symlink");
        fs::remove_file(&sub).unwrap();
        fs::create_dir(&sub).unwrap();
        let keep = create_worktree(t.path(), None).unwrap();
        assert_eq!(create_worktree(sub.to_str().unwrap(), None).unwrap_err(), "worktree_create_failed");
        assert_eq!(git_status(t.path()).worktrees.len(), 2);
        assert_eq!(t.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads/nocap"]), keep.branch.unwrap());
        assert!(Path::new(&keep.path).is_dir() && outside.0.is_dir());
    }

    #[test]
    fn foreign_branch_or_primary_repository_is_refused_before_deletion() {
        let (t, other) = (Temp::repo(), Temp::repo());
        t.git(&["branch", "nocap/mine"]); // coincidental name, never checked out here
        for (owner, sl, branch) in [(&t, "mine", "personal"), (&other, "foreign", "nocap/foreign")] {
            let path = t.0.join(WORKTREES_DIR).join(sl);
            owner.git(&["worktree", "add", "--quiet", "-b", branch, path.to_str().unwrap(), "HEAD"]);
            let sub = path.join("local");
            fs::create_dir(&sub).unwrap();
            fs::write(sub.join("valuable"), "keep").unwrap();
            assert_eq!(remove_worktree(sub.to_str().unwrap()).unwrap_err(), "not_a_nocap_worktree");
            assert!(sub.join("valuable").is_file());
            assert!(!git_status(owner.path()).worktrees.iter().find(|w| w.path == text(&path)).unwrap().is_nocap_managed);
        }
    }

    #[test]
    fn separate_git_directory_never_becomes_a_checkout_parent() {
        let (t, elsewhere) = (Temp::repo(), Temp::new());
        let metadata = elsewhere.0.join("metadata");
        t.git(&["init", "--quiet", "--separate-git-dir", metadata.to_str().unwrap()]);
        let first = create_worktree(t.path(), None).unwrap();
        let second = create_worktree(&first.path, None).unwrap();
        for wt in [&first, &second] {
            assert_eq!(Path::new(&wt.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
            assert_eq!(git_status(&wt.path).repo_root.as_deref(), Some(t.path()));
            remove_worktree(&wt.path).unwrap();
        }
        t.git(&["config", "core.worktree", t.path()]);
        let linked = elsewhere.0.join("linked");
        t.git(&["worktree", "add", "--quiet", "--detach", linked.to_str().unwrap(), "HEAD"]);
        let wt = create_worktree(linked.to_str().unwrap(), None).unwrap();
        assert_eq!(Path::new(&wt.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
        assert!(!linked.join(WORKTREES_DIR).exists() && !metadata.join(WORKTREES_DIR).exists());
    }

    #[test]
    fn bare_repository_has_no_primary_checkout() {
        let (t, outside) = (Temp::repo(), Temp::new());
        let (bare, linked) = (outside.0.join("bare"), outside.0.join("linked"));
        t.git(&["clone", "--bare", "--quiet", t.path(), bare.to_str().unwrap()]);
        assert!(Command::new("git")
            .args(["--git-dir", bare.to_str().unwrap(), "worktree", "add", "--detach", linked.to_str().unwrap(), "HEAD"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap()
            .success());
        for cwd in [&bare, &linked] {
            assert_eq!(create_worktree(cwd.to_str().unwrap(), None).unwrap_err(), "not_a_git_repo");
            assert!(!cwd.join(WORKTREES_DIR).exists());
        }
    }

    #[test]
    fn removal_is_refused_outside_the_worktrees_folder() {
        let (t, foreign, lookalike) = (Temp::repo(), Temp::new(), Temp::new());
        let wt = create_worktree(t.path(), None).unwrap();
        let elsewhere = foreign.0.join("elsewhere");
        t.git(&["worktree", "add", "--quiet", "-b", "mine", elsewhere.to_str().unwrap(), "HEAD"]);
        let plain = lookalike.0.join(WORKTREES_DIR).join("plain");
        let own = t.0.join(WORKTREES_DIR).join("own-repo");
        fs::create_dir_all(&plain).unwrap();
        fs::create_dir_all(&own).unwrap();
        git(&own, &["init", "--quiet"], CHECKOUT_TIMEOUT).unwrap();
        let link = t.0.join(WORKTREES_DIR).join("link");
        symlink(&elsewhere, &link).unwrap();
        let (escape, nested) = (format!("{}/../..", wt.path), format!("{}/README.md", wt.path));
        for p in [
            t.path(), "/", "~", "", &escape, &nested,
            t.0.join(WORKTREES_DIR).to_str().unwrap(), elsewhere.to_str().unwrap(),
            plain.to_str().unwrap(), own.to_str().unwrap(), link.to_str().unwrap(),
        ] {
            let err = remove_worktree(p).unwrap_err();
            assert!(err == "not_a_nocap_worktree" || err == "worktree_not_found", "{p}: {err}");
        }
        assert_eq!(remove_worktree(&format!("{}/missing", t.path())).unwrap_err(), "worktree_not_found");
        assert!(t.0.join("README.md").is_file() && elsewhere.join("README.md").is_file());
        assert!(plain.is_dir() && own.join(".git").is_dir() && Path::new(&wt.path).is_dir());
        assert_eq!(git_status(t.path()).worktrees.len(), 3);
        remove_worktree(&wt.path).unwrap();
    }

    #[test]
    fn orphans_are_listed_and_only_clean_ones_pruned() {
        let t = Temp::repo();
        let (live, clean, dirty) = (create_worktree(t.path(), Some("live")).unwrap(), create_worktree(t.path(), None).unwrap(), create_worktree(t.path(), None).unwrap());
        fs::write(Path::new(&dirty.path).join("wip.txt"), "keep me").unwrap();
        let active = HashMap::from([(PathBuf::from(&live.path).join("sub"), "thread-1".to_owned())]);
        let listed = list_managed_worktrees(&t.0, &active).unwrap();
        let by = |p: &str| listed.iter().find(|w| w.path == p).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!((by(&live.path).orphan, by(&live.path).thread_id.as_deref()), (false, Some("thread-1")));
        assert_eq!((by(&clean.path).orphan, by(&clean.path).dirty_files), (true, 0));
        assert_eq!((by(&dirty.path).orphan, by(&dirty.path).dirty_files), (true, 1));
        assert_eq!(by(&clean.path).branch, clean.branch.clone().unwrap());
        assert_eq!(prune_orphan_worktrees(Path::new(&live.path), &active).unwrap(), vec![clean.path.clone()]);
        assert!(!Path::new(&clean.path).exists() && Path::new(&dirty.path).join("wip.txt").is_file() && Path::new(&live.path).is_dir());
        assert_eq!(list_managed_worktrees(&t.0, &HashMap::new()).unwrap().len(), 2);
    }

    #[test]
    fn merge_returns_to_the_linked_checkout_where_the_work_started() {
        let main = Temp::repo();
        main.git(&["branch", "-M", "main"]);
        let before = main.git(&["rev-parse", "HEAD"]);
        let feature = Temp::new();
        main.git(&["worktree", "add", "-b", "feature", feature.path()]);
        fs::write(feature.0.join("unfinished.txt"), "WIP").unwrap();
        feature.git(&["add", "."]);
        feature.commit("feature WIP");
        let inside = Temp(create_worktree(feature.path(), Some("수정")).unwrap().path.into());
        fs::write(inside.0.join("fix.txt"), "fix").unwrap();
        inside.git(&["add", "."]);
        inside.commit("fix");
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap().base_branch, "feature");
        assert!(feature.0.join("fix.txt").is_file());
        assert_eq!(main.git(&["rev-parse", "HEAD"]), before);
        assert!(!main.0.join("unfinished.txt").exists() && !main.0.join("fix.txt").exists());
        fs::remove_dir_all(&feature.0).unwrap();
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "base_branch_not_checked_out: check out feature first");
    }

    #[test]
    fn merge_waits_for_the_original_branch_and_checks_the_start_of_legacy_work() {
        let t = Temp::repo();
        t.git(&["branch", "-M", "main"]);
        t.git(&["checkout", "-b", "feature"]);
        fs::write(t.0.join("unfinished.txt"), "WIP").unwrap();
        t.git(&["add", "."]);
        t.commit("feature WIP");
        let wt = create_worktree(t.path(), None).unwrap();
        let key = format!("branch.{}.nocap-merge-base", wt.branch.unwrap());
        let inside = Temp(wt.path.into());
        fs::write(inside.0.join("fix.txt"), "fix").unwrap();
        inside.git(&["add", "."]);
        inside.commit("fix");
        t.git(&["checkout", "main"]);
        let before = t.git(&["rev-parse", "main"]);
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "base_branch_not_checked_out: check out feature first");
        t.git(&["config", "--unset", &key]);
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "base_branch_unknown");
        assert_eq!(t.git(&["rev-parse", "main"]), before);
        t.git(&["config", &key, "feature"]);
        t.git(&["checkout", "feature"]);
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap().base_branch, "feature");
        assert!(t.0.join("fix.txt").is_file());
    }

    #[test]
    fn deleted_starting_branch_can_fall_back_to_main_after_integration() {
        let t = Temp::repo();
        t.git(&["branch", "-M", "main"]);
        t.git(&["checkout", "-b", "feature"]);
        fs::write(t.0.join("feature.txt"), "feature").unwrap();
        t.git(&["add", "."]);
        t.commit("feature");
        let wt = create_worktree(t.path(), None).unwrap();
        assert_eq!(t.git(&["config", "--get", &format!("branch.{}.nocap-merge-base", wt.branch.unwrap())]), "feature");
        let inside = Temp(wt.path.into());
        fs::write(inside.0.join("fix.txt"), "fix").unwrap();
        inside.git(&["add", "."]);
        inside.commit("fix");
        t.git(&["checkout", "main"]);
        t.git(&["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid", "merge", "--ff-only", "feature"]);
        t.git(&["branch", "-d", "feature"]);
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap().base_branch, "main");
        assert!(t.0.join("fix.txt").is_file());
    }

    #[test]
    fn merge_preserves_ignored_settings_before_clean_and_conflicting_merges() {
        for conflict in [false, true] {
            let t = Temp::repo();
            fs::write(t.0.join(".gitignore"), "local.json\n").unwrap();
            t.git(&["add", "."]);
            t.commit("ignore local settings");
            fs::write(t.0.join("local.json"), "my settings").unwrap();
            let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
            fs::write(inside.0.join(".gitignore"), "").unwrap();
            fs::write(inside.0.join("local.json"), "agent settings").unwrap();
            if conflict {
                fs::write(t.0.join("README.md"), "ours").unwrap();
                fs::write(inside.0.join("README.md"), "theirs").unwrap();
                t.git(&["add", "."]);
                t.commit("ours");
            }
            inside.git(&["add", "."]);
            inside.commit("theirs");
            let before = t.git(&["rev-parse", "HEAD"]);
            assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "would_overwrite_ignored: local.json; nothing was merged");
            assert_eq!(fs::read_to_string(t.0.join("local.json")).unwrap(), "my settings");
            assert_eq!(t.git(&["rev-parse", "HEAD"]), before);
            assert!(t.git(&["status", "--porcelain"]).is_empty());
        }
    }

    #[test]
    fn merge_refuses_to_replace_an_ignored_folder_with_a_file() {
        for tracked in [false, true] {
            let t = Temp::repo();
            fs::write(t.0.join(".gitignore"), "out/\n").unwrap();
            fs::create_dir(t.0.join("out")).unwrap();
            if tracked {
                fs::write(t.0.join("out/app"), "app").unwrap();
                t.git(&["add", "-f", "out/app"]);
            }
            t.git(&["add", "."]);
            t.commit("ignore output");
            fs::write(t.0.join("out/settings"), "local").unwrap();
            let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
            if tracked { fs::remove_dir_all(inside.0.join("out")).unwrap(); }
            fs::write(inside.0.join("out"), "file").unwrap();
            inside.git(&["add", "."]);
            inside.commit("new file");
            assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "would_overwrite_ignored: out; nothing was merged");
            assert_eq!(fs::read_to_string(t.0.join("out/settings")).unwrap(), "local");
        }
    }

    #[test]
    fn merge_refuses_to_move_a_new_file_over_an_ignored_one_in_a_renamed_folder() {
        let t = Temp::repo();
        fs::create_dir(t.0.join("config")).unwrap();
        for name in ["a", "b"] {
            fs::write(t.0.join("config").join(name), format!("{name}\n").repeat(9)).unwrap();
        }
        fs::write(t.0.join(".gitignore"), "local.json\n").unwrap();
        t.git(&["add", "."]);
        t.commit("seed");
        fs::write(t.0.join("config/local.json"), "my settings").unwrap();
        let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
        fs::write(inside.0.join(".gitignore"), "").unwrap();
        fs::write(inside.0.join("config/local.json"), "agent settings").unwrap();
        inside.git(&["add", "."]);
        inside.commit("agent settings");
        t.git(&["mv", "config", "settings"]);
        t.commit("rename the folder");
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "would_overwrite_ignored: settings/local.json; nothing was merged");
        assert_eq!(fs::read_to_string(t.0.join("settings/local.json")).unwrap(), "my settings");
    }

    #[test]
    fn merge_allows_untouched_untracked_paths_case_renames_and_new_nested_files() {
        let t = Temp::repo();
        for dir in ["src", "docs"] {
            fs::create_dir(t.0.join(dir)).unwrap();
            fs::write(t.0.join(dir).join("old"), "old").unwrap();
        }
        fs::write(t.0.join("local"), "original").unwrap();
        t.git(&["add", "."]);
        t.commit("seed");
        let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
        t.git(&["rm", "--cached", "local"]);
        fs::write(t.0.join(".gitignore"), "local\n").unwrap();
        fs::write(t.0.join("local"), "mine").unwrap();
        t.git(&["add", ".gitignore"]);
        t.commit("untrack local");
        inside.git(&["mv", "README.md", "tmp.md"]);
        inside.git(&["mv", "tmp.md", "readme.md"]);
        fs::remove_dir_all(inside.0.join("docs")).unwrap();
        for name in ["docs", "src/new", "src/새 문서 [id].tsx"] {
            fs::write(inside.0.join(name), "new").unwrap();
        }
        inside.git(&["add", "."]);
        inside.commit("new files");
        merge_worktree_into_base(&inside.0, None).unwrap();
        assert_eq!(fs::read_to_string(t.0.join("local")).unwrap(), "mine");
        assert!(t.git(&["ls-files"]).lines().any(|p| p == "readme.md"));
        assert!(t.0.join("src/new").is_file() && t.0.join("src/새 문서 [id].tsx").is_file() && t.0.join("docs").is_file());
    }

    #[test]
    fn merge_conflicts_show_korean_paths() {
        let t = Temp::repo();
        let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
        for (repo, side) in [(&t, "ours"), (&inside, "theirs")] {
            fs::write(repo.0.join("한글 문서.md"), side).unwrap();
            repo.git(&["add", "."]);
            repo.commit(side);
        }
        let err = merge_worktree_into_base(&inside.0, None).unwrap_err();
        assert!(err.starts_with("merge_conflict: 한글 문서.md;"), "{err}");
    }

    #[test]
    fn concurrent_merges_cannot_share_a_destination_checkout() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        let inside = Temp(wt.path.into());
        fs::write(inside.0.join("new"), "new").unwrap();
        inside.git(&["add", "."]);
        inside.commit("change");
        let other_merge = fs::File::open(&t.0).unwrap();
        other_merge.lock().unwrap();
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "merge_failed");
        assert!(!t.0.join("new").exists());
        drop(other_merge);
        merge_worktree_into_base(&inside.0, None).unwrap();
        assert!(t.0.join("new").exists());
    }

    #[test]
    fn a_clean_pending_merge_belongs_to_the_user() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        let inside = Temp(wt.path.into());
        fs::write(inside.0.join("new"), "new").unwrap();
        inside.git(&["add", "."]);
        inside.commit("change");
        fs::write(t.0.join(".git/index.lock"), []).unwrap();
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "merge_failed");
        fs::remove_file(t.0.join(".git/index.lock")).unwrap();
        t.git(&["-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
            "merge", "--no-ff", "--no-commit", "-s", "ours", wt.branch.as_deref().unwrap()]);
        assert!(t.git(&["status", "--porcelain"]).is_empty());
        let pending = t.git(&["rev-parse", "--verify", "MERGE_HEAD"]);
        assert!(merge_worktree_into_base(&inside.0, None).is_err());
        assert_eq!(t.git(&["rev-parse", "--verify", "MERGE_HEAD"]), pending);
    }

    #[test]
    fn signing_failure_aborts_without_an_unsigned_merge() {
        use std::os::unix::fs::PermissionsExt;
        let t = Temp::repo();
        let inside = Temp(create_worktree(t.path(), None).unwrap().path.into());
        fs::write(inside.0.join("new"), "new").unwrap();
        inside.git(&["add", "."]);
        inside.commit("change");
        let gpg = t.0.join(".git/failing-gpg");
        fs::write(&gpg, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&gpg, fs::Permissions::from_mode(0o700)).unwrap();
        t.git(&["config", "commit.gpgsign", "true"]);
        t.git(&["config", "gpg.program", gpg.to_str().unwrap()]);
        let before = t.git(&["rev-parse", "HEAD"]);
        let err = merge_worktree_into_base(&inside.0, None).unwrap_err();
        assert!(err.starts_with("merge_signing_failed:"), "{err}");
        assert_eq!(t.git(&["rev-parse", "HEAD"]), before);
        assert!(t.git(&["status", "--porcelain"]).is_empty());
        assert!(!t.0.join(".git/MERGE_HEAD").exists());

        // An edit to an incoming file during signing prevents Git from rolling it back.
        fs::write(&gpg, "#!/bin/sh\necho 'edited while signing' > new\nexit 1\n").unwrap();
        assert_eq!(merge_worktree_into_base(&inside.0, None).unwrap_err(), "merge_abort_failed");
        assert!(t.0.join(".git/MERGE_HEAD").exists());
        assert_eq!(fs::read_to_string(t.0.join("new")).unwrap(), "edited while signing\n");
    }

    #[test]
    fn merge_refuses_dirt_merges_cleanly_and_aborts_conflicts() {
        let t = Temp::repo();
        let base = t.git(&["branch", "--show-current"]);
        let wt = create_worktree(t.path(), None).unwrap();
        let (inside, branch) = (Temp(PathBuf::from(&wt.path)), wt.branch.clone().unwrap());
        assert!(merge_worktree_into_base(&inside.0, None).unwrap().message.contains("already contains"));
        fs::write(inside.0.join("feature.txt"), "feature\n").unwrap();
        assert!(merge_worktree_into_base(&inside.0, None).unwrap_err().starts_with("worktree_dirty"));
        inside.git(&["add", "."]);
        inside.commit("feature");
        fs::write(t.0.join("scratch.txt"), "local").unwrap();
        assert!(merge_worktree_into_base(&inside.0, Some(&base)).unwrap_err().starts_with("base_dirty"));
        fs::remove_file(t.0.join("scratch.txt")).unwrap();
        assert_eq!(merge_worktree_into_base(&inside.0, Some("nope")).unwrap_err(), "base_branch_not_checked_out: check out nope first");
        let out = merge_worktree_into_base(&inside.0, None).unwrap();
        assert_eq!((out.merged_branch.as_str(), out.base_branch.as_str()), (branch.as_str(), base.as_str()));
        assert!(t.0.join("feature.txt").is_file() && out.message.starts_with(&format!("Merge {branch} into {base}")));

        for (repo, side) in [(&t, "ours"), (&inside, "theirs")] {
            fs::write(repo.0.join("README.md"), format!("{side}\n")).unwrap();
            repo.git(&["add", "."]);
            repo.commit(side);
        }
        let before = t.git(&["rev-parse", "HEAD"]);
        let err = merge_worktree_into_base(&inside.0, None).unwrap_err();
        assert!(err.starts_with("merge_conflict: README.md"), "{err}");
        assert_eq!((t.git(&["rev-parse", "HEAD"]), t.git(&["status", "--porcelain"])), (before, String::new()));
        std::mem::forget(inside);
        remove_worktree(&wt.path).unwrap();
    }
}
