//! Antigravity CLI 状态栏：从 stdin 读取会话 JSON，渲染模型、目录、Git 分支、
//! 模式与沙箱标记、Vim 模式、上下文占用、剩余配额、运行中子代理/后台任务与扩展配置计数。
//!
//! 单进程完成全部计算，不启动任何子进程，适配 Antigravity CLI 高频（最高 300ms）刷新。

mod inflate;

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const WHITE: &str = "\x1b[37m";
const YELLOW: &str = "\x1b[33m";
const MAGENTA: &str = "\x1b[35m";
const RED: &str = "\x1b[31m";

const WORKSPACE_DOT_DIRS: &[&str] = &[".agents", ".agent", "_agents", "_agent"];

fn main() {
    let mut buf = Vec::new();
    if std::io::stdin().read_to_end(&mut buf).is_err() || buf.is_empty() {
        return;
    }
    // 解析失败按空对象处理，各字段走默认值，状态栏仍能渲染
    let root: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
    let global_dir = default_global_config_dir();

    let _ = std::io::stdout().write_all(render(&root, global_dir.as_deref()).as_bytes());
}

fn default_global_config_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|h| h.join(".gemini").join("config"))
}

fn render(root: &Value, global_dir: Option<&Path>) -> String {
    let model = at(root, &["model", "display_name"])
        .or_else(|| at(root, &["model", "id"]))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("?");
    let cwd = at(root, &["workspace", "current_dir"])
        .or_else(|| at(root, &["cwd"]))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("?");
    let short_dir = last_component(cwd);
    let branch = git_branch(Path::new(cwd))
        .map(|b| format!("/{b}"))
        .unwrap_or_default();

    let mut line1 = vec![
        format!("🤖 {BOLD}{CYAN}{model}{RESET}"),
        format!("📁 {WHITE}{short_dir}{branch}{RESET}"),
    ];
    if let Some(badge) = cycle_mode_badge(root) {
        line1.push(badge);
    }
    if sandbox_enabled(root) {
        line1.push(format!("{GREEN}🔒 sandbox{RESET}"));
    }
    if let Some(badge) = vim_mode_badge(root) {
        line1.push(badge);
    }

    // 非有限值与非正数一并归零，后面所有分支共用这个已归一的值
    let pct = at(root, &["context_window", "used_percentage"])
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);
    // 首选 token 明细，已用量由百分比与窗口大小推算，两者口径必然自洽；
    // 窗口大小缺失或为 0（未知）时退回百分比
    let window_size = at(root, &["context_window", "context_window_size"])
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);
    let ctx_text = if window_size > 0.0 {
        let used = (window_size * pct / 100.0) as u64;
        format!("{}/{}", fmt_k(used), fmt_k(window_size as u64))
    } else {
        format!("{}%", pct as i64)
    };
    // 占用超过窗口一半时警示；不使用 `exceeds_200k_tokens`，对 1M 窗口会过早告警。
    // ⚠ 为宽字符，尾部补一个空格避免与下一段贴紧
    let over_mark = if pct >= 50.0 { " ⚠ " } else { "" };

    let mut line2 = vec![format!("{WHITE}CTX {ctx_text}{RESET}{over_mark}")];
    if let Some(q) = quota_segment(root) {
        line2.push(q);
    }
    let running_agents = running_subagent_count(root);
    if running_agents > 0 {
        let unit = if running_agents == 1 { "agent" } else { "agents" };
        line2.push(format!("{YELLOW}👥 {running_agents} {unit}{RESET}"));
    }
    let tasks = at(root, &["task_count"]).and_then(Value::as_u64).unwrap_or(0);
    if tasks > 0 {
        let unit = if tasks == 1 { "task" } else { "tasks" };
        line2.push(format!("{YELLOW}⏳ {tasks} {unit}{RESET}"));
    }

    let (mcp, hooks, skills) = counts(cwd, global_dir);
    let mut summary = Vec::new();
    if mcp > 0 {
        summary.push(format!("📡 {mcp} MCP"));
    }
    if hooks > 0 {
        summary.push(format!("🪝 {hooks} hooks"));
    }
    if skills > 0 {
        summary.push(format!("⚡ {skills} skills"));
    }
    if !summary.is_empty() {
        line2.push(format!("{WHITE}{}{RESET}", summary.join(" ")));
    }

    format!("{}\n{}\n", line1.join(" "), line2.join(" "))
}

