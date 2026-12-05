//! Orca-style Git worktree isolation. Every nocap-made worktree lives in
//! `<repo_root>/.nocap-worktrees/<slug>` on its own `nocap/<slug>` branch, and that
//! folder is the only place this module ever deletes from.
//!
//! Everything here blocks on `git`. Call it from `spawn_blocking`.

use chat_protocol::{GitStatusInfo, GitWorktreeInfo};
use std::{
    fs,
    io::{Read, Write},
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
/// The slug with its `-xxxx` suffix. It names a folder and a branch.
const SLUG_MAX: usize = 32;
const SUFFIX_LEN: usize = 4;

type Result<T> = std::result::Result<T, String>;

/// Run `git -C <dir> <args>` and return its stdout. A `git` that outlives `limit` is killed.
fn git(dir: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // Never wait for a credential or an editor, and never touch the index for a query.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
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
    status
        .success()
        .then(|| String::from_utf8_lossy(&out).trim_end_matches(['\n', '\r']).to_owned())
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
    /// The folder itself sits in a linked worktree, not in the main working tree.
    is_worktree: bool,
}

fn repo(cwd: &Path) -> Option<Repo> {
    if !cwd.is_dir() {
        return None;
    }
    // Fails outside a repository, and inside a bare one or a `.git` directory.
    let toplevel = canonical(Path::new(&git(cwd, &["rev-parse", "--show-toplevel"], QUERY_TIMEOUT)?));
    // Both may come back relative to `cwd`.
    let dir = |flag| Some(canonical(&cwd.join(git(cwd, &["rev-parse", flag], QUERY_TIMEOUT)?)));
    let common_dir = dir("--git-common-dir")?;
    let git_dir = dir("--git-dir")?;
    let root = match common_dir.parent() {
        Some(parent) if common_dir.file_name().is_some_and(|name| name == ".git") => {
            parent.to_owned()
        }
        // A bare repository with worktrees, or a `--separate-git-dir` checkout.
        _ => toplevel,
    };
    Some(Repo {
        root,
        is_worktree: git_dir != common_dir,
        common_dir,
    })
}

/// `git worktree list --porcelain`, the main working tree first.
fn list(root: &Path) -> Vec<GitWorktreeInfo> {
    let Some(out) = git(root, &["worktree", "list", "--porcelain"], QUERY_TIMEOUT) else {
        return Vec::new();
    };
    let managed = canonical(root).join(WORKTREES_DIR);
    let mut worktrees: Vec<GitWorktreeInfo> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = canonical(Path::new(path));
            worktrees.push(GitWorktreeInfo {
                is_nocap_managed: path.parent() == Some(managed.as_path()),
                worktree_root: Some(text(&path)),
                path: text(&path),
                branch: None,
            });
        } else if let (Some(branch), Some(last)) = (line.strip_prefix("branch "), worktrees.last_mut()) {
            last.branch = Some(branch.strip_prefix("refs/heads/").unwrap_or(branch).to_owned());
        }
    }
    worktrees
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
    let dirty_files = git(&cwd, &["status", "--porcelain"], QUERY_TIMEOUT)
        .map_or(0, |out| out.lines().filter(|line| !line.is_empty()).count());
    GitStatusInfo {
        is_git_repo: true,
        worktrees: list(&repo.root),
        repo_root: Some(text(&repo.root)),
        branch,
        is_worktree: repo.is_worktree,
        dirty_files: u32::try_from(dirty_files).unwrap_or(u32::MAX),
        dirty_files_known: Some(true),
        has_commits: Some(true),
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
    format!("{base}-{:04x}", rand::random::<u16>())
}

/// Keep the worktrees folder out of the main repository's `git status`, without
/// touching a tracked `.gitignore`.
fn exclude(common_dir: &Path) -> Result<()> {
    // Two threads creating worktrees at once must not both append the line.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let info = common_dir.join("info");
    let file = info.join("exclude");
    let current = fs::read_to_string(&file).unwrap_or_default();
    let listed = current
        .lines()
        .any(|line| line.trim().trim_start_matches('/').trim_end_matches('/') == WORKTREES_DIR);
    if listed {
        return Ok(());
    }
    let newline = if current.is_empty() || current.ends_with('\n') { "" } else { "\n" };
    fs::create_dir_all(&info)
        .and_then(|()| fs::OpenOptions::new().create(true).append(true).open(&file))
        .and_then(|mut f| writeln!(f, "{newline}{WORKTREES_DIR}/"))
        .map_err(|_| "worktree_create_failed".to_owned())
}

