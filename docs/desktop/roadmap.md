# 实施计划与 Claude 编码任务

以[对标清单](parity.md)的 ID 为验收单位；[交互规格](interaction.md)决定入口和反馈，[架构](architecture.md)约束实现。这里的“交付”指**同一任务在两台机器上做得完且结果可核验**，不是菜单条目数量。当前状态以[项目入口](README.md)的验证记录为准。

## 1. 顺序与投入

目标顺序是「能打开 → 能替代阅读 → 能本地提交 → 能同步 → 能处理事故 → 其余完整功能 → 对照收口」。不先实现个人偏好；需要更改 Fork 习惯的想法先放文末。优先单人可维护，每次只合入一项可演示的垂直功能，而非先搭全套空壳。

| 阶段 | 估算专注人日¹ | 交付给使用者的场景 | 阶段硬门槛 |
|---|---:|---|---|
| M0 | 3–6 | 从目录打开，核对 HEAD、历史、详情和改动 | 双端窗口和目录选择、真实 Git、错误恢复、重复切仓、无写按钮 |
| M1 | 15–25 | 多仓审阅、图上追踪合并、定位和比较 | 重启恢复，两窗不串选、图跨页、渲染不阻塞；首个可日常阅读版 |
| M2 | 20–35 | 审阅差异、精确暂存、提交和 amend | 对比真实 index、选择外字节不变、hook 失败可重试；首个本地工作版 |
| M3 | 15–25 | 克隆、分支、暂存现场、拉推与同步 | 临时 bare 双客户端模拟分叉，取消和失败不会误报；冲突能进入 M4 的基础进行态 |
| M4 | 20–35 | 合并、解冲突、重排提交、恢复和定位坏提交 | 中途关窗再开可继续，取消零误写，备份与回退演练；主力替代候选 |
| M5 | 15–30 | 查具体行的历史、复杂工程、多工作树、LFS | 大仓及缺外部扩展可降级，子模块和 worktree 不串仓 |
| M6 | 20–40 | 托管、签名、工具链与平台细节 | 按服务验能力，关闭集成后离线核心仍可用；无凭据泄漏 |
| M7 | 10–20 | 安装、迁移、完整工作日与功能差异清零 | 双端证据齐备，批准的差异逐项留档；再决定退役 TUI |

¹ 初步容量估计，合计 **118–216 人日**，按一名熟悉 Rust 的开发者含审查、真机测试和返修估算，不是承诺工期或 Claude 持续运行时间。账号、设备、签名等待另计。做完 M0、M2 后用实际耗时和未决项重估；M7 的竞品盘点、M6 的输入法/凭据验证、M5 的仓库身份设计从 M0 就开始，不能拖到最后才发现技术限制。

## 2. 工作包与依赖

表中的 A/B 等为可派发的任务包，**一个包仍可按验收 ID 分成更小的变更**。例如 2C 先只交付一个普通文本 hunk，再交付部分行，最后做反向应用和特殊文件。每包都应交付可见行为、非 UI 测试和双端复现步骤。