fn cycle_mode_badge(root: &Value) -> Option<String> {
    let mode = at(root, &["cycle_mode"])
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let color = match mode {
        "plan" => MAGENTA,
        "auto" => GREEN,
        "accept-edits" => YELLOW,
        _ => YELLOW,
    };
    Some(format!("{BOLD}{color}[{mode}]{RESET}"))
}

fn sandbox_enabled(root: &Value) -> bool {
    at(root, &["sandbox", "enabled"])
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn vim_mode_badge(root: &Value) -> Option<String> {
    let mode = at(root, &["vim", "mode"])
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let color = match mode {
        "INSERT" => GREEN,
        "NORMAL" => YELLOW,
        "VISUAL" | "VISUAL LINE" => MAGENTA,
        _ => WHITE,
    };
    Some(format!("{BOLD}{color}[{mode}]{RESET}"))
}

/// 格式化剩余配额：跳过 `disabled: true` 的桶；单桶只显示百分比，多桶附带精简桶名；
/// 任意桶未满 100% 且带 `reset_in_seconds` 时追加刷新倒计时。
fn quota_segment(root: &Value) -> Option<String> {
    let map = at(root, &["quota"]).and_then(Value::as_object)?;
    let mut items: Vec<(&str, String)> = Vec::new();

    for (bucket, value) in map {
        let Some(obj) = value.as_object() else {
            continue;
        };
        if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(frac) = obj
            .get("remaining_fraction")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
        {
            let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as u64;
            let color = if pct < 20 {
                RED
            } else if pct < 50 {
                YELLOW
            } else {
                GREEN
            };
            let suffix = reset_suffix(obj, pct);
            items.push((bucket.as_str(), format!("{color}{pct}%{RESET}{suffix}")));
        } else if let Some(amount) = obj
            .get("remaining_amount")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            let text = if (amount - amount.round()).abs() < 0.05 {
                format!("{}", amount.round() as u64)
            } else {
                format!("{amount:.1}")
            };
            let color = if amount <= 0.0 { RED } else { WHITE };
            items.push((bucket.as_str(), format!("{color}{text}{RESET}")));
        }
    }

    if items.is_empty() {
        return None;
    }
    if items.len() == 1 {
        return Some(format!("🔋 {}", items[0].1));
    }
    let parts: Vec<String> = items
        .into_iter()
        .map(|(bucket, formatted)| {
            let label = bucket
                .strip_prefix("gemini-")
                .filter(|s| !s.is_empty())
                .unwrap_or(bucket);
            format!("{WHITE}{label}:{RESET}{formatted}")
        })
        .collect();
    Some(format!("🔋 {}", parts.join(" ")))
}

fn reset_suffix(obj: &serde_json::Map<String, Value>, pct: u64) -> String {
    if pct >= 100 {
        return String::new();
    }
    let Some(secs) = obj
        .get("reset_in_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    else {
        return String::new();
    };
    format!("{WHITE}({}){RESET}", fmt_countdown(secs))
}

/// 格式化倒计时：满 24 小时展示 `Xd`/`XdYh`，不足 24 小时展示 `Xh`/`XhYm`/`Ym`/`<1m`
fn fmt_countdown(secs: f64) -> String {
    let total_mins = (secs.floor() as u64) / 60;
    if total_mins == 0 {
        return "<1m".to_string();
    }
    let total_hours = total_mins / 60;
    if total_hours >= 24 {
        let days = total_hours / 24;
        let hours = total_hours % 24;
        return if hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d{hours}h")
        };
    }
    let mins = total_mins % 60;
    match (total_hours, mins) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h{m}m"),
    }
}

