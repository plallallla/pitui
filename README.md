# Pitui

> [!IMPORTANT]
> **Vibe Coding 声明：当前仓库中的全部代码、测试和文档均通过 vibe coding 生成；维护者负责提出需求、审阅结果并运行验证。**

## 新方向：Pitui Desktop（开发中）

目标是在 macOS 和 Windows 上用 Rust + GPUI 做个人 Git 客户端，先对齐 Fork 的操作与结果，再做个人调整。
桌面端是 [独立 Cargo 工作区](desktop/Cargo.toml)：已能浏览历史与差异、行级暂存与提交、管理分支/标签/远端、克隆、抓取、推送、拉取与快进、继续/跳过/中止 Git 进行中的操作并处理冲突、暂存（stash）、发起合并与普通变基（先问 Git 再执行）、三方合并编辑器、整侧选择与外部合并工具、拣选与反做（逐提交预测）、soft/mixed/hard 重置与备份引用、HEAD 的 reflog 找回、交互式变基与快捷改写（先出计划再执行、结果与计划比对）、bisect、文件/目录/行段历史、blame 与统计（含目录热图）；任意版本的整棵文件树、子模块、多工作树等尚未接入，尚不能替代 Fork。见
[设计与进度](docs/desktop/README.md) · [功能对标](docs/desktop/parity.md) · [交互线框](docs/desktop/interaction.md) · [技术方案](docs/desktop/architecture.md) · [分阶段任务](docs/desktop/roadmap.md)。

## 原有版本：Pitui TUI

**以下说明仅针对根目录的终端版本。** 重构期间保留可用版本及其测试作为对照。
根包 `pitui` 使用 Rust、`bevy_ecs`、ratatui 和 Git CLI。所有界面状态、焦点、操作、Git 请求与渲染结果都通过
类型化数据表达。

## 当前能力

- 同时打开一个或多个本地 Git 仓库。
- 以仓库/分支树浏览分支，并查看对应 commit 列表。
- 查看 commit 作者、时间、tag、message、changed files 和文件 diff；Commit 详情字段是可逐项
  Active/多选/复制的独立 Dataset，Commit 下的 Files 可在同一份底层 DAG 上切换目录树或扁平列表。
- 查看 staged/unstaged changes；两个边界内分别按路径构建目录树，边界分组、文件和目录都可选择，
  选中 `Staged`/`Unstaged` 分组或目录会级联全部后代；stage/unstage 会递归作用于所选范围内的全部
  文件，并可使用 staged 文件创建 commit。
- 查看 reflog，并复制 reflog hash。
- 在 Commits 或 Reflog 中对当前条目执行 soft/mixed/hard reset；hard reset 必须经过默认选择
  `Cancel` 的二次确认，确认后才会产生 Git 写操作。
- 多选 commits 后安全执行 cherry-pick；冲突时自动尝试 abort。
- 复制 commit hash/info/message，以及文件名、绝对路径和仓库相对路径。
- 查看会话 Git 操作日志，并可持久化为自动轮转的 JSONL 日志。
- 每个 Dataset Template 的 Operation Set 拥有独立 Hotkey 表；快捷键、底部提示、Help 和 Command
  Palette 共用当前唯一有效的解析结果；可在启动时用严格 profile 覆盖按键。
- 只在数据发生变化或终端 resize 时重绘；Git 数据使用 `Ctrl+R` 手动刷新。

当前尚未实现 remote 管理、fetch、pull、push、sync 和 rebase。相关未实现命令会明确拒绝，不会静默执行。
语义功能使用编译期 Rust 实现；快捷键从 Operation 中分离，由 `pitui-config` 中每个 Dataset 的 Hotkey
表独立绑定。外部 profile 只能覆盖已声明 Operation 的 Hotkey，不能注入功能或 Git 命令。

## 运行

要求：

- Rust 1.95 或更新版本
- `git` 可从 `PATH` 调用