| 包 | 对应 ID | 前置 | 具体改动与判定 |
|---|---|---|---|
| 0A | M0-01 | 无 | 独立桌面包、平台入口、菜单按键、文件夹选择、非仓库/无 Git/取消与退出；其余不创建空入口。 |
| 0B | M0-02、03 | 无 | `pitui-git::desktop` 的 snapshot/details，临时仓测起始提交、空仓、detached、合并、NUL 路径、分页边界和错误。 |
| 0C | M0-01～03 | 0A+B | 主窗接后台结果；当前分支和历史选择分离；点击详情、刷新、快速切仓、取消选目录。实际跑两端检查与窗口冒烟，记录所用 Git/OS。 |
| 1A | M1-01、04、05；M5-08 基础 | 0C | 引入 RepoId/WorktreeId、标签与窗口状态。两个同名仓、一个 linked worktree，加载期间关页和重开；模拟旧结果最后返回。 |
| 1B | M1-01～03 | 1A | 目录拖入、初始化确认、最近与分组管理器、摘要、安全扫描与可恢复配置。删除书签不删目录；损坏配置隔离。 |
| 1C | M1-06～09 | 0B、1A | 分离 refs/status/history，固定起点流式页、刷新监听、图轨道及折叠。先纯算法黄金测试，再画 GPUI 可见行和命中区。 |
| 1D | M1-10～13 | 1C | 详情分隔条、横竖布局、完整元数据、父跳转、双选比较端、复制、独立审阅窗；比较端接 2A。 |
| 1E | M1-14～16 | 1A、1C | 动作注册和可用性、快速启动与搜索、匹配高亮，取消旧查询；不可把搜索输入作任意 rev 参数。 |
| 2A | M2-01、03～07 | 1D | 引入比较端/文件元数据/按需 patch，统一和并排渲染、词级/语法、上下文、查找；巨型文件先给降级入口。 |
| 2B | M2-02、10 | 1A、2A | 写队列、预检查和信任边界先行；整文件暂存/取消、批量、忽略。用特殊文件名和其他文件有未提交内容的反例验证精确路径。 |
| 2C | M2-11、12 | 2B | 原始 patch 与选择索引、局部正反应用、丢弃预览和恢复；覆盖 CRLF、无尾换行、新文件、重复行、外部改动与无法映射场景。 |
| 2D | M2-13、14 | 2C | 补丁剪贴板/文件进出，预检、冲突、按提交回放；在独立副本重放后树一致。 |
| 2E | M2-15～18 | 2B | 输入法正确的编辑器、草稿、模板与 hook、首次提交和 amend；签名配置早探测。提交推送组合在 3C 后才显示。 |
| 2F | M2-08、09 | 2A | 受限图像解码与比较，逐格式、异常文件验收；与 2B～E 可并行。 |
| 3A | M3-03～06 | 2B | 新建、移动、跟踪、切换、删除分支和标签；先演练 dirty 状态和另一工作树占用。 |
| 3B | M3-01、02、07、10 | 2B；M6-02 基础 | 克隆、远端、凭据交互、进度取消、自动 fetch 去重、重试。临时 bare 之外不进行测试写入。 |
| 3C | M3-08、09；M2-18 | 3A+B、4A | 快进、拉取、推送、上游和改写保护；远端在预览和执行间改变则拒绝。部分成功明确展示。 |
| 3D | M3-11、12 | 2C、4A | 保存/弹出/部分 stash、详情与图内展示。外部插入新 stash 不得让数字下标转移到其他对象。 |
| 4A | M4-03、04 基础 | 2B | **提前到 3C 前**：权威进行态探针、冲突分类和不可用动作、继续/跳过/中止；未知状态只读并提示恢复。 |
| 4B | M4-01、02、04～06 | 4A、2A | 合并与普通变基、三方编辑器、整侧/手工合并、外部工具、冲突中断恢复，含改删和双方新增。 |
| 4C | M4-07、10、11 | 4B | 拣选、反做、reset、备份、reflog 找回；用多提交中途冲突和硬重置取消验收。 |
| 4D | M4-08、09、12 | 4C | 可视化 todo、根提交、拖拽重排、快捷改写、bisect；预期树/消息/父关系与实际比对。 |
| 5A | M5-01～06 | 2A | 版本树、行/文件历史、blame、统计/热图/基准；查询可取消，不阻塞本地操作。 |
| 5B | M5-07～10、16 | 4B | 多工作树增删、子模块和嵌套跳转，验证 SHA-256、reftable、bare 主仓、外部删除。 |
| 5C | M5-11～13 | 2F、4B | LFS 探针、指针、传输和锁、图片/二进制冲突；无 LFS 和离线均不破坏普通工作。 |
| 5D | M5-14、15 | 3C、4B | Git Flow 与 Lean branching 编排，先逐步预览，再复用已有动作；某步失败后只续未完成部分。 |
| 6A | M6-01～03 | 0C，部分提前 | Git 路径、作用域、身份、SSH/HTTPS 和签名。必要的系统助手可用性先于网络写，完整设置页后置。 |
| 6B | M6-04～07 | 6A、3B | 按托管服务逐项接入账号、项目、PR/MR、issue 与通知；先假服务，再按授权真机验证。 |
| 6C | M6-08～12、15 | 1E、6A | 平台工具、外部 diff/merge、自定义动作、CLI、协议、可选 AI。外部输入不可自动执行；集成按能力独立禁用。 |
| 6D | M6-13、14 | 各阶段同步 | 菜单/快捷键、主题、输入法、缩放、键盘与无障碍。M0 验系统窗口，M2 验正文编辑，M6 统一偏好页和全量冲突测试。 |
| 7A | M7-01～03、05 | 每包开始；M6 汇总 | 记录菜单和真机差异、双端回归、压力与故障注入。分类为缺实现、入口不同、结果不符、安全差异或待复验。 |
| 7B | M7-04、05 | 7A | 干净机器安装与回退、旧入口覆盖对照、迁移说明；确认后另开收尾变更。 |

## 3. 下一批可直接派给 Claude 的任务

0C 的 macOS 验证缺口已关（见 README 验证记录）。之后按如下小批次派发，**并行任务互不写同一文件**；入口、Cargo 依赖与锁只由集成任务合并。

**派发顺序（2026-12-22 调整）**：D02 → D03 → D04 → 1C → 1D → 2A → 2B → 2E →（1B、1E）→ 2C → 2D → 2F → 3A → 3B → 4A → 3C → 3D → 4B → 4C → 4D → 5A～5D → 6A～6D → 7A → 7B。与第 2 节表格相比只有两处变化：**1B 仓库管理器、1E 搜索/快速启动后移到 2E 之后**，让"看 diff → 整文件暂存 → 提交"的闭环提前落地；**2E 提交编辑器提到 2C 行级暂存之前**。1B 的 M5-08 基础部分（仓库身份隔离）仍随 D02 在 1A 内完成。

**Windows 验证**：开发者目前没有 Windows 环境。CI 的 `desktop` 与 `test` job 在 windows-latest 上执行 fmt/clippy/check/test，这是 Windows 侧的最低门禁；窗口、目录选择、输入法和快捷键等真机走查项在验证记录中保持"未验"，直到有设备时集中补做，不得凭 CI 通过标为完成。