fn running_subagent_count(root: &Value) -> usize {
    at(root, &["subagents"])
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|item| item.get("status").and_then(Value::as_str) == Some("running"))
                .count()
        })
        .unwrap_or(0)
}

/// token 数缩写：200000 → 200k，1048576 → 1M，1500000 → 1.5M
fn fmt_k(n: u64) -> String {
    if n >= 1_000_000 {
        let millions = n as f64 / 1_000_000.0;
        if (millions - millions.round()).abs() < 0.05 {
            format!("{}M", millions.round() as u64)
        } else {
            format!("{millions:.1}M")
        }
    } else if n >= 1000 {
        format!("{}k", (n + 500) / 1000)
    } else {
        n.to_string()
    }
}

/// 按路径取字段，任一层缺失都返回 None
fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(root, |cur, key| cur.get(key))
}

/// 取路径最后一段；尾部分隔符（`D:/proj/`）也能正确取到目录名
fn last_component(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}

/// 统计 AGY 生效的 MCP server、hook、skill 数量。
///
/// 覆盖全局 `~/.gemini/config/` 与从 `cwd` 向上到仓库根的 `.agents/`（及 `.agent/`、
/// `_agents/`、`_agent/`），同时计入已启用的插件内配置；跳过 `disabled: true` 的 MCP
/// server、`enabled: false` 的 hook 与被禁用的插件。
fn counts(cwd: &str, global_dir: Option<&Path>) -> (usize, usize, usize) {
    let mut mcp_names: HashSet<String> = HashSet::new();
    let mut hooks: usize = 0;
    let mut skill_names: HashSet<String> = HashSet::new();

    let global_config = global_dir.and_then(|g| load(&g.join("config.json")));

    if let Some(g) = global_dir {
        collect_mcp_servers(&g.join("mcp_config.json"), None, &mut mcp_names);
        hooks += count_enabled_hooks(&g.join("hooks.json"));
        collect_skills(&g.join("skills"), None, &mut skill_names);
        collect_plugins(
            &g.join("plugins"),
            global_config.as_ref(),
            &mut mcp_names,
            &mut hooks,
            &mut skill_names,
        );
    }

    for ws_dir in workspace_config_dirs(Path::new(cwd), global_dir) {
        hooks += count_enabled_hooks(&ws_dir.join("hooks.json"));
        collect_skills(&ws_dir.join("skills"), None, &mut skill_names);
        collect_plugins(
            &ws_dir.join("plugins"),
            global_config.as_ref(),
            &mut mcp_names,
            &mut hooks,
            &mut skill_names,
        );
    }

    (mcp_names.len(), hooks, skill_names.len())
}

/// 从 `cwd` 向上走到包含 `.git` 的仓库根（无 `.git` 时仅检查 `cwd`），收集存在的
/// AGY 工作区配置目录，跳过与全局目录指向同一位置的路径。
fn workspace_config_dirs(cwd: &Path, global_dir: Option<&Path>) -> Vec<PathBuf> {
    if !cwd.is_dir() {
        return Vec::new();
    }
    let mut ancestors = Vec::new();
    let mut cur = Some(cwd);
    let mut found_repo = false;
    while let Some(dir) = cur {
        ancestors.push(dir);
        if dir.join(".git").exists() {
            found_repo = true;
            break;
        }
        cur = dir.parent();
    }
    if !found_repo {
        ancestors.truncate(1);
    }

    let global_canon = global_dir.and_then(|g| std::fs::canonicalize(g).ok());
    let mut result = Vec::new();
    for dir in ancestors {
        for dot in WORKSPACE_DOT_DIRS {
            let candidate = dir.join(dot);
            if !candidate.is_dir() {
                continue;
            }
            if let (Some(g), Ok(c)) = (&global_canon, std::fs::canonicalize(&candidate))
                && &c == g
            {
                continue;
            }
            result.push(candidate);
        }
    }
    result
}

/// 读取 `mcp_config.json` 中未禁用的 `mcpServers` 条目
fn collect_mcp_servers(path: &Path, namespace: Option<&str>, out: &mut HashSet<String>) {
    let Some(doc) = load(path) else {
        return;
    };
    let Some(servers) = doc.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    for (name, cfg) in servers {
        if cfg.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let key = match namespace {
            Some(ns) => format!("{ns}:{name}"),
            None => name.clone(),
        };
        out.insert(key);
    }
}

