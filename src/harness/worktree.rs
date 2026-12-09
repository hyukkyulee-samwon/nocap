//! Orca-style Git worktree isolation. Every nocap-made worktree lives in
//! `<repo_root>/.nocap-worktrees/<slug>` on its own `nocap/<slug>` branch, and that
//! folder is the only place this module ever deletes from.
//!
//! Everything here blocks on `git`. Call it from `spawn_blocking`.

use chat_protocol::{GitStatusInfo, GitWorktreeInfo};
use std::{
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
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

/// The folder inside a repository that holds nocap's worktrees.
pub const WORKTREES_DIR: &str = ".nocap-worktrees";
const BRANCH_PREFIX: &str = "nocap/";
/// Long enough for a cold disk, short enough that a stuck `git` never stalls a caller.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// A checkout of a large repository takes a while, but still not forever.
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(60);
/// The slug with its random suffix. It names a folder and a branch.
const SLUG_MAX: usize = 32;
const SUFFIX_LEN: usize = 8;

type Result<T> = std::result::Result<T, String>;

/// Reject bare repositories (including planted `HEAD`+`objects`+`refs` layouts inside
/// non-git folders or subdirectories of a parent repo) before spawning `git`, so the
/// protection holds even on Git versions older than 2.38 that ignore `safe.bareRepository`.
fn is_git_dir_layout(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

fn has_non_bare_git_root(dir: &Path) -> bool {
    let Ok(canonical_dir) = dir.canonicalize() else {
        return false;
    };
    for ancestor in canonical_dir.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_file() || (dot_git.is_dir() && is_git_dir_layout(&dot_git)) {
            return true;
        }
        if is_git_dir_layout(ancestor) {
            return false;
        }
    }
    false
}

/// Run `git -C <dir> <args>` and return its stdout. A `git` that outlives `limit` is killed.
fn git(dir: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut command = git_command();
    command.arg("-C").arg(dir).args(args);
    run_git(command, limit)
}

fn git_command() -> Command {
    let mut command = Command::new(if Path::new("/usr/bin/git").exists() {
        "/usr/bin/git"
    } else {
        "git"
    });
    #[cfg(test)]
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "safe.bareRepository=explicit",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.smudge=cat",
            "-c",
            "filter.lfs.required=false",
        ])
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_EXEC_PATH")
        // Never wait for a credential or an editor, and never touch the index for a query.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

fn run_git(mut command: Command, limit: Duration) -> Option<String> {
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on the side, so a chatty `git` cannot fill the pipe and block its own exit.
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()?.ok()?;
    status.success().then(|| {
        String::from_utf8_lossy(&out)
            .trim_end_matches(['\n', '\r'])
            .to_owned()
    })
}