1. **D01 仓库身份（1A，Git 侧）** —— 已完成（2026-12-22，`crates/pitui-git/src/desktop/discovery.rs`，9 个临时仓测试）：在 `crates/pitui-git/src/desktop/` 增加 discovery 查询，返回绝对 root、git-dir、common-dir、object format、HEAD 状态；用同名目录、子目录、指向同一仓的路径和 linked worktree 验证相等性。不要破坏 M0 API 或碰 GPUI。
2. **D02 工作区会话（1A，状态侧）** —— 已完成（2026-12-22，`desktop/src/tabs.rs`，17 个测试）：`OpenWindows` 统一分配窗口/标签 id（永不复用），`TabbedWindow` 管可重排标签、MRU 激活历史与关闭栈（上限 20），每个 `Tab` 持自己的 `Session` 与 `WorktreeKey{RepoId, WorktreeId, root}`。迟到响应按标签 id 路由，关闭/重开后的旧响应即使 generation 相同也丢弃；跨窗口移动标签保留 id 与会话。D04 已接入主窗；MRU 切换和标签拖拽接口保留未接（D04 的 ⌥⌘←/→ 先按位置切换）。
3. **D03 图计算（1C，算法侧）** —— 已完成（2026-12-22，`crates/pitui-core/src/graph.rs`）：`Frontier::extend(rows)` 按页消费 `(oid, parents)` 返回 `GraphRow{lane, track, lanes_above, lanes_below, edges}`，边分 Into/OutOf/Through 并带 `TrackId`（颜色跟轨道身份）；槽按待到达 OID 维护，首父续用本列，其余父连已有槽或在末尾开新槽，只在行边界收紧；缺失父保持槽打开，不画成根。10 个黄金测试覆盖线性/菱形/八爪/双根/tip/缺失父/跨页合并及 1·2·3·200 行分块一致；`pitui-git` 真实仓测试校验每条父边沿轨道到达父提交。折叠/过滤映射留给 1C；像素绘制已在 D04 完成。
4. **D04 接线（串行）** —— 已完成（2026-12-23，`desktop/src/app_state.rs`、`workspace.rs`、`history.rs`、`main.rs`）：`AppState` 持 `OpenWindows` 和每标签滚动句柄，`Workspace` 只读转发；标签栏、`+`/⌘T 开第二个标签、⌘O 复用已有标签并抬窗、⌘W/⇧⌘T/⌥⌘←→/⌘N、打开失败的 **COULD NOT OPEN** 横幅、`on_window_should_close` 回收标签到后继窗口；历史按 D03 的 `GraphRow` 画真实父边；`tabs.rs` 去掉了整文件 `allow(dead_code)`，只剩拖拽/改名/MRU 的定点标记。双工作区门禁全过，`cargo run` 以本仓库、临时 bare 仓、不存在路径启动均稳定。真机走查（标签栏、父边、多窗口、目录选择、快捷键）未做，见验证记录。

5. **1C 分页、折叠、引用树与刷新（M1-06～09）** —— 已完成（2026-12-23）：Git 侧 `crates/pitui-git/src/desktop.rs` 拆成 `refs`/`status`/`tips`/`history`/`scoped_snapshot`，历史起点固定为对象 ID 经 `--stdin` 喂给 `git log`，`is_tip` 在启动 Git 前拒绝范围、`^{}`、`@{n}` 等写法（33 个临时仓测试）；`crates/pitui-core/src/graph.rs` 增加 `visible_rows`/`visible_position`，折叠只切掉合并到第二及以后父的边，起点 = 无入边的行 ∪ 引用 tip，被其他可见路径引用的节点不消失（10 个黄金测试）；`desktop/src/state.rs` 用 `Frontier` 逐页延伸轨道、`PageRequest` 去重并丢弃迟到页、`collapsed`/`visible`/`fold_anchor` 管折叠与选中、`scope`/`first_parent` 随每次加载下发；`desktop/src/ref_tree.rs` 分组/排序/固定/过滤模型；`desktop/src/watcher.rs` 以 `notify` 监听工作树、git-dir、common-dir，200 ms 静默后刷新，加载中则推迟；侧栏按 `RefRow` 画分区/分组/★/◎，历史只画可见行，合并点空心环表示已折叠，条件条可清除限定/首父/全部展开。**未做**：名称过滤输入框（GPUI 无现成文本框，随 1E 一起解决）、折叠/固定/分组展开的持久化（1B 可恢复配置）、窗口重新激活与事件丢失后的校准、网络盘退回手动刷新、滚动到底自动续页（现为 **Load more** 按钮）。