```bash
cargo run -- /path/to/repository
```

同时打开多个仓库：

```bash
cargo run -- /repo/one /repo/two
```

不传路径时默认打开当前目录。

## 主要快捷键

底部只显示当前焦点下真正可执行的快捷键；按 `h` 可查看当前上下文帮助。

| 快捷键 | 操作 |
|---|---|
| `W/A/S/D` 或方向键 | 上/左/下/右导航 |
| `Space` | 选择或反选当前 Changes 分组、文件或目录；分组和目录会级联全部后代 |
| `Esc` | 返回或关闭交互层 |
| `h` | 当前上下文帮助 |
| `Ctrl+P` | Command Palette |
| `Ctrl+R` | 手动刷新当前上下文 |
| `Ctrl+G` | 打开 Changes |
| `Ctrl+C`, `h/i/m` | 复制 commit hash/info/message |
| `Ctrl+C`, `v` | 在 Commit 详情中复制当前或已选择的字段值 |
| `Ctrl+C`, `n/a/r` | 复制文件名/绝对路径/相对路径 |
| `Ctrl+X`, `s/m/h` | 对当前 Commit/Reflog 条目执行 soft/mixed/hard reset |
| `v` | Files Active 时切换 Tree/List View |
| `Shift+S` | Stage 选中的 Unstaged 分组、文件或目录（分组/目录递归展开） |
| `Shift+U` | Unstage 选中的 Staged 分组、文件或目录（分组/目录递归展开） |
| `Shift+C` | 使用 staged 文件创建 commit |
| `Home/End/PageUp/PageDown` | 详细内容和 diff 滚动 |
| `q` | 退出 |

二级快捷键只会在输入第一级后展示第二级提示。

## Hotkey 配置

通过 `PITUI_HOTKEY_CONFIG` 在启动时指定严格 profile：

```bash
PITUI_HOTKEY_CONFIG=~/.config/pitui/hotkeys.toml cargo run -- /repo
```

```toml
version = 1

[global]
"global.help" = ["h"]

[datasets.commits]
"copy.commit.hash" = ["ctrl+c h"]
"copy.commit.info" = ["ctrl+c i"]
```

未列出的绑定保留默认值，空数组用于解绑。配置按副本校验后原子应用；未知 Dataset Template、未在该
Dataset Operation Set 中声明的 Operation、空按键、重复或前缀歧义都会拒绝启动。当前不支持运行时
reload。完整格式见 [`docs/hotkeys.md`](docs/hotkeys.md)。

## Data Driven + ECS 架构

```text
Terminal Event
    -> pitui-tui Input Listener
    -> InputIntent
    -> Active Dataset ResolvedOperationSet cache
    -> OperationInvocation
    -> OperationManager[OperationId]
    -> ECS Operation System
         -> Dataset/Collection/ActiveElement/Selection/ActiveHandoff
         -> GitCommandData -> GitExecutor -> GitResultData
    -> Reconcile bindings/layout/operations
    -> immutable UiFrame
    -> ratatui Renderer
```

核心约束：

- `DatasetIdentity` 是稳定业务身份，Bevy `Entity` 只是运行时句柄。
- Git 请求拥有单调 request ID；成功后才生成 typed refresh jobs，所有 refresh 保留 root correlation ID。
- Context Stack 帧区分 View、ActiveHandoff 和 Overlay；跨 Overlay 延迟的 Operation 使用稳定
  `DatasetIdentity`，弹层关闭后再解析 Entity。
- 一个 Render 同时只有一个 Active Dataset；每个 Dataset 最多保留一个 Active Element，空集合为
  `None`。只有 Active Dataset 的 Active Element 会高亮。
- 同一时间只有一个 `ActiveRenderMode` 和一个 `ResolvedOperationSet`。
- Input Listener 只把终端事件解析为 `InputIntent`；Operation Executor 使用当前 Active Dataset 对应的
  `ResolvedOperationSet` 缓存查询快捷键，未绑定的输入不会进入执行阶段。
