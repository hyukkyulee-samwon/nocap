use chat_protocol::{Provider, SlashCommandInfo, WorkspaceFileEntry};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// `(name, description, argument_hint, aliases, execution)` as the provider's own CLI lists it.
/// `execution` tells a client how to run the command: `side` (side chat), `rpc` (harness call),
/// `local` (client-side action) or `passthrough` (sent to the provider as prompt text).
type Builtin = (
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static [&'static str],
    &'static str,
);

/// codex-cli 0.173.0. Its side chat is `/side`; it has no `/btw`, `/fast` or `/ultrafast`.
#[rustfmt::skip]
const CODEX: &[Builtin] = &[
    ("side", "Start a side conversation in a temporary fork without polluting the main thread", Some("[question]"), &[], "side"),
    ("review", "Review my current changes and find issues", Some("[target]"), &[], "rpc"),
    ("compact", "Summarize conversation to prevent hitting the context limit", None, &[], "rpc"),
    ("fork", "Fork the current chat into a new thread", None, &[], "rpc"),
    ("plan", "Switch to Plan mode", Some("[prompt]"), &[], "local"),
    ("diff", "Show git diff (including untracked files)", None, &[], "local"),
    ("new", "Start a new chat during a conversation", None, &[], "local"),
    ("clear", "Clear the terminal and start a new chat", None, &[], "local"),
    ("resume", "Resume a saved chat", None, &[], "local"),
    ("rename", "Rename the current thread", Some("<title>"), &[], "local"),
    ("model", "Choose what model and reasoning effort to use", None, &[], "local"),
    ("permissions", "Choose what Codex is allowed to do", None, &[], "local"),
    ("status", "Show current session configuration and token usage", None, &[], "local"),
    ("usage", "View account usage or use a usage limit reset", None, &[], "local"),
    ("mcp", "List MCP tools", None, &[], "rpc"),
    ("skills", "Use skills to improve how Codex performs specific tasks", None, &[], "rpc"),
    ("init", "Create an AGENTS.md file with instructions for Codex", None, &[], "local"),
    ("mention", "Mention a file", None, &[], "local"),
    ("copy", "Copy the last response", None, &[], "local"),
    ("export", "Export the conversation as markdown", None, &[], "local"),
    ("worktree", "Start or continue a conversation in a new worktree", None, &[], "local"),
    ("goal", "Set or view the goal for a long-running task", None, &[], "local"),
    ("recap", "Summarize the current conversation now", None, &[], "local"),
    ("agents", "Open the agent command center", None, &[], "local"),
    ("subagents", "Switch between this session's subagents", None, &[], "local"),
    ("hooks", "View and manage lifecycle hooks", None, &[], "local"),
    ("plugins", "Browse plugins", None, &[], "local"),
    ("apps", "Manage apps", None, &[], "local"),
    ("ps", "List background terminals", None, &[], "local"),
    ("stop", "Stop all background terminals", None, &[], "local"),
];

/// Claude Code 2.1.336. Its side chat is `/btw`; it has no `/side`, `/review` or `/agents`, and
/// `/cost` is an alias of `/usage`.
#[rustfmt::skip]
const CLAUDE: &[Builtin] = &[
    ("btw", "Ask a side question without interrupting Claude", Some("[question]"), &[], "side"),
    ("compact", "Free up context by summarizing the conversation so far", None, &[], "passthrough"),
    ("clear", "Start a new session with empty context", None, &["reset", "new"], "local"),
    ("plan", "Turn on plan mode or view the plan", Some("[prompt]"), &[], "local"),
    ("security-review", "Audit pending changes for security issues", None, &[], "passthrough"),
    ("code-review", "Review code changes for bugs and quality", None, &[], "passthrough"),
    ("ultrareview", "Deep multi-angle review of current changes", None, &[], "passthrough"),
    ("context", "Inspect current context window usage", None, &[], "passthrough"),
    ("usage", "Show session cost, plan usage, and activity stats", None, &["cost", "stats"], "passthrough"),
    ("status", "Show version, model, and session status", None, &[], "local"),
    ("model", "Switch the active model", Some("[model]"), &[], "local"),
    ("effort", "Set reasoning effort level", Some("[level]"), &[], "passthrough"),
    ("fast", "Toggle Claude fast mode", None, &[], "passthrough"),
    ("diff", "Show working tree and turn diff", None, &[], "local"),
    ("fork", "Copy this conversation into a new background session", Some("[prompt]"), &[], "local"),
    ("branch", "Create a branch of the current conversation at this point", None, &[], "local"),
    ("rewind", "Rewind conversation to a previous checkpoint", None, &["undo", "checkpoint"], "local"),
    ("rename", "Rename the current conversation", Some("<title>"), &["name"], "local"),
    ("export", "Export the conversation as markdown", None, &[], "local"),
    ("resume", "Resume a previous session", None, &[], "local"),
    ("memory", "View or edit project memory files", None, &[], "local"),
    ("mcp", "Inspect connected MCP servers", None, &[], "passthrough"),
    ("hooks", "Inspect configured lifecycle hooks", None, &[], "local"),
    ("permissions", "Manage tool permission rules", None, &["allowed-tools"], "local"),
    ("init", "Initialize CLAUDE.md instructions for this repo", None, &[], "passthrough"),
    ("help", "Show available Claude Code commands", None, &[], "local"),
    ("doctor", "Check Claude Code installation health", None, &["checkup"], "local"),
    ("tasks", "List active background tasks", None, &["bashes"], "local"),
    ("skills", "List available Claude skills", None, &[], "local"),
    ("config", "View or update Claude settings", None, &["settings"], "local"),
    ("goal", "Set a long-running task goal", None, &[], "passthrough"),
    ("recap", "Summarize recent session progress", None, &[], "passthrough"),
    ("loop", "Run a recurring prompt loop", None, &[], "passthrough"),
    ("schedule", "Manage scheduled routines", None, &["routines"], "passthrough"),
];

/// agy 1.5.25: the stackable prompt prefixes first, then the built-in commands. Its side chat is
/// `/btw`; it has no `/side`, `/status`, `/memory` or `/workflows`. `swarm` and `automation` are
/// bundled skills, so discovery supplies them together with their real descriptions.
#[rustfmt::skip]
const ANTIGRAVITY: &[Builtin] = &[
    ("goal", "Run a long-running task autonomously until complete", None, &[], "passthrough"),
    ("compact", "Compact conversation context while keeping attachments", None, &[], "passthrough"),
    ("plan", "Switch to Plan mode to align before editing", None, &[], "passthrough"),
    ("browser", "Invoke a browser agent for web tasks", None, &[], "passthrough"),
    ("computer", "Invoke a computer-use agent to operate apps on this Mac", None, &[], "passthrough"),
    ("grill-me", "Interview me to align on a plan", None, &[], "passthrough"),
    ("teamwork", "Invoke a team of agents to autonomously tackle large projects", None, &[], "passthrough"),
    ("learn", "Reflect on recent successes or corrections to capture reusable skills or rules", None, &[], "passthrough"),
    ("boost", "Invoke the Boost multi-agent orchestrator for complex tasks", None, &[], "passthrough"),
    ("schedule", "Schedule a timer or recurring automation", None, &[], "passthrough"),
    ("btw", "Ask a side question without interrupting the current task", Some("[question]"), &[], "side"),
    ("diff", "View uncommitted changes and per-turn diffs", None, &[], "local"),
    ("fork", "Create a branch of the current conversation at this point", None, &[], "local"),
    ("clear", "Clear conversation and start a new one", None, &["new"], "local"),
    ("copy", "Copy the last planner response or /btw answer", Some("[n|btw]"), &[], "local"),
    ("resume", "Browse and resume past conversations", None, &[], "local"),
    ("rewind", "Rewind conversation to a previous message", None, &[], "local"),
    ("rename", "Rename the current conversation", Some("<title>"), &[], "local"),
    ("model", "Set a model, or run a single prompt on another model", None, &[], "local"),
    ("effort", "Set reasoning effort level", None, &[], "local"),
    ("mcp", "Manage MCP servers", None, &[], "local"),
    ("plugin", "Manage, discover, install, enable, and disable plugins", None, &["plugins"], "local"),
    ("skills", "List available skills", None, &[], "local"),
    ("hooks", "Manage hook configurations for tool events", None, &[], "local"),
    ("permissions", "Manage tool permissions", None, &[], "local"),
    ("usage", "View model quota usage", None, &["quota"], "local"),
    ("credits", "Show remaining G1 credits", None, &[], "local"),
    ("tasks", "View background tasks", None, &[], "local"),
    ("artifact", "View and review artifacts", None, &[], "local"),
    ("open", "Open a file or view opened/edited files", Some("<file_path>"), &[], "local"),
    ("codesearch", "Search code in the workspace", Some("<query>"), &["cs", "search"], "local"),
    ("context", "Inspect conversation context usage", None, &[], "local"),
    ("help", "Show available commands and keybindings", None, &[], "local"),
];

/// Folders Antigravity reads project skills and workflows from, in precedence order.
const AGENT_DIRS: &[&str] = &[".agents", ".agent", "_agents", "_agent"];

#[derive(Default)]
struct Manifest {
    name: Option<String>,
    description: Option<String>,
    argument_hint: Option<String>,
    /// `user-invocable: false` or `disable-slash-command: true`.
    hidden: bool,
}

/// Read the top-level scalar fields used by skill, command and workflow manifests. Without a
/// `description`, the first body line that is not a heading stands in for it.
fn manifest(text: &str) -> Manifest {
    let mut out = Manifest::default();
    let mut lines = text.trim_start_matches('\u{feff}').lines().peekable();
    if lines.peek().map(|s| s.trim_end()) == Some("---") {
        lines.next();
        let mut header = lines
            .by_ref()
            .take_while(|s| !matches!(s.trim_end(), "---" | "..."))
            .peekable();
        while let Some(line) = header.next() {
            let Some((key, raw)) = line.split_once(':') else {
                continue;
            };
            if !matches!(
                key,
                "name" | "description" | "argument-hint" | "user-invocable" | "disable-slash-command"
            ) {
                continue;
            }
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
            let scalar = scalar.filter(|s| !s.is_empty());
            match key {
                "name" => out.name = scalar,
                "description" => out.description = scalar,
                "argument-hint" => out.argument_hint = scalar,
                flag => {
                    let hides = if flag == "user-invocable" {
                        "false"
                    } else {
                        "true"
                    };
                    out.hidden |= scalar.is_some_and(|s| s.eq_ignore_ascii_case(hides));
                }
            }
        }
    }
    if out.description.is_none() {
        out.description = lines
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.starts_with('#'))
            .map(str::to_owned);
    }
    out
}