6. **1D 详情面板、比较端与审阅窗（M1-10～13）** —— 已完成（2026-12-23）：Git 侧 `pitui_git::desktop::details` 返回消息、作者/提交者（`.mailmap` 已合并）、父提交、引用与相对所选父的变更文件（NUL 分隔，9 个字段），`compare` 以类型化的 `DiffEnd::{EmptyTree, Commit, Index, Worktree, Stash}` 做名称状态比较，非法端组合在启动 Git 前拒绝（临时仓测试 43 个）；`desktop/src/state.rs` 增加比较端（⌘/Ctrl 点击：选中行 + 另一行成两端，第三次点击替换远端，点已选端取消，`begin_comparison`/`apply_comparison` 按请求代次去重与丢弃迟到）、详情开关与空格预览、分隔比例（钳位 0.15～0.85，中点吸附，双击复位）、三种布局（Auto 列宽 ≥ 1180 并排 / 上下 / 左右）、父切换、`navigate_to`/`go_back`/`go_forward` 导航栈（上限 500，跳转清前进栈，目标不再加载则跳过）、复制 OID/主题/消息/作者、`split_subject`/`initials`/`format_absolute_date`，30 个新单测；`desktop/src/details.rs` 画提交页（主题动词着色、作者头像与本人强调、PARENTS 可点击跳转、合并提交可切换按哪个父比较、REFS、完整 OID、文件列表最多 200 行）和比较页（两端徽标、⇄ Swap、× Close、差异文件），分隔条用 `on_drag`/`on_drag_move` 按容器 bounds 算比例；`desktop/src/review.rs` 独立 **pitui Review** 窗口（760×620，自己的后退/前进与父切换，标题带短 OID）；`history.rs` 行上加 ≡ 正文标记、主题动词前缀着色、16px 作者头像、比较端高亮与行尾 `◀ base`/`▶ target` 徽标列（表头同步留位）；`keys.rs` 新增 ⇧⌘S/⇧⌘C/⌘C 复制、⌘D 开关详情、⇧⌘L 布局、⌘↑ 跳父、⌘[/⌘] 后退/前进、⇧⌘R 交换端、Esc、⇧⌘O 审阅窗、Tab/⇧Tab 焦点轮转；工具栏仅在可后退/前进时显示按钮。**未做**：比较端只支持提交对提交（分支/标签/stash 对工作树随 2A）、文件内容 diff（2A）、分隔比例/布局选择/审阅窗尺寸持久化（1B）、头像图片（不联网）。

