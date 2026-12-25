use std::{fs, path::PathBuf, process::Command};

fn git_path(arg: &str) -> Option<PathBuf> {
    let out = Command::new("git").args(["rev-parse", "--git-path", arg]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let trimmed = raw.trim_suffix('\n').trim_suffix('\r');
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn emit_if_exists(path: Option<PathBuf>) {
    if let Some(p) = path
        && p.exists()
    {
        println!("cargo::rerun-if-changed={}", p.display());
    }
}

fn main() {
    if let Some(head_path) = git_path("HEAD") {
        emit_if_exists(Some(head_path.clone()));
        if let Ok(head) = fs::read_to_string(&head_path)
            && let Some(reference) = head.trim_ascii().strip_prefix("ref: ")
        {
            emit_if_exists(git_path(reference.trim_ascii()));
        }
        emit_if_exists(git_path("packed-refs"));
        emit_if_exists(git_path("logs/HEAD"));
    } else {
        for fallback in [".git/HEAD", ".git/refs/heads/main", ".git/packed-refs", ".git/logs/HEAD"] {
            emit_if_exists(Some(PathBuf::from(fallback)));
        }
    }

    let sha = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim_ascii().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into());

    println!("cargo::rerun-if-env-changed=NOCAP_PORTABLE_RELEASE");
    println!("cargo::rerun-if-env-changed=GITHUB_ACTIONS");
    let scrub_repo_dir = std::env::var_os("NOCAP_PORTABLE_RELEASE").is_some_and(|v| v == "1")
        || std::env::var_os("GITHUB_ACTIONS").is_some_and(|v| v == "true");
    let manifest_dir = if scrub_repo_dir {
        String::new()
    } else {
        std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default()
    };

    println!("cargo::rustc-env=NOCAP_GIT_SHA={sha}");
    println!("cargo::rustc-env=NOCAP_BUILD_REPO_DIR={manifest_dir}");
}