/// 统计 `hooks.json` 中未禁用的顶层 hook 条目数
fn count_enabled_hooks(path: &Path) -> usize {
    let Some(doc) = load(path) else {
        return 0;
    };
    let Some(map) = doc.as_object() else {
        return 0;
    };
    map.values()
        .filter(|v| {
            v.is_object() && v.get("enabled").and_then(Value::as_bool) != Some(false)
        })
        .count()
}

/// 收集目录下含 `SKILL.md` 的子目录名（跳过隐藏目录）
fn collect_skills(dir: &Path, namespace: Option<&str>, out: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || !entry.path().join("SKILL.md").is_file() {
            continue;
        }
        let key = match namespace {
            Some(ns) => format!("{ns}:{name}"),
            None => name,
        };
        out.insert(key);
    }
}

/// 扫描 `plugins/` 下已启用的插件，汇总其 MCP、hooks 与 skills
fn collect_plugins(
    plugins_dir: &Path,
    global_config: Option<&Value>,
    mcp_names: &mut HashSet<String>,
    hooks: &mut usize,
    skill_names: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if !is_plugin_enabled(&dir, &name, global_config) {
            continue;
        }
        collect_mcp_servers(&dir.join("mcp_config.json"), Some(&name), mcp_names);
        *hooks += count_enabled_hooks(&dir.join("hooks.json"));
        collect_skills(&dir.join("skills"), Some(&name), skill_names);
    }
}

/// 判断插件目录是否合法且已启用：`config.json` 中显式开关优先于插件 manifest 的 `disabled`
fn is_plugin_enabled(plugin_dir: &Path, dir_name: &str, global_config: Option<&Value>) -> bool {
    let manifest_path = [
        plugin_dir.join("plugin.json"),
        plugin_dir.join(".antigravity-plugin").join("plugin.json"),
        plugin_dir.join(".gemini-plugin").join("plugin.json"),
    ]
    .into_iter()
    .find(|p| p.is_file());

    let Some(manifest_path) = manifest_path else {
        return false;
    };
    if let Some(enabled) = global_config
        .and_then(|c| at(c, &["plugins", dir_name, "enabled"]))
        .and_then(Value::as_bool)
    {
        return enabled;
    }
    load(&manifest_path)
        .and_then(|m| m.get("disabled").and_then(Value::as_bool))
        != Some(true)
}

fn load(path: &Path) -> Option<Value> {
    let text = std::fs::read(path).ok()?;
    serde_json::from_slice(&text).ok()
}

/// 从 cwd 逐级向上找 `.git` 并读 HEAD：分支返回分支名，detached HEAD 优先匹配指向
/// 该 commit 的 tag（覆盖松散/packed-refs/附注 tag），否则退回 7 位短 SHA。
fn git_branch(start: &Path) -> Option<String> {
    if !start.is_dir() {
        return None;
    }
    let mut dir = start;
    loop {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let target = PathBuf::from(content.trim().strip_prefix("gitdir:")?.trim());
            if target.is_absolute() {
                target
            } else {
                dir.join(target)
            }
        } else {
            dir = dir.parent()?;
            continue;
        };

        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        if let Some(name) = head.strip_prefix("ref: refs/heads/") {
            return Some(name.to_string());
        }
        if !head.is_empty() && head.bytes().all(|b| b.is_ascii_hexdigit()) {
            let common = common_git_dir(&git_dir);
            return Some(
                find_tag(&common, head).unwrap_or_else(|| head.chars().take(7).collect()),
            );
        }
        return None;
    }
}

