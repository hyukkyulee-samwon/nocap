use chat_protocol::{Provider, SlashCommandInfo, WorkspaceFileEntry};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};

type Builtin = (&'static str, &'static str, Option<&'static str>, &'static [&'static str], &'static str);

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
    ("effort", "Set reasoning effort level", Some("[level]"), &[], "local"),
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

const AGENT_DIRS: &[&str] = &[".agents", ".agent", "_agents", "_agent"];
const SKIP: &[&str] = &[
    ".git", "node_modules", "target", ".nocap-worktrees", "build", "dist", ".gradle", ".next", "__pycache__",
];

/// More to leave out of a file search of the whole home folder: other apps' data and logins.
const SKIP_IN_HOME: &[&str] = &["Library", ".codex", ".claude", ".gemini", ".ssh", ".aws", ".gnupg"];
/// Folders in the home folder that macOS asks the user about before an app may read them. They are listed, not opened.
const ASKS_IN_HOME: &[&str] = &["Desktop", "Documents", "Downloads", "Movies", "Music", "Pictures"];

#[derive(Clone, Default)]
struct Manifest {
    name: Option<String>,
    description: Option<String>,
    argument_hint: Option<String>,
    hidden: bool,
}

fn manifest(text: &str) -> Manifest {
    let mut out = Manifest::default();
    let mut lines = text.trim_prefix('\u{feff}').lines().peekable();
    if lines.peek().map(|s| s.trim_end()) == Some("---") {
        lines.next();
        let mut header = lines.by_ref().take_while(|s| !matches!(s.trim_end(), "---" | "...")).peekable();
        while let Some(line) = header.next() {
            let Some((key, raw)) = line.split_once(':') else { continue };
            if !matches!(key, "name" | "description" | "argument-hint" | "user-invocable" | "disable-slash-command") {
                continue;
            }
            let mut val = raw.trim().to_owned();
            if val.starts_with(['|', '>']) {
                val.clear();
            }
            while let Some(l) = header.next_if(|s| s.is_empty() || s.starts_with(char::is_whitespace)) {
                if !l.trim().is_empty() {
                    val.push(' ');
                    val.push_str(l.trim());
                }
            }
            let v = val.trim();
            let scalar = if let Some(q) = v.strip_prefix('\'') {
                q.rsplit_once('\'').map(|(s, _)| s.replace("''", "'"))
            } else if v.starts_with('"') {
                serde_json::Deserializer::from_str(v).into_iter::<String>().next().and_then(Result::ok)
            } else {
                Some(v.split_once(" #").map_or(v, |(s, _)| s).trim().to_owned())
            }
            .filter(|s| !s.is_empty());
            match key {
                "name" => out.name = scalar,
                "description" => out.description = scalar,
                "argument-hint" => out.argument_hint = scalar,
                flag => {
                    let hides = if flag == "user-invocable" { "false" } else { "true" };
                    out.hidden |= scalar.is_some_and(|s| s.eq_ignore_ascii_case(hides));
                }
            }
        }
    }
    if out.description.is_none() {
        out.description = lines.map(str::trim).find(|s| !s.is_empty() && !s.starts_with('#')).map(str::to_owned);
    }
    out
}

type ManifestCacheMap = HashMap<PathBuf, (u64, u128, Manifest)>;

fn manifest_cache() -> &'static Mutex<ManifestCacheMap> {
    static CACHE: OnceLock<Mutex<ManifestCacheMap>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn read_manifest(dir: &Path, file: &str) -> Option<Manifest> {
    let path = dir.join(file).canonicalize().ok()?;
    let meta = fs::metadata(&path).ok()?;
    if !path.starts_with(dir) || !meta.is_file() {
        return None;
    }
    let sig = (
        meta.len(),
        meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()),
    );
    if let Some((len, ns, cached)) = manifest_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&path)
        && (*len, *ns) == sig
    {
        return Some(cached.clone());
    }
    let mut buf = Vec::new();
    fs::File::open(&path).ok()?.take(32 * 1024).read_to_end(&mut buf).ok()?;
    let parsed = manifest(&String::from_utf8_lossy(&buf));
    let mut cache = manifest_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 1024 {
        cache.clear();
    }
    cache.insert(path, (sig.0, sig.1, parsed.clone()));
    Some(parsed)
}

fn children(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    names
}

pub(crate) fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let Ok(cwd) = cwd.canonicalize() else { return Vec::new() };
    let chain: Vec<&Path> = cwd.ancestors().collect();
    let take = chain.split_once(|d| d.join(".git").exists()).map_or(1, |(below, _)| below.len() + 1);
    chain.into_iter().take(take).map(Path::to_path_buf).collect()
}

#[derive(Default)]
struct Catalog {
    entries: Vec<SlashCommandInfo>,
    seen: HashMap<String, usize>,
    disabled_skill_files: HashSet<PathBuf>,
    disabled_dollar_names: HashSet<String>,
}

impl Catalog {
    fn is_disabled_dollar_skill(&self, name: &str) -> bool {
        !self.disabled_dollar_names.is_empty()
            && self.disabled_dollar_names.contains(&name.trim().trim_start_matches('$').to_ascii_lowercase())
    }

    fn insert(&mut self, mut entry: SlashCommandInfo) {
        let name = entry.name.trim().trim_start_matches(['/', '$']).to_owned();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return;
        }
        if entry.trigger == "$" && self.is_disabled_dollar_skill(&name) {
            return;
        }
        entry.description = entry.description.trim().chars().take(140).collect();
        let make_key = |n: &str| format!("{}{}", entry.trigger, n.to_lowercase());
        let primary = make_key(&name);
        if let Some(&at) = self.seen.get(&primary) {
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
        self.seen.insert(primary, at);
        for alias in &entry.aliases {
            self.seen.entry(make_key(alias)).or_insert(at);
        }
        entry.name = name;
        self.entries.push(entry);
    }

    fn found(&mut self, name: &str, m: Manifest, source: &str, trigger: &str) {
        if m.hidden {
            return;
        }
        self.insert(SlashCommandInfo {
            name: name.into(),
            description: m.description.unwrap_or_default(),
            source: source.into(),
            trigger: trigger.into(),
            argument_hint: m.argument_hint,
            aliases: Vec::new(),
            execution: Some("passthrough".into()),
        });
    }

    fn skills(&mut self, provider: Provider, root: &Path, source: &str) {
        let Ok(root) = root.canonicalize() else { return };
        let depth = if provider == Provider::Codex { 3 } else { 1 };
        let mut visited = HashSet::from([root.clone()]);
        self.skill_dirs(provider, &root, source, depth, &mut visited);
    }

    fn skill_dirs(&mut self, provider: Provider, dir: &Path, source: &str, depth: usize, visited: &mut HashSet<PathBuf>) {
        for name in children(dir) {
            let reserved = match provider {
                Provider::Claude => name.starts_with('.') || name == "synced",
                Provider::Codex => name.starts_with('.') && name != ".system",
                Provider::Antigravity => name.starts_with('.'),
            };
            if reserved {
                continue;
            }
            let Ok(path) = dir.join(&name).canonicalize() else { continue };
            if !path.is_dir() {
                continue;
            }
            if provider == Provider::Codex
                && !self.disabled_skill_files.is_empty()
                && path.join("SKILL.md").canonicalize().is_ok_and(|md| self.disabled_skill_files.contains(&md))
            {
                continue;
            }
            match read_manifest(&path, "SKILL.md") {
                Some(mut m) => {
                    let declared = (provider != Provider::Claude).then(|| m.name.take()).flatten();
                    let trigger = if provider == Provider::Codex { "$" } else { "/" };
                    self.found(declared.as_deref().unwrap_or(&name), m, source, trigger);
                }
                None if depth > 1 && visited.insert(path.clone()) => {
                    self.skill_dirs(provider, &path, source, depth - 1, visited);
                }
                None => {}
            }
        }
    }

    fn workflows(&mut self, dir: &Path, source: &str) {
        let Ok(dir) = dir.canonicalize() else { return };
        for file in children(&dir) {
            let Some(stem) = file.strip_suffix(".md") else { continue };
            if let Some(mut m) = read_manifest(&dir, &file) {
                let declared = m.name.take();
                self.found(declared.as_deref().unwrap_or(stem), m, source, "/");
            }
        }
    }

    fn commands(&mut self, root: &Path, source: &str) {
        let Ok(root) = root.canonicalize() else { return };
        let mut visited = HashSet::from([root.clone()]);
        self.command_dirs(&root, "", source, 6, &mut visited);
    }