/// Check out the commit `cwd` is on into a new `<repo_root>/.nocap-worktrees/<slug>`
/// on a new branch `nocap/<slug>`. The user's own working tree is left as it is.
pub fn create_worktree(cwd: &str, hint: Option<&str>) -> Result<GitWorktreeInfo> {
    let cwd = expand(cwd);
    if !cwd.is_dir() {
        return Err("cwd_not_found".into());
    }
    let repo = repo(&cwd).ok_or("not_a_git_repo")?;
    // The commit of the working tree the caller is in, which a linked worktree has its own of.
    let head = git(&cwd, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], QUERY_TIMEOUT)
        .filter(|sha| !sha.is_empty())
        .ok_or("git_repo_has_no_commits")?;
    exclude(&repo.common_dir)?;
    let parent = repo.root.join(WORKTREES_DIR);
    // The suffix makes a clash a one in 65536 event. Draw again rather than fail on it.
    for _ in 0..8 {
        let slug = slug(hint);
        let path = parent.join(&slug);
        let branch = format!("{BRANCH_PREFIX}{slug}");
        let taken = path.exists()
            || git(
                &repo.root,
                &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")],
                QUERY_TIMEOUT,
            )
            .is_some();
        if taken {
            continue;
        }
        let added = git(
            &repo.root,
            &["worktree", "add", "--quiet", "-b", &branch, &text(&path), &head],
            CHECKOUT_TIMEOUT,
        );
        if added.is_some() && path.is_dir() {
            let prefix = git(&cwd, &["rev-parse", "--show-prefix"], QUERY_TIMEOUT)
                .map(|p| p.trim_end_matches('/').to_owned())
                .filter(|p| !p.is_empty());
            let final_path = prefix
                .map(|sub| path.join(sub))
                .filter(|p| p.is_dir())
                .unwrap_or_else(|| path.clone());
            return Ok(GitWorktreeInfo {
                path: text(&canonical(&final_path)),
                worktree_root: Some(text(&canonical(&path))),
                branch: Some(branch),
                is_nocap_managed: true,
            });
        }
        // Clean up any partial checkout/branch left by a timed-out or failed `worktree add`.
        let _ = git(&repo.root, &["worktree", "remove", "--force", &text(&path)], QUERY_TIMEOUT);
        let _ = git(&repo.root, &["branch", "-D", &branch], QUERY_TIMEOUT);
        return Err("worktree_create_failed".into());
    }
    Err("worktree_create_failed".into())
}