/// Parse `dir/file` only when it resolves to a regular file inside the already-canonical `dir`.
/// Only the first 32 KiB are read, which is ample for the frontmatter.
fn read_manifest(dir: &Path, file: &str) -> Option<Manifest> {
    let path = dir.join(file).canonicalize().ok()?;
    if !path.starts_with(dir) || !path.is_file() {
        return None;
    }
    let mut buffer = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(32 * 1024)
        .read_to_end(&mut buffer)
        .ok()?;
    Some(manifest(&String::from_utf8_lossy(&buffer)))
}

/// UTF-8 entry names of `dir` in a stable order.
fn children(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    names
}

/// `cwd` and its ancestors up to the enclosing git root, nearest first. Outside a repository
/// only `cwd` itself counts, so discovery never wanders up to `/`.
fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let Ok(cwd) = cwd.canonicalize() else {
        return Vec::new();
    };
    let chain: Vec<&Path> = cwd.ancestors().collect();
    let root = chain
        .iter()
        .position(|dir| dir.join(".git").exists())
        .unwrap_or(0);
    chain[..=root].iter().map(|dir| dir.to_path_buf()).collect()
}

#[derive(Default)]
struct Catalog {
    entries: Vec<SlashCommandInfo>,
    /// Trigger plus lowercased name or alias -> index into `entries`. `/review` and `$review`
    /// are different commands, so the trigger is part of the key.
    seen: HashMap<String, usize>,
}