fn find_tag(git_dir: &Path, sha: &str) -> Option<String> {
    if let Some(name) = find_loose_tag(&git_dir.join("refs/tags"), git_dir, sha) {
        return Some(name);
    }

    let text = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
    // `^` 行是上一行附注 tag 解引用后的 commit，用 pending 记住该 tag 名
    let mut pending: Option<&str> = None;
    for line in text.lines() {
        if let Some(peeled) = line.strip_prefix('^') {
            if peeled.trim() == sha
                && let Some(name) = pending
            {
                return Some(name.to_string());
            }
            pending = None;
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((value, name)) = line.split_once(' ') else {
            continue;
        };
        pending = name.strip_prefix("refs/tags/");
        if value == sha
            && let Some(name) = pending
        {
            return Some(name.to_string());
        }
    }
    None
}

fn find_loose_tag(dir: &Path, git_dir: &Path, sha: &str) -> Option<String> {
    let mut annotated: Vec<(String, String)> = Vec::new();
    if let Some(name) = collect_loose_tags(dir, "", sha, &mut annotated) {
        return Some(name);
    }

    let mut candidates: Vec<[u8; 20]> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for (name, object_sha) in &annotated {
        if read_loose_object(git_dir, object_sha)
            .and_then(|object| tag_target(&object))
            .as_deref()
            == Some(sha)
        {
            return Some(name.clone());
        }
        if let Some(sha20) = hex_to_sha(object_sha) {
            candidates.push(sha20);
            names.push(name.clone());
        }
    }

    for (i, object) in read_packed_objects(git_dir, &candidates) {
        if tag_target(&object).as_deref() == Some(sha) {
            return Some(names[i].clone());
        }
    }
    None
}

fn collect_loose_tags(
    dir: &Path,
    prefix: &str,
    sha: &str,
    pending: &mut Vec<(String, String)>,
) -> Option<String> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        // git ref 名固定使用 `/` 分隔，避免 Windows Path::join 拼出 `\`
        let full = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if path.is_dir() {
            if let Some(hit) = collect_loose_tags(&path, &full, sha, pending) {
                return Some(hit);
            }
            continue;
        }
        if name.ends_with(".lock") {
            continue;
        }
        let Some(content) = std::fs::read_to_string(&path).ok() else {
            continue;
        };
        let content = content.trim();
        if content == sha {
            return Some(full);
        }
        if content.len() == 40 && content.bytes().all(|b| b.is_ascii_hexdigit()) {
            pending.push((full, content.to_string()));
        }
    }
    None
}

fn common_git_dir(git_dir: &Path) -> PathBuf {
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(content) => {
            let common = PathBuf::from(content.trim());
            if common.is_absolute() {
                common
            } else {
                git_dir.join(common)
            }
        }
        Err(_) => git_dir.to_path_buf(),
    }
}

fn tag_target(object: &[u8]) -> Option<String> {
    let content = match object.iter().position(|&b| b == 0) {
        Some(end) if end < 32 => &object[end + 1..],
        _ => object,
    };
    let first = content.split(|b| *b == b'\n').next()?;
    let target = std::str::from_utf8(first).ok()?.strip_prefix("object ")?;
    let target = target.trim();
    (target.len() == 40 && target.bytes().all(|b| b.is_ascii_hexdigit())).then(|| target.to_string())
}

fn read_loose_object(git_dir: &Path, sha: &str) -> Option<Vec<u8>> {
    let path = git_dir.join("objects").join(&sha[..2]).join(&sha[2..]);
    inflate::zlib_decompress(&std::fs::read(path).ok()?, 256)
}

const IDX_HEADER: usize = 8 + 256 * 4;