    fn command_dirs(&mut self, dir: &Path, prefix: &str, source: &str, depth: usize, visited: &mut HashSet<PathBuf>) {
        for name in children(dir) {
            if name.starts_with('.') {
                continue;
            }
            if let Some(stem) = name.strip_suffix(".md") {
                if let Some(m) = read_manifest(dir, &name) {
                    self.found(&format!("{prefix}{stem}"), m, source, "/");
                }
                continue;
            }
            let Ok(path) = dir.join(&name).canonicalize() else { continue };
            if !path.is_dir() {
                continue;
            }
            let scoped = format!("{prefix}{name}");
            match read_manifest(&path, "SKILL.md") {
                Some(m) => self.found(&scoped, m, source, "/"),
                None if depth > 1 && visited.insert(path.clone()) => {
                    self.command_dirs(&path, &format!("{scoped}:"), source, depth - 1, visited);
                }
                None => {}
            }
        }
    }
}

#[allow(dead_code)]
pub fn discover_commands(provider: Provider, cwd: Option<&str>, live_commands: &[String]) -> Vec<SlashCommandInfo> {
    discover_commands_with_entries(provider, cwd, &[], live_commands)
}

pub fn discover_commands_with_entries(
    provider: Provider,
    cwd: Option<&str>,
    live_entries: &[SlashCommandInfo],
    live_commands: &[String],
) -> Vec<SlashCommandInfo> {
    discover_under_with_entries_and_disabled(
        provider,
        dirs::home_dir().as_deref(),
        cwd,
        live_commands,
        live_entries,
        &HashSet::new(),
    )
}

#[allow(dead_code)]
pub(crate) fn discover_under_with_entries_and_disabled(
    provider: Provider,
    home: Option<&Path>,
    cwd: Option<&str>,
    live: &[String],
    live_entries: &[SlashCommandInfo],
    disabled: &HashSet<String>,
) -> Vec<SlashCommandInfo> {
    discover_under_core(provider, home, None, cwd.map(Path::new), live, live_entries, disabled)
}

fn builtin_table(provider: Provider) -> &'static [Builtin] {
    match provider {
        Provider::Claude => CLAUDE,
        Provider::Codex => CODEX,
        Provider::Antigravity => ANTIGRAVITY,
    }
}

pub fn is_slash_command(prompt: &str) -> bool {
    prompt.split_whitespace().next().and_then(|word| word.strip_prefix('/'))
        .is_some_and(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':')))
}

#[allow(dead_code)]
pub(crate) fn is_known_builtin(provider: Provider, name: &str) -> bool {
    let lower = name.trim().trim_start_matches('/').to_ascii_lowercase();
    builtin_table(provider)
        .iter()
        .any(|&(cmd, _, _, aliases, _)| cmd.eq_ignore_ascii_case(&lower) || aliases.iter().any(|a| a.eq_ignore_ascii_case(&lower)))
}

pub(super) fn reserved_slash(provider: Provider, name: &str) -> bool {
    matches!(name, "help" | "status" | "allowed-tools")
        || builtin_table(provider)
            .iter()
            .any(|&(cmd, _, _, aliases, exec)| exec != "passthrough" && (cmd == name || aliases.contains(&name)))
}

pub(super) fn is_blocked_cloud_slash(provider: Provider, name: &str) -> bool {
    let lower = name.trim().trim_start_matches('/').to_ascii_lowercase();
    match provider {
        Provider::Claude => matches!(lower.as_str(), "remote-control" | "rc" | "teleport" | "cloud"),
        Provider::Codex => matches!(lower.as_str(), "remote-control" | "rc" | "cloud"),
        Provider::Antigravity => matches!(lower.as_str(), "remote-control" | "rc" | "remote-agent"),
    }
}

fn parse_enabled_codex_plugins(config_path: &Path) -> Vec<(String, String)> {
    let Ok(file) = fs::File::open(config_path) else { return Vec::new() };
    let mut buf = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let valid_part = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.contains(['/', '\\', '"', '\''])
    };
    // Codex treats a listed plugin as on unless its table says `enabled = false`.
    let mut current: Option<((String, String), bool)> = None;
    let mut out = Vec::new();
    let flush = |cur: &mut Option<((String, String), bool)>, list: &mut Vec<(String, String)>| {
        if let Some((pair, true)) = cur.take()
            && !list.contains(&pair)
        {
            list.push(pair);
        }
    };
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            flush(&mut current, &mut out);
            let inner = section.trim();
            let id = inner
                .strip_prefix("plugins.")
                .map(str::trim)
                .and_then(|s| {
                    s.strip_prefix('"').and_then(|q| q.strip_suffix('"'))
                        .or_else(|| s.strip_prefix('\'').and_then(|q| q.strip_suffix('\'')))
                });
            if let Some((plugin, market)) = id.and_then(|s| s.split_once('@'))
                && valid_part(plugin)
                && valid_part(market)
            {
                current = Some(((plugin.to_owned(), market.to_owned()), true));
            }
            continue;
        }
        if let Some((_, enabled)) = current.as_mut()
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "enabled"
        {
            *enabled = v.trim() != "false";
        }
    }
    flush(&mut current, &mut out);
    out
}

/// A strict total order: numeric parts by value, and always above the parts that are not numbers.
fn compare_version_names(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.split(['.', '-', '_']);
    let mut ib = b.split(['.', '-', '_']);
    loop {
        match (ia.next(), ib.next()) {
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Less,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if !ord.is_eq() {
                    return ord;
                }
            }
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (None, None) => return a.cmp(b),
        }
    }
}

fn resolve_codex_home_with_env(home: Option<&Path>, env_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(raw) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(rest) = raw.strip_prefix("~")
            && let Some(h) = home
        {
            return Some(h.join(rest));
        }
        return Some(raw.to_path_buf());
    }
    Some(home?.join(".codex"))
}

fn resolve_codex_home(home: Option<&Path>) -> Option<PathBuf> {
    let env_override = if cfg!(test) {
        None
    } else {
        std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                super::login_shell_env()
                    .get("CODEX_HOME")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
    };
    resolve_codex_home_with_env(home, env_override.as_deref())
}

fn strip_toml_comment(raw: &str) -> &str {
    let (mut in_single, mut in_double, mut escaped) = (false, false, false);
    for (idx, ch) in raw.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &raw[..idx],
                _ => {}
            }
        }
    }
    raw
}

fn parse_toml_string_scalar(v: &str) -> Option<String> {
    let v = v.trim();
    if let Some(rest) = v.strip_prefix('\'') {
        rest.split_once('\'').map(|(s, _)| s.to_owned())
    } else if v.starts_with('"') {
        serde_json::Deserializer::from_str(v).into_iter::<String>().next().and_then(Result::ok)
    } else {
        None
    }
    .filter(|s| !s.is_empty())
}

fn resolve_skill_config_paths(
    raw_path: &str,
    config_dir: &Path,
    home: Option<&Path>,
    project_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let p = Path::new(raw_path);
    if let Ok(rest) = p.strip_prefix("~") {
        if let Some(h) = home {
            candidates.push(h.join(rest));
        }
    } else if p.is_absolute() {
        candidates.push(p.to_path_buf());
    } else {
        if let Some(proj) = project_root {
            candidates.push(proj.join(p));
        }
        candidates.push(config_dir.join(p));
    }
    let mut out = Vec::new();
    for cand in candidates {
        let Ok(canon) = cand.canonicalize() else { continue };
        let md = if canon.is_dir() {
            canon.join("SKILL.md").canonicalize().ok()
        } else {
            Some(canon)
        };
        if let Some(md) = md && !out.contains(&md) {
            out.push(md);
        }
    }
    out
}

fn collect_codex_skills_config(
    config_path: &Path,
    home: Option<&Path>,
    project_root: Option<&Path>,
    states: &mut HashMap<PathBuf, bool>,
) {
    let Ok(file) = fs::File::open(config_path) else { return };
    let mut buf = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut buf).is_err() {
        return;
    }
    let Some(config_dir) = config_path.parent() else { return };
    let text = String::from_utf8_lossy(&buf);
    let mut current: Option<(Option<String>, bool)> = None;
    let mut flush = |cur: &mut Option<(Option<String>, bool)>| {
        if let Some((Some(raw_path), enabled)) = cur.take() {
            for md in resolve_skill_config_paths(&raw_path, config_dir, home, project_root) {
                states.insert(md, enabled);
            }
        }
    };
    for raw in text.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(section) = line.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
            flush(&mut current);
            if section.trim() == "skills.config" {
                current = Some((None, true));
            }
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            flush(&mut current);
            continue;
        }
        if let Some((path_slot, enabled_slot)) = current.as_mut()
            && let Some((k, v)) = line.split_once('=')
        {
            match k.trim() {
                "path" => *path_slot = parse_toml_string_scalar(v),
                "enabled" => *enabled_slot = v.trim() != "false",
                _ => {}
            }
        }
    }
    flush(&mut current);
}

