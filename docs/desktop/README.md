# Pitui Desktop · 设计与进度

**先做一个能替代 Fork 的个人 Git 客户端，再按自己的习惯调整。** 使用 Rust + GPUI，目标为 macOS 和 Windows。保留 Pitui 名称与自有实现。衡量标准是打开同样的仓库，能找到相应的操作、看清影响，得到同样的 Git 结果，并能处理失败。不是照搬商标、资源或授权系统。

## 先读哪份

| 你要决定什么 | 文档 |
|---|---|
| Fork 都能做什么，什么算做完？ | [功能与验收清单](parity.md) · 97 组 ID，每组双端分别核验，含回归门槛；不是已实现数 |
| 点哪里，页面怎么排，取消后回到哪？ | [界面与交互](interaction.md) · 主工作台、仓库管理器、变更、冲突、交互式变基、快捷键和 10 个场景 |
| 旧项目留什么，为什么不用原来的 ECS？ | [架构决策与技术方案](architecture.md) · Git 边界、提交图、选区补丁、异步、恢复、双端适配和性能 |
| Claude 下一次具体写哪块？ | [分包与验收计划](roadmap.md) · M0～M7、前置依赖、D01～D04 和派工模板 |

**基线冻结于 2026-12-22**：[Fork macOS 2.73](https://git-fork.com/releasenotes) 和 [Windows 2.24](https://git-fork.com/releasenoteswin) 的功能并集，另参考[官方功能与截图](https://git-fork.com/)。这台 Mac 上检测到的是 2.70.2，并非冻结版本；目前依据公开资料设计，没有把官网介绍等同于双端实测。真机走查发现遗漏要追加 ID。Git、安全、平台实现差异单独记录。

## 当前开发切片：M0，单仓只读

1. 从命令行传一个受信的本地工作树路径，或用 **Open Repository** 选目录。默认使用当前目录。非仓库、bare 工作区和 Git 失败不自动修复或初始化。
2. **All Commits** 首批取 200 条，包含本地与远端引用可达的提交；单击分支只定位 tip，**不会 checkout**。选中历史行读取提交消息、父节点和相对第一父的变更文件；可复制完整 OID。简化轨道标记不等于完整的合并图。
3. **Local Changes** 查看冲突、暂存、未暂存和未跟踪路径。同一路径可能出现在两个分区。外部修改后手动 **Refresh**。⌘/Ctrl + O 选目录、⌘/Ctrl + R 刷新、上下键选提交。
4. 不提供 diff 操作、暂存、提交、推送、变基等写入流程。还没有多标签、自动刷新和安装包。首版只针对自己信任的仓库；它会调用本机 Git，并非隔离环境。

### 启动与验证

在仓库根目录执行。桌面版使用 [GPUI](https://docs.rs/gpui/latest/gpui/) 和 [gpui_platform](https://docs.rs/gpui_platform/latest/gpui_platform/) 的配套版本 0.3.0。Rust 1.97 编译该版宏时会因 `trim_prefix` 失败；`desktop/Cargo.toml` 要求 1.100 及以上 stable。还需 PATH 中的 Git 2.31 及以上版本（身份查询依赖 `rev-parse --path-format`）；[macOS](https://gpui.rs/docs/platforms/macos/) 需要完整 Xcode 和 Metal（项目启用运行时着色器与字体支持），[Windows](https://gpui.rs/docs/platforms/windows/) 需要 MSVC 工具链、Windows SDK 及支持 Direct3D 11 的驱动。

```bash
rustc -V
git --version
cargo run --manifest-path desktop/Cargo.toml -- .
```

将末尾的 `.` 换成另一个工作树路径即可打开指定仓库。**直接在根目录运行 `cargo run` 仍会启动旧版 TUI**。

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --locked -p pitui-git --test desktop
cargo fmt --manifest-path desktop/Cargo.toml -- --check
cargo clippy --manifest-path desktop/Cargo.toml --locked --all-targets -- -D warnings
cargo check --manifest-path desktop/Cargo.toml --locked --all-targets
cargo test --manifest-path desktop/Cargo.toml --locked --all-targets
```

根工作区完整门禁另见 [CONTRIBUTING](../../CONTRIBUTING.md)。双端 CI 编译和单测不能代替 [UX-01](interaction.md) 的实际窗口验收。测试仓应独立创建，不能拿本人仓库演练写入、丢弃或恢复。

### 验证记录

| 日期 | 环境 | 已验证 | 未验证 |
|---|---|---|---|
| 2026-12-22 | macOS 27.3 arm64 · rustc 1.100.1 · git 2.54.0 | 0A/0B/0C 代码在 gpui 0.3.0 上通过 check、clippy `-D warnings`、fmt；桌面端 18 个状态测试与 `pitui-git::desktop` 22 个临时仓测试通过；`cargo run` 打开本仓库后进程稳定停留在事件循环 | 窗口内容未经截图确认（终端无屏幕录制权限）；目录选择、切仓、刷新、错误恢复尚未真机走查；Windows 端未编译 |
| 2026-12-22 | 同上 | D01 `pitui_git::desktop::discovery`：root/git-dir/common-dir/object format/HEAD 三态；子目录、`.`/`..`、符号链接归为同一工作树，同名目录分开，linked worktree 共享仓库身份，bare 与非仓库分别报告 | 尚未接入主窗（D02/D04）；Windows 盘符与 UNC 路径未测 |
| 2026-12-22 | 同上 | D02 `desktop/src/tabs.rs` 纯状态：16 个测试覆盖打开聚焦已有标签、`open_another`、id 永不复用、MRU 切换、关闭后右邻/末尾接替、重排保持激活、重开恢复面板与自定义标题、同名目录按父目录/全路径区分、关闭/重开后旧快照与详情响应按标签 id 丢弃（即使 generation 相同）、跨窗口移动标签保留会话与在途响应、窗口互不影响、关窗后标签可在后继窗口重开、关闭栈上限 20 | 尚未接入主窗（D04）；多窗口真机行为未验 |
| 2026-12-22 | 同上 | D03 `pitui_core::graph`：轨道/父边算法，10 个黄金测试（线性、菱形、八爪、双根、无子的 tip、缺失父、跨页合并、1/2/3/200 行分块与整批一致）；`pitui-git` 真实临时仓测试：`git log --topo-order` 输出经 layout 后每条父边沿轨道到达对应父提交，轨道在行间连续并在根收口 | 尚未接入主窗绘制（D04）；折叠/过滤映射未做 |