fn expand(path: &str) -> PathBuf {
    match (Path::new(path).strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The repository a folder belongs to.
struct Repo {
    /// The main working tree. A linked worktree reports the repository it hangs off.
    root: PathBuf,
    /// The `.git` directory all of the repository's worktrees share.
    common_dir: PathBuf,
    /// The checkout containing the requested folder.
    toplevel: PathBuf,
    worktrees: Vec<GitWorktreeInfo>,
}

fn git_path(cwd: &Path, flag: &str) -> Option<PathBuf> {
    cwd.join(git(cwd, &["rev-parse", flag], QUERY_TIMEOUT)?)
        .canonicalize()
        .ok()
}

fn repo(cwd: &Path) -> Option<Repo> {
    if !has_non_bare_git_root(cwd) {
        return None;
    }
    let toplevel = git_path(cwd, "--show-toplevel")?;
    let common_dir = git_path(cwd, "--git-common-dir")?;
    let listing = git(
        cwd,
        &["worktree", "list", "--porcelain", "-z"],
        QUERY_TIMEOUT,
    )?;
    let mut entries = listing.split("\0\0").filter(|record| !record.is_empty());
    let main = entries.next()?;
    if main.split('\0').any(|field| field == "bare") {
        return None;
    }
    let listed = Path::new(main.split('\0').next()?.strip_prefix("worktree ")?);
    let root = if git_path(cwd, "--git-dir")? == common_dir {
        toplevel.clone()
    } else {
        // Some Git versions list the metadata directory for submodules and
        // --separate-git-dir. Verify the main checkout against the shared gitdir.
        let primary = |candidate: &Path| -> Option<PathBuf> {
            let path = candidate.canonicalize().ok()?;
            (path.join(".git").exists()
                && git_path(&path, "--git-dir")? == common_dir
                && git_path(&path, "--show-toplevel")? == path)
                .then_some(path)
        };
        primary(listed)
            .or_else(|| {
                let configured = git(
                    cwd,
                    &["config", "--path", "--get", "core.worktree"],
                    QUERY_TIMEOUT,
                )?;
                primary(&common_dir.join(configured))
            })
            .or_else(|| {
                // A linked checkout under the main tree can also locate it through
                // its ancestors, even when Git stored no reverse link to it.
                toplevel.ancestors().skip(1).find_map(primary)
            })?
    };
    let parent = root.join(WORKTREES_DIR);
    let valid_parent = real_directory(&parent);
    let mut worktrees = Vec::new();
    for (i, entry) in std::iter::once(main).chain(entries).enumerate() {
        let mut fields = entry.split('\0');
        let listed = Path::new(fields.next()?.strip_prefix("worktree ")?);
        let path = if i == 0 {
            root.clone()
        } else {
            canonical(listed)
        };
        let branch = fields
            .find_map(|f| f.strip_prefix("branch refs/heads/"))
            .map(str::to_owned);
        let is_nocap_managed = i != 0
            && valid_parent
            && listed.parent() == Some(&parent)
            && real_directory(listed)
            && path.parent() == Some(&parent)
            && branch
                .as_deref()
                .and_then(|b| b.strip_prefix(BRANCH_PREFIX))
                .is_some_and(|slug| Some(slug) == path.file_name().and_then(|n| n.to_str()));
        worktrees.push(GitWorktreeInfo {
            path: text(&path),
            worktree_root: Some(text(&path)),
            branch,
            is_nocap_managed,
        });
    }
    Some(Repo {
        root,
        common_dir,
        toplevel,
        worktrees,
    })
}

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        && path.canonicalize().is_ok_and(|p| p == path)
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

/// What Git knows about a folder. A folder outside any repository, a missing one and a
/// `git` that does not answer in time all read as "not a repository".
pub fn git_status(cwd: &str) -> GitStatusInfo {
    let cwd = expand(cwd);
    let Some(repo) = repo(&cwd) else {
        return not_a_repo();
    };
    // A repository without a commit has a branch name but no `HEAD` to abbreviate.
    let branch = git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"], QUERY_TIMEOUT)
        .or_else(|| git(&cwd, &["symbolic-ref", "--short", "HEAD"], QUERY_TIMEOUT))
        .filter(|branch| !branch.is_empty() && branch != "HEAD");
    let status = git(
        &cwd,
        &["status", "--porcelain", "--untracked-files=all"],
        QUERY_TIMEOUT,
    );
    let has_commits = git(
        &cwd,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        QUERY_TIMEOUT,
    )
    .is_some();
    let dirty_files = status
        .as_ref()
        .map_or(0, |out| out.lines().filter(|line| !line.is_empty()).count());
    GitStatusInfo {
        is_git_repo: true,
        worktrees: repo.worktrees,
        repo_root: Some(text(&repo.root)),
        branch,
        is_worktree: repo.toplevel != repo.root,
        dirty_files: u32::try_from(dirty_files).unwrap_or(u32::MAX),
        dirty_files_known: Some(status.is_some()),
        has_commits: Some(has_commits),
    }
}

/// `[a-z0-9-]` only, never empty, with a random suffix that keeps parallel creations apart.
fn slug(hint: Option<&str>) -> String {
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
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "session" } else { base };
    format!("{base}-{:08x}", rand::random::<u32>())
}

/// Keep the worktrees folder out of the main repository's `git status`, without
/// touching a tracked `.gitignore`.
fn exclude(common_dir: &Path) -> Result<()> {
    // Two threads creating worktrees at once must not both append the line.
    static LOCK: Mutex<()> = Mutex::new(());
    const RULE: &str = "/.nocap-worktrees/";
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let info = common_dir.join("info");
    let failed = "worktree_create_failed";
    ensure_directory(&info)?;
    let path = info.join("exclude");
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(failed.into()),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x0100); // Darwin O_NOFOLLOW
    }
    let mut file = options.open(&path).map_err(|_| failed)?;
    // Check the opened file and its directory entry before reading or writing.
    let opened = file.metadata().map_err(|_| failed)?;
    let named = fs::symlink_metadata(&path).map_err(|_| failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
            return Err(failed.into());
        }
    }
    if !real_directory(&info) || !named.is_file() || !opened.is_file() {
        return Err(failed.into());
    }
    let mut current = String::new();
    file.read_to_string(&mut current).map_err(|_| failed)?;
    // A later negation may override an earlier entry. Put our rule after it.
    if current
        .lines()
        .rev()
        .find(|&line| line == RULE || line.starts_with('!'))
        != Some(RULE)
    {
        let newline = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        writeln!(file, "{newline}{RULE}").map_err(|_| failed)?;
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("worktree_create_failed".into()),
    }
    real_directory(path)
        .then_some(())
        .ok_or_else(|| "worktree_create_failed".into())
}