fn read_packed_objects(git_dir: &Path, shas: &[[u8; 20]]) -> Vec<(usize, Vec<u8>)> {
    let mut hits = Vec::new();
    let Ok(entries) = std::fs::read_dir(git_dir.join("objects").join("pack")) else {
        return hits;
    };
    for entry in entries.flatten() {
        let idx_path = entry.path();
        if idx_path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let mut head = [0u8; IDX_HEADER];
        let Ok(mut file) = File::open(&idx_path) else {
            continue;
        };
        if file.read_exact(&mut head).is_err()
            || head[..4] != [0xff, b't', b'O', b'c']
            || u32::from_be_bytes(head[4..8].try_into().expect("固定 4 字节")) != 2
        {
            continue;
        }
        let fanout = |byte: usize| -> usize {
            u32::from_be_bytes(
                head[8 + byte * 4..12 + byte * 4]
                    .try_into()
                    .expect("fanout 固定 4 字节"),
            ) as usize
        };
        let has_candidate = shas.iter().any(|sha| {
            let first = sha[0] as usize;
            let lo = if first == 0 { 0 } else { fanout(first - 1) };
            lo != fanout(first)
        });
        if !has_candidate {
            continue;
        }

        let Ok(idx) = std::fs::read(&idx_path) else {
            continue;
        };
        let count = fanout(255);
        for (i, sha) in shas.iter().enumerate() {
            if hits.iter().any(|(hit, _)| *hit == i) {
                continue;
            }
            let first = sha[0] as usize;
            let lo = if first == 0 { 0 } else { fanout(first - 1) };
            let hi = fanout(first);
            if let Some(object) = search_idx(&idx_path, &idx, count, lo, hi, sha) {
                hits.push((i, object));
            }
        }
    }
    hits
}

fn search_idx(
    idx_path: &Path,
    idx: &[u8],
    count: usize,
    mut lo: usize,
    mut hi: usize,
    sha: &[u8; 20],
) -> Option<Vec<u8>> {
    while lo < hi {
        let mid = (lo + hi) / 2;
        match idx
            .get(IDX_HEADER + mid * 20..IDX_HEADER + mid * 20 + 20)?
            .cmp(&sha[..])
        {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                let offsets = IDX_HEADER + count * 20 + count * 4;
                let off32 = u32::from_be_bytes(
                    idx.get(offsets + mid * 4..offsets + mid * 4 + 4)?
                        .try_into()
                        .ok()?,
                );
                let offset = if off32 & 0x8000_0000 == 0 {
                    off32 as u64
                } else {
                    let big = offsets + count * 4 + (off32 & 0x7fff_ffff) as usize * 8;
                    u64::from_be_bytes(idx.get(big..big + 8)?.try_into().ok()?)
                };
                return read_pack_entry(&idx_path.with_extension("pack"), offset);
            }
        }
    }
    None
}

fn read_pack_entry(pack_path: &Path, offset: u64) -> Option<Vec<u8>> {
    let mut file = File::open(pack_path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;

    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).ok()?;
    let obj_type = (byte[0] >> 4) & 7;
    let mut size = (byte[0] & 0x0f) as u64;
    let mut shift = 4;
    while byte[0] & 0x80 != 0 {
        file.read_exact(&mut byte).ok()?;
        size |= ((byte[0] & 0x7f) as u64) << shift;
        shift += 7;
    }
    // 4 = 完整 tag 对象；6/7 为 delta 存储，放弃后由调用方退回短 SHA
    if obj_type != 4 || size > 64 * 1024 {
        return None;
    }

    let mut compressed = Vec::new();
    file.take(size * 2 + 1024)
        .read_to_end(&mut compressed)
        .ok()?;
    let out = inflate::zlib_decompress(&compressed, (size + 1) as usize)?;
    (out.len() as u64 == size).then_some(out)
}