7. **2A 第一刀：文件列与文本差异查看器（M2-01、03、04、06）** —— 已完成（2026-12-23）：Git 侧 `crates/pitui-git/src/desktop/patch.rs` 以 `git diff --no-color --no-ext-diff --unified=N [-w]` 取单个路径的补丁，`DiffEnd` 两端任意组合，`--max-size` 之外再加 8 MiB 字节上限与仓外路径拒绝，未跟踪文件走 `diff --no-index` 对空树（临时仓测试 69 个）；`desktop/src/diff_state.rs` 把补丁解析成 `DiffView`（hunk 头、上下文/增/删行、双侧行号、并排配对、空白忽略、上下文 3/5/10/整文件、按布局的折行列数、按文件记住滚动行、查找匹配与当前项、Binary/截断/加载/失败通知），37 个单测；`desktop/src/file_tree.rs` 文件列模型（Tree/List/Flat 视图、Path/Status 排序、折叠、过滤、选中行、重命名 `old → new`，27 个单测）；`desktop/src/diff_view.rs` 画表头条（状态徽标、路径、+N −M、通知、Retry、布局/上下文/空白/折行/词级开关、上下 hunk 按钮）、`uniform_list` 行（行号列、增删标记、空白可见、按测得字符宽折行、词级与查找高亮分段）、hunk 标记条（点击跳转）、查找条（输入框、▲▼、n/m、Close），25 个单测；`desktop/src/text_input.rs` 单行输入框（光标、选区、按词/行首尾移动、⌘C/⌘X、按 keystroke 编辑，44 个单测；`keys.rs` 用 `NoAction` + `TextInput` 键上下文让方向键/Esc/⌘C 留在输入框而不是触发全局动作）；`state.rs` 的 `files()`/`diff()`/`find_open()`/`details_page()`、按请求代次去重的 `begin_patch`/`apply_patch`、刷新后按 OID 与路径保持文件选中，32 个新单测；`workspace.rs` 新增 Local Changes 面板、详情页 Commit/Changes 标签、文件列与补丁列各自的焦点、`sync_diff_view` 按标签/文件切换记住并恢复滚动行、按列宽算折行列数、←→ 在文件列折叠/展开、⌘F/⏎/⇧⏎/Esc 查找、⌘↓/⌘↑ 上下 hunk、▲▼ 切换文件视图/排序。**未做**：滚动条缩略图（后续）；比较端只接了提交对提交与 HEAD 对工作树，分支/标签/stash 对工作树随 2B。
8. **2A 第二刀：语法着色、特殊文件、文件列过滤（M2-05、07）** —— 已完成（2026-12-23）：`desktop/src/syntax.rs` 手写分词器（Rust、TS/JS、Python、Go、Java、Kotlin、Swift、C/C++、Ruby、Shell、TOML、YAML、JSON、HTML、CSS、SQL、Markdown；注释/关键字/字符串/数字/类型/函数/常量/标点八种作用域，38 个单测）；`diff_state.rs` 的 `DiffOptions::syntax`（默认开）、`DiffCell::spans`、统一布局整文件一次高亮（hunk 头不算行，块注释跨 hunk 延续）、并排布局两侧各算一次，超过 5000 行或 256 KiB 不着色，`mode_change`/`is_symlink`/`is_gitlink`/`similarity`/`no_newline`/`header_only` 事实（48 个单测）；`diff_view.rs` 的 Syntax 开关、模式 `100644 → 100755`、Symlink/Submodule/`Renamed 92%` 徽标、无内容变更与无尾换行提示、按作用域着色并在折行时裁剪 span（33 个单测）；`theme::syntax(Scope)`；文件列 **Filter** 按钮与过滤框（`Session::set_file_filter`/`file_filter_key`，按路径与旧路径过滤，选中按文件键跟随，刷新保留、换仓库重置，9 个新单测）；查找框与过滤框 ⌘/Ctrl + V 粘贴（`Key::Paste`、`is_paste`，换行变空格）。**未做**：滚动条缩略图；语法着色在 > 5000 行的补丁上关闭。
9. **2B 本地变更写操作：暂存/取消暂存/取消跟踪/忽略、标记、写队列（M2-02、08）** —— 已完成（2026-12-24）：Git 侧 `pitui_git::desktop::write`（`WriteRequest::{Stage, Unstage, Untrack, Ignore}`、`WriteReport`、`check_paths`、`IGNORE_TEMPLATES`，`--literal-pathspecs`，重命名两端路径，冲突项按已解决 `git add`，未出生分支走 `git rm --cached`，`.gitignore` 规则转义，临时仓测试；Windows CI 失败根因是测试助手设了 `GIT_CONFIG_NOSYSTEM=1` 而执行器没有，系统 `core.autocrlf=true` 污染了字节比较，临时仓固定 `core.autocrlf false`），`ChangeKind::Ignored`（`!!`）与 `StatusOptions{untracked, ignored}`，`snapshot_with`/`scoped_snapshot_with` 带状态选项；`pitui_core::FileStatus::is_ignored`；`desktop/src/state.rs` 的 `FileKey` 标记（⌘/Ctrl 点击、⇧ 点击范围、刷新后按文件键修剪）、`write_targets`/`write_paths`、`stage_all`/`unstage_all`/`toggle_stage_row`、`untrack`、`ignore_selected(IgnoreKind)`（文件/文件夹/`*.ext`/模板模式）、串行写队列 `enqueue_write`/`begin_write`/`finish_write`（进行中不重入，失败后清空队列并记 `write_failure`，成功记 `write_notice`）、Untracked/Ignored 开关耦合（显示忽略必显示未跟踪，隐藏未跟踪同时隐藏忽略）、忽略菜单草稿与 `ignore_key`（⏎ 提交模式、Esc 关闭），21 个新单测；`git_io::write`；`app_state.rs` 的 `run_write_action`/`pump_writes`（后台执行，完成后再泵或重新加载并把通知放到加载之后）、`escape` 先关忽略菜单；`file_column.rs` 的行首复选框（Staged ☑、其余 ☐，点击只切换该行）、`FileColumn` 键上下文、`click_row` 按修饰键分流、标记行琥珀底，3 个单测；`keys.rs` 的 Space → `ToggleStage`（仅 `FileColumn` 上下文；`field_keys` 加入 space 让过滤框里的空格不暂存）；`changes.rs` 页头的 Untracked/Ignored 开关、Stage All/Unstage All、Stage/Unstage/Untrack/Ignore ▾▴（仅在有对象时显示）、Writing…、`N marked ×`，忽略菜单作为 `relative` 容器的绝对定位覆盖层，2 个单测；`ignore_menu.rs` 模式输入框 + 本文件/本文件夹/`*.ext` + 模板（分隔线），`on_mouse_down_out` 关闭但放过自己的按钮（canvas 记录按钮 bounds），6 个单测；`workspace.rs` 的 **COULD NOT WRITE** 横幅（红，Dismiss）、转发方法、Space 快速预览在文件列有焦点时让位给暂存。desktop 共 357 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环。**未做**：写操作（暂存/取消/忽略/取消跟踪、Space、标记、下拉）未经真机走查；Windows 未编译；行级暂存随 2C；分支/标签/stash 对工作树的比较端随 2D。

