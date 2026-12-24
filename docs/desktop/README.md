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

## 当前开发切片：M0 + 1A + 1C + 1D + 2A + 2B + 2E，多标签、提交图、详情、diff、暂存与提交

1. 从命令行传一个受信的本地工作树路径，或用 **Open Repository** 选目录。默认使用当前目录。非仓库、bare 工作区和 Git 失败不自动修复或初始化，只在窗口顶部提示 **COULD NOT OPEN**。
2. 每个窗口顶部有标签栏：⌘/Ctrl + T 或 **+** 再开一个标签（同一仓库可开多个），⌘/Ctrl + O 对已打开的工作树只把它的窗口和标签带到前面。⌘/Ctrl + W 关闭，⇧⌘/Ctrl + Shift + T 重开，⇧⌘[ / ⇧⌘] 按位置切换，⌘/Ctrl + N 新窗口；关掉最后一个标签留下空窗口，关掉最后一个窗口退出。
3. 侧栏引用树按 **LOCAL / REMOTE / TAGS** 分区，`feature/auth` 这类带斜杠的名字按路径分组；点组名折叠/展开，REFS 右侧的按钮在字母序和最近提交序之间切换，★ 把引用固定到顶部的 **PINNED**。单击引用只定位 tip，**不会 checkout**；引用右侧的 ◎ 把历史限定到该引用，再点一次或点条件条上的 × 恢复全部。名称过滤还没有输入框。
4. **All Commits** 首批取 200 条，滚到底部按 **Load more** 续页；起点固定为首批记录的全部引用 tip（分支、标签、stash、HEAD），引用在翻页期间移动不会让后续页错位。侧栏 **First Parent** 只沿第一父阅读。合并提交可折叠：点合并点或按 ← / → 折叠/展开选中合并，⇧⌘← / ⇧⌘→（Windows 为 Ctrl+Shift+←/→）全部折叠/展开；折叠只隐藏该合并独有的侧线，被引用指向的提交保持可见，焦点落在被藏行时回到合并点，展开后恢复。引用标签按轨道着色，HEAD 用强调色。有正文的提交在主题前有 ≡ 标记，`fix:` 这类 recognised 动词用强调色，自己的提交作者名用强调色，作者旁有首字母头像（不联网取图；别名由 `.mailmap` 合并）。
5. **详情面板**：⌘/Ctrl + D 开关，拖中间分隔条调比例（拖到中点吸附对半，双击恢复默认），按住空格在面板收起时临时弹出；Tab / ⇧Tab 在侧栏、列表、详情之间移动焦点；⇧⌘/Ctrl + Shift + L 在自动（列宽 ≥ 1180 时并排）、上下、左右三种布局间切换。面板列出主题与完整消息、作者与提交者（头像、邮箱、绝对时间）、所有父提交（点击跳转，合并提交可切换按哪个父比较，⌘/Ctrl + ↑ 跳到第一父）、引用、完整 OID 和变更文件（最多 200 行，重命名显示旧路径）。⌘/Ctrl + C 复制 OID，⇧⌘/Ctrl + Shift + S 复制主题，⇧⌘/Ctrl + Shift + C 复制完整消息，⇧⌘/Ctrl + Shift + A 复制作者；⌘[ / ⌘]（Windows 为 Alt+←/→）在后退/前进，⇧⌘/Ctrl + Shift + O 把该提交开到独立 **pitui Review** 窗口，里面能沿父提交继续走并有自己的后退/前进。
6. **比较两端**：⌘/Ctrl + 点击一行把它设为比较端，再点另一行设另一端，详情面板改为列出两端之间变更的文件；面板里 **⇄ Swap** 或 ⇧⌘/Ctrl + Shift + R 交换左右端，**× Close** 或 Esc 关闭。目前只支持提交对提交；分支/标签/stash 对本地工作树的比较端选择尚未接入（Git 侧 `DiffEnd` 已支持）。
7. **Diff 查看器**：详情面板的页头有 **Commit | Changes** 两个页签（提交页与比较页都有），Changes 页左边是文件列、右边是所选文件的补丁；**Local Changes** 面板用同一套查看器。文件列按分区列出文件（提交：按状态；比较：变更文件；本地：Conflicted / Staged / Unstaged / Untracked，Ignored 默认隐藏），**Tree / List / Flat** 按钮在目录树、按分区平铺、不分区的平铺之间切换，**Path / Status** 按钮切换排序；点目录折叠/展开（选中目录时 ← / → 同样），↑ / ↓ 在文件间移动并保持选中行可见，点文件显示补丁。补丁按需加载：提交页 = 父 → 该提交（根提交 = 空树 → 该提交），比较页 = 两端之间，本地 = 暂存文件 HEAD → 索引、未暂存文件 索引 → 工作树、未跟踪文件整文件新增，冲突文件不显示补丁。补丁页头的按钮：统一 / 并排布局切换，上下文 3 → 1 → 5 → 10 → 整文件循环，忽略空白、自动换行、显示空白符、行内词级高亮各一个开关。⌘/Ctrl + F 打开查找条，⏎ / ⇧⏎ 下一个 / 上一个匹配，Esc 关闭并把焦点交还补丁；⌘/Ctrl + ↓ 下一个 hunk，补丁有焦点时 ⌘/Ctrl + ↑ 上一个 hunk（否则仍是跳到父提交），页头 ▲▼ 同样。页头还有 **Syntax** 开关（按扩展名识别 Rust、TS/JS、Python、Go、C/C++、Java、Ruby、Shell 等语言的着色，未知语言保持纯文本，超过 5000 行或 256 KiB 的补丁不着色）；模式变更显示 `100644 → 100755` 徽标，符号链接 / 子模块 / 重命名相似度各有徽标，没有尾换行的行尾有提示。文件列上方 **Filter** 按钮打开过滤框，输入即按路径（含重命名前的旧路径）过滤，⏎ / ⇧⏎ 在匹配文件间移动，Esc 关闭并回到文件列；查找框和过滤框都支持 ⌘/Ctrl + V 粘贴（换行变成空格）。切到别的文件再回来时，每个文件记住自己的滚动位置；换行宽度按补丁列的实际宽度计算，窗口变宽变窄会重排。二进制文件显示 **Binary**，超出 8 MiB 的补丁截断显示并标出。编辑器、命令行 Git 等外部写入在停止约 200 ms 后自动刷新，选中按 OID 与路径保持；⌘/Ctrl + R 仍可手动刷新。
8. 不提供推送、拉取、变基等远端与历史写流程（推送随 3C，变基随 5A）。滚动条缩略图、词级高亮在并排布局下的着色未做；分隔条比例、布局选择、折叠、固定和分组展开状态还不持久化，没有安装包。首版只针对自己信任的仓库；它会调用本机 Git，并非隔离环境。
9. **Local Changes 写操作**：Local Changes 文件列里每个文件前有暂存框（已暂存 ☑，否则 ☐），点框只切换该文件、不改变选中；**Space** 在 Local Changes 的文件列上切换所选文件（有标记时作用于全部标记文件；其他面板里 Space 仍是快速预览）。点文件选中，⌘/Ctrl + 点标记或取消标记，⇧ + 点把从所选到该行的文件全部标记，标记的行用琥珀色底，页头 **N marked ×** 清除标记。页头右侧依次是 **Untracked** / **Ignored** 开关（Git 只在列出未跟踪文件时才列出忽略文件，所以打开 Ignored 会一并打开 Untracked，关闭 Untracked 会一并关闭 Ignored；切换后重新加载），**Stage All** / **Unstage All**，以及只对所选或标记文件有效的 **Stage / Unstage / Untrack / Ignore ▾**；没有可操作文件时按钮不出现。**Ignore ▾** 下拉第一行是自定义模式输入框（⏎ 写入 `.gitignore`，Esc 关闭，点其他位置关闭），其后是 Ignore this file / this folder / `*.ext`，再往下是常用模板（`.DS_Store`、Thumbs.db、`*.log`、`*.swp`、node_modules/、target/、build/、dist/、`__pycache__/`、.idea/）。写请求串行排队、一次只跑一个 Git 进程，队列跑完后重新加载并在蓝色提示条显示 `Staged N paths`；失败时红色 **COULD NOT WRITE** 横幅显示 Git 的话，队列里后面的请求不再执行。每个路径在运行前预检查（空、NUL、绝对路径、`..`、`:` 开头整单拒绝），以 NUL 分隔的原始字节经 stdin 交给 `git --literal-pathspecs … --pathspec-from-file=-`，`a[b].txt` 这类名字不会被当作通配；暂存冲突文件即为标记已解决；已重命名的条目同时作用于新旧路径；取消暂存在尚无提交的仓库走 `rm --cached`；Untrack 只把文件移出索引、磁盘保留；忽略规则逐字转义后追加到 `.gitignore`。这些操作**只在本机 Git 上执行，没有撤销**。
10. **提交编辑器**：Local Changes 面板底部是一个 5 行的多行消息编辑器，⏎ 换行（⇧⏎ 同样换行；提交只由右侧的 **Commit** 按钮触发，暂无组合键）。← → ↑ ↓ 移动光标，Home / End 到行首尾（macOS 也可 ⌘← / ⌘→），⌥← / ⌥→（Windows 为 Ctrl+← / →）按词移动，加 ⇧ 扩展选区，⌘A 全选，⌘C / ⌘X 复制或剪切，⌘V 粘贴（CRLF 折成 `\n`），⌫ / Delete 删除，⌥⌫ / ⌥Delete（Windows 为 Ctrl+Backspace / Ctrl+Delete）按词删除，Esc 把焦点交还文件列；Tab / ⇧Tab 轮转焦点时经过编辑器。输入法组合期间编辑器不处理按键，候选与下划线由 GPUI 的 `InputHandler` 桥接（UTF-16 范围换算）。首行是主题：超过 50 字符时计数变琥珀色，超过 72 变红并在第 72 列画标尺。编辑器上方一行：左侧 `N files staged`（Amend 时显示 `Amending oid · subject`，该提交已被远端包含时再加 ⚠ Already pushed to a remote），右侧是主题字数、**Amend** 开关（有 HEAD 时才显示；进入时编辑器填入 HEAD 的消息并记住原草稿，退出时给回，HEAD 变成别的提交时自动退出）、**Sign-off** 开关（追加 `Signed-off-by:`，是偏好，换仓库保留）、🔒 Signed（`commit.gpgsign` 开启时显示；签名由 Git 完成，钥匙未配置时由 Git 报错）、**Recent ▾**（有历史时显示：最近 20 条消息，点一条替换当前消息；最近作者按出现次数排序最多 30 人，点一位追加 `Co-authored-by:` trailer，已有的不加）和 **Commit** / **Amend commit** 按钮；不能提交时按钮变灰并把原因写在左侧：Committing… / user.name or user.email is not set / The subject is empty / N unmerged paths / Nothing staged（Amend 不需要暂存）。消息按工作树保存为草稿（macOS 在 `~/Library/Application Support/pitui/drafts/`，Windows 在 `%LOCALAPPDATA%\pitui\drafts\`，文件名是路径的 FNV-1a 哈希），输入即原子写入，清空编辑器即删除，提交成功后清空；`commit.template` 只填进空编辑器，`#` 行由 `--cleanup=strip` 去掉。提交以 `git commit --quiet --cleanup=strip -F - [--amend] [--signoff]` 运行，消息经 stdin，钩子照常运行：Git 拒绝时红色 **COULD NOT COMMIT** 横幅显示它的输出，`prepare-commit-msg` / `commit-msg` 改写的消息以 **Use hook's message** 收回编辑器（Dismiss 丢弃）；成功且 Git 打印了内容（如 `post-commit`）时显示 **HOOK OUTPUT** 块，蓝色提示条 `Committed abc1234 · N files`；进行中按钮显示 Committing…，暂存等写操作等它结束；写请求还在途时点提交会排队，等队列跑完并重新加载后再执行，所以"暂存后立刻点提交"不会撞上 Nothing staged。这些操作**只在本机 Git 上执行，没有撤销**。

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
cargo test --locked -p pitui-core graph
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
| 2026-12-23 | 同上 | 1C 分页与折叠：`pitui_git::desktop` 拆成 `refs`/`status`/`tips`/`history`/`scoped_snapshot`，历史起点经 `git log --stdin` 固定为对象 ID，非法起点在启动 Git 前拒绝；`pitui_core::visible_rows` 折叠算法 10 个黄金测试；`desktop/src/state.rs` 流式分页（`PageRequest` 去重、迟到页丢弃）、折叠/展开与选中锚点、引用限定与首父模式，25 个测试；`ref_tree.rs` 分组/排序/固定 16 个测试；`watcher.rs` 200 ms 合并规则与真实 FSEvents 写入测试 3 个；`git status` 加 `--no-optional-lock` 避免刷新触发自己。双工作区门禁全过（desktop 62 单测，`pitui-git` desktop 33 个临时仓测试） | 引用树、折叠交互、条件条、自动刷新均未经真机走查；名称过滤输入框、折叠偏好持久化、窗口重新激活校准、网络盘降级未做；Windows 未编译 |
| 2026-12-23 | 同上 | D04 接线：`AppState` 持 `OpenWindows`，`Workspace` 只读转发；标签栏、每标签滚动位置、`+`/⌘T 开第二个标签、⌘O 复用已有标签并抬窗、⌘W/⇧⌘T/⌧/⌥⌘→/⌘N、打开失败的 **COULD NOT OPEN** 横幅、`on_window_should_close` 回收标签到后继窗口；历史按 D03 的 `GraphRow` 画 Into/OutOf/Through 真实父边（6 色按 `TrackId`）。双工作区门禁全过：desktop fmt/clippy/check、36 个单测，根 fmt/clippy/test；`cargo run` 分别以本仓库、临时 bare 仓、不存在的路径启动，进程均停留在事件循环 | 标签栏、真实父边、多窗口、目录选择与各快捷键均未经真机走查（终端无屏幕录制权限）；Windows 未编译；标签拖拽、MRU 切换未做 |
| 2026-12-23 | 同上 | 1D 详情面板与比较端：`pitui_git::desktop::details`/`compare`，类型化 `DiffEnd`，非法端组合在启动 Git 前拒绝（临时仓测试 43 个）；`desktop/src/state.rs` 比较端（⌘/Ctrl 点击两端、请求代次去重、迟到丢弃、刷新保留仍加载的两端）、分隔比例钳位与中点吸附、三种布局、父切换、导航栈（后退跳过已消失的提交）、复制标记、`split_subject`/`initials`/`format_absolute_date`，30 个新单测；`details.rs` 提交页/比较页与分隔条拖动，`review.rs` 独立审阅窗，`history.rs` 正文标记、动词着色、头像、比较端高亮与徽标列，`keys.rs` 全部快捷键，工具栏后退/前进/布局按钮。desktop 94 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 分别以临时仓和本仓库启动，进程停留在事件循环 | 分隔条拖动、空格预览、⌘点击比较端与徽标列、Tab 焦点轮转、审阅窗、后退/前进、布局切换均未经真机走查；Windows 未编译；比较端仅支持提交对提交，文件内容 diff 随 2A；头像不取图 |
| 2026-12-23 | 同上 | 2A 第一刀 文件列与文本差异：`pitui_git::desktop::patch` 以 `DiffEnd` 两端取单路径补丁，未跟踪文件对空树，8 MiB 上限与仓外路径拒绝（临时仓测试 69 个）；`desktop/src/diff_state.rs` 补丁解析、并排配对、上下文/空白/折行选项、按文件滚动记忆、查找匹配 37 个单测；`file_tree.rs` 视图/排序/过滤/折叠 27 个；`text_input.rs` 编辑模型与按键映射 44 个；`diff_view.rs` 行分段、+N −M 计数、宽度与折行列数、hunk 标记 25 个；`state.rs` 文件列选择、补丁请求代次、查找 32 个新单测。desktop 共 258 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程停留在事件循环 | 文件列、三种布局、页头开关、查找条、hunk 跳转、滚动记忆、Local Changes 面板均未经真机走查；Windows 未编译；语法着色、过滤输入框、特殊文件提示随 2A 第二刀；分支/标签/stash 对工作树的比较端未接 |
| 2026-12-23 | 同上 | 2A 第二刀 语法着色、特殊文件与过滤：`desktop/src/syntax.rs` 手写分词器（Rust、TS/JS、Python、Go、Java、Kotlin、Swift、C/C++、Ruby、Shell、TOML、YAML、JSON、HTML、CSS、SQL、Markdown），38 个单测；`diff_state.rs` 的 `DiffOptions::syntax`、`DiffCell::spans`、模式/符号链接/gitlink/相似度/无尾换行事实，48 个单测（新增 11）；`diff_view.rs` 的 Syntax 开关、徽标、换行提示、着色分段与折行裁剪（修正了 `then_some` 急切求值导致的下溢），33 个（新增 8）；`theme::syntax(Scope)`；`state.rs`/`app_state.rs`/`workspace.rs`/`file_column.rs`/`viewer.rs` 的文件过滤框（打开、输入、⏎/⇧⏎、Esc、刷新与仓库切换时的处理）9 个新单测；`text_input.rs` 的 `Key::Paste`/`is_paste`（查找框与过滤框 ⌘/Ctrl + V），2 个新单测，按键映射测试按平台拆分。desktop 共 326 个单测、fmt、clippy `-D warnings` 全过；`cargo run` 以本仓库启动，进程 8 秒后仍在事件循环 | 语法着色、徽标、过滤框、粘贴均未经真机走查；Windows 未编译（CI 的 Windows 桌面测试在 b68b050 失败，已修测试的平台假设，待 CI 复验） |
| 2026-12-24 | 同上 | 2B 本地变更写操作：`pitui_git::desktop::write`（Stage/Unstage/Untrack/Ignore，`--literal-pathspecs`，临时仓测试；Windows CI 的失败根因是测试助手 `GIT_CONFIG_NOSYSTEM=1` 与执行器不对称，临时仓固定 `core.autocrlf false` 后 97dadfe 的 Windows job 全过）、`ChangeKind::Ignored`、`StatusOptions` 与 `snapshot_with`/`scoped_snapshot_with`；`state.rs` 标记、写目标、串行队列、忽略菜单草稿与 Untracked/Ignored 开关 21 个新单测；`file_column.rs` 复选框与修饰键点击 3 个、`changes.rs` 2 个、`ignore_menu.rs` 6 个；`keys.rs` Space → `ToggleStage`（仅文件列）；`app_state.rs`/`git_io.rs` 后台写与队列泵；`workspace.rs` COULD NOT WRITE 横幅。desktop 共 357 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环 | 暂存/取消暂存/取消跟踪/忽略、Space、⌘点击标记、⇧ 范围、Ignore 下拉、COULD NOT WRITE 横幅均未经真机走查；Windows 未编译；写操作只在本机 Git 执行、没有撤销 |
| 2026-12-24 | 同上 | 2E 提交编辑器：`pitui_git::desktop::commit`/`commit_context`（`commit --quiet --cleanup=strip -F - [--amend] [--signoff]`，消息经 stdin；提交前探测 `GIT_COMMITTER_IDENT`、HEAD 消息、`commit.gpgsign`/`gpg.format`/`user.signingkey`、`commit.template`、是否已被远端包含、暂存与未合并路径、最近 20 条消息与 30 位作者；`COMMIT_EDITMSG` 回读钩子改写的消息；临时仓集成测试 13 个、单测 7 个）；`desktop/src/commit_editor.rs` 多行编辑模型（光标/选区/IME 组合范围、按词移动与删除、UTF-16 换算）38 个单测；`drafts.rs` 按工作树的草稿原子写入 11 个单测（其中 3 个按平台各跑一个）；`state.rs` 的 `CommitState`（amend 进出与原草稿回退、HEAD 变更自动退出 amend、模板只填空编辑器、阻塞原因排序、钩子消息收回、提交排队）12 个新单测；`commit_pane.rs` 状态行、编辑框、标尺、Recent 菜单、失败与钩子输出块 25 个；`workspace.rs` 实现 `InputHandler` 供输入法组合，编辑器加入 Tab 焦点轮转；`app_state.rs` 把排队的提交挪到重新加载之后执行（修了"暂存后立刻提交撞上 Nothing staged"）。desktop 共 442 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环 | 编辑器输入、中文输入法组合、Amend/Sign-off/Recent 菜单、钩子输出块、COULD NOT COMMIT 横幅均未经真机走查；Windows 未编译；点击定位光标、⌘⏎ 提交未做；推送随 3C |