/// Remove a worktree nocap made, with whatever is uncommitted in it. Anything that is
/// not a linked worktree directly inside a `.nocap-worktrees` folder of its own
/// repository is refused.
pub fn remove_worktree(path: &str) -> Result<()> {
    // Resolved first, so neither `..` nor a symlink can point the removal elsewhere.
    let path = expand(path).canonicalize().map_err(|_| "worktree_not_found")?;
    let parent = path.parent().ok_or("not_a_nocap_worktree")?;
    let inside = path.is_dir() && parent.file_name().is_some_and(|name| name == WORKTREES_DIR);
    let root = parent.parent().filter(|_| inside).ok_or("not_a_nocap_worktree")?;
    // Git has to agree: a registered worktree of the repository around it, and never
    // that repository's main working tree.
    let wanted = text(&path);
    let entry = list(root)
        .into_iter()
        .skip(1)
        .find(|w| w.is_nocap_managed && w.path == wanted)
        .ok_or("not_a_nocap_worktree")?;
    git(root, &["worktree", "remove", "--force", &wanted], CHECKOUT_TIMEOUT)
        .ok_or("worktree_remove_failed")?;
    // `-d` only deletes a branch whose commits are all reachable elsewhere, so work
    // committed in the worktree survives it.
    if let Some(branch) = entry.branch.filter(|b| b.starts_with(BRANCH_PREFIX)) {
        let _ = git(root, &["branch", "--quiet", "-d", &branch], QUERY_TIMEOUT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        fn commit(&self, message: &str) {
            let identity = ["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid"];
            let commit = ["-c", "commit.gpgsign=false", "commit", "--quiet", "--no-verify", "-m", message];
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
        assert_eq!(create_worktree(t.path(), None).unwrap_err(), "not_a_git_repo");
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
        assert_eq!(create_worktree(t.path(), None).unwrap_err(), "git_repo_has_no_commits");
        assert!(!t.0.join(WORKTREES_DIR).exists());
    }

    #[test]
    fn slugs_are_safe_bounded_and_distinct() {
        for hint in [None, Some(""), Some("../../etc"), Some("--force"), Some("한글 only")] {
            let s = slug(hint);
            assert!(s.starts_with("session-") || s.starts_with("etc-") || s.starts_with("force-")
                || s.starts_with("only-"), "{s}");
        }
        let s = slug(Some("Fix the LOGIN bug!!  (again) and then some more words"));
        assert!(s.starts_with("fix-the-login-bug-again-and"), "{s}");
        assert!(s.len() <= SLUG_MAX, "{s}");
        assert!(s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        assert!(!s.contains("--") && !s.starts_with('-'));
    }

    #[test]
    fn a_worktree_is_created_isolated_and_removed() {
        let t = Temp::repo();
        let before = t.git(&["rev-parse", "HEAD"]);
        let wt = create_worktree(t.path(), Some("Fix Login")).unwrap();
        let slug = Path::new(&wt.path).file_name().unwrap().to_str().unwrap().to_owned();
        assert!(slug.starts_with("fix-login-"), "{slug}");
        assert_eq!(wt.branch.as_deref(), Some(format!("nocap/{slug}").as_str()));
        assert!(wt.is_nocap_managed);
        assert_eq!(Path::new(&wt.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
        assert!(Path::new(&wt.path).join("README.md").is_file());
        // The main repository neither moved nor noticed.
        assert_eq!(t.git(&["rev-parse", "HEAD"]), before);
        assert_eq!(t.git(&["status", "--porcelain"]), "");
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(excluded.lines().filter(|l| *l == ".nocap-worktrees/").count(), 1);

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
        assert_eq!(Path::new(&second.path).parent().unwrap(), t.0.join(WORKTREES_DIR));
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(excluded.lines().filter(|l| *l == ".nocap-worktrees/").count(), 1);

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
    fn parallel_creations_never_collide() {
        let t = Temp::repo();
        let made: Vec<_> = thread::scope(|s| {
            let jobs: Vec<_> = (0..6)
                .map(|_| s.spawn(|| create_worktree(t.path(), Some("same name"))))
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let mut paths: Vec<_> = made.into_iter().flatten().map(|w| w.path).collect();
        paths.sort();
        paths.dedup();
        // Git serialises on its own lock and may turn a contender away. None may share a folder.
        assert!(!paths.is_empty());
        assert_eq!(git_status(t.path()).worktrees.len(), paths.len() + 1);
        let excluded = fs::read_to_string(t.0.join(".git/info/exclude")).unwrap();
        assert_eq!(excluded.lines().filter(|l| *l == ".nocap-worktrees/").count(), 1);
    }

    #[test]
    fn removal_is_refused_outside_the_worktrees_folder() {
        let t = Temp::repo();
        let wt = create_worktree(t.path(), None).unwrap();
        // A worktree Git knows, but nocap did not make.
        let foreign = Temp::new();
        let elsewhere = foreign.0.join("elsewhere");
        t.git(&["worktree", "add", "--quiet", "-b", "mine", elsewhere.to_str().unwrap(), "HEAD"]);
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
            assert!(err == "not_a_nocap_worktree" || err == "worktree_not_found", "{path}: {err}");
        }
        assert_eq!(remove_worktree(&format!("{}/missing", t.path())).unwrap_err(), "worktree_not_found");
        // Nothing was touched.
        assert!(t.0.join("README.md").is_file() && elsewhere.join("README.md").is_file());
        assert!(plain.is_dir() && own.join(".git").is_dir() && Path::new(&wt.path).is_dir());
        assert_eq!(git_status(t.path()).worktrees.len(), 3);
        remove_worktree(&wt.path).unwrap();
    }
}