// Values from the Darwin and Linux fcntl headers. read(true) supplies O_RDONLY.
#[cfg(target_os = "macos")]
const DIRECTORY_NOFOLLOW: i32 = 0x100000 | 0x100;
#[cfg(all(
    not(target_os = "macos"),
    any(target_arch = "arm", target_arch = "aarch64")
))]
const DIRECTORY_NOFOLLOW: i32 = 0o40000 | 0o100000;
#[cfg(all(
    not(target_os = "macos"),
    not(any(target_arch = "arm", target_arch = "aarch64"))
))]
const DIRECTORY_NOFOLLOW: i32 = 0o200000 | 0o400000;

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(not(target_os = "macos"))]
type Mode = u32;
#[cfg(target_os = "macos")]
const AT_REMOVEDIR: i32 = 0x80;
#[cfg(not(target_os = "macos"))]
const AT_REMOVEDIR: i32 = 0x200;
unsafe extern "C" {
    fn mkdirat(dir: i32, path: *const std::ffi::c_char, mode: Mode) -> i32;
    fn unlinkat(dir: i32, path: *const std::ffi::c_char, flags: i32) -> i32;
    fn fchdir(dir: i32) -> i32;
}

fn same_directory(dir: &fs::File, path: &Path) -> bool {
    let Ok(opened) = dir.metadata() else {
        return false;
    };
    fs::symlink_metadata(path).is_ok_and(|named| {
        named.is_dir() && (named.dev(), named.ino()) == (opened.dev(), opened.ino())
    }) && path.canonicalize().is_ok_and(|canonical| canonical == path)
}

