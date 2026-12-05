use chat_protocol::{Provider, SlashCommandInfo, WorkspaceFileEntry};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const CLAUDE: &[&str] = &[
    "btw",
    "compact",
    "clear",
    "plan",
    "review",
    "security-review",
    "cost",
    "context",
    "usage",
    "status",
    "model",
    "diff",
    "fork",
    "memory",
    "mcp",
    "agents",
    "init",
    "help",
];
const CODEX: &[&str] = &[
    "btw",
    "compact",
    "plan",
    "review",
    "diff",
    "model",
    "status",
    "clear",
    "new",
    "fork",
    "mcp",
    "permissions",
    "skills",
];
const ANTIGRAVITY: &[&str] = &[
    "btw",
    "goal",
    "compact",
    "schedule",
    "browser",
    "plan",
    "grill-me",
    "teamwork",
    "learn",
    "boost",
    "swarm",
    "diff",
    "clear",
    "fork",
    "plugin",
    "automation",
];

/// Read the two top-level scalar fields used by skill and command manifests.
fn frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (None, None);
    }
    let mut header = lines
        .take_while(|s| !matches!(s.trim_end(), "---" | "..."))
        .peekable();
    let (mut name, mut description) = (None, None);
    while let Some(line) = header.next() {
        let Some((key, raw)) = line.split_once(':') else {
            continue;
        };
        let field = match key {
            "name" => &mut name,
            "description" => &mut description,
            _ => continue,
        };
        let mut value = raw.trim().to_owned();
        if value.starts_with(['|', '>']) {
            value.clear();
        }
        while let Some(line) =
            header.next_if(|s| s.is_empty() || s.starts_with(char::is_whitespace))
        {
            if !line.trim().is_empty() {
                value.push(' ');
                value.push_str(line.trim());
            }
        }
        let value = value.trim();
        let scalar = if let Some(quoted) = value.strip_prefix('\'') {
            quoted.rsplit_once('\'').map(|(s, _)| s.replace("''", "'"))
        } else if value.starts_with('"') {
            serde_json::Deserializer::from_str(value)
                .into_iter::<String>()
                .next()
                .and_then(Result::ok)
        } else {
            Some(
                value
                    .split_once(" #")
                    .map_or(value, |(s, _)| s)
                    .trim()
                    .to_owned(),
            )
        };
        *field = scalar.filter(|s| !s.is_empty());
    }
    (name, description)
}

struct Catalog {
    entries: Vec<SlashCommandInfo>,
    seen: HashSet<String>,
}

impl Catalog {
    fn insert(&mut self, name: &str, description: &str, source: &str, trigger: &str) {
        let name = name.trim().trim_start_matches(['/', '$']);
        if name.is_empty()
            || name.contains(char::is_whitespace)
            || !self.seen.insert(name.to_lowercase())
        {
            return;
        }
        self.entries.push(SlashCommandInfo {
            name: name.into(),
            description: description.chars().take(140).collect(),
            source: source.into(),
            trigger: trigger.into(),
            argument_hint: None,
            aliases: Vec::new(),
            execution: None,
        });
    }