10. **2E 提交编辑器：输入法正确的多行编辑器、草稿、模板与钩子、首次提交和 amend（M2-15～18）** —— 已完成（2026-12-24）：Git 侧 `crates/pitui-git/src/desktop/commit.rs`（`commit_context` 一次问清 `GIT_COMMITTER_IDENT`、HEAD 的 OID/主题/消息/父数、`commit.gpgsign`/`gpg.format`/`user.signingkey`、`commit.template`、该提交是否已被远端包含、暂存与未合并路径、最近 20 条消息与最近 200 个提交里最多 30 位作者；`commit` 以 `git commit --quiet --cleanup=strip -F - [--amend] [--signoff]` 运行，消息只经 stdin，永不传 `--no-verify`，空消息在启动 Git 前拒绝，失败带回 Git 的输出和从 `COMMIT_EDITMSG` 回读的钩子改写消息，成功报告 OID/主题/父数/变更文件数/输出；`CommitBlock::{EmptyMessage, IdentityMissing}`，临时仓集成测试 13 个 + 单测 7 个）；`desktop/src/commit_editor.rs` 纯数据编辑模型（字节偏移光标、选区锚点、IME `marked` 范围、上下行记忆列、按词移动/删除、全选、剪切复制、`range_to_utf16`/`range_from_utf16`，组合期间忽略按键；38 个单测）；`desktop/src/drafts.rs` 按工作树根的草稿（`data_local_dir()/pitui/drafts/<fnv1a>.msg`，写临时文件再 rename，空白文本即删除；11 个单测）；`state.rs` 的 `CommitState`：amend 进入/退出与原草稿回退、HEAD 变成别的提交自动退出、模板只填空编辑器、Sign-off 偏好跨仓库保留、`CommitBlocker` 顺序 Committing→Identity→EmptySubject→Unmerged→NothingStaged（amend 不需暂存）、`begin_commit`/`finish_commit`（成功清空编辑器并提示 `Committed abc1234 · N files`，钩子输出另存，Git 拒绝显示原因，钩子改写的消息以待确认草稿收回）、`commit_queued` 排队位、`insert_co_author` 的 trailer 规则、`begin_write` 在提交中返回 None（12 个新单测）；`commit_pane.rs` 画状态行（N files staged / Amending oid · 主题 / ⚠ pushed、主题字数三档颜色、Amend/Sign-off 开关、🔒 Signed、Recent ▾、Commit 按钮与阻塞原因）、5 行编辑框（第 72 列标尺、选区与组合背景、光标）、Recent 菜单（消息与作者两列）、COULD NOT COMMIT 横幅（Use hook's message / Dismiss）和 HOOK OUTPUT 块（25 个单测）；`workspace.rs` 为编辑器实现 `gpui::InputHandler`（`replace_text_in_range`/`replace_and_mark_text_in_range`/`unmark_text`/`bounds_for_range`，查询方法只读不触发草稿写入）、`commit_focus` 加入 Tab 轮转、`commit_key` 走 `field_key`；`text_input.rs` 的 `Key` 增加 `Up/Down/SelectUp/SelectDown/Enter`，抽出 `word_left`/`word_right`；`app_state.rs`/`git_io.rs` 以 `load_with_context` 同时取快照与提交上下文，草稿按 `draft_root` 只读一次，排队的提交改在 `accept_snapshot` 里 `apply_commit_context` 之后执行（否则"暂存后立刻点提交"会被旧的 Nothing staged 拦住）。desktop 共 442 个单测、fmt、clippy `-D warnings` 全过；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环。**未做**：真机走查（输入、中文组合、Amend/Sign-off/Recent、钩子输出）；点击定位光标（`character_index_for_point` 返回 None）；⌘⏎ 提交未绑定（等 interaction.md 真机核定，与 3C 的提交并推送一起）；提交并推送随 3C；Windows 未编译。
11. **1B 仓库管理器：最近/分组列表、可恢复配置、拖入、Init 确认、概要（M1-14～18）** —— 已完成（2026-12-24）：Git 侧 `crates/pitui-git/src/desktop/summary.rs`（`RepoSummary`：`count-objects -v` 的对象库大小、`rev-list --count HEAD`、`rev-list --left-right --count HEAD...@{upstream}`、`for-each-ref` 的本地/远程分支与标签（`%00` 分隔的名字/短 OID/作者/主题/unix 与 ISO 日期）、`log -1` 与 `rev-list --max-parents=0` + `show -s` 的首/末提交、`config --get remote.*.url` + `remote` 列表识别 `RemoteKind::{GitHub, GitLab, Bitbucket, BitbucketServer, Other}` 并解析 host/path、README 取根目录 `README.md` 等 7 个名字（不分大小写）前 64 KiB、bare/未出生/detached 三态；17 个单测）、`init.rs`（`InitOptions{branch, gitignore}`，分支名按 Git 规则预检、目标目录存在且非空即拒绝、`git init --quiet [-b]`，`.gitignore` 以 `create_new` 写入，`InitReport{root, branch, gitignore}`；5 个单测）、`scan.rs`（`ScanLimits{max_depth: 6, max_entries: 50_000}`，识别 `.git` 目录/文件的工作树与 bare 仓，不跟随符号链接目录，`ScanOutcome{hits, truncated, skipped}`；6 个单测）；`tests/desktop_manager.rs` 29 个临时仓集成测试。桌面侧 `desktop/src/config.rs` 仓库列表 `Book`（`Entry{path, alias, group, added_at, last_opened_at, open_count}`、`Group` 森林按路径寻址、`source_roots`、`open/recent/filter/entries_in/move_to_group/rename_group/delete_group/add_source_root/relocate`；`load_at` 读 `repositories.json`：缺文件 → 空表可写、JSON/版本/分组树坏 → 复制 `.corrupt` 后空表可写、`schema_version` 更新 → 空表只读、单条坏 → 丢弃并计 `Repaired{skipped}`；`save` 临时文件 + rename 整体替换；47 个单测）、`manager.rs` 模型 `Manager`（`Row::{Recent, Group, Entry}` 扁平化、折叠集合、过滤、按路径记忆选中、`SummaryStatus` 按代次去重、`Pending::{Remove, Init, NewGroup, Import}` 单一对话框、init 在途互斥、导入草稿勾选、`notice` + `save_failure`、`OpenRequest{path, summary_needed}`；60 个单测）、`manager_window.rs` 单实例 **pitui — Repositories** 窗（920×600；搜索框、↑/↓、⏎ 打开/确认、Esc 分层、Tab 轮转、拖入文件夹、`pump` 后台跑概要/init/scan）与 `manager_window/{sidebar, detail, dialogs}.rs`（标题行计数/read-only 徽标、Collapse/Expand all、Recent/分组行与 Rename/Delete 悬显、底部 Add…/Init…/Scan…/New Group；详情头部 Open/New Tab/New Window/Alias…/Move to Group…/Locate…/Remove from List… 与 added/opened 时长，概要 CHANGED/COMMITS/OBJECTS、bare/unborn/detached、分支/上游 ahead-behind、远端 + forge 链接、LATEST/FIRST、BRANCHES/TAGS 表、README 块；Remove/Alias/MoveGroup/RenameGroup/DeleteGroup/Scan/Init/NewGroup/Import 九种对话框；16 个单测）；`app_state.rs` 的 `manager: Entity<Manager>`、`manager_window` 单实例抬窗、`open_manager`、`open_from_manager(OpenHow::{FocusedWindow, NewTab, NewWindow})`（不重复记账）、`accept_discovered(record)` 把主窗口打开记入列表；`keys.rs` 的 `OpenManager`（⌘⇧M / Ctrl+Shift+M）；`workspace.rs` 三处 **Repositories** 按钮与 `.on_drop` 拖入；`tabs.rs` 的 `focused_id` 转正；`git_io.rs` 的 `summary/init/scan` 包装。desktop 共 565 个单测、fmt、clippy `-D warnings` 全过（`config.rs`/`manager.rs` 整页 `allow(dead_code)` 已去掉：有 UI 用途的接进去，其余删除或改为测试专用缝）；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环。**未做**：真机走查（全部）；统计页（按贡献者/日期的图表，interaction §2.3 的 Statistics 页签）；分组拖拽排序与组拖放；管理器选中/折叠/窗口尺寸的会话恢复；列表的 **Clone** 按钮与 **Accounts** 区随 3B（克隆、凭据）接入；Windows 未编译（本机 `cargo check --target x86_64-pc-windows-msvc` 被 gpui build.rs 的 `llvm-rc` 挡住，以 CI 为准）。
12. **1E 提交搜索、页内结果整理与快速启动（M1-14～16）** —— 已完成（2026-12-24）：Git 侧 `crates/pitui-git/src/desktop/search.rs`（`SearchQuery{message, author, oid, path, diff, all_branches, limit}`、`SearchHit{oid, parents, subject, author, author_email, date_iso, refs}`、`SearchOutcome{hits, truncated}`；单次 `git log`：message/author 走 `--grep/--author --fixed-strings -i --all-match`，diff 文本转义正则后交 `-G`，path 转义成四条 `:(glob,icase)` pathspec（字面、`**/` 前缀、`/**` 后缀、两端），OID 先校验 4～64 位十六进制再 `rev-parse --disambiguate` + `cat-file --batch-check` 只留 commit 并按前缀长度与字典序取前 1000 个、`merge-base --is-ancestor` 过滤到 HEAD 可达，起点经 `--stdin` 传入；`--max-count=limit+1` 必须排在 `--no-walk=sorted` 之前；7 字段 `-z` 格式；`MAX_HITS=1000`、`MIN_OID_PREFIX=4`；7 个单测）+ `tests/desktop_search.rs` 19 个临时仓集成测试（消息/作者/路径/补丁/OID、AND 组合、大小写、unborn、不可达、截断）。桌面侧 `fuzzy.rs`（子序列匹配、字符偏移范围；13 个单测）、`quick_launch.rs`（`LaunchItem/LaunchId::{Action, Repository, Branch}/Step::{Root, Parameter}/Outcome/QuickLaunch`：按标签→说明→类别排序，参数步骤；18 个单测）、`search_state.rs`（`SearchField` 五字段表单与焦点步进、`SearchTerms::to_git_query`/`describe`、`is_oid_prefix`、`SearchRequest{generation, sequence}`、`SearchState::begin_search/apply_search` 按代次 + 序号丢弃迟到答案、`hidden` 集合、最近 10 条、`highlight`/`pieces` 字符偏移高亮；`SEARCH_LIMIT=200`；27 个单测）、`search_page.rs`（表单两行 + All branches 开关 + Search/Stop + Recent 菜单，结果 `uniform_list` 主题高亮/引用徽标/OID/作者头像/日期/×，详情页签 Commit/Changes 复用 `details::*_section`，Show in All Commits / Copy / Open in Window，失败条与空态与截断提示；7 个单测）、`palette.rs`（`ACTIONS` 表、动作/仓库/分支三类条目、覆盖层面板、模糊高亮、`on_mouse_down_out` 关闭、参数步骤标题；5 个单测）；`keys.rs` 改为单一 `BINDINGS` 表——`install` 与面板徽标同源，`shortcut()` 由键名推导标签，并修正了原先写反的 Review/Manager 徽标（`QuickLaunch` ⌘P / Ctrl+P、`QuickBranch` ⌘B / Ctrl+B、`ShowSearch` ⌘⇧F / Ctrl+Shift+F、`RemoveSearchHit` Delete 仅在 `SearchList`；Tab 在 `SearchForm`/`Palette` 下不切焦点；3 个单测）；`state.rs` 的 `Pane::Search`、`Session.search`、`commit_text()`（搜索页选中命中）、`scope_offer`（未加载提交/ref 定位时横幅提供 **Show the history from here**）、引用过滤；`app_state.rs` 的 `run_search`/`cancel_search`/`locate_hit`/`show_history_from_offer`/`copy_*`；`workspace.rs` 的 `open_palette`/`close_palette`/`choose_launch`/`dispatch_launch`/`open_branch_picker`/`locate_ref`/`search_*`；`sidebar.rs` 第三行 **Search** 与 REFS 过滤框；`git_io::search`。desktop 共 644 个单测、fmt、clippy `-D warnings` 全过（新文件不带 `allow(dead_code)`）；根工作区 fmt/clippy/test 全过；`cargo run` 以本仓库启动，进程 6 秒后仍在事件循环。**未做**：真机走查（全部：搜索页、⌘P 面板、⌘B 分支选择、引用过滤）；搜索字段的 ⌘C 选中复制（TextInput 现有行为）；结果行列出命中的文件；从 ⌘B 直接 checkout（随 3A）；worktree 条目进快速启动（随 6A）；Windows 未编译（以 CI 为准）。