- Dataset Template 绑定 `OperationId` 和独立 Hotkey 表，`OperationManager` 将 `OperationId` 直接映射到
  编译期 Bevy ECS System；Command 只保留命令面板名称等数据，不参与函数寻址。
- Dataset Template 同时声明 Collection Manager、可切换 Dataset View、Render Proxy 与 Operation；
  `DatasetViewState` 选择 View，View 决定当前 Manager 和 Proxy，但不修改 Dataset ownership DAG。
- `TreeManager` 统一管理 Repositories/Branches、Files 和 Changes 的可见节点类型、有序 Element、
  层级深度及父子级联选择；Repository、目录等父节点均可用 `Space` 级联选择后代。
- 其他集合默认使用 `ListManager`，可按配置管理直接子项，或穿过结构节点将后代扁平化为独立选择。
  Files 的 List View 只显示 File 后代且深度统一为 0；未来可在同一边界增加 `TableManager`，当前没有实现
  Table 行为。
- `PathTree` 只是文件树的显示 Proxy；Projection 读取 Manager 已生成的 Collection Element/depth 数据，
  不再自行推导树结构。
- 左右方向执行 Active 接力：Repositories/Branches 与 Commits 在 `history` RenderMode 内切换；
  从 Commits 继续向右只切换到 `commit` RenderMode，Active Dataset 仍是 Commits，Active Element
  仍是原来的 Commit；再次向右把 Active Dataset 接力给独立的 Commit 详情，详情内 Active Element
  对应 hash/author/date/subject/message 等字段；再向右才接力给 Files。从 Files 继续向右同样只切换到
  `file-diff` RenderMode并保留 Files 及当前 File，再次向右才把 Active Dataset 接力给 FileChanges。
  反向接力恢复上一份 Active Context。
- Renderer 只能读取 `UiFrame`，不能访问或修改 ECS `World`。
- Collection、GC、完整校验和 Projection 分层执行：普通输入只协调脏集合；Projection 只因当前可见
  Dataset/row 或 Context/Operation Set 改变而失效。
- Git effect 只能通过类型化 `GitCommand` 进入 `pitui-git`，不拼接 shell 命令字符串。
- Help、footer、输入响应和 Command Palette 读取同一份已解析操作数据。

## 源码布局

```text
src/                    pitui binary、composition root、端到端测试
crates/pitui-core/      纯 Git 值类型与 diff 算法
crates/pitui-data/      Dataset、Context、Operation、Render 数据协议
crates/pitui-config/    Template、Proxy、Mode、Command 和快捷键配置数据
crates/pitui-git/       Git executor、parser 与 JSONL 日志
crates/pitui-ecs/       World、Schedule、Systems、Reconcile 与 Projection
crates/pitui-tui/       crossterm/ratatui 终端适配器
docs/                   当前实现状态和代码资产说明
```

详细说明见：

- [`docs/implementation-status.md`](docs/implementation-status.md)
- [`docs/code-assets.md`](docs/code-assets.md)

## 安全边界

- Git 命令使用 argv 调用，不通过 shell 执行。
- Git 错误和日志进入 UI/持久化前会截断并隐藏 URL 类敏感内容。
- cherry-pick 前检查工作区状态；发生本次冲突时自动尝试 `git cherry-pick --abort`。
- hard reset 的确认层默认选中 `Cancel`；只有显式选择 `Reset --hard` 并提交后才释放写操作。
- stage/unstage 只作用于当前光标或显式选择的 Changes 分组、目录、文件及其后代文件。
- 所有真实 Git 写操作测试只使用 `tempfile` 创建的临时仓库。

## 开发验证

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets
cargo test --workspace --doc
```

## License

Pitui 使用 [MIT License](LICENSE)。