    fn scan(&mut self, base: Option<&Path>, dir: &str, skills: bool, source: &str, trigger: &str) {
        let Some(base) = base.and_then(|p| p.canonicalize().ok()) else {
            return;
        };
        let Ok(root) = base.join(dir).canonicalize() else {
            return;
        };
        if !root.starts_with(&base) {
            return;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort_unstable();
        for entry in paths {
            let (manifest, fallback) = if skills {
                (entry.join("SKILL.md"), entry.file_name())
            } else if entry.extension().is_some_and(|e| e == "md") {
                (entry.clone(), entry.file_stem())
            } else {
                continue;
            };
            let Some(fallback) = fallback.and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(path) = manifest.canonicalize() else {
                continue;
            };
            if !path.starts_with(&root) || !path.is_file() {
                continue;
            }
            let Ok(file) = fs::File::open(path) else {
                continue;
            };
            let mut buffer = Vec::new();
            if file.take(32 * 1024).read_to_end(&mut buffer).is_err() {
                continue;
            }
            let (name, desc) = frontmatter(&String::from_utf8_lossy(&buffer));
            self.insert(
                name.as_deref().unwrap_or(fallback),
                desc.as_deref().unwrap_or(""),
                source,
                trigger,
            );
        }
    }
}

pub fn discover_commands(
    provider: Provider,
    cwd: Option<&str>,
    live_commands: &[String],
) -> Vec<SlashCommandInfo> {
    let home = dirs::home_dir();
    discover_under(provider, home.as_deref(), cwd.map(Path::new), live_commands)
}

fn discover_under(
    provider: Provider,
    home: Option<&Path>,
    cwd: Option<&Path>,
    live: &[String],
) -> Vec<SlashCommandInfo> {
    let mut catalog = Catalog {
        entries: Vec::new(),
        seen: HashSet::new(),
    };
    let builtins = match provider {
        Provider::Claude => CLAUDE,
        Provider::Codex => CODEX,
        Provider::Antigravity => ANTIGRAVITY,
    };
    for name in builtins {
        catalog.insert(name, "", "builtin", "/");
    }
    match provider {
        Provider::Claude => {
            catalog.scan(cwd, ".claude/commands", false, "project", "/");
            catalog.scan(cwd, ".claude/skills", true, "skill", "/");
            catalog.scan(home, ".claude/commands", false, "skill", "/");
            catalog.scan(home, ".claude/skills", true, "skill", "/");
        }
        Provider::Codex => {
            catalog.scan(cwd, ".codex/skills", true, "skill", "$");
            catalog.scan(home, ".codex/skills", true, "skill", "$");
        }
        Provider::Antigravity => {
            catalog.scan(cwd, ".agent/workflows", false, "project", "/");
            catalog.scan(cwd, ".agents/skills", true, "skill", "/");
            catalog.scan(home, ".gemini/config/skills", true, "skill", "/");
            catalog.scan(
                home,
                ".gemini/antigravity/builtin/skills",
                true,
                "skill",
                "/",
            );
        }
    }
    for name in live {
        catalog.insert(name, "", "builtin", "/");
    }
    let order = |entry: &SlashCommandInfo| match entry.source.as_str() {
        "builtin" => 0,
        "project" => 1,
        _ => 2,
    };
    catalog
        .entries
        .sort_by_cached_key(|e| (order(e), e.name.to_lowercase()));
    catalog.entries
}

pub(super) async fn command_names(
    provider: Provider,
    home: Option<PathBuf>,
    live: Vec<String>,
) -> Vec<String> {
    tokio::task::spawn_blocking(move || {
        discover_under(provider, home.as_deref(), None, &live)
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    })
    .await
    .expect("command discovery worker panicked")
}

const SKIP: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".nocap-worktrees",
    "build",
    "dist",
    ".gradle",
    ".next",
    "__pycache__",
];

fn rank(path: &str, q: &str) -> Option<u8> {
    let name = path.rsplit('/').next()?;
    if q.is_empty() || name == q {
        return Some(0);
    }
    if name.starts_with(q) {
        return Some(1);
    }
    if path.starts_with(q) {
        return Some(2);
    }
    if name.contains(q) {
        return Some(3);
    }
    if path.contains(q) {
        return Some(4);
    }
    let mut chars = path.chars();
    q.chars()
        .all(|c| chars.by_ref().any(|p| p == c))
        .then_some(5)
}