impl Catalog {
    /// The first entry for a name wins. A later duplicate only lends its description to an entry
    /// that has none.
    fn insert(&mut self, mut entry: SlashCommandInfo) {
        let name = entry.name.trim().trim_start_matches(['/', '$']).to_owned();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return;
        }
        entry.description = entry.description.trim().chars().take(140).collect();
        let trigger = entry.trigger.clone();
        let key = |name: &str| format!("{trigger}{}", name.to_lowercase());
        if let Some(&at) = self.seen.get(&key(&name)) {
            let known = &mut self.entries[at];
            if known.description.is_empty() && !entry.description.is_empty() {
                known.description = entry.description;
                if known.argument_hint.is_none() {
                    known.argument_hint = entry.argument_hint;
                }
            }
            return;
        }
        let at = self.entries.len();
        self.seen.insert(key(&name), at);
        for alias in &entry.aliases {
            self.seen.entry(key(alias)).or_insert(at);
        }
        entry.name = name;
        self.entries.push(entry);
    }

    fn found(&mut self, name: &str, manifest: Manifest, source: &str, trigger: &str) {
        if manifest.hidden {
            return;
        }
        self.insert(SlashCommandInfo {
            name: name.into(),
            description: manifest.description.unwrap_or_default(),
            source: source.into(),
            trigger: trigger.into(),
            argument_hint: manifest.argument_hint,
            aliases: Vec::new(),
            execution: Some("passthrough".into()),
        });
    }

    /// Skill folders under `root`. Codex nests them up to three levels deep (`.system/<skill>`);
    /// Claude and Antigravity keep them flat.
    fn skills(&mut self, provider: Provider, root: &Path, source: &str) {
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let depth = if provider == Provider::Codex { 3 } else { 1 };
        let mut visited = HashSet::from([root.clone()]);
        self.skill_dirs(provider, &root, source, depth, &mut visited);
    }

    fn skill_dirs(
        &mut self,
        provider: Provider,
        dir: &Path,
        source: &str,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
    ) {
        for name in children(dir) {
            let reserved = match provider {
                // `synced` holds account skills that a live session reports under their own names.
                Provider::Claude => name.starts_with('.') || name == "synced",
                Provider::Codex => name.starts_with('.') && name != ".system",
                Provider::Antigravity => name.starts_with('.'),
            };
            if reserved {
                continue;
            }
            // A skill folder may be a symlink to anywhere, but its manifest may not leave it.
            let Ok(path) = dir.join(&name).canonicalize() else {
                continue;
            };
            if !path.is_dir() {
                continue;
            }
            match read_manifest(&path, "SKILL.md") {
                Some(mut manifest) => {
                    // Claude invokes a skill by its folder name; the others by its declared name.
                    let declared = match provider {
                        Provider::Claude => None,
                        Provider::Codex | Provider::Antigravity => manifest.name.take(),
                    };
                    let trigger = if provider == Provider::Codex { "$" } else { "/" };
                    self.found(declared.as_deref().unwrap_or(&name), manifest, source, trigger);
                }
                None if depth > 1 && visited.insert(path.clone()) => {
                    self.skill_dirs(provider, &path, source, depth - 1, visited);
                }
                None => {}
            }
        }
    }

    /// Flat `*.md` Antigravity workflows.
    fn workflows(&mut self, dir: &Path, source: &str) {
        let Ok(dir) = dir.canonicalize() else {
            return;
        };
        for file in children(&dir) {
            let Some(stem) = file.strip_suffix(".md") else {
                continue;
            };
            if let Some(mut manifest) = read_manifest(&dir, &file) {
                let declared = manifest.name.take();
                self.found(declared.as_deref().unwrap_or(stem), manifest, source, "/");
            }
        }
    }

    /// Claude custom commands: `a/b/c.md` is `/a:b:c`, at most six levels deep.
    fn commands(&mut self, root: &Path, source: &str) {
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let mut visited = HashSet::from([root.clone()]);
        self.command_dirs(&root, "", source, 6, &mut visited);
    }

    fn command_dirs(
        &mut self,
        dir: &Path,
        prefix: &str,
        source: &str,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
    ) {
        for name in children(dir) {
            if name.starts_with('.') {
                continue;
            }
            if let Some(stem) = name.strip_suffix(".md") {
                if let Some(manifest) = read_manifest(dir, &name) {
                    self.found(&format!("{prefix}{stem}"), manifest, source, "/");
                }
                continue;
            }
            let Ok(path) = dir.join(&name).canonicalize() else {
                continue;
            };
            if !path.is_dir() {
                continue;
            }
            let scoped = format!("{prefix}{name}");
            match read_manifest(&path, "SKILL.md") {
                // A folder with a `SKILL.md` is one command; its other files are its resources.
                Some(manifest) => self.found(&scoped, manifest, source, "/"),
                None if depth > 1 && visited.insert(path.clone()) => {
                    self.command_dirs(&path, &format!("{scoped}:"), source, depth - 1, visited);
                }
                None => {}
            }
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

fn builtin_table(provider: Provider) -> &'static [Builtin] {
    match provider {
        Provider::Claude => CLAUDE,
        Provider::Codex => CODEX,
        Provider::Antigravity => ANTIGRAVITY,
    }
}

pub(super) fn reserved_slash(provider: Provider, name: &str) -> bool {
    matches!(name, "help" | "status" | "allowed-tools")
        || builtin_table(provider).iter().any(|&(command, _, _, aliases, execution)| {
            execution != "passthrough" && (command == name || aliases.contains(&name))
        })
}

/// Cloud remote-control / teleport slash commands blocked by nocap's Local-Only Privacy Guard
/// so shared provider accounts never expose local machine sessions through vendor clouds.
pub(super) fn is_blocked_cloud_slash(provider: Provider, name: &str) -> bool {
    let lower = name.trim().trim_start_matches('/').to_ascii_lowercase();
    match provider {
        Provider::Claude => matches!(lower.as_str(), "remote-control" | "rc" | "teleport" | "cloud"),
        Provider::Codex => matches!(lower.as_str(), "remote-control" | "rc" | "cloud"),
        Provider::Antigravity => matches!(lower.as_str(), "remote-control" | "rc" | "remote-agent"),
    }
}

fn discover_under(
    provider: Provider,
    home: Option<&Path>,
    cwd: Option<&Path>,
    live: &[String],
) -> Vec<SlashCommandInfo> {
    let mut catalog = Catalog::default();
    let builtin = |name: &str, description: &str| SlashCommandInfo {
        name: name.into(),
        description: description.into(),
        source: "builtin".into(),
        trigger: "/".into(),
        argument_hint: None,
        aliases: Vec::new(),
        execution: None,
    };
    for &(name, description, argument_hint, aliases, execution) in builtin_table(provider) {
        catalog.insert(SlashCommandInfo {
            argument_hint: argument_hint.map(Into::into),
            aliases: aliases.iter().map(|&alias| alias.into()).collect(),
            execution: Some(execution.into()),
            ..builtin(name, description)
        });
    }
    match provider {
        Provider::Claude => {
            for (base, source) in [(cwd, "project"), (home, "skill")] {
                let Some(base) = base else { continue };
                catalog.commands(&base.join(".claude/commands"), source);
                catalog.skills(provider, &base.join(".claude/skills"), "skill");
            }
        }
        Provider::Codex => {
            if let Some(cwd) = cwd {
                catalog.skills(provider, &cwd.join(".agents/skills"), "project");
                catalog.skills(provider, &cwd.join(".codex/skills"), "project");
            }
            if let Some(home) = home {
                catalog.skills(provider, &home.join(".codex/skills"), "skill");
                catalog.skills(provider, &home.join(".agents/skills"), "skill");
            }
        }
        Provider::Antigravity => {
            let levels = cwd.map(project_dirs).unwrap_or_default();
            let agent_dirs = levels
                .iter()
                .flat_map(|level| AGENT_DIRS.iter().map(move |dir| level.join(dir)));
            for dir in agent_dirs.clone() {
                catalog.skills(provider, &dir.join("skills"), "skill");
            }
            for dir in agent_dirs {
                catalog.workflows(&dir.join("workflows"), "project");
            }
            if let Some(home) = home {
                catalog.skills(provider, &home.join(".gemini/config/skills"), "skill");
                catalog.workflows(&home.join(".gemini/config/global_workflows"), "skill");
                catalog.workflows(&home.join(".gemini/config/workflows"), "skill");
                catalog.skills(provider, &home.join(".agents/skills"), "skill");
                catalog.skills(
                    provider,
                    &home.join(".gemini/antigravity/builtin/skills"),
                    "skill",
                );
            }
        }
    }
    for name in live {
        if is_blocked_cloud_slash(provider, name) {
            continue;
        }
        catalog.insert(builtin(name, ""));
    }
    let group = |entry: &SlashCommandInfo| match entry.source.as_str() {
        "builtin" => 0,
        "project" => 1,
        _ => 2,
    };
    // Built-ins keep their native order (the sort is stable); the rest is alphabetical.
    catalog.entries.sort_by_cached_key(|entry| {
        let group = group(entry);
        let name = if group == 0 {
            String::new()
        } else {
            entry.name.to_lowercase()
        };
        (group, name)
    });
    catalog.entries
}

/// Capability probes omit the cwd; thread commands include the project catalog.
pub(super) async fn command_entries(
    provider: Provider,
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    live: Vec<String>,
) -> Vec<SlashCommandInfo> {
    tokio::task::spawn_blocking(move || discover_under(provider, home.as_deref(), cwd.as_deref(), &live))
        .await
        .expect("command discovery worker panicked")
}

/// Legacy flat list: bare names for `/` commands and `$name` for Codex skills.
#[cfg(test)]
pub(super) async fn command_names(
    provider: Provider,
    home: Option<PathBuf>,
    live: Vec<String>,
) -> Vec<String> {
    command_entries(provider, home, None, live)
        .await
        .into_iter()
        .map(legacy_command_name)
        .collect()
}

pub(super) fn legacy_command_name(entry: SlashCommandInfo) -> String {
    match entry.trigger.as_str() {
        "$" => format!("${}", entry.name),
        _ => entry.name,
    }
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

        fn link(&self, target: &Path, name: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, path).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    const ALL: [Provider; 3] = [Provider::Codex, Provider::Claude, Provider::Antigravity];

    fn builtins(provider: Provider) -> Vec<SlashCommandInfo> {
        discover_under(provider, None, None, &[])
    }

    fn find<'a>(entries: &'a [SlashCommandInfo], name: &str) -> Option<&'a SlashCommandInfo> {
        entries.iter().find(|c| c.name == name)
    }

    fn names(entries: &[SlashCommandInfo]) -> Vec<&str> {
        entries.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn discovers_each_provider_in_project_and_user_roots() {
        let home = Fixture::new();
        let cwd = Fixture::new();
        let doc = "---\nname: 'Named'\ndescription: >-\n  First line:\n  second line\n---\n# Body";
        for (provider, project_skill, user_skill, trigger, source) in [
            (Provider::Codex, ".codex/skills", ".codex/skills", "$", "project"),
            (
                Provider::Antigravity,
                ".agents/skills",
                ".gemini/config/skills",
                "/",
                "skill",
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
            assert_eq!(named[0].source, source);
            assert_eq!(named[0].trigger, trigger);
            assert_eq!(named[0].execution.as_deref(), Some("passthrough"));
            let global = find(&entries, "global").unwrap();
            assert_eq!(global.description, "Writes # notes");
            assert_eq!((global.source.as_str(), global.trigger.as_str()), ("skill", trigger));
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
    fn builtin_tables_are_complete_and_never_bleed_across_providers() {
        for provider in ALL {
            let entries = builtins(provider);
            for entry in &entries {
                assert_eq!(entry.source, "builtin");
                assert_eq!(entry.trigger, "/");
                assert!(!entry.description.is_empty(), "{provider:?} {}", entry.name);
                assert!(
                    matches!(
                        entry.execution.as_deref(),
                        Some("side" | "rpc" | "local" | "passthrough")
                    ),
                    "{provider:?} {}",
                    entry.name
                );
            }
            // No built-in is listed twice, and no alias shadows another built-in.
            let table = match provider {
                Provider::Codex => CODEX,
                Provider::Claude => CLAUDE,
                Provider::Antigravity => ANTIGRAVITY,
            };
            assert_eq!(entries.len(), table.len());
            for entry in &entries {
                for alias in &entry.aliases {
                    assert!(find(&entries, alias).is_none(), "{provider:?} {alias}");
                }
            }
            let side: Vec<_> = entries
                .iter()
                .filter(|c| c.execution.as_deref() == Some("side"))
                .collect();
            assert_eq!(side.len(), 1);
            assert_eq!(side[0].argument_hint.as_deref(), Some("[question]"));
        }

        let codex = builtins(Provider::Codex);
        assert_eq!(names(&codex)[..4], ["side", "review", "compact", "fork"]);
        assert_eq!(codex.len(), 30);
        let side = find(&codex, "side").unwrap();
        assert_eq!(
            side.description,
            "Start a side conversation in a temporary fork without polluting the main thread"
        );
        assert_eq!(side.execution.as_deref(), Some("side"));
        for absent in ["btw", "fast", "ultrafast", "security-review", "grill-me"] {
            assert!(find(&codex, absent).is_none(), "codex {absent}");
        }
        let review = find(&codex, "review").unwrap();
        assert_eq!(review.description, "Review my current changes and find issues");
        assert_eq!(review.argument_hint.as_deref(), Some("[target]"));
        assert_eq!(review.execution.as_deref(), Some("rpc"));
        for name in ["init", "goal", "recap"] {
            assert_eq!(find(&codex, name).unwrap().execution.as_deref(), Some("local"));
        }
        assert_eq!(find(&codex, "rename").unwrap().argument_hint.as_deref(), Some("<title>"));
        assert!(codex.iter().all(|c| c.aliases.is_empty()));

        let claude = builtins(Provider::Claude);
        assert_eq!(claude.len(), 34);
        let btw = find(&claude, "btw").unwrap();
        assert_eq!(btw.description, "Ask a side question without interrupting Claude");
        assert_eq!(btw.execution.as_deref(), Some("side"));
        for absent in ["side", "review", "agents", "cost", "new", "grill-me", "worktree"] {
            assert!(find(&claude, absent).is_none(), "claude {absent}");
        }
        for name in ["memory", "doctor"] {
            assert_eq!(find(&claude, name).unwrap().execution.as_deref(), Some("local"));
        }
        assert_eq!(find(&claude, "usage").unwrap().aliases, ["cost", "stats"]);
        assert_eq!(find(&claude, "clear").unwrap().aliases, ["reset", "new"]);
        let rename = find(&claude, "rename").unwrap();
        assert_eq!(rename.aliases, ["name"]);
        assert_eq!(rename.argument_hint.as_deref(), Some("<title>"));
        assert_eq!(find(&claude, "model").unwrap().argument_hint.as_deref(), Some("[model]"));
        assert_eq!(find(&claude, "compact").unwrap().argument_hint, None);

        let agy = builtins(Provider::Antigravity);
        assert_eq!(agy.len(), 33);
        let btw = find(&agy, "btw").unwrap();
        assert_eq!(
            btw.description,
            "Ask a side question without interrupting the current task"
        );
        assert_eq!(btw.execution.as_deref(), Some("side"));
        for absent in ["side", "status", "memory", "workflows", "review", "swarm", "automation"] {
            assert!(find(&agy, absent).is_none(), "antigravity {absent}");
        }
        assert_eq!(names(&agy)[..3], ["goal", "compact", "plan"]);
        assert!(agy[..10].iter().all(|c| c.execution.as_deref() == Some("passthrough")));
        for name in ["mcp", "plugin", "codesearch", "context", "credits"] {
            assert_eq!(find(&agy, name).unwrap().execution.as_deref(), Some("local"));
        }
        assert_eq!(find(&agy, "codesearch").unwrap().aliases, ["cs", "search"]);
        assert_eq!(find(&agy, "plugin").unwrap().aliases, ["plugins"]);
        assert_eq!(find(&agy, "copy").unwrap().argument_hint.as_deref(), Some("[n|btw]"));
    }

    #[test]
    fn an_alias_or_builtin_name_is_never_listed_twice() {
        let home = Fixture::new();
        home.write(".claude/commands/cost.md", "A custom cost command");
        home.write(".claude/skills/btw/SKILL.md", "---\ndescription: Shadow\n---");
        let live = ["cost".into(), "Settings".into(), "usage".into(), "vim".into()];
        let claude = discover_under(Provider::Claude, Some(&home.0), None, &live);
        for hidden in ["cost", "Settings", "settings"] {
            assert!(find(&claude, hidden).is_none(), "{hidden}");
        }
        assert_eq!(claude.iter().filter(|c| c.name == "usage").count(), 1);
        assert_eq!(
            find(&claude, "btw").unwrap().description,
            "Ask a side question without interrupting Claude"
        );
        let vim = find(&claude, "vim").unwrap();
        assert_eq!((vim.source.as_str(), vim.execution.as_deref()), ("builtin", None));
        // Live commands trail the native table instead of being sorted into it.
        assert_eq!(names(&claude)[..2], ["btw", "compact"]);
        assert_eq!(claude[CLAUDE.len()].name, "vim");

        // `$review` is a Codex skill; `/review` stays the built-in.
        home.write(".codex/skills/review/SKILL.md", "---\ndescription: Skill review\n---");
        let codex = discover_under(Provider::Codex, Some(&home.0), None, &[]);
        let reviews: Vec<_> = codex.iter().filter(|c| c.name == "review").collect();
        assert_eq!(reviews.len(), 2);
        assert_eq!((reviews[0].trigger.as_str(), reviews[0].source.as_str()), ("/", "builtin"));
        assert_eq!((reviews[1].trigger.as_str(), reviews[1].source.as_str()), ("$", "skill"));
        assert_eq!(reviews[1].description, "Skill review");
    }

    #[test]
    fn symlinked_skill_folders_are_followed_but_manifests_may_not_escape() {
        let home = Fixture::new();
        let elsewhere = Fixture::new();
        elsewhere.write(
            "tools/ego-browser/SKILL.md",
            "---\nname: ego-browser-internal\ndescription: Drive the browser\n---",
        );
        elsewhere.write("secret.md", "---\ndescription: Leaked\n---");
        let skill = elsewhere.0.join("tools/ego-browser");

        home.link(&skill, ".claude/skills/ego-browser");
        home.link(&skill, ".agents/skills/ego-browser");
        home.link(&skill, ".gemini/config/skills/ego-browser");
        // A real folder whose manifest is a symlink to a file outside of it.
        home.link(&elsewhere.0.join("secret.md"), ".claude/skills/escape/SKILL.md");
        home.link(&elsewhere.0.join("secret.md"), ".agents/skills/escape/SKILL.md");
        home.link(&elsewhere.0.join("secret.md"), ".claude/commands/escape.md");
        home.link(&elsewhere.0.join("missing"), ".claude/skills/dangling");
        home.write(".claude/skills/.trash/SKILL.md", "---\ndescription: Deleted\n---");
        home.write(".claude/skills/.trash/old/SKILL.md", "---\ndescription: Deleted\n---");
        home.write(".claude/skills/synced/SKILL.md", "---\ndescription: Reserved\n---");
        home.write(".claude/skills/synced/pdf/SKILL.md", "---\ndescription: Synced\n---");
        home.write(".claude/skills/loose.md", "---\ndescription: Not a skill\n---");

        let claude = discover_under(Provider::Claude, Some(&home.0), None, &[]);
        let ego = find(&claude, "ego-browser").unwrap();
        assert_eq!(ego.description, "Drive the browser");
        assert_eq!((ego.source.as_str(), ego.trigger.as_str()), ("skill", "/"));
        for hidden in [
            "ego-browser-internal",
            "escape",
            "dangling",
            ".trash",
            "old",
            "synced",
            "pdf",
            "loose",
        ] {
            assert!(find(&claude, hidden).is_none(), "claude {hidden}");
        }

        let codex = discover_under(Provider::Codex, Some(&home.0), None, &[]);
        let ego = find(&codex, "ego-browser-internal").unwrap();
        assert_eq!((ego.source.as_str(), ego.trigger.as_str()), ("skill", "$"));
        assert!(find(&codex, "escape").is_none());

        let agy = discover_under(Provider::Antigravity, Some(&home.0), None, &[]);
        assert_eq!(
            find(&agy, "ego-browser-internal").unwrap().description,
            "Drive the browser"
        );
    }

    #[test]
    fn manifests_are_capped_and_can_hide_themselves() {
        let home = Fixture::new();
        home.write(
            ".claude/skills/internal/SKILL.md",
            "---\ndescription: Model only\nuser-invocable: false\n---",
        );
        home.write(
            ".claude/skills/disabled/SKILL.md",
            "---\ndisable-slash-command: True\n---\nBody",
        );
        home.write(
            ".claude/skills/visible/SKILL.md",
            "---\nuser-invocable: true\ndisable-slash-command: false\nargument-hint: \"[issue]\"\n---\n\n# Title\n\n  First body line.\nSecond.",
        );
        home.write(".claude/commands/quiet.md", "---\nuser-invocable: false\n---");
        // Frontmatter that only closes past the 32 KiB cap still yields what was read.
        home.write(
            ".claude/skills/huge/SKILL.md",
            &format!("---\ndescription: Big\nx: {}\nuser-invocable: false\n---", "y".repeat(40_000)),
        );
        let claude = discover_under(Provider::Claude, Some(&home.0), None, &[]);
        for hidden in ["internal", "disabled", "quiet"] {
            assert!(find(&claude, hidden).is_none(), "{hidden}");
        }
        let visible = find(&claude, "visible").unwrap();
        assert_eq!(visible.description, "First body line.");
        assert_eq!(visible.argument_hint.as_deref(), Some("[issue]"));
        assert_eq!(find(&claude, "huge").unwrap().description, "Big");
    }

    #[test]
    fn claude_commands_are_namespaced_by_folder() {
        let home = Fixture::new();
        let cwd = Fixture::new();
        cwd.write(
            ".claude/commands/a/b/c.md",
            "---\ndescription: Nested\nargument-hint: [pr-number] [priority]\n---",
        );
        cwd.write(".claude/commands/top.md", "# Heading\nFrom the body");
        cwd.write(".claude/commands/x/SKILL.md", "---\nname: ignored\ndescription: Folder skill\n---");
        cwd.write(".claude/commands/x/reference.md", "---\ndescription: Resource\n---");
        cwd.write(".claude/commands/x/deep/inner.md", "");
        cwd.write(".claude/commands/ns/y/SKILL.md", "");
        cwd.write(".claude/commands/.hidden/secret.md", "");
        cwd.write(".claude/commands/notes.txt", "");
        cwd.write(".claude/commands/1/2/3/4/5/six.md", "");
        cwd.write(".claude/commands/1/2/3/4/5/6/seven.md", "");
        cwd.link(&cwd.0.join(".claude/commands"), ".claude/commands/a/cycle");
        home.write(".claude/commands/a/b/c.md", "---\ndescription: Shadowed\n---");
        home.write(".claude/commands/git/commit.md", "");
        home.write(".claude/skills/dir-name/SKILL.md", "---\nname: Declared Name\n---");

        let cs = discover_under(Provider::Claude, Some(&home.0), Some(&cwd.0), &[]);
        let nested = find(&cs, "a:b:c").unwrap();
        assert_eq!(nested.description, "Nested");
        assert_eq!(nested.argument_hint.as_deref(), Some("[pr-number] [priority]"));
        assert_eq!(nested.source, "project");
        assert_eq!(nested.execution.as_deref(), Some("passthrough"));
        assert_eq!(cs.iter().filter(|c| c.name == "a:b:c").count(), 1);
        assert_eq!(find(&cs, "top").unwrap().description, "From the body");
        assert_eq!(find(&cs, "x").unwrap().description, "Folder skill");
        assert_eq!(find(&cs, "git:commit").unwrap().source, "skill");
        assert!(find(&cs, "ns:y").is_some());
        assert!(find(&cs, "1:2:3:4:5:six").is_some());
        assert!(find(&cs, "dir-name").is_some());
        let listed = names(&cs);
        for absent in ["ignored", "x:reference", "x:deep:inner", "secret", "notes", "Declared"] {
            assert!(!listed.contains(&absent), "{absent}");
        }
        assert!(!listed.iter().any(|name| {
            name.contains("seven") || name.contains("cycle") || name.contains("hidden")
        }));
    }

    #[test]
    fn codex_skills_are_found_recursively_in_priority_order() {
        let home = Fixture::new();
        let cwd = Fixture::new();
        let skill = |description: &str| format!("---\ndescription: {description}\n---");
        cwd.write(".agents/skills/shared/SKILL.md", &skill("Project agents"));
        cwd.write(".codex/skills/shared/SKILL.md", &skill("Project codex"));
        cwd.write(".codex/skills/local/SKILL.md", &skill("Local"));
        home.write(".codex/skills/shared/SKILL.md", &skill("Home codex"));
        home.write(".codex/skills/.system/skill-creator/SKILL.md", &skill("Create skills"));
        home.write(".codex/skills/.system/openai-docs/SKILL.md", &skill("Docs"));
        home.write(".codex/skills/.cache/stale/SKILL.md", &skill("Stale"));
        home.write(".codex/skills/team/group/three/SKILL.md", &skill("Depth three"));
        home.write(".codex/skills/team/group/three/nested/SKILL.md", &skill("Inside a skill"));
        home.write(".codex/skills/team/group/sub/four/SKILL.md", &skill("Depth four"));
        home.write(".codex/skills/user/SKILL.md", "---\nname: imagegen\n---\nGenerate images");
        home.write(".agents/skills/ego-browser/SKILL.md", &skill("Browser"));
        home.write(".agents/skills/reverse-engineer-anything/SKILL.md", &skill("REA"));
        home.write(
            ".agents/skills/user/SKILL.md",
            "---\nname: imagegen\ndescription: Lower priority\n---",
        );
        home.link(&home.0.join(".codex/skills"), ".codex/skills/team/cycle");

        let codex = discover_under(Provider::Codex, Some(&home.0), Some(&cwd.0), &[]);
        let skills: Vec<_> = codex.iter().filter(|c| c.trigger == "$").collect();
        assert!(skills.iter().all(|c| c.execution.as_deref() == Some("passthrough")));
        assert_eq!(
            skills
                .iter()
                .map(|c| (c.name.as_str(), c.source.as_str(), c.description.as_str()))
                .collect::<Vec<_>>(),
            [
                ("local", "project", "Local"),
                ("shared", "project", "Project agents"),
                ("ego-browser", "skill", "Browser"),
                ("imagegen", "skill", "Generate images"),
                ("openai-docs", "skill", "Docs"),
                ("reverse-engineer-anything", "skill", "REA"),
                ("skill-creator", "skill", "Create skills"),
                ("three", "skill", "Depth three"),
            ]
        );
        // Neither Claude nor Antigravity reads the Codex-only roots.
        for provider in [Provider::Claude, Provider::Antigravity] {
            let other = discover_under(provider, Some(&home.0), None, &[]);
            assert!(find(&other, "skill-creator").is_none());
            assert!(other.iter().all(|c| c.trigger == "/"));
        }
    }

    #[tokio::test]
    async fn legacy_names_prefix_codex_skills_with_a_dollar() {
        let home = Fixture::new();
        home.write(".codex/skills/imagegen/SKILL.md", "");
        home.write(".claude/skills/pdf/SKILL.md", "");
        let codex = command_names(Provider::Codex, Some(home.0.clone()), Vec::new()).await;
        assert!(codex.contains(&"$imagegen".to_owned()));
        assert!(codex.contains(&"side".to_owned()));
        assert!(!codex.iter().any(|name| name == "imagegen" || name == "btw"));
        let claude = command_names(Provider::Claude, Some(home.0.clone()), vec!["live".into()]).await;
        assert!(["btw", "pdf", "live"].iter().all(|name| claude.iter().any(|c| c == name)));
        assert!(!claude.iter().any(|name| name.starts_with('$') || name == "side"));
        let entries = command_entries(Provider::Codex, Some(home.0.clone()), None, Vec::new()).await;
        assert_eq!(entries.len(), codex.len());
        assert_eq!(find(&entries, "imagegen").unwrap().trigger, "$");
    }

    #[test]
    fn antigravity_walks_to_the_git_root_and_honors_disabled_skills() {
        let home = Fixture::new();
        let repo = Fixture::new();
        let skill = |name: &str, description: &str| {
            format!("---\nname: {name}\ndescription: {description}\n---")
        };
        repo.write(".git/HEAD", "");
        repo.write("pkg/app/src/main.rs", "");
        repo.write("pkg/app/.agents/skills/near/SKILL.md", &skill("near", "Nearest"));
        repo.write("pkg/_agent/skills/near/SKILL.md", &skill("near", "Farther"));
        repo.write("pkg/.agent/skills/mid/SKILL.md", &skill("mid", "Middle"));
        repo.write("_agents/skills/root/SKILL.md", &skill("root", "Root"));
        repo.write("_agents/workflows/release.md", "---\ndescription: Ship it\n---");
        repo.write("pkg/app/_agent/workflows/near.md", "---\ndescription: Workflow loses\n---");
        repo.write("pkg/app/.agent/workflows/notes.txt", "");
        repo.write("other/.agents/skills/sibling/SKILL.md", &skill("sibling", "Unrelated"));

        home.write(".gemini/config/skills/shared/SKILL.md", &skill("shared", "Config wins"));
        home.write(".agents/skills/shared/SKILL.md", &skill("shared", "Agents loses"));
        home.write(".agents/skills/ego-browser/SKILL.md", &skill("ego-browser", "Browser"));
        home.write(".gemini/config/global_workflows/daily.md", "Daily standup");
        home.write(".gemini/config/workflows/weekly.md", "---\nname: weekly-review\n---");
        let builtin = ".gemini/antigravity/builtin/skills";
        for internal in [
            "conversations",
            "swarm_monitor",
            "swarm_narrator",
            "swarm_pane",
            "ui-plugin-navigation",
        ] {
            home.write(
                &format!("{builtin}/{internal}/SKILL.md"),
                &format!("---\nname: {internal}\ndescription: Internal\ndisable-slash-command: true\n---"),
            );
        }
        home.write(
            &format!("{builtin}/native_swarm/SKILL.md"),
            &skill("swarm", "Coordinate a swarm of agents"),
        );
        home.write(
            &format!("{builtin}/automation/SKILL.md"),
            &skill("automation", "Create recurring automations"),
        );
        // An empty override keeps its precedence but borrows the bundled description.
        home.write(".gemini/config/skills/automation/SKILL.md", "---\nname: automation\n---");

        let cwd = repo.0.join("pkg/app/src");
        let agy = discover_under(Provider::Antigravity, Some(&home.0), Some(&cwd), &[]);
        let described = |name: &str| {
            let entry = find(&agy, name).unwrap_or_else(|| panic!("missing {name}"));
            (entry.source.as_str(), entry.description.as_str())
        };
        assert_eq!(described("near"), ("skill", "Nearest"));
        assert_eq!(described("mid"), ("skill", "Middle"));
        assert_eq!(described("root"), ("skill", "Root"));
        assert_eq!(described("release"), ("project", "Ship it"));
        assert_eq!(described("shared"), ("skill", "Config wins"));
        assert_eq!(described("ego-browser"), ("skill", "Browser"));
        assert_eq!(described("daily"), ("skill", "Daily standup"));
        assert_eq!(described("weekly-review"), ("skill", ""));
        assert_eq!(described("swarm"), ("skill", "Coordinate a swarm of agents"));
        assert_eq!(described("automation"), ("skill", "Create recurring automations"));
        assert_eq!(agy.iter().filter(|c| c.name == "near").count(), 1);
        for hidden in [
            "conversations",
            "swarm_monitor",
            "swarm_narrator",
            "swarm_pane",
            "ui-plugin-navigation",
            "native_swarm",
            "sibling",
            "notes",
        ] {
            assert!(find(&agy, hidden).is_none(), "{hidden}");
        }
        assert!(agy.iter().all(|c| c.trigger == "/"));

        // Without a repository only the working directory itself is searched.
        let plain = Fixture::new();
        plain.write(".agents/skills/outer/SKILL.md", "");
        plain.write("sub/.agents/skills/inner/SKILL.md", "");
        let sub = plain.0.join("sub");
        let agy = discover_under(Provider::Antigravity, None, Some(&sub), &[]);
        assert!(find(&agy, "inner").is_some());
        assert!(find(&agy, "outer").is_none());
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

    #[test]
    fn cloud_remote_slash_commands_are_blocked_and_filtered_from_live_catalog() {
        assert!(is_blocked_cloud_slash(Provider::Claude, "remote-control"));
        assert!(is_blocked_cloud_slash(Provider::Claude, "/rc"));
        assert!(is_blocked_cloud_slash(Provider::Claude, "teleport"));
        assert!(is_blocked_cloud_slash(Provider::Claude, "cloud"));
        assert!(!is_blocked_cloud_slash(Provider::Claude, "btw"));

        assert!(is_blocked_cloud_slash(Provider::Codex, "remote-control"));
        assert!(is_blocked_cloud_slash(Provider::Codex, "cloud"));
        assert!(!is_blocked_cloud_slash(Provider::Codex, "side"));

        assert!(is_blocked_cloud_slash(Provider::Antigravity, "remote-control"));
        assert!(is_blocked_cloud_slash(Provider::Antigravity, "remote-agent"));
        assert!(!is_blocked_cloud_slash(Provider::Antigravity, "btw"));

        let live = vec![
            "help".to_owned(),
            "remote-control".to_owned(),
            "teleport".to_owned(),
            "cloud".to_owned(),
        ];
        let entries = discover_under(Provider::Claude, None, None, &live);
        assert!(entries.iter().any(|e| e.name == "help"));
        assert!(!entries.iter().any(|e| e.name == "remote-control"));
        assert!(!entries.iter().any(|e| e.name == "teleport"));
        assert!(!entries.iter().any(|e| e.name == "cloud"));
    }
}