fn hex_to_sha(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut sha = [0u8; 20];
    for (i, byte) in sha.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(sha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agy-statusline-test-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn renders_official_payload_and_counts() {
        let global = TempDir::new("global");
        let ws = TempDir::new("ws");
        std::fs::create_dir_all(ws.path().join(".git")).unwrap();
        std::fs::write(ws.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        std::fs::write(
            global.path().join("mcp_config.json"),
            r#"{"mcpServers":{"a":{"command":"x","disabled":false},"b":{"command":"y","disabled":true},"c":{"url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();
        std::fs::write(
            global.path().join("hooks.json"),
            r#"{"lint":{"PostToolUse":[]},"off":{"enabled":false,"Stop":[]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(global.path().join("skills/s1")).unwrap();
        std::fs::write(global.path().join("skills/s1/SKILL.md"), "---\nname: s1\n---").unwrap();
        std::fs::create_dir_all(global.path().join("skills/.hidden")).unwrap();
        std::fs::write(global.path().join("skills/.hidden/SKILL.md"), "---").unwrap();

        let payload = json!({
            "cwd": ws.path().to_string_lossy(),
            "model": { "id": "m", "display_name": "Gemini 4 Argon (Medium)" },
            "workspace": { "current_dir": ws.path().to_string_lossy() },
            "context_window": { "used_percentage": 14.24, "context_window_size": 1048576 },
            "quota": { "gemini-weekly": { "remaining_fraction": 0.9378 } },
            "cycle_mode": "plan",
            "sandbox": { "enabled": true },
            "vim": { "mode": "NORMAL" },
            "subagents": [
                { "name": "a1", "role": "research", "status": "running" },
                { "name": "a2", "role": "build", "status": "completed" }
            ],
            "task_count": 2
        });

        let rendered = strip_ansi(&render(&payload, Some(global.path())));
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 2);
        let ws_str = ws.path().to_string_lossy();
        let dir_name = last_component(&ws_str);
        assert_eq!(
            lines[0],
            format!("🤖 Gemini 4 Argon (Medium) 📁 {dir_name}/main [plan] 🔒 sandbox [NORMAL]")
        );
        assert_eq!(
            lines[1],
            "CTX 149k/1M 🔋 94% 👥 1 agent ⏳ 2 tasks 📡 2 MCP 🪝 1 hooks ⚡ 1 skills"
        );
    }

    #[test]
    fn handles_minimal_and_empty_json() {
        let rendered = strip_ansi(&render(&Value::Null, None));
        assert_eq!(rendered, "🤖 ? 📁 ?\nCTX 0%\n");
    }

    #[test]
    fn context_over_half_shows_warning_and_zero_window_falls_back() {
        let over = json!({
            "context_window": { "used_percentage": 62.5, "context_window_size": 1000000 }
        });
        assert!(strip_ansi(&render(&over, None)).contains("CTX 625k/1M ⚠ "));

        let unknown_window = json!({
            "context_window": { "used_percentage": 35.0, "context_window_size": 0 }
        });
        assert!(strip_ansi(&render(&unknown_window, None)).contains("CTX 35%"));
    }

    #[test]
    fn quota_multi_bucket_and_disabled() {
        let payload = json!({
            "quota": {
                "gemini-5h": { "remaining_fraction": 0.15 },
                "gemini-weekly": { "remaining_fraction": 0.88 },
                "gemini-off": { "remaining_fraction": 0.5, "disabled": true }
            }
        });
        let raw = render(&payload, None);
        assert!(raw.contains(&format!("{RED}15%{RESET}")));
        assert!(raw.contains(&format!("{GREEN}88%{RESET}")));
        let plain = strip_ansi(&raw);
        assert!(plain.contains("🔋 5h:15% weekly:88%"));
        assert!(!plain.contains("off"));
    }

    #[test]
    fn quota_reset_countdown() {
        let payload = json!({
            "quota": {
                "3p-5h": { "remaining_fraction": 1.0, "reset_in_seconds": 18000 },
                "3p-weekly": { "remaining_fraction": 1.0, "reset_in_seconds": 500000 },
                "gemini-5h": { "remaining_fraction": 0.76, "reset_in_seconds": 8100 },
                "gemini-weekly": { "remaining_fraction": 0.87, "reset_in_seconds": 560580 }
            }
        });
        let plain = strip_ansi(&render(&payload, None));
        assert!(plain.contains("🔋 3p-5h:100% 3p-weekly:100% 5h:76%(2h15m) weekly:87%(6d11h)"));

        // 第三方桶未满 100% 时同样展示倒计时
        let third_party = json!({
            "quota": {
                "3p-5h": { "remaining_fraction": 0.80, "reset_in_seconds": 12000 },
                "3p-weekly": { "remaining_fraction": 0.90, "reset_in_seconds": 500000 }
            }
        });
        assert!(
            strip_ansi(&render(&third_party, None))
                .contains("🔋 3p-5h:80%(3h20m) 3p-weekly:90%(5d18h)")
        );

        // 未满 100% 且不足 1 分钟时显示 (<1m)，单桶时同样附带倒计时
        let sub_minute = json!({
            "quota": {
                "3p-5h": { "remaining_fraction": 0.0, "reset_in_seconds": 45 }
            }
        });
        assert!(strip_ansi(&render(&sub_minute, None)).contains("🔋 0%(<1m)"));

        // 单桶 weekly 未满 100% 时也展示倒计时
        let single_weekly = json!({
            "quota": {
                "gemini-weekly": { "remaining_fraction": 0.5, "reset_in_seconds": 172800 }
            }
        });
        assert!(strip_ansi(&render(&single_weekly, None)).contains("🔋 50%(2d)"));

        assert_eq!(fmt_countdown(45.0), "<1m");
        assert_eq!(fmt_countdown(2700.0), "45m");
        assert_eq!(fmt_countdown(7200.0), "2h");
        assert_eq!(fmt_countdown(8100.0), "2h15m");
        assert_eq!(fmt_countdown(86340.0), "23h59m");
        assert_eq!(fmt_countdown(86400.0), "1d");
        assert_eq!(fmt_countdown(90000.0), "1d1h");
        assert_eq!(fmt_countdown(560580.0), "6d11h");
    }

    #[test]
    fn counts_workspace_hierarchy_and_plugins() {
        let global = TempDir::new("g2");
        let repo = TempDir::new("repo");
        let sub = repo.path().join("pkg/sub");
        std::fs::create_dir_all(repo.path().join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        // 全局与工作区同名 skill 去重，插件 skill 独立命名空间不冲突
        std::fs::create_dir_all(global.path().join("skills/shared")).unwrap();
        std::fs::write(global.path().join("skills/shared/SKILL.md"), "---").unwrap();
        std::fs::create_dir_all(repo.path().join(".agents/skills/shared")).unwrap();
        std::fs::write(repo.path().join(".agents/skills/shared/SKILL.md"), "---").unwrap();
        std::fs::create_dir_all(sub.join(".agents/skills/local-only")).unwrap();
        std::fs::write(sub.join(".agents/skills/local-only/SKILL.md"), "---").unwrap();

        // 两个插件：p-on 启用，p-off 由 config.json 禁用
        let p_on = repo.path().join(".agents/plugins/p-on");
        std::fs::create_dir_all(p_on.join("skills/shared")).unwrap();
        std::fs::write(p_on.join("plugin.json"), r#"{"name":"p-on"}"#).unwrap();
        std::fs::write(
            p_on.join("mcp_config.json"),
            r#"{"mcpServers":{"srv":{"command":"x"}}}"#,
        )
        .unwrap();
        std::fs::write(p_on.join("hooks.json"), r#"{"h1":{"Stop":[]}}"#).unwrap();
        std::fs::write(p_on.join("skills/shared/SKILL.md"), "---").unwrap();

        let p_off = repo.path().join(".agents/plugins/p-off");
        std::fs::create_dir_all(&p_off).unwrap();
        std::fs::write(p_off.join("plugin.json"), r#"{"name":"p-off"}"#).unwrap();
        std::fs::write(
            p_off.join("mcp_config.json"),
            r#"{"mcpServers":{"ignored":{"command":"y"}}}"#,
        )
        .unwrap();
        std::fs::write(
            global.path().join("config.json"),
            r#"{"plugins":{"p-off":{"enabled":false}}}"#,
        )
        .unwrap();

        let (mcp, hooks, skills) = counts(&sub.to_string_lossy(), Some(global.path()));
        assert_eq!(mcp, 1);
        assert_eq!(hooks, 1);
        assert_eq!(skills, 3); // shared(去重) + local-only + p-on:shared
    }

    #[test]
    fn fmt_k_formats_units() {
        assert_eq!(fmt_k(0), "0");
        assert_eq!(fmt_k(999), "999");
        assert_eq!(fmt_k(200_000), "200k");
        assert_eq!(fmt_k(1_048_576), "1M");
        assert_eq!(fmt_k(1_500_000), "1.5M");
    }
}
