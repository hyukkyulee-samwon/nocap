use std::{fs, path::PathBuf, process::Command};

fn git_path(arg: &str) -> Option<PathBuf> {
    let out = Command::new("git").args(["rev-parse", "--git-path", arg]).output().ok()?;
    if !out.status.success() { return None; }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

fn emit_if_exists(path: Option<PathBuf>) {
    if let Some(p) = path && p.exists() {
        println!("cargo:rerun-if-changed={}", p.display());
    }
}

fn main() {
    if let Some(head_path) = git_path("HEAD") {
        let head_exists = head_path.exists();
        if head_exists {
            println!("cargo:rerun-if-changed={}", head_path.display());
        }
        if let Ok(head) = fs::read_to_string(&head_path)
            && let Some(reference) = head.trim().strip_prefix("ref: ")
        {
            emit_if_exists(git_path(reference.trim()));
        }
        emit_if_exists(git_path("packed-refs"));
    } else {
        for fallback in [".git/HEAD", ".git/refs/heads/main", ".git/packed-refs"] {
            emit_if_exists(Some(PathBuf::from(fallback)));
        }
    }

    let sha = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into());

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    println!("cargo:rustc-env=NOCAP_GIT_SHA={sha}");
    println!("cargo:rustc-env=NOCAP_BUILD_REPO_DIR={manifest_dir}");
}
