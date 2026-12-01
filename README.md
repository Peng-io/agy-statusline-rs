# agy-statusline-rs

Antigravity CLI（`agy`）状态栏的 Rust 实现：从 stdin 读取会话状态 JSON，向 stdout 输出两行状态文本。单进程零子进程完成全部计算，适配 Antigravity CLI 最高 300ms 一次的刷新频率。

## 显示效果

```text
🤖 Gemini 4 Argon (Medium) 📁 my-project/main [plan] 🔒 sandbox [NORMAL]
CTX 149k/1M 🔋 94% 👥 1 agent ⏳ 2 tasks 📡 3 MCP 🪝 1 hooks ⚡ 6 skills
```

- 第一行：模型 | 当前目录末级 + git 分支/tag | 模式标记（`cycle_mode`） | 沙箱标记（`sandbox`） | Vim 模式（`vim.mode`）
- 第二行：上下文占用 | 剩余配额（`quota`） | 运行中子代理数 | 后台任务数 | 扩展配置计数（MCP / hooks / skills）

缺数据或值为 0 的段自动省略；上下文占用达到窗口 50% 时在 `CTX` 后追加 `⚠`。

## 输入字段

| 字段 | 用途 | 缺失或异常时 |
| --- | --- | --- |
| `model.display_name`（回退 `model.id`） | 模型名 | 显示 `?` |
| `workspace.current_dir`（回退 `cwd`） | 取末级目录名，并作为 git 与工作区配置探测起点 | 显示 `?` |
| `cycle_mode` | 模式标签（`plan` / `auto` / `accept-edits`） | 不显示 |
| `sandbox.enabled` | 终端沙箱开启时显示 `🔒 sandbox` | 不显示 |
| `vim.mode` | Vim 模式标签（`NORMAL` / `INSERT` / `VISUAL` 等） | 不显示 |
| `context_window.used_percentage` | 上下文占用百分比 | 视为 0 |
| `context_window.context_window_size` | 换算 `已用/总量` | 为 0 或缺失时退回显示百分比 |
| `quota.<bucket>.remaining_fraction` | 剩余配额百分比（自动跳过 `disabled: true`；单桶仅显百分比，多桶附精简桶名） | 不显示 |
| `quota.<bucket>.reset_in_seconds` | 任意配额桶未满 `100%` 时附带刷新倒计时（`≥ 24h` 显示 `6d11h`，`< 24h` 显示 `2h15m` / `45m` / `<1m`） | 省略倒计时 |
| `subagents[].status == "running"` | 统计运行中的子代理数量 | 为 0 时不显示 |
| `task_count` | 后台任务数量 | 为 0 时不显示 |

输入为空时不输出任何内容；非法 JSON 按空对象降级渲染。

## 从文件系统读取的内容

全程直接读文件，不产生子进程：

- **Git 分支 / tag**：从 `cwd` 向上查找 `.git`（支持 worktree 与 submodule 的 `gitdir:` 指针），分支显示分支名，detached HEAD 优先匹配指向该 commit 的 tag（覆盖松散引用、packed-refs 与附注 tag 解引用），否则退回 7 位短 SHA。
- **AGY 扩展计数**：
  - 全局目录：`~/.gemini/config/`（`mcp_config.json`、`hooks.json`、`skills/`、`plugins/`、`config.json`）
  - 工作区目录：从 `cwd` 向上至仓库根（`.git` 所在目录，非仓库则仅查 `cwd`）的 `.agents/`、`.agent/`、`_agents/`、`_agent/`（`hooks.json`、`skills/`、`plugins/`）
  - 自动跳过 `disabled: true` 的 MCP server、`enabled: false` 的 hook 与被禁用的插件；同名工作区 skill 覆盖全局 skill 时自动去重。

## 编译与安装

需要 Rust stable 工具链：

```bash
cargo test
cargo build --release
```

将产物复制到 `~/.gemini/antigravity-cli/`：

- Windows：复制 `target/release/agy-statusline-rs.exe` 到 `~/.gemini/antigravity-cli/statusline.exe`
- macOS / Linux：复制 `target/release/agy-statusline-rs` 到 `~/.gemini/antigravity-cli/statusline`

在 Antigravity CLI 的 TUI 中执行：

```text
/statusline ~/.gemini/antigravity-cli/statusline.exe
```

或在 `~/.gemini/antigravity-cli/settings.json` 中手动配置：

```json
{
  "statusLine": {
    "type": "command",
    "command": "~/.gemini/antigravity-cli/statusline.exe"
  }
}
```

## 项目结构

```text
src/main.rs     # 渲染逻辑、AGY 配置计数、Git 引用解析与单元测试
src/inflate.rs  # 极简 zlib 解压（读取 git 附注 tag 对象），含单元测试
Cargo.toml      # release 体积优化配置，唯一依赖 serde_json
```