fn discover_codex_plugin_skills(catalog: &mut Catalog, codex_home: &Path) {
    let plugins = parse_enabled_codex_plugins(&codex_home.join("config.toml"));
    if plugins.is_empty() {
        return;
    }
    let Ok(cache_root) = codex_home.join("plugins/cache").canonicalize() else { return };
    for (plugin, market) in plugins {
        let Ok(plugin_dir) = cache_root.join(&market).join(&plugin).canonicalize() else { continue };
        if !plugin_dir.starts_with(&cache_root) || !plugin_dir.is_dir() {
            continue;
        }
        let mut versions: Vec<String> = children(&plugin_dir)
            .into_iter()
            .filter(|v| !v.starts_with('.') && plugin_dir.join(v).is_dir())
            .collect();
        versions.sort_by(|a, b| {
            if a == "latest" {
                std::cmp::Ordering::Greater
            } else if b == "latest" {
                std::cmp::Ordering::Less
            } else {
                compare_version_names(a, b)
            }
        });
        // Only the newest version is live: one that dropped its skills must not bring back an older version's.
        let Some(skills_dir) = versions
            .last()
            .and_then(|v| plugin_dir.join(v).join("skills").canonicalize().ok())
            .filter(|p| p.starts_with(&plugin_dir) && p.is_dir())
        else {
            continue;
        };
        for dir_name in children(&skills_dir) {
            if dir_name.starts_with('.') {
                continue;
            }
            let Ok(skill_path) = skills_dir.join(&dir_name).canonicalize() else { continue };
            if !skill_path.starts_with(&skills_dir) || !skill_path.is_dir() {
                continue;
            }
            if !catalog.disabled_skill_files.is_empty()
                && skill_path.join("SKILL.md").canonicalize().is_ok_and(|md| catalog.disabled_skill_files.contains(&md))
            {
                continue;
            }
            if let Some(mut m) = read_manifest(&skill_path, "SKILL.md") {
                let short = m.name.take().unwrap_or(dir_name);
                let qualified = if short.contains(':') { short } else { format!("{plugin}:{short}") };
                catalog.found(&qualified, m, "skill", "$");
            }
        }
    }
}

#[cfg(test)]
fn discover_under(provider: Provider, home: Option<&Path>, cwd: Option<&Path>, live: &[String]) -> Vec<SlashCommandInfo> {
    discover_under_with_entries(provider, home, cwd, &[], live)
}

fn discover_under_with_entries(
    provider: Provider,
    home: Option<&Path>,
    cwd: Option<&Path>,
    live_entries: &[SlashCommandInfo],
    live: &[String],
) -> Vec<SlashCommandInfo> {
    discover_under_core(provider, home, None, cwd, live, live_entries, &HashSet::new())
}