pub fn workspace_files(cwd: &str, q: &str) -> io::Result<Vec<WorkspaceFileEntry>> {
    let root = Path::new(cwd).canonicalize()?;
    let mut dirs = VecDeque::from([(PathBuf::new(), 1)]);
    let mut remaining = 4000;
    let query = q.trim().to_lowercase();
    let mut matches = Vec::new();
    while let Some((relative, depth)) = dirs.pop_front() {
        let dir = root.join(&relative);
        if !dir.canonicalize().is_ok_and(|path| path == dir) {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if depth == 1 => return Err(error),
            Err(_) => continue,
        };
        let mut children = Vec::new();
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if SKIP.contains(&name) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_file() && !kind.is_dir() {
                continue;
            }
            let path = relative.join(name);
            let display = path.to_string_lossy();
            if let Some(score) = rank(&display.to_lowercase(), &query) {
                matches.push((
                    score,
                    depth,
                    WorkspaceFileEntry {
                        path: display.into_owned(),
                        is_dir: kind.is_dir(),
                    },
                ));
            }
            if kind.is_dir() && depth < 6 {
                children.push(path);
            }
        }
        if remaining == 0 {
            break;
        }
        children.sort_unstable();
        dirs.extend(children.into_iter().map(|child| (child, depth + 1)));
    }
    matches.sort_unstable_by(|a, b| (a.0, a.1, &a.2.path).cmp(&(b.0, b.1, &b.2.path)));
    Ok(matches
        .into_iter()
        .take(30)
        .map(|(_, _, entry)| entry)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("nocap-discovery-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn discovers_each_provider_in_project_and_user_roots() {
        let home = Fixture::new();
        let cwd = Fixture::new();
        let doc = "---\nname: 'Named'\ndescription: >-\n  First line:\n  second line\n---\n# Body";
        for (provider, project_skill, user_skill, trigger) in [
            (Provider::Claude, ".claude/skills", ".claude/skills", "/"),
            (Provider::Codex, ".codex/skills", ".codex/skills", "$"),
            (
                Provider::Antigravity,
                ".agents/skills",
                ".gemini/config/skills",
                "/",
            ),
        ] {
            cwd.write(&format!("{project_skill}/directory/SKILL.md"), doc);
            home.write(&format!("{user_skill}/named/SKILL.md"), "shadowed");
            home.write(
                &format!("{user_skill}/global/SKILL.md"),
                "---\ndescription: \"Writes # notes\"\n---",
            );
            let entries = discover_under(provider, Some(&home.0), Some(&cwd.0), &[]);
            let named: Vec<_> = entries
                .iter()
                .filter(|c| c.name.eq_ignore_ascii_case("named"))
                .collect();
            assert_eq!(named.len(), 1);
            assert_eq!(named[0].name, "Named");
            assert_eq!(named[0].description, "First line: second line");
            assert_eq!(named[0].source, "skill");
            assert_eq!(named[0].trigger, trigger);
            assert!(
                entries
                    .iter()
                    .any(|c| c.name == "global" && c.description == "Writes # notes")
            );
        }
        home.write(".gemini/antigravity/builtin/skills/vendor/SKILL.md", "");
        cwd.write(
            ".agent/workflows/check.md",
            "---\ndescription: Workflow\n---",
        );
        let agy = discover_under(Provider::Antigravity, Some(&home.0), Some(&cwd.0), &[]);
        assert!(
            agy.iter()
                .any(|c| c.name == "vendor" && c.source == "skill")
        );
        assert!(
            agy.iter()
                .any(|c| c.name == "check" && c.source == "project")
        );
        cwd.write(
            ".claude/commands/deploy.md",
            &format!("---\ndescription: {}\n---", "가".repeat(200)),
        );
        home.write(".claude/commands/global-command.md", "");
        home.write(".claude/commands/DEPLOY.md", "");
        let live = ["/remote-command".into(), "DePloy".into(), "/HELP".into()];
        let cs = discover_under(Provider::Claude, Some(&home.0), Some(&cwd.0), &live);
        let groups: Vec<_> = cs.iter().map(|c| c.source.as_str()).collect();
        assert!(groups.is_sorted());
        let deploy = cs.iter().find(|c| c.name == "deploy").unwrap();
        assert_eq!(deploy.description, "가".repeat(140));
        assert_eq!(deploy.source, "project");
        assert_eq!(
            cs.iter()
                .filter(|c| c.name.eq_ignore_ascii_case("deploy"))
                .count(),
            1
        );
        assert_eq!(
            cs.iter()
                .filter(|c| c.name.eq_ignore_ascii_case("help"))
                .count(),
            1
        );
        assert!(cs.iter().any(|c| c.name == "remote-command"));
        assert!(cs.iter().any(|c| c.name == "global-command"));
    }

    #[test]
    fn file_search_ranks_relative_paths_and_bounds_its_walk() {
        let f = Fixture::new();
        let outside = Fixture::new();
        outside.write("needle/private", "");
        for name in [
            "needle",
            "src/needle.rs",
            "src/use-needle.rs",
            "src/new-edit-loop-example",
        ] {
            f.write(name, "");
        }
        for dir in SKIP {
            f.write(&format!("{dir}/needle/private"), "");
        }
        f.write("one/two/three/four/five/needle", "");
        f.write("one/two/three/four/five/six/needle", "");
        for i in 0..40 {
            f.write(&format!("items/file-{i}"), "");
        }
        symlink(&outside.0, f.0.join("external")).unwrap();
        symlink(&f.0, f.0.join("cycle")).unwrap();
        symlink(outside.0.join("needle/private"), f.0.join("needle-alias")).unwrap();
        let cwd = f.0.to_str().unwrap();
        let hits = workspace_files(cwd, "NEEDLE").unwrap();
        assert_eq!(
            hits.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            [
                "needle",
                "one/two/three/four/five/needle",
                "src/needle.rs",
                "src/use-needle.rs",
                "src/new-edit-loop-example"
            ]
        );
        assert!(
            workspace_files(cwd, "sr")
                .unwrap()
                .iter()
                .any(|e| e.path == "src" && e.is_dir)
        );
        assert_eq!(workspace_files(cwd, "file-").unwrap().len(), 30);
        assert!(workspace_files(cwd, "absent").unwrap().is_empty());
        assert!(workspace_files(f.0.join("needle").to_str().unwrap(), "").is_err());
    }
}