### 每次派工的固定合同

```text
任务：<包号 / 对标 ID / 一个用户场景>
阅读：docs/desktop/{parity,interaction,architecture,roadmap}.md 的对应小节；
      列明当前有关代码和已确定接口。
写集合：<准确文件或目录>；禁止顺手改旧 TUI、全局配置、用户仓库或其他任务的文件。
实现：真实 Git，不用假数据或无效按钮；后台读取；写动作需明确授权、前置条件和恢复路径。
测试：最小正常用例 + 失败 + 取消/迟到 + 平台边界；只在临时仓库构造写入，
      网络写仅临时本地 bare，不联系真实服务。禁止提交或推送。
返回：文件、接口、验证命令与结果、未测项。禁止仅凭静态推断声称双端可用。
```

我方负责确定数据合同、分配不相交的文件、审查真实 diff、验证和记录缺口。Claude 负责编码和相应测试，失败时给出复现和期望让 Claude 做定点修正。没有持续运行的后台开发承诺。

## 4. 回归方法

| 夹具 | 数据 | 核验条件 |
|---|---|---|
| R0 身份 | 空目录、空仓、普通、detached 独有提交、bare、同名仓、linked worktree | 正确身份；无自动初始化、误切仓或过期覆盖 |
| R1 拓扑 | 线性、孤立根、菱形、八爪、浅克隆、同指多 ref、重复主题 | 逐个 OID/parents 对 Git，跨页无跳线；刷新后选中对象保持 |
| R2 路径 | 中文、空格、以 `-` 开头、方括号、通配字符、换行、Unix 非 UTF-8、Windows 长路径 | 只操作精确选中路径；不支持的文件系统用例注明平台，不凭显示串写入 |
| R3 内容 | 同时 staged+unstaged、改删、改名、二进制、空文件、含 BOM/CRLF、无尾换行、超长行 | 分别校验 HEAD 树、索引内容与磁盘字节；不可映射时拒绝并保留现场 |
| R4 中断 | 拒绝 hook、锁、并发改动、应用重启、合并/变基冲突、外部进行态 | 失败不误报、草稿不丢、无需删除 Git 锁文件；继续/中止结果明确 |
| R5 同步 | 临时 bare 和 A/B 两份克隆，分叉、远端在 push 前推进、无上游 | 旧 lease 被拒，远端 OID 不变；提交成功推送失败不得重提 |
| R6 性能 | 大历史、大量引用、巨型 diff/图片、快速切换与关闭 | 采样按[性能目标](architecture.md)；取消后无遗留任务与持续内存增长 |

**退出标准**：每项每端留实际版本、操作、期望、结果、证据；出现误写仓库、丢修改、泄漏凭据、确认范围漂移，立即冻结下一写入功能。单测通过不等于 GPUI 真机通过。尚未验证或缺设备不算完成，不将历史修复记录当作现有产品实测。用相同初始状态的两份副本对比 Fork 和 Pitui，避免先跑的一方改变后跑的结果。

## 5. 个人调整停车区

完整对标前不做个人专属工作流、偏离默认布局的重排、额外 AI 功能或全新插件框架。之后每个想法填写「遇到的具体场景 → Fork 当前步骤 → 希望减少的动作 → 可否通过现有偏好解决 → 回退开关」，由使用者排优先级。保护用户数据的必要差异不受此限制，但必须在对标记录里显式标注。