fn add_in_parent(parent: &fs::File, common_dir: &Path, slug: &str, branch: &str) -> Option<String> {
    let mut command = git_command();
    command
        .arg("--git-dir")
        .arg(common_dir)
        .arg("--work-tree=.")
        .args(["worktree", "add", "--quiet", &format!("./{slug}"), branch]);
    let fd = parent.as_raw_fd();
    // parent remains open across spawn. fchdir is async-signal-safe and pins
    // the child's working directory before Git interprets the relative destination.
    unsafe {
        command.pre_exec(move || {
            if fchdir(fd) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    run_git(command, CHECKOUT_TIMEOUT)
}

fn session_path(root: &Path, prefix: &str) -> Result<PathBuf> {
    if prefix.is_empty() {
        return Ok(root.to_owned());
    }
    match root.join(prefix).canonicalize() {
        Ok(path) if path == root || !path.starts_with(root) => Err("worktree_create_failed".into()),
        Ok(path) if path.is_dir() => Ok(path),
        // An untracked directory in the caller's checkout may be absent at HEAD.
        Ok(_) => Ok(root.to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(root.to_owned()),
        Err(_) => Err("worktree_create_failed".into()),
    }
}

/// Check out the caller's commit on a new branch directly under the primary repository.
pub fn create_worktree(cwd: &str, hint: Option<&str>) -> Result<GitWorktreeInfo> {
    create_with_slugs(cwd, std::iter::repeat_with(|| slug(hint)))
}

fn create_with_slugs(cwd: &str, slugs: impl Iterator<Item = String>) -> Result<GitWorktreeInfo> {
    let cwd = expand(cwd);
    if !cwd.is_dir() {
        return Err("cwd_not_found".into());
    }
    let repo = repo(&cwd).ok_or("not_a_git_repo")?;
    // The commit of the working tree the caller is in, which a linked worktree has its own of.
    let head = git(
        &cwd,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        QUERY_TIMEOUT,
    )
    .filter(|sha| !sha.is_empty())
    .ok_or("git_repo_has_no_commits")?;
    let failed = "worktree_create_failed";
    let prefix = git(&cwd, &["rev-parse", "--show-prefix"], QUERY_TIMEOUT).ok_or(failed)?;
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
        // A prunable checkout may still have a registered name with no directory.
        if repo.worktrees.iter().any(|w| Path::new(&w.path) == path)
            || fs::symlink_metadata(&path).is_ok()
        {
            continue;
        }
        // Git reserves the branch atomically. Keep it reserved until all cleanup
        // of the directory is done, including when Git removes the directory itself.
        if git(
            &repo.root,
            &["branch", "--no-track", &branch, &head],
            QUERY_TIMEOUT,
        )
        .is_none()
        {
            let reference = format!("refs/heads/{branch}");
            if git(
                &repo.root,
                &["show-ref", "--verify", "--quiet", &reference],
                QUERY_TIMEOUT,
            )
            .is_some()
            {
                continue;
            }
            return Err(failed.into());
        }
        // Delete only a ref we created, using Git's checked-out/merged safeguards.
        let release_branch = || git(&cwd, &["branch", "-d", &branch], QUERY_TIMEOUT);
        // Reserve the leaf on the same descriptor used by Git and by rollback.
        if unsafe { mkdirat(parent_dir.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
            let err = io::Error::last_os_error();
            release_branch();
            if err.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(failed.into());
        }
        let remove_reservation =
            || unsafe { unlinkat(parent_dir.as_raw_fd(), name.as_ptr(), AT_REMOVEDIR) };
        if !same_directory(&parent_dir, &parent) || !real_directory(&path) {
            remove_reservation();
            release_branch();
            return Err(failed.into());
        }
        if add_in_parent(&parent_dir, &repo.common_dir, &slug, &branch).is_none() {
            // A failed Git command does not prove that a checkout was installed.
            // Only release the empty reservation and our own unused branch.
            remove_reservation();
            release_branch();
            return Err(failed.into());
        }
        if !same_directory(&parent_dir, &parent) || !real_directory(&path) {
            return Err(failed.into());
        }
        let final_path = session_path(&path, &prefix).inspect_err(|_| {
            let _ = remove_worktree(&text(&path));
        })?;
        return Ok(GitWorktreeInfo {
            path: text(&final_path),
            worktree_root: Some(text(&path)),
            branch: Some(branch),
            is_nocap_managed: true,
        });
    }
    Err("worktree_create_failed".into())
}

/// Remove a worktree nocap made, with whatever is uncommitted in it. Anything that is
/// not a linked worktree directly inside a `.nocap-worktrees` folder of its own
/// repository is refused.
pub fn remove_worktree(path: &str) -> Result<()> {
    // Resolved first, so neither `..` nor a symlink can point the removal elsewhere.
    let path = expand(path)
        .canonicalize()
        .map_err(|_| "worktree_not_found")?;
    let repo = repo(&path).ok_or("not_a_nocap_worktree")?;
    let wanted = text(&repo.toplevel);
    let entry = repo
        .worktrees
        .iter()
        .find(|w| w.is_nocap_managed && w.path == wanted)
        .ok_or("not_a_nocap_worktree")?;
    git(
        &repo.root,
        &["worktree", "remove", "--force", &wanted],
        CHECKOUT_TIMEOUT,
    )
    .ok_or("worktree_remove_failed")?;
    // `-d` only deletes a branch whose commits are all reachable elsewhere, so work
    // committed in the worktree survives it.
    if let Some(branch) = &entry.branch {
        let _ = git(
            &repo.root,
            &["branch", "--quiet", "-d", branch],
            QUERY_TIMEOUT,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("nocap-worktree-{}", uuid::Uuid::new_v4()));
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
        fn commit(&self, message: &str) {
            let identity = [
                "-c",
                "user.name=nocap",
                "-c",
                "user.email=nocap@example.invalid",
            ];
            let commit = [
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--no-verify",
                "-m",
                message,
            ];
            self.git(&[&identity[..], &commit[..]].concat());
        }
        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_folder_outside_git_is_not_a_repo() {
        let t = Temp::new();
        assert_eq!(git_status(t.path()), not_a_repo());
        assert_eq!(git_status(&format!("{}/missing", t.path())), not_a_repo());
        assert_eq!(
            create_worktree(t.path(), None).unwrap_err(),
            "not_a_git_repo"
        );
        assert_eq!(
            create_worktree(&format!("{}/missing", t.path()), None).unwrap_err(),
            "cwd_not_found"
        );
    }

    #[test]
    fn a_repo_without_a_commit_has_nothing_to_branch_from() {
        let t = Temp::new();
        t.git(&["init", "--quiet"]);
        let status = git_status(t.path());
        assert!(status.is_git_repo && status.branch.is_some() && !status.is_worktree);
        assert_eq!(status.has_commits, Some(false));
        assert_eq!(status.dirty_files_known, Some(true));
        assert_eq!(
            create_worktree(t.path(), None).unwrap_err(),
            "git_repo_has_no_commits"
        );
        assert!(!t.0.join(WORKTREES_DIR).exists());
    }

    #[test]
    fn slugs_are_safe_bounded_and_distinct() {
        for hint in [
            None,
            Some(""),
            Some("../../etc"),
            Some("--force"),
            Some("한글 only"),
        ] {
            let s = slug(hint);
            assert!(
                s.starts_with("session-")
                    || s.starts_with("etc-")
                    || s.starts_with("force-")
                    || s.starts_with("only-"),
                "{s}"
            );
        }
        let s = slug(Some(
            "Fix the LOGIN bug!!  (again) and then some more words",
        ));
        assert!(s.starts_with("fix-the-login-bug-again"), "{s}");
        assert!(s.len() <= SLUG_MAX, "{s}");
        assert!(
            s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        );
        assert!(!s.contains("--") && !s.starts_with('-'));
    }

    #[test]
    fn a_worktree_is_created_isolated_and_removed() {
        let t = Temp::repo();
        let before = t.git(&["rev-parse", "HEAD"]);
        let wt = create_worktree(t.path(), Some("Fix Login")).unwrap();
        let slug = Path::new(&wt.path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(slug.starts_with("fix-login-"), "{slug}");
        assert_eq!(wt.branch.as_deref(), Some(format!("nocap/{slug}").as_str()));
        assert!(wt.is_nocap_managed);
        assert_eq!(
            Path::new(&wt.path).parent().unwrap(),
            t.0.join(WORKTREES_DIR)
        );
        assert!(Path::new(&wt.path).join("README.md").is_file());
        // The main repository neither moved nor noticed.
        assert_eq!(t.git(&["rev-parse", "HEAD"]), before);
        assert_eq!(t.git(&["status", "--porcelain"]), "");
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(
            excluded
                .lines()
                .filter(|l| *l == "/.nocap-worktrees/")
                .count(),
            1
        );

        let main = git_status(t.path());
        assert!(main.is_git_repo && !main.is_worktree);
        assert_eq!(main.repo_root.as_deref(), Some(t.path()));
        assert_eq!(main.dirty_files, 0);
        assert_eq!(main.worktrees.len(), 2);
        assert!(!main.worktrees[0].is_nocap_managed);
        assert_eq!(main.worktrees[1], wt);
        // Seen from inside, it is a worktree of the same repository.
        fs::write(Path::new(&wt.path).join("scratch.txt"), "wip").unwrap();
        let inside = git_status(&wt.path);
        assert!(inside.is_worktree);
        assert_eq!(inside.repo_root, main.repo_root);
        assert_eq!(inside.branch, wt.branch);
        assert_eq!(inside.dirty_files, 1);
        assert_eq!(git_status(t.path()).dirty_files, 0);

        // A second one, asked for from inside the first, does not nest and adds no line.
        let second = create_worktree(&wt.path, Some("Fix Login")).unwrap();
        assert_ne!(second.path, wt.path);
        assert_eq!(
            Path::new(&second.path).parent().unwrap(),
            t.0.join(WORKTREES_DIR)
        );
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(
            excluded
                .lines()
                .filter(|l| *l == "/.nocap-worktrees/")
                .count(),
            1
        );

        // Uncommitted work does not block the removal, and the untouched branch goes too.
        remove_worktree(&wt.path).unwrap();
        remove_worktree(&second.path).unwrap();
        assert!(!Path::new(&wt.path).exists() && !Path::new(&second.path).exists());
        assert_eq!(t.git(&["branch", "--list", "nocap/*"]), "");
        assert_eq!(git_status(t.path()).worktrees.len(), 1);
        assert_eq!(t.git(&["status", "--porcelain"]), "");
        assert_eq!(remove_worktree(&wt.path).unwrap_err(), "worktree_not_found");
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
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(DIRECTORY_NOFOLLOW)
            .open(&parent)
            .unwrap();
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
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        // Force all callers to draw the same first candidate.
                        let names = std::iter::once("same-name-00000000".into())
                            .chain(std::iter::repeat_with(|| slug(Some("same name"))));
                        create_with_slugs(t.path(), names).unwrap()
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let live = git_status(t.path()).worktrees;
        assert_eq!(live.len(), made.len() + 1);
        for wt in made {
            assert!(live.contains(&wt));
            assert!(Path::new(&wt.path).join("README.md").is_file());
            assert_eq!(
                git(
                    Path::new(&wt.path),
                    &["branch", "--show-current"],
                    QUERY_TIMEOUT
                ),
                wt.branch
            );
        }
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(
            excluded
                .lines()
                .filter(|l| *l == "/.nocap-worktrees/")
                .count(),
            1
        );
    }

    #[test]
    fn status_counts_untracked_files_and_reports_an_unreadable_index() {
        let t = Temp::repo();
        fs::create_dir(t.0.join("untracked")).unwrap();
        for name in ["a", "b"] {
            fs::write(t.0.join("untracked").join(name), "").unwrap();
        }
        let status = git_status(t.path());
        assert_eq!(
            (status.dirty_files, status.dirty_files_known),
            (2, Some(true))
        );
        assert_eq!(status.has_commits, Some(true));

        fs::write(t.0.join(".git/index"), b"corrupt index").unwrap();
        let status = git_status(t.path());
        assert!(status.is_git_repo);
        assert_eq!(status.dirty_files_known, Some(false));
        assert_eq!(status.has_commits, Some(true));
    }

    #[test]
    fn checkout_root_and_session_subdirectory_both_resolve_for_removal() {
        let t = Temp::repo();
        let sub = t.0.join("src/nested");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("tracked"), "").unwrap();
        t.git(&["add", "src"]);
        t.commit("add subdirectory");
        for remove_by_root in [true, false] {
            let wt = create_worktree(sub.to_str().unwrap(), None).unwrap();
            let root = Path::new(wt.worktree_root.as_deref().unwrap());
            assert_eq!(root.parent().unwrap(), t.0.join(WORKTREES_DIR));
            assert_eq!(Path::new(&wt.path), root.join("src/nested"));
            assert!(Path::new(&wt.path).join("tracked").is_file());
            remove_worktree(if remove_by_root {
                root.to_str().unwrap()
            } else {
                &wt.path
            })
            .unwrap();
            assert!(!root.exists());
            assert_eq!(t.git(&["branch", "--list", "nocap/*"]), "");
        }
    }

    #[test]
    fn occupied_names_survive_retry() {
        let t = Temp::repo();
        let occupied = t.0.join(WORKTREES_DIR).join("occupied-path");
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("keep"), "mine").unwrap();
        t.git(&["branch", "nocap/occupied-branch"]);
        let names = ["occupied-path", "occupied-branch", "available"]
            .into_iter()
            .map(str::to_owned);
        let wt = create_with_slugs(t.path(), names).unwrap();
        assert_eq!(wt.branch.as_deref(), Some("nocap/available"));
        assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"mine");
        assert_eq!(
            t.git(&["rev-parse", "nocap/occupied-branch"]),
            t.git(&["rev-parse", "HEAD"])
        );
        assert!(!t.0.join(WORKTREES_DIR).join("occupied-branch").exists());
    }

    #[test]
    fn symlinked_parent_or_exclude_is_refused() {
        use std::os::unix::fs::symlink;
        let t = Temp::repo();
        let outside = Temp::new();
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
        assert_eq!(t.git(&["branch", "--list", "nocap/*"]), "");
    }

    #[test]
    fn exclude_appends_an_exact_effective_root_rule() {
        let t = Temp::repo();
        let file = t.0.join(".git/info/exclude");
        for previous in [
            " /.nocap-worktrees/",
            ".nocap-worktrees/",
            "/.nocap-worktrees/\n!/.nocap-worktrees/",
        ] {
            fs::write(&file, previous).unwrap();
            exclude(&t.0.join(".git")).unwrap();
            exclude(&t.0.join(".git")).unwrap();
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                format!("{previous}\n/.nocap-worktrees/\n")
            );
        }
    }

    #[test]
    fn escaping_tracked_prefix_rolls_back_only_the_new_checkout() {
        let t = Temp::repo();
        let outside = Temp::new();
        let sub = t.0.join("src");
        std::os::unix::fs::symlink(&outside.0, &sub).unwrap();
        t.git(&["add", "src"]);
        t.commit("track symlink");
        fs::remove_file(&sub).unwrap();
        fs::create_dir(&sub).unwrap();
        let keep = create_worktree(t.path(), None).unwrap();
        assert_eq!(
            create_worktree(sub.to_str().unwrap(), None).unwrap_err(),
            "worktree_create_failed"
        );
        assert_eq!(git_status(t.path()).worktrees.len(), 2);
        assert_eq!(
            t.git(&[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/nocap"
            ]),
            keep.branch.unwrap()
        );
        assert!(Path::new(&keep.path).is_dir() && outside.0.is_dir());
    }

    #[test]
    fn foreign_branch_or_primary_repository_is_refused_before_deletion() {
        let t = Temp::repo();
        let other = Temp::repo();
        for (owner, slug, branch) in [
            (&t, "mine", "personal"),
            (&other, "foreign", "nocap/foreign"),
        ] {
            let path = t.0.join(WORKTREES_DIR).join(slug);
            owner.git(&[
                "worktree",
                "add",
                "--quiet",
                "-b",
                branch,
                path.to_str().unwrap(),
                "HEAD",
            ]);
            let sub = path.join("local");
            fs::create_dir(&sub).unwrap();
            fs::write(sub.join("valuable"), "keep").unwrap();
            assert_eq!(
                remove_worktree(sub.to_str().unwrap()).unwrap_err(),
                "not_a_nocap_worktree"
            );
            assert!(sub.join("valuable").is_file());
            assert!(
                !git_status(owner.path())
                    .worktrees
                    .iter()
                    .find(|w| w.path == text(&path))
                    .unwrap()
                    .is_nocap_managed
            );
        }
    }

    #[test]
    fn separate_git_directory_never_becomes_a_checkout_parent() {
        let t = Temp::repo();
        let elsewhere = Temp::new();
        let metadata = elsewhere.0.join("metadata");
        t.git(&[
            "init",
            "--quiet",
            "--separate-git-dir",
            metadata.to_str().unwrap(),
        ]);
        let first = create_worktree(t.path(), None).unwrap();
        let second = create_worktree(&first.path, None).unwrap();
        for wt in [&first, &second] {
            assert_eq!(
                Path::new(&wt.path).parent().unwrap(),
                t.0.join(WORKTREES_DIR)
            );
            assert_eq!(git_status(&wt.path).repo_root.as_deref(), Some(t.path()));
            remove_worktree(&wt.path).unwrap();
        }
        // A linked checkout outside the primary tree can use Git's configured
        // core.worktree, as submodules with absorbed gitdirs do.
        t.git(&["config", "core.worktree", t.path()]);
        let linked = elsewhere.0.join("linked");
        t.git(&[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ]);
        let wt = create_worktree(linked.to_str().unwrap(), None).unwrap();
        assert_eq!(
            Path::new(&wt.path).parent().unwrap(),
            t.0.join(WORKTREES_DIR)
        );
        assert!(!linked.join(WORKTREES_DIR).exists() && !metadata.join(WORKTREES_DIR).exists());
    }

    #[test]
    fn bare_repository_has_no_primary_checkout() {
        let t = Temp::repo();
        let outside = Temp::new();
        let bare = outside.0.join("bare");
        t.git(&[
            "clone",
            "--bare",
            "--quiet",
            t.path(),
            bare.to_str().unwrap(),
        ]);
        let linked = outside.0.join("linked");
        assert!(
            Command::new("git")
                .args([
                    "--git-dir",
                    bare.to_str().unwrap(),
                    "worktree",
                    "add",
                    "--detach",
                    linked.to_str().unwrap(),
                    "HEAD",
                ])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success()
        );
        for cwd in [&bare, &linked] {
            assert_eq!(
                create_worktree(cwd.to_str().unwrap(), None).unwrap_err(),
                "not_a_git_repo"
            );
            assert!(!cwd.join(WORKTREES_DIR).exists());
        }
    }

    #[test]
    fn removal_is_refused_outside_the_worktrees_folder() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        // A worktree Git knows, but nocap did not make.
        let foreign = Temp::new();
        let elsewhere = foreign.0.join("elsewhere");
        t.git(&[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "mine",
            elsewhere.to_str().unwrap(),
            "HEAD",
        ]);
        // A folder that only looks the part, and a repository of the user's own inside one.
        let lookalike = Temp::new();
        let plain = lookalike.0.join(WORKTREES_DIR).join("plain");
        fs::create_dir_all(&plain).unwrap();
        let own = t.0.join(WORKTREES_DIR).join("own-repo");
        fs::create_dir_all(&own).unwrap();
        git(&own, &["init", "--quiet"], CHECKOUT_TIMEOUT).unwrap();
        // A link inside the folder that leads out of it.
        let link = t.0.join(WORKTREES_DIR).join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let escape = format!("{}/../..", wt.path);
        let nested = format!("{}/README.md", wt.path);
        for path in [
            t.path(),
            "/",
            "~",
            "",
            escape.as_str(),
            nested.as_str(),
            t.0.join(WORKTREES_DIR).to_str().unwrap(),
            elsewhere.to_str().unwrap(),
            plain.to_str().unwrap(),
            own.to_str().unwrap(),
            link.to_str().unwrap(),
        ] {
            let err = remove_worktree(path).unwrap_err();
            assert!(
                err == "not_a_nocap_worktree" || err == "worktree_not_found",
                "{path}: {err}"
            );
        }
        assert_eq!(
            remove_worktree(&format!("{}/missing", t.path())).unwrap_err(),
            "worktree_not_found"
        );
        // Nothing was touched.
        assert!(t.0.join("README.md").is_file() && elsewhere.join("README.md").is_file());
        assert!(plain.is_dir() && own.join(".git").is_dir() && Path::new(&wt.path).is_dir());
        assert_eq!(git_status(t.path()).worktrees.len(), 3);
        remove_worktree(&wt.path).unwrap();
    }
}