#[allow(clippy::too_many_arguments)]
#[optimize(size)]
fn discover_under_core(
    provider: Provider,
    home: Option<&Path>,
    codex_home_override: Option<&Path>,
    cwd: Option<&Path>,
    live: &[String],
    live_entries: &[SlashCommandInfo],
    disabled: &HashSet<String>,
) -> Vec<SlashCommandInfo> {
    let mut catalog = Catalog {
        disabled_dollar_names: disabled
            .iter()
            .map(|s| s.trim().trim_start_matches('$').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        ..Default::default()
    };
    let builtin = |name: &str, desc: &str| SlashCommandInfo {
        name: name.into(),
        description: desc.into(),
        source: "builtin".into(),
        trigger: "/".into(),
        argument_hint: None,
        aliases: Vec::new(),
        execution: None,
    };
    for &(name, desc, hint, aliases, exec) in builtin_table(provider) {
        catalog.insert(SlashCommandInfo {
            argument_hint: hint.map(Into::into),
            aliases: aliases.iter().map(|&a| a.into()).collect(),
            execution: Some(exec.into()),
            ..builtin(name, desc)
        });
    }
    let levels = cwd.map(project_dirs).unwrap_or_default();
    // Nearest folder first, the home folder last. A home folder that is itself the git root is not also a project.
    let home_root = home.and_then(|h| h.canonicalize().ok());
    let project_bases: Vec<(&Path, &str)> = levels
        .iter()
        .enumerate()
        .filter(|&(i, l)| i == 0 || Some(l) != home_root.as_ref())
        .map(|(_, l)| (l.as_path(), "project"))
        .collect();
    let bases: Vec<(&Path, &str)> = project_bases
        .iter()
        .copied()
        .chain(home.map(|h| (h, "skill")))
        .collect();
    match provider {
        Provider::Claude => {
            for &(base, src) in &bases {
                catalog.commands(&base.join(".claude/commands"), src);
                catalog.skills(provider, &base.join(".claude/skills"), "skill");
                catalog.skills(provider, &base.join(".agents/skills"), "skill");
            }
        }
        Provider::Codex => {
            let codex_home = codex_home_override
                .and_then(|p| resolve_codex_home_with_env(home, Some(p)))
                .or_else(|| resolve_codex_home(home));
            let mut skill_states = HashMap::new();
            if let Some(ch) = codex_home.as_deref() {
                collect_codex_skills_config(&ch.join("config.toml"), home, None, &mut skill_states);
            }
            for &(proj, _) in project_bases.iter().rev() {
                collect_codex_skills_config(&proj.join(".codex/config.toml"), home, Some(proj), &mut skill_states);
            }
            catalog.disabled_skill_files = skill_states
                .into_iter()
                .filter_map(|(path, enabled)| (!enabled).then_some(path))
                .collect();
            for &(proj, src) in &project_bases {
                for d in [".agents/skills", ".codex/skills"] {
                    catalog.skills(provider, &proj.join(d), src);
                }
            }
            if let Some(ch) = codex_home.as_deref() {
                catalog.skills(provider, &ch.join("skills"), "skill");
            }
            if let Some(home) = home {
                catalog.skills(provider, &home.join(".agents/skills"), "skill");
            }
            if let Some(ch) = codex_home.as_deref() {
                discover_codex_plugin_skills(&mut catalog, ch);
            }
        }
        Provider::Antigravity => {
            let agent_dirs: Vec<_> = levels
                .iter()
                .flat_map(|l| AGENT_DIRS.iter().map(move |d| l.join(d)))
                .collect();
            for d in &agent_dirs {
                catalog.skills(provider, &d.join("skills"), "skill");
            }
            for d in &agent_dirs {
                catalog.workflows(&d.join("workflows"), "project");
            }
            if let Some(home) = home {
                for d in [".gemini/config/skills", ".agents/skills", ".gemini/antigravity/builtin/skills"] {
                    catalog.skills(provider, &home.join(d), "skill");
                }
                for d in [".gemini/config/global_workflows", ".gemini/config/workflows"] {
                    catalog.workflows(&home.join(d), "skill");
                }
            }
        }
    }
    for entry in live_entries {
        if !is_blocked_cloud_slash(provider, &entry.name) {
            catalog.insert(entry.clone());
        }
    }
    for name in live {
        if !is_blocked_cloud_slash(provider, name) {
            catalog.insert(builtin(name, ""));
        }
    }
    catalog.entries.sort_by_cached_key(|e| {
        let g = match e.source.as_str() { "builtin" => 0, "project" => 1, _ => 2 };
        (g, if g == 0 { String::new() } else { e.name.to_lowercase() })
    });
    catalog.entries
}

#[cfg(test)]
pub(super) async fn command_entries(
    provider: Provider,
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    live: Vec<String>,
) -> Vec<SlashCommandInfo> {
    command_entries_with_live(provider, home, cwd, Vec::new(), live).await
}

pub(super) async fn command_entries_with_live(
    provider: Provider,
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    live_entries: Vec<SlashCommandInfo>,
    live: Vec<String>,
) -> Vec<SlashCommandInfo> {
    tokio::task::spawn_blocking(move || {
        discover_under_with_entries(provider, home.as_deref(), cwd.as_deref(), &live_entries, &live)
    })
    .await
    .expect("command discovery worker panicked")
}

#[cfg(test)]
pub(super) async fn command_names(provider: Provider, home: Option<PathBuf>, live: Vec<String>) -> Vec<String> {
    command_entries(provider, home, None, live).await.into_iter().map(legacy_command_name).collect()
}

pub(super) fn legacy_command_name(entry: SlashCommandInfo) -> String {
    if entry.trigger == "$" { format!("${}", entry.name) } else { entry.name }
}

#[inline]
#[optimize(speed)]
fn ascii_contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

#[optimize(speed)]
fn rank_ascii(path: &str, q: &str) -> Option<u8> {
    let name = path.rsplit('/').next()?;
    let (pb, nb, qb) = (path.as_bytes(), name.as_bytes(), q.as_bytes());
    if qb.is_empty() || nb.eq_ignore_ascii_case(qb) { return Some(0); }
    if nb.len() >= qb.len() && nb[..qb.len()].eq_ignore_ascii_case(qb) { return Some(1); }
    if pb.len() >= qb.len() && pb[..qb.len()].eq_ignore_ascii_case(qb) { return Some(2); }
    if ascii_contains_ci(nb, qb) { return Some(3); }
    if ascii_contains_ci(pb, qb) { return Some(4); }
    let mut it = pb.iter();
    qb.iter().all(|&b| it.by_ref().any(|p| p.eq_ignore_ascii_case(&b))).then_some(5)
}

#[optimize(speed)]
fn rank(path: &str, q: &str) -> Option<u8> {
    if path.is_ascii() && q.is_ascii() {
        return rank_ascii(path, q);
    }
    let path = path.to_lowercase();
    let name = path.rsplit('/').next()?;
    if q.is_empty() || name == q { return Some(0); }
    if name.starts_with(q) { return Some(1); }
    if path.starts_with(q) { return Some(2); }
    if name.contains(q) { return Some(3); }
    if path.contains(q) { return Some(4); }
    let mut chars = path.chars();
    q.chars().all(|c| chars.by_ref().any(|p| p == c)).then_some(5)
}

pub fn workspace_files(cwd: &str, q: &str) -> io::Result<Vec<WorkspaceFileEntry>> {
    files_under(cwd, q, dirs::home_dir().as_deref())
}

fn files_under(cwd: &str, q: &str, home: Option<&Path>) -> io::Result<Vec<WorkspaceFileEntry>> {
    let root = Path::new(cwd).canonicalize()?;
    let home_canon = home.and_then(|h| h.canonicalize().ok());
    let mut dirs = VecDeque::from([(PathBuf::new(), 1usize)]);
    let mut remaining = 4000usize;
    let query = q.trim().to_lowercase();
    let mut matches = Vec::new();
    while let Some((relative, depth)) = dirs.pop_front() {
        let dir = root.join(&relative);
        if !dir.canonicalize().is_ok_and(|p| p == dir) {
            continue;
        }
        let at_home = home_canon.as_deref() == Some(dir.as_path());
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(err) if depth == 1 => return Err(err),
            Err(_) => continue,
        };
        let mut children = Vec::new();
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if SKIP.contains(&name) || (at_home && SKIP_IN_HOME.contains(&name)) {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if !kind.is_file() && !kind.is_dir() {
                continue;
            }
            let path = relative.join(name);
            let display = path.to_string_lossy();
            if let Some(score) = rank(&display, &query) {
                matches.push((score, depth, WorkspaceFileEntry { path: display.into_owned(), is_dir: kind.is_dir() }));
            }
            if kind.is_dir() && depth < 6 && !(at_home && ASKS_IN_HOME.contains(&name)) {
                children.push(path);
            }
        }
        if remaining == 0 {
            break;
        }
        children.sort_unstable();
        dirs.extend(children.into_iter().map(|c| (c, depth + 1)));
    }
    matches.sort_unstable_by(|a, b| (a.0, a.1, &a.2.path).cmp(&(b.0, b.1, &b.2.path)));
    Ok(matches.into_iter().take(30).map(|(_, _, e)| e).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nocap-discovery-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, name: &str, text: &str) {
            let p = self.0.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        fn link(&self, target: &Path, name: &str) {
            let p = self.0.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            symlink(target, p).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); }
    }

    const ALL: [Provider; 3] = [Provider::Codex, Provider::Claude, Provider::Antigravity];
    fn builtins(p: Provider) -> Vec<SlashCommandInfo> { discover_under(p, None, None, &[]) }
    fn find<'a>(es: &'a [SlashCommandInfo], n: &str) -> Option<&'a SlashCommandInfo> { es.iter().find(|c| c.name == n) }
    fn names(es: &[SlashCommandInfo]) -> Vec<&str> { es.iter().map(|c| c.name.as_str()).collect() }

    #[test]
    fn discovers_each_provider_in_project_and_user_roots() {
        let (home, cwd) = (Fixture::new(), Fixture::new());
        let doc = "---\nname: 'Named'\ndescription: >-\n  First line:\n  second line\n---\n# Body";
        for (p, proj, user, trig, src) in [
            (Provider::Codex, ".codex/skills", ".codex/skills", "$", "project"),
            (Provider::Antigravity, ".agents/skills", ".gemini/config/skills", "/", "skill"),
        ] {
            cwd.write(&format!("{proj}/directory/SKILL.md"), doc);
            home.write(&format!("{user}/named/SKILL.md"), "shadowed");
            home.write(&format!("{user}/global/SKILL.md"), "---\ndescription: \"Writes # notes\"\n---");
            let es = discover_under(p, Some(&home.0), Some(&cwd.0), &[]);
            let named: Vec<_> = es.iter().filter(|c| c.name.eq_ignore_ascii_case("named")).collect();
            assert_eq!(named.len(), 1);
            assert_eq!((named[0].name.as_str(), named[0].description.as_str(), named[0].source.as_str(), named[0].trigger.as_str(), named[0].execution.as_deref()),
                ("Named", "First line: second line", src, trig, Some("passthrough")));
            let global = find(&es, "global").unwrap();
            assert_eq!((global.description.as_str(), global.source.as_str(), global.trigger.as_str()), ("Writes # notes", "skill", trig));
        }
        home.write(".gemini/antigravity/builtin/skills/vendor/SKILL.md", "");
        cwd.write(".agent/workflows/check.md", "---\ndescription: Workflow\n---");
        let agy = discover_under(Provider::Antigravity, Some(&home.0), Some(&cwd.0), &[]);
        assert!(agy.iter().any(|c| c.name == "vendor" && c.source == "skill"));
        assert!(agy.iter().any(|c| c.name == "check" && c.source == "project"));

        cwd.write(".claude/commands/deploy.md", &format!("---\ndescription: {}\n---", "가".repeat(200)));
        home.write(".claude/commands/global-command.md", "");
        home.write(".claude/commands/DEPLOY.md", "");
        let live = ["/remote-command".into(), "DePloy".into(), "/HELP".into()];
        let cs = discover_under(Provider::Claude, Some(&home.0), Some(&cwd.0), &live);
        assert!(cs.iter().map(|c| c.source.as_str()).collect::<Vec<_>>().is_sorted());
        let deploy = find(&cs, "deploy").unwrap();
        assert_eq!((deploy.description.as_str(), deploy.source.as_str()), ("가".repeat(140).as_str(), "project"));
        assert_eq!(cs.iter().filter(|c| c.name.eq_ignore_ascii_case("deploy")).count(), 1);
        assert_eq!(cs.iter().filter(|c| c.name.eq_ignore_ascii_case("help")).count(), 1);
        assert!(find(&cs, "remote-command").is_some() && find(&cs, "global-command").is_some());
    }

    #[test]
    fn builtin_tables_are_complete_and_never_bleed_across_providers() {
        for p in ALL {
            let es = builtins(p);
            assert_eq!(es.len(), builtin_table(p).len());
            for e in &es {
                assert_eq!((e.source.as_str(), e.trigger.as_str()), ("builtin", "/"));
                assert!(!e.description.is_empty(), "{p:?} {}", e.name);
                assert!(matches!(e.execution.as_deref(), Some("side" | "rpc" | "local" | "passthrough")));
                for a in &e.aliases {
                    assert!(find(&es, a).is_none(), "{p:?} {a}");
                }
            }
            let side: Vec<_> = es.iter().filter(|c| c.execution.as_deref() == Some("side")).collect();
            assert_eq!(side.len(), 1);
            assert_eq!(side[0].argument_hint.as_deref(), Some("[question]"));
        }
        let codex = builtins(Provider::Codex);
        assert_eq!((codex.len(), &names(&codex)[..4]), (30, &["side", "review", "compact", "fork"][..]));
        assert_eq!(find(&codex, "side").unwrap().description, "Start a side conversation in a temporary fork without polluting the main thread");
        for a in ["btw", "fast", "ultrafast", "security-review", "grill-me"] { assert!(find(&codex, a).is_none()); }
        let rev = find(&codex, "review").unwrap();
        assert_eq!((rev.description.as_str(), rev.argument_hint.as_deref(), rev.execution.as_deref()),
            ("Review my current changes and find issues", Some("[target]"), Some("rpc")));
        for n in ["init", "goal", "recap"] { assert_eq!(find(&codex, n).unwrap().execution.as_deref(), Some("local")); }
        assert_eq!(find(&codex, "rename").unwrap().argument_hint.as_deref(), Some("<title>"));
        assert!(codex.iter().all(|c| c.aliases.is_empty()));

        let claude = builtins(Provider::Claude);
        assert_eq!(claude.len(), 34);
        assert_eq!(find(&claude, "btw").unwrap().description, "Ask a side question without interrupting Claude");
        for a in ["side", "review", "agents", "cost", "new", "grill-me", "worktree"] { assert!(find(&claude, a).is_none()); }
        for n in ["memory", "doctor", "effort"] { assert_eq!(find(&claude, n).unwrap().execution.as_deref(), Some("local")); }
        assert!(reserved_slash(Provider::Claude, "effort"));
        assert!(is_known_builtin(Provider::Claude, "/cost") && is_known_builtin(Provider::Claude, "effort") && !is_known_builtin(Provider::Claude, "custom-skill"));
        assert_eq!(find(&claude, "usage").unwrap().aliases, ["cost", "stats"]);
        assert_eq!(find(&claude, "clear").unwrap().aliases, ["reset", "new"]);
        let ren = find(&claude, "rename").unwrap();
        assert_eq!((ren.aliases.as_slice(), ren.argument_hint.as_deref()), (&["name".to_owned()][..], Some("<title>")));
        assert_eq!((find(&claude, "model").unwrap().argument_hint.as_deref(), find(&claude, "compact").unwrap().argument_hint.as_deref()), (Some("[model]"), None));

        let agy = builtins(Provider::Antigravity);
        assert_eq!((agy.len(), &names(&agy)[..3]), (33, &["goal", "compact", "plan"][..]));
        assert_eq!(find(&agy, "btw").unwrap().description, "Ask a side question without interrupting the current task");
        for a in ["side", "status", "memory", "workflows", "review", "swarm", "automation"] { assert!(find(&agy, a).is_none()); }
        assert!(agy[..10].iter().all(|c| c.execution.as_deref() == Some("passthrough")));
        for n in ["mcp", "plugin", "codesearch", "context", "credits"] { assert_eq!(find(&agy, n).unwrap().execution.as_deref(), Some("local")); }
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
        for h in ["cost", "Settings", "settings"] { assert!(find(&claude, h).is_none()); }
        assert_eq!(claude.iter().filter(|c| c.name == "usage").count(), 1);
        assert_eq!(find(&claude, "btw").unwrap().description, "Ask a side question without interrupting Claude");
        let vim = find(&claude, "vim").unwrap();
        assert_eq!((vim.source.as_str(), vim.execution.as_deref()), ("builtin", None));
        assert_eq!(names(&claude)[..2], ["btw", "compact"]);
        assert_eq!(claude[CLAUDE.len()].name, "vim");

        home.write(".codex/skills/review/SKILL.md", "---\ndescription: Skill review\n---");
        let codex = discover_under(Provider::Codex, Some(&home.0), None, &[]);
        let revs: Vec<_> = codex.iter().filter(|c| c.name == "review").collect();
        assert_eq!(revs.len(), 2);
        assert_eq!((revs[0].trigger.as_str(), revs[0].source.as_str()), ("/", "builtin"));
        assert_eq!((revs[1].trigger.as_str(), revs[1].source.as_str(), revs[1].description.as_str()), ("$", "skill", "Skill review"));
    }

    #[test]
    fn symlinked_skill_folders_are_followed_but_manifests_may_not_escape() {
        let (home, elsewhere) = (Fixture::new(), Fixture::new());
        elsewhere.write("tools/ego-browser/SKILL.md", "---\nname: ego-browser-internal\ndescription: Drive the browser\n---");
        elsewhere.write("secret.md", "---\ndescription: Leaked\n---");
        let skill = elsewhere.0.join("tools/ego-browser");
        for dst in [".claude/skills/ego-browser", ".agents/skills/ego-browser", ".gemini/config/skills/ego-browser"] {
            home.link(&skill, dst);
        }
        for dst in [".claude/skills/escape/SKILL.md", ".agents/skills/escape/SKILL.md", ".claude/commands/escape.md"] {
            home.link(&elsewhere.0.join("secret.md"), dst);
        }
        home.link(&elsewhere.0.join("missing"), ".claude/skills/dangling");
        for (p, s) in [
            (".claude/skills/.trash/SKILL.md", "Deleted"), (".claude/skills/.trash/old/SKILL.md", "Deleted"),
            (".claude/skills/synced/SKILL.md", "Reserved"), (".claude/skills/synced/pdf/SKILL.md", "Synced"),
            (".claude/skills/loose.md", "Not a skill"),
        ] {
            home.write(p, &format!("---\ndescription: {s}\n---"));
        }
        let claude = discover_under(Provider::Claude, Some(&home.0), None, &[]);
        let ego = find(&claude, "ego-browser").unwrap();
        assert_eq!((ego.description.as_str(), ego.source.as_str(), ego.trigger.as_str()), ("Drive the browser", "skill", "/"));
        for h in ["ego-browser-internal", "escape", "dangling", ".trash", "old", "synced", "pdf", "loose"] {
            assert!(find(&claude, h).is_none(), "{h}");
        }
        let codex = discover_under(Provider::Codex, Some(&home.0), None, &[]);
        let ego = find(&codex, "ego-browser-internal").unwrap();
        assert_eq!((ego.source.as_str(), ego.trigger.as_str()), ("skill", "$"));
        assert!(find(&codex, "escape").is_none());
        let agy = discover_under(Provider::Antigravity, Some(&home.0), None, &[]);
        assert_eq!(find(&agy, "ego-browser-internal").unwrap().description, "Drive the browser");
    }

    #[test]
    fn manifests_are_capped_and_can_hide_themselves() {
        let home = Fixture::new();
        home.write(".claude/skills/internal/SKILL.md", "---\ndescription: Model only\nuser-invocable: false\n---");
        home.write(".claude/skills/disabled/SKILL.md", "---\ndisable-slash-command: True\n---\nBody");
        home.write(".claude/skills/visible/SKILL.md", "---\nuser-invocable: true\ndisable-slash-command: false\nargument-hint: \"[issue]\"\n---\n\n# Title\n\n  First body line.\nSecond.");
        home.write(".claude/commands/quiet.md", "---\nuser-invocable: false\n---");
        home.write(".claude/skills/huge/SKILL.md", &format!("---\ndescription: Big\nx: {}\nuser-invocable: false\n---", "y".repeat(40_000)));
        let claude = discover_under(Provider::Claude, Some(&home.0), None, &[]);
        for h in ["internal", "disabled", "quiet"] { assert!(find(&claude, h).is_none()); }
        let vis = find(&claude, "visible").unwrap();
        assert_eq!((vis.description.as_str(), vis.argument_hint.as_deref()), ("First body line.", Some("[issue]")));
        assert_eq!(find(&claude, "huge").unwrap().description, "Big");
    }

    #[test]
    fn claude_commands_are_namespaced_by_folder() {
        let (home, cwd) = (Fixture::new(), Fixture::new());
        cwd.write(".claude/commands/a/b/c.md", "---\ndescription: Nested\nargument-hint: [pr-number] [priority]\n---");
        cwd.write(".claude/commands/top.md", "# Heading\nFrom the body");
        cwd.write(".claude/commands/x/SKILL.md", "---\nname: ignored\ndescription: Folder skill\n---");
        cwd.write(".claude/commands/x/reference.md", "---\ndescription: Resource\n---");
        for p in [".claude/commands/x/deep/inner.md", ".claude/commands/ns/y/SKILL.md", ".claude/commands/.hidden/secret.md",
                  ".claude/commands/notes.txt", ".claude/commands/1/2/3/4/5/six.md", ".claude/commands/1/2/3/4/5/6/seven.md"] {
            cwd.write(p, "");
        }
        cwd.link(&cwd.0.join(".claude/commands"), ".claude/commands/a/cycle");
        home.write(".claude/commands/a/b/c.md", "---\ndescription: Shadowed\n---");
        home.write(".claude/commands/git/commit.md", "");
        home.write(".claude/skills/dir-name/SKILL.md", "---\nname: Declared Name\n---");

        let cs = discover_under(Provider::Claude, Some(&home.0), Some(&cwd.0), &[]);
        let n = find(&cs, "a:b:c").unwrap();
        assert_eq!((n.description.as_str(), n.argument_hint.as_deref(), n.source.as_str(), n.execution.as_deref()),
            ("Nested", Some("[pr-number] [priority]"), "project", Some("passthrough")));
        assert_eq!(cs.iter().filter(|c| c.name == "a:b:c").count(), 1);
        assert_eq!(find(&cs, "top").unwrap().description, "From the body");
        assert_eq!(find(&cs, "x").unwrap().description, "Folder skill");
        assert_eq!(find(&cs, "git:commit").unwrap().source, "skill");
        assert!(find(&cs, "ns:y").is_some() && find(&cs, "1:2:3:4:5:six").is_some() && find(&cs, "dir-name").is_some());
        let listed = names(&cs);
        for a in ["ignored", "x:reference", "x:deep:inner", "secret", "notes", "Declared"] { assert!(!listed.contains(&a)); }
        assert!(!listed.iter().any(|n| n.contains("seven") || n.contains("cycle") || n.contains("hidden")));
    }

    #[test]
    fn codex_skills_are_found_recursively_in_priority_order() {
        let (home, cwd) = (Fixture::new(), Fixture::new());
        let sk = |d: &str| format!("---\ndescription: {d}\n---");
        for (p, d) in [(".agents/skills/shared/SKILL.md", "Project agents"), (".codex/skills/shared/SKILL.md", "Project codex"), (".codex/skills/local/SKILL.md", "Local")] {
            cwd.write(p, &sk(d));
        }
        for (p, d) in [
            (".codex/skills/shared/SKILL.md", "Home codex"), (".codex/skills/.system/skill-creator/SKILL.md", "Create skills"),
            (".codex/skills/.system/openai-docs/SKILL.md", "Docs"), (".codex/skills/.cache/stale/SKILL.md", "Stale"),
            (".codex/skills/team/group/three/SKILL.md", "Depth three"), (".codex/skills/team/group/three/nested/SKILL.md", "Inside a skill"),
            (".codex/skills/team/group/sub/four/SKILL.md", "Depth four"), (".agents/skills/ego-browser/SKILL.md", "Browser"),
            (".agents/skills/reverse-engineer-anything/SKILL.md", "REA"),
        ] {
            home.write(p, &sk(d));
        }
        home.write(".codex/skills/user/SKILL.md", "---\nname: imagegen\n---\nGenerate images");
        home.write(".agents/skills/user/SKILL.md", "---\nname: imagegen\ndescription: Lower priority\n---");
        home.link(&home.0.join(".codex/skills"), ".codex/skills/team/cycle");

        let codex = discover_under(Provider::Codex, Some(&home.0), Some(&cwd.0), &[]);
        let skills: Vec<_> = codex.iter().filter(|c| c.trigger == "$").collect();
        assert!(skills.iter().all(|c| c.execution.as_deref() == Some("passthrough")));
        assert_eq!(skills.iter().map(|c| (c.name.as_str(), c.source.as_str(), c.description.as_str())).collect::<Vec<_>>(), [
            ("local", "project", "Local"), ("shared", "project", "Project agents"), ("ego-browser", "skill", "Browser"),
            ("imagegen", "skill", "Generate images"), ("openai-docs", "skill", "Docs"),
            ("reverse-engineer-anything", "skill", "REA"), ("skill-creator", "skill", "Create skills"), ("three", "skill", "Depth three"),
        ]);
        for p in [Provider::Claude, Provider::Antigravity] {
            let other = discover_under(p, Some(&home.0), None, &[]);
            assert!(find(&other, "skill-creator").is_none() && other.iter().all(|c| c.trigger == "/"));
        }
    }

    #[tokio::test]
    async fn legacy_names_prefix_codex_skills_with_a_dollar() {
        let home = Fixture::new();
        home.write(".codex/skills/imagegen/SKILL.md", "");
        home.write(".claude/skills/pdf/SKILL.md", "");
        let codex = command_names(Provider::Codex, Some(home.0.clone()), Vec::new()).await;
        assert!(codex.contains(&"$imagegen".to_owned()) && codex.contains(&"side".to_owned()));
        assert!(!codex.iter().any(|n| n == "imagegen" || n == "btw"));
        let claude = command_names(Provider::Claude, Some(home.0.clone()), vec!["live".into()]).await;
        assert!(["btw", "pdf", "live"].iter().all(|n| claude.iter().any(|c| c == n)));
        assert!(!claude.iter().any(|n| n.starts_with('$') || n == "side"));
        let entries = command_entries(Provider::Codex, Some(home.0.clone()), None, Vec::new()).await;
        assert_eq!(entries.len(), codex.len());
        assert_eq!(find(&entries, "imagegen").unwrap().trigger, "$");
    }

    #[test]
    fn antigravity_walks_to_the_git_root_and_honors_disabled_skills() {
        let (home, repo) = (Fixture::new(), Fixture::new());
        let sk = |n: &str, d: &str| format!("---\nname: {n}\ndescription: {d}\n---");
        repo.write(".git/HEAD", "");
        repo.write("pkg/app/src/main.rs", "");
        for (p, body) in [
            ("pkg/app/.agents/skills/near/SKILL.md", sk("near", "Nearest")),
            ("pkg/_agent/skills/near/SKILL.md", sk("near", "Farther")),
            ("pkg/.agent/skills/mid/SKILL.md", sk("mid", "Middle")),
            ("_agents/skills/root/SKILL.md", sk("root", "Root")),
            ("_agents/workflows/release.md", "---\ndescription: Ship it\n---".into()),
            ("pkg/app/_agent/workflows/near.md", "---\ndescription: Workflow loses\n---".into()),
            ("pkg/app/.agent/workflows/notes.txt", String::new()),
            ("other/.agents/skills/sibling/SKILL.md", sk("sibling", "Unrelated")),
        ] {
            repo.write(p, &body);
        }
        let builtin = ".gemini/antigravity/builtin/skills";
        for (p, body) in [
            (".gemini/config/skills/shared/SKILL.md", sk("shared", "Config wins")),
            (".agents/skills/shared/SKILL.md", sk("shared", "Agents loses")),
            (".agents/skills/ego-browser/SKILL.md", sk("ego-browser", "Browser")),
            (".gemini/config/global_workflows/daily.md", "Daily standup".into()),
            (".gemini/config/workflows/weekly.md", "---\nname: weekly-review\n---".into()),
            (&format!("{builtin}/native_swarm/SKILL.md"), sk("swarm", "Coordinate a swarm of agents")),
            (&format!("{builtin}/automation/SKILL.md"), sk("automation", "Create recurring automations")),
            (".gemini/config/skills/automation/SKILL.md", "---\nname: automation\n---".into()),
        ] {
            home.write(p, &body);
        }
        for internal in ["conversations", "swarm_monitor", "swarm_narrator", "swarm_pane", "ui-plugin-navigation"] {
            home.write(&format!("{builtin}/{internal}/SKILL.md"), &format!("---\nname: {internal}\ndescription: Internal\ndisable-slash-command: true\n---"));
        }
        let agy = discover_under(Provider::Antigravity, Some(&home.0), Some(&repo.0.join("pkg/app/src")), &[]);
        for (n, src, desc) in [
            ("near", "skill", "Nearest"), ("mid", "skill", "Middle"), ("root", "skill", "Root"),
            ("release", "project", "Ship it"), ("shared", "skill", "Config wins"), ("ego-browser", "skill", "Browser"),
            ("daily", "skill", "Daily standup"), ("weekly-review", "skill", ""),
            ("swarm", "skill", "Coordinate a swarm of agents"), ("automation", "skill", "Create recurring automations"),
        ] {
            let e = find(&agy, n).unwrap_or_else(|| panic!("missing {n}"));
            assert_eq!((e.source.as_str(), e.description.as_str()), (src, desc));
        }
        assert_eq!(agy.iter().filter(|c| c.name == "near").count(), 1);
        for h in ["conversations", "swarm_monitor", "swarm_narrator", "swarm_pane", "ui-plugin-navigation", "native_swarm", "sibling", "notes"] {
            assert!(find(&agy, h).is_none(), "{h}");
        }
        assert!(agy.iter().all(|c| c.trigger == "/"));

        let plain = Fixture::new();
        plain.write(".agents/skills/outer/SKILL.md", "");
        plain.write("sub/.agents/skills/inner/SKILL.md", "");
        let agy = discover_under(Provider::Antigravity, None, Some(&plain.0.join("sub")), &[]);
        assert!(find(&agy, "inner").is_some() && find(&agy, "outer").is_none());
    }

    #[test]
    fn file_search_ranks_relative_paths_and_bounds_its_walk() {
        let (f, outside) = (Fixture::new(), Fixture::new());
        outside.write("needle/private", "");
        for n in ["needle", "src/needle.rs", "src/use-needle.rs", "src/new-edit-loop-example",
                  "one/two/three/four/five/needle", "one/two/three/four/five/six/needle"] {
            f.write(n, "");
        }
        for d in SKIP { f.write(&format!("{d}/needle/private"), ""); }
        for i in 0..40 { f.write(&format!("items/file-{i}"), ""); }
        symlink(&outside.0, f.0.join("external")).unwrap();
        symlink(&f.0, f.0.join("cycle")).unwrap();
        symlink(outside.0.join("needle/private"), f.0.join("needle-alias")).unwrap();
        let cwd = f.0.to_str().unwrap();
        let hits = workspace_files(cwd, "NEEDLE").unwrap();
        assert_eq!(hits.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            ["needle", "one/two/three/four/five/needle", "src/needle.rs", "src/use-needle.rs", "src/new-edit-loop-example"]);
        assert!(workspace_files(cwd, "sr").unwrap().iter().any(|e| e.path == "src" && e.is_dir));
        assert_eq!(workspace_files(cwd, "file-").unwrap().len(), 30);
        assert!(workspace_files(cwd, "absent").unwrap().is_empty());
        assert!(workspace_files(f.0.join("needle").to_str().unwrap(), "").is_err());
    }

    #[test]
    fn file_search_of_the_home_folder_leaves_private_folders_out() {
        let home = Fixture::new();
        for d in SKIP_IN_HOME.iter().chain(ASKS_IN_HOME).chain(&["code"]) { home.write(&format!("{d}/needle"), ""); }
        home.write("code/app/Library/needle", "");
        let search = |cwd: &Path, q: &str| -> Vec<String> {
            files_under(cwd.to_str().unwrap(), q, Some(&home.0)).unwrap().into_iter().map(|e| e.path).collect()
        };
        assert_eq!(search(&home.0, "needle"), ["code/needle", "code/app/Library/needle"]);
        assert_eq!(search(&home.0, "documents"), ["Documents"], "still offered by name");
        assert!(search(&home.0, "ssh").is_empty());
        assert_eq!(search(&home.0.join("Documents"), "needle"), ["needle"], "a project in Documents is searched");
        assert_eq!(search(&home.0.join("code/app"), "needle"), ["Library/needle"], "a repo may have a Library folder");
    }

    #[test]
    fn file_search_from_parent_of_home_leaves_private_folders_out() {
        let parent = Fixture::new();
        let home = parent.0.join("alice");
        for d in SKIP_IN_HOME.iter().chain(ASKS_IN_HOME).chain(&["code"]) {
            parent.write(&format!("alice/{d}/needle"), "");
        }
        let found: Vec<String> = files_under(parent.0.to_str().unwrap(), "needle", Some(&home))
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(found, ["alice/code/needle"]);
        assert!(files_under(parent.0.to_str().unwrap(), "ssh", Some(&home)).unwrap().is_empty());
    }

    #[test]
    fn only_a_slash_followed_by_a_command_name_counts() {
        for text in ["/usage", "  /team:code-review_2 /tmp/file.rs", "/검토\nfile.txt"] {
            assert!(is_slash_command(text), "{text}");
        }
        for text in ["", "/", "/ arg", "//cmd", " /Users/me", "/file.txt", "/name?", "read /file"] {
            assert!(!is_slash_command(text), "{text}");
        }
    }

    #[test]
    fn cloud_remote_slash_commands_are_blocked_and_filtered_from_live_catalog() {
        for (p, blocked, allowed) in [
            (Provider::Claude, &["remote-control", "/rc", "teleport", "cloud"][..], "btw"),
            (Provider::Codex, &["remote-control", "cloud"][..], "side"),
            (Provider::Antigravity, &["remote-control", "remote-agent"][..], "btw"),
        ] {
            for b in blocked { assert!(is_blocked_cloud_slash(p, b)); }
            assert!(!is_blocked_cloud_slash(p, allowed));
        }
        let live: Vec<_> = ["help", "remote-control", "teleport", "cloud"].into_iter().map(str::to_owned).collect();
        let es = discover_under(Provider::Claude, None, None, &live);
        assert!(find(&es, "help").is_some());
        for b in ["remote-control", "teleport", "cloud"] { assert!(find(&es, b).is_none()); }
    }

    #[test]
    fn codex_enabled_plugins_claude_agents_skills_and_live_entries_preserve_metadata() {
        let (home, cwd) = (Fixture::new(), Fixture::new());
        home.write(
            ".codex/config.toml",
            r#"
[plugins."spreadsheets@openai-primary-runtime"]
enabled = true

[plugins."disabled-plugin@openai-curated-remote"]
enabled = false
"#,
        );
        home.write(
            ".codex/plugins/cache/openai-primary-runtime/spreadsheets/0.9.0/skills/spreadsheets/SKILL.md",
            "---\nname: Spreadsheets\ndescription: Older version\n---",
        );
        home.write(
            ".codex/plugins/cache/openai-primary-runtime/spreadsheets/0.10.0/skills/spreadsheets/SKILL.md",
            "---\nname: Spreadsheets\ndescription: Work with spreadsheets\n---",
        );
        home.write(
            ".codex/plugins/cache/openai-curated-remote/disabled-plugin/1.0.0/skills/secret/SKILL.md",
            "---\ndescription: Should not load\n---",
        );
        let codex = discover_under(Provider::Codex, Some(&home.0), Some(&cwd.0), &[]);
        let sheet = find(&codex, "spreadsheets:Spreadsheets").expect("enabled plugin skill discovered");
        assert_eq!((sheet.trigger.as_str(), sheet.source.as_str(), sheet.description.as_str()), ("$", "skill", "Work with spreadsheets"));
        assert!(codex.iter().all(|c| !c.name.contains("disabled-plugin")));

        home.write(".agents/skills/shared-agent-skill/SKILL.md", "---\ndescription: Shared across agents\n---");
        let rich = vec![SlashCommandInfo {
            name: "frontend-design:frontend-design".into(),
            description: "Distinctive UI design".into(),
            source: "skill".into(),
            trigger: "/".into(),
            argument_hint: Some("[brief]".into()),
            aliases: vec!["frontend-design".into()],
            execution: Some("passthrough".into()),
        }];
        let claude = discover_under_with_entries(Provider::Claude, Some(&home.0), Some(&cwd.0), &rich, &[]);
        assert_eq!(find(&claude, "shared-agent-skill").unwrap().description, "Shared across agents");
        let plugin = find(&claude, "frontend-design:frontend-design").unwrap();
        assert_eq!((plugin.source.as_str(), plugin.description.as_str(), plugin.aliases.as_slice()), ("skill", "Distinctive UI design", &["frontend-design".to_owned()][..]));
    }

    #[test]
    fn version_names_have_a_strict_total_order() {
        let sorted = [
            "1a", "abc", "0.1.1a", "0.1.2", "0.1.2-proactive.1", "0.1.10", "0.10.0", "0.10.0-1a", "0.10.0-2", "1.0.0", "2",
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(compare_version_names(a, b), i.cmp(&j), "{a} vs {b}");
            }
        }
        for shift in 0..sorted.len() {
            let mut mixed = sorted;
            mixed.rotate_left(shift);
            mixed.sort_by(|a, b| compare_version_names(a, b));
            assert_eq!(mixed, sorted);
        }
    }

    #[test]
    fn codex_plugins_default_to_enabled_and_only_use_their_newest_version() {
        let home = Fixture::new();
        home.write(
            ".codex/config.toml",
            "[plugins.\"implicit@m\"]\n\n[plugins.\"off@m\"]\nenabled = false # not now\n\n[plugins.\"dropped@m\"]\nenabled = true\n\n[plugins.\"off@m\".tools.\"x\"]\nmode = \"ask\"\n\n[other]\nenabled = true\n",
        );
        let pair = |p: &str| (p.to_owned(), "m".to_owned());
        assert_eq!(parse_enabled_codex_plugins(&home.0.join(".codex/config.toml")), [pair("implicit"), pair("dropped")]);

        let cache = ".codex/plugins/cache/m";
        for (p, d) in [
            ("implicit/0.1.2-proactive.1/skills/tool", "Old"), ("implicit/0.10.0/skills/tool", "New"),
            ("implicit/1a/skills/tool", "Odd"), ("off/1.0.0/skills/hidden", "Off"), ("dropped/1.0.0/skills/stale", "Stale"),
        ] {
            home.write(&format!("{cache}/{p}/SKILL.md"), &format!("---\ndescription: {d}\n---"));
        }
        home.write(&format!("{cache}/implicit/99"), "a file is not a version");
        home.write(&format!("{cache}/dropped/2.0.0/plugin.json"), "{}");
        let codex = discover_under(Provider::Codex, Some(&home.0), None, &[]);
        let skills: Vec<_> = codex.iter().filter(|c| c.trigger == "$").map(|c| (c.name.as_str(), c.description.as_str())).collect();
        assert_eq!(skills, [("implicit:tool", "New")]);
    }

    #[test]
    fn claude_and_codex_walk_from_a_subfolder_to_the_git_root() {
        let (home, outer) = (Fixture::new(), Fixture::new());
        let sk = |d: &str| format!("---\ndescription: {d}\n---");
        outer.write("repo/.git/HEAD", "");
        outer.write("repo/pkg/app/main.rs", "");
        for (p, d) in [
            (".claude/skills/above/SKILL.md", "Above"), (".agents/skills/above/SKILL.md", "Above"),
            ("repo/.claude/commands/ship.md", "Root"), ("repo/.claude/commands/near.md", "Root"),
            ("repo/pkg/app/.claude/commands/near.md", "Nearest"), ("repo/.claude/skills/claude-root/SKILL.md", "Root"),
            ("repo/.agents/skills/shared-root/SKILL.md", "Root"), ("repo/.codex/skills/codex-root/SKILL.md", "Root"),
            ("repo/.agents/skills/near/SKILL.md", "Root"), ("repo/pkg/app/.codex/skills/near/SKILL.md", "Nearest"),
            ("repo/other/.agents/skills/sibling/SKILL.md", "Sibling"),
        ] {
            outer.write(p, &sk(d));
        }
        home.write(".claude/commands/ship.md", &sk("Home"));
        home.write(".codex/skills/codex-root/SKILL.md", &sk("Home"));
        let cwd = outer.0.join("repo/pkg/app");
        let check = |provider, expected: &[(&str, &str, &str)]| {
            let es = discover_under(provider, Some(&home.0), Some(&cwd), &[]);
            for &(name, source, description) in expected {
                let hits: Vec<_> = es.iter().filter(|c| c.name == name).map(|c| (c.source.as_str(), c.description.as_str())).collect();
                assert_eq!(hits, [(source, description)], "{provider:?} {name}");
            }
            assert!(find(&es, "above").is_none() && find(&es, "sibling").is_none());
        };
        check(Provider::Claude, &[
            ("ship", "project", "Root"), ("near", "project", "Nearest"), ("claude-root", "skill", "Root"), ("shared-root", "skill", "Root"),
        ]);
        check(Provider::Codex, &[
            ("near", "project", "Nearest"), ("shared-root", "project", "Root"), ("codex-root", "project", "Root"),
        ]);

        home.write(".git/HEAD", "");
        home.write("notes/today.md", "");
        let codex = discover_under(Provider::Codex, Some(&home.0), Some(&home.0.join("notes")), &[]);
        assert_eq!(find(&codex, "codex-root").unwrap().source, "skill", "a home folder kept in git stays the user's own");
    }

    #[test]
    fn codex_custom_home_skills_config_and_disabled_set_exclude_disabled_skills() {
        let (home, custom_codex, cwd) = (Fixture::new(), Fixture::new(), Fixture::new());
        home.write(".codex/skills/ignored-default/SKILL.md", "---\ndescription: Default codex home\n---");
        home.write(".agents/skills/shared-home/SKILL.md", "---\ndescription: Home agents\n---");
        custom_codex.write("skills/kept-user/SKILL.md", "---\ndescription: Custom codex home\n---");
        custom_codex.write("skills/disabled-user/SKILL.md", "---\ndescription: Disabled in codex home\n---");
        custom_codex.write("skills/reenabled-in-proj/SKILL.md", "---\ndescription: Re-enabled by project\n---");
        custom_codex.write(
            "plugins/cache/m/sheets/1.0.0/skills/calc/SKILL.md",
            "---\ndescription: Plugin calc\n---",
        );
        custom_codex.write(
            "plugins/cache/m/sheets/1.0.0/skills/off-calc/SKILL.md",
            "---\ndescription: Disabled plugin skill\n---",
        );
        cwd.write(".git/HEAD", "");
        cwd.write(".codex/skills/proj-off/SKILL.md", "---\ndescription: Disabled in project\n---");
        cwd.write(".codex/skills/proj-on/SKILL.md", "---\ndescription: Enabled in project\n---");
        cwd.write(".codex/skills/rpc-disabled/SKILL.md", "---\nname: RpcDisabled\ndescription: Disabled via RPC set\n---");

        let off_plugin_md = custom_codex
            .0
            .join("plugins/cache/m/sheets/1.0.0/skills/off-calc/SKILL.md")
            .display()
            .to_string();
        custom_codex.write(
            "config.toml",
            &format!(
                r#"
[plugins."sheets@m"]
enabled = true

[[skills.config]]
path = "skills/disabled-user/SKILL.md"
enabled = false # disabled globally

[[skills.config]]
path = '~/.agents/skills/shared-home/SKILL.md'
enabled = false

[[skills.config]]
path = "skills/reenabled-in-proj/SKILL.md"
enabled = false

[[skills.config]]
path = "{off_plugin_md}"
enabled = false
"#
            ),
        );
        let reenabled_md = custom_codex
            .0
            .join("skills/reenabled-in-proj/SKILL.md")
            .display()
            .to_string();
        cwd.write(
            ".codex/config.toml",
            &format!(
                r#"
[[skills.config]]
path = ".codex/skills/proj-off/SKILL.md"
enabled = false

[[skills.config]]
path = "{reenabled_md}"
enabled = true
"#
            ),
        );

        let disabled = HashSet::from(["rpcdisabled".to_owned(), "review".to_owned()]);
        let es = discover_under_core(
            Provider::Codex,
            Some(&home.0),
            Some(&custom_codex.0),
            Some(&cwd.0),
            &[],
            &[],
            &disabled,
        );
        // Builtin `/` command `review` is never filtered out by `disabled` (only `$` skills are).
        assert!(es.iter().any(|c| c.trigger == "/" && c.name == "review"));
        let dollar_names: Vec<&str> = es.iter().filter(|c| c.trigger == "$").map(|c| c.name.as_str()).collect();
        assert_eq!(dollar_names, ["proj-on", "kept-user", "reenabled-in-proj", "sheets:calc"]);

        // Public overload `discover_under_with_entries_and_disabled` filters `$` skills case-insensitively.
        home.write(".codex/skills/alpha/SKILL.md", "---\nname: AlphaSkill\ndescription: Alpha\n---");
        home.write(".codex/skills/beta/SKILL.md", "---\nname: BetaSkill\ndescription: Beta\n---");
        let filtered = discover_under_with_entries_and_disabled(
            Provider::Codex,
            Some(&home.0),
            cwd.0.to_str(),
            &[],
            &[SlashCommandInfo {
                name: "LiveDollar".into(),
                description: "From RPC".into(),
                source: "skill".into(),
                trigger: "$".into(),
                argument_hint: None,
                aliases: Vec::new(),
                execution: Some("passthrough".into()),
            }],
            &HashSet::from([
                "alphaskill".to_owned(),
                "LiveDollar".to_owned(),
                "proj-on".to_owned(),
                "RpcDisabled".to_owned(),
            ]),
        );
        let remaining_dollars: Vec<&str> = filtered.iter().filter(|c| c.trigger == "$").map(|c| c.name.as_str()).collect();
        assert_eq!(remaining_dollars, ["BetaSkill", "ignored-default", "shared-home"]);
    }
}
