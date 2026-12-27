# AGENTS.md

Windows 输入法多语言与大写锁定状态指示工具：在文本光标与鼠标指针旁以彩色小点提示当前输入语言（ISO 639-1 语言码）及 `caps` 大写锁定状态，并支持按程序名单自动切换原生语言/英文。托盘进程常驻后台，图形设置窗口以独立进程按需拉起。

仓库含两个实现：`rust_indicator/`（主力，所有新功能与修复只进此目录）与 `python_indicator/`（早期原型，仅作 Win32 调用参考）。

## 构建、测试与排查

以下命令均在 `rust_indicator/` 目录下执行：

```powershell
cargo run              # 调试运行托盘与指示器（windows 子系统无控制台输出）
cargo build --release  # 发布构建（单 exe，开启 LTO）
cargo test             # 纯逻辑单测（config.rs、ime_switcher.rs、updater.rs 及 gui 下的拾取/规则/主题等）
```

- **GUI 依赖**：设置窗口基于 [cpui](https://github.com/DEEIX-AI/cpui)，`Cargo.toml` 中为本地 path 依赖（有意跟随本地 HEAD，不用发版滞后的 crate）。换机构建需自备 cpui 仓库并调整路径。
- **单独调试设置窗口**：`cargo run -- --settings` 直接拉起设置进程；正常使用时由托盘左键或菜单「设置」拉起。
- **嵌套构建**：`build.rs` 会自动以 release 模式嵌套构建 `payload_ime/` 并通过 `IMECOMP_DLL` 环境变量由 `include_bytes!` 内嵌进主程序（`Cargo.toml` 的 `default-members` 刻意排除了 `payload_ime`）。
- **运行日志**：无控制台输出；排查问题时将 exe 同目录 `config.toml` 的 `[log] level` 设为 `"debug"`，日志写入 exe 同目录 `latest.log`（单文件追加，启动时超 1MB 自动重建）。轮询类日志按「内容变化才打」收口，不会刷屏。`--settings` 进程刻意不初始化 logger，避免与宿主争写同一文件，错误以窗口内 toast 呈现。
- **Win32 行为探针**：Win32 相关逻辑（光标探测、IME 读写、悬浮窗）无自动化测试，改动前/后结合 `tools/` 探针验证：
  - `tools/caret_probe_gui.py`：与 `caret_detector.rs` 探测路径对应的实时 GUI 探针（`uv run --with uiautomation python -u tools/caret_probe_gui.py`）
  - `tools/ime_switch_test.py`：复刻 `ime_switcher.rs` 切换逻辑，用于测试第三方输入法
  - `tools/test_*.py`：设置窗口 IPC / 重启 / 显隐行为的外部验证脚本
- **验收边界**：UI 视觉、动效与动态跟随体验由用户本人实测验收，代理不替代验收。

## 架构与模块地图

### 进程与线程模型（`main.rs`）

进程分两类：托盘宿主（单实例常驻，负责指示与托盘）与设置窗口（用户打开时独立拉起，带 `--settings`）。两者不共享内存地址空间，只通过 Win32 IPC 协作。

宿主由三个职责隔离的线程构成，线程间仅通过 `SharedState`（`running: AtomicBool`、`color: AtomicU32`、`mouse_on_target: AtomicBool`、`foreground_elevated: AtomicBool`，其中 `color == 0` 表示隐藏）通信：

1. **主线程**：托盘消息循环（`tray.rs`，`Shell_NotifyIconW`），同时承载 `WM_COPYDATA` 跨进程命令。
2. **检测线程（`run_detector_loop`）**：每 `100ms` 读取输入语言与 CapsLock 状态（`resolve_color`）→ 判定并执行自动切换 → 跑光标探测管线 → 更新光标指示球；期间每 `50ms` 复用新鲜光标位置刷新一次 overlay。
3. **跟随线程（`run_mouse_follower`）**：由 Raw Input 活动事件驱动唤醒（`ActivityMonitor::wait_follower` / `notify_follower`），按 DWM 实际显示刷新周期（`frame_pacer`）合并更新——一帧最多读取一次最新 `GetCursorPos`，叠加启动时算好的 I-Beam 锚点偏移后控制鼠标指示球显隐与位置；静止或隐藏时阻塞等事件，可见静止时按保活超时重绘；前台为提权窗口（UIPI 拦截低权限全局钩子）时回退为按帧节拍轮询。

> **硬约束**：检测线程与跟随线程**不能合并**。跨进程 COM（UIA 探测）可能阻塞数百毫秒，合线程会直接冻住鼠标跟随。

设置窗口是独立进程（cpui 事件循环），不参与上述 `SharedState`；它持有配置草稿，通过 IPC 让宿主预览/落盘/重启。这样 GUI 卡顿或 COM 初始化不会影响指示器跟随。

### 模块职责

| 模块 | 职责 |
| :--- | :--- |
| `main.rs` | 线程编排、`SharedState`、`resolve_color`（`caps` 高优覆盖语言色） |
| `caret_detector.rs` | 五路光标探测管线与只读文档门控 |
| `cursor_detector.rs` | 鼠标指针形状识别（I-Beam 等目标光标）与指示球锚点（I-Beam 位图底部中心，所有样式共用） |
| `ime_detector.rs` | 键盘布局语言码提取、CJK IME 原生/英文态探测、`ImeTracker` 防抖、`caps_lock_on` |
| `ime_switcher.rs` | 进入/离开输入框的自动切换状态机，按配置下发 IME 消息或模拟 Shift / Ctrl+空格 |
| `ime_comp.rs` & `payload_ime/` | 针对自绘应用的 DLL 注入通道与共享内存读取 |
| `dpi.rs` | `PER_MONITOR_AWARE_V2` 下的多屏物理坐标与字高换算 |
| `overlay.rs` | GDI+ 分层窗口绘制与位置更新（按上次状态缓存跳过重复重绘） |
| `config.rs` | 零依赖 TOML 解析、模板合并、`parse_and_repair` 校验回退、不可变快照与代数热更新 |
| `tray.rs` / `logger.rs` | 系统托盘菜单与极简文件日志 |
| `gui/` | cpui 设置窗口：五个页面、双路预览舞台、拖动拾取、无边框窗口子类化 |
| `ipc.rs` | `WM_COPYDATA` 命令、设置窗单实例与 HWND 发布、宿主存活探测 |
| `updater.rs` | 「关于」页版本检查、下载与自替换 |
| `autostart.rs` | 开机自启（普通权限写 Run 键，管理员写最高权限计划任务） |
| `i18n.rs` | 托盘/对话框四语文案与语言热切换（设置窗口文案另在 `gui/locale.rs`） |
| `idle_wake.rs` | 键鼠与窗口活动监听、左键状态跟踪与松手延迟任务，空闲后进入事件驱动休眠 |
| `frame_pacer.rs` | 按 DWM 刷新率计算显示帧间隔与高精度可等待定时器，供跟随线程合并更新 |
| `win_ctx.rs` | 前台窗口快照、进程名/提权判定、exe 目录与 shell 打开 |

## 关键设计与硬约束

### 1. 光标检测管线（`caret_detector.rs`）

按 `config.toml` 中 `[caret] methods` 的配置顺序依次尝试（不列入即不启用）：

1. `gui_info`：`GetGUIThreadInfo.hwndCaret`，过滤 `(0,0)` 的 `1x1` 占位 caret 及虚拟屏幕外坐标，覆盖记事本等原生控件。
2. `msaa_caret`：`AccessibleObjectFromWindow(OBJID_CARET)`，结合 `INVISIBLE` 状态位过滤 Chromium 失焦残留，覆盖 VS Code / Edge。
3. `uia_selection`：UIA TextPattern `GetSelection` 包围盒取右缘；无选区时将退化区间扩一个字符格，并用 `CompareEndpoints` 区分插入点在格左缘还是右缘，覆盖 Listary 自绘控件与 Windows Terminal。
4. `ime_comp`：注入目标进程读取 IME 组合窗坐标（见下节），覆盖 Zed 等自绘应用。
5. `uia_empty_edit`：可编辑 Edit/Document 且前路全空时返回控件左上角，兜底微信空输入框。

- **只读文档门控**（`focus_is_readonly_document`）：仅闸住 UIA 推断类（`uia_selection`、`uia_empty_edit`）以防浏览器只读页面误报；**不能**闸 `gui_info` / `msaa_caret`（真实系统插入符，否则 conhost 等会被误杀）。

### 2. 注入通道（`ime_comp.rs` + `payload_ime/`）

- **双重安全边界**：需同时满足 `[caret] methods` 包含 `ime_comp` **且**前台进程命中 `[ime_comp] match`（默认 `zed.exe`）才会触发注入；注入失败静默返回 `None`（可能被杀软拦截）。
- **常驻与回收模型**：`payload_ime.dll` 注入一次即常驻目标进程，每 `50ms` 按指示器写入的 HWND 直连采样 `ImmGetContext`；指示器每拍用 `WaitForSingleObject` 验活（按 PID 缓存多目标），目标退出时内核句柄置有信号，payload 借同一哨兵句柄 `FreeLibraryAndExitThread` 自卸载。
- **共享内存协议**：命名段 `Local\ime_indicator_comp_{pid}`，双侧通过 `#[path]` 共用 `payload_ime/src/shm.rs`（奇偶 seqlock 原子协议）；**修改内存布局必须双侧同步重编**。

### 3. 输入语言、CapsLock 与自动切换（`ime_detector.rs` / `ime_switcher.rs`）

- **语言探测两层解耦**：先由 `GetKeyboardLayout` + `GetLocaleInfoW(LOCALE_SISO639LANGNAME)` 取 ISO 639-1 语言码（`ImeTracker` 缓存布局并做连续超时防抖）；对中日韩（`zh`/`ja`/`ko`）等 IME 布局再经 `ImmGetDefaultIMEWnd` + `WM_IME_CONTROL`（`IMC_GETOPENSTATUS` / `IMC_GETCONVERSIONMODE`）以 `IME_CMODE_NATIVE` 区分原生输入态与英文态（英文态统一归为 `en`）。`open==0` 默认判英文以兼容微信假镜像；但若 open 持续为 0 期间观测到 NATIVE 位翻转（小狼毫类 IME），则转为按 `conv` 判定，直到 open 恢复为 1 或切换窗口/布局后重置。
- **切换实测约束**：
  - 切原生语言（`enter = "native"`）必须将 `open = 1` 与 `conv = NATIVE` **同时压入**（新版微软拼音会忽略单发）。
  - 切英文仅压 `open = 0`（微信英文态下 `conv` 为 CUAS 假镜像）。
  - 纯英文键盘布局按 `GetKeyboardLayout` 主语言 `0x009` 判定跳过（`ImmIsIME` 实测不可靠）。
- **切换方式（`[autoswitch] method`）**：
  - `"ime"`（默认）：按上述规则对默认 IME 窗口下发 `WM_IME_CONTROL`。
  - `"shift"` / `"ctrl_space"`：模拟一次 Shift 或 Ctrl+空格 按下+抬起翻转中英文，用于只响应这些按键的输入法（如豆包）。按键是翻转而非置位，必须先比对本拍探测到的语言与目标是否一致，已处于目标态则不发。
  - 鼠标点击换焦点时左键可能尚未松开，此时注入按键会被应用当作 Shift/Ctrl+Click；检测线程把切换任务挂到左键松开后执行。左键状态由 Raw Input 监听线程维护，挂起任务在该线程收到松开事件时取出并在锁外执行（投递瞬间另以 `GetAsyncKeyState` 复核物理按键，不依赖 Raw Input 消息先后）。执行前会重新确认焦点未变并重新探测真实中英态，避免按住期间焦点或语言变化后翻错方向。仅当自动切换开启且方式为按键翻转时才解析 Raw Input 鼠标按钮，其余时候在 `GetRawInputData` 之前返回，避免为每个输入事件增加解码开销。

### 4. 配置与多屏 DPI

- **配置（`config.rs`）**：`config.toml` 位于 exe 同目录（开发时在 `target/debug/config.toml`，`rust_indicator/config.toml` 已被 gitignore）。`[colors]` 为动态字典段，只要用户配置存在非空 `[colors]` 段即原文透传，不强制补回用户注释/删除的键；其余段缺失键补默认并回写，模板外旧键丢弃，无效值由 `parse_and_repair` 回退默认并回写。
- **运行期配置模型**：内存中保存不可变 `Arc<Config>` 快照 + 单调递增 `generation`。设置窗口走两条写路径：`save_config` 序列化落盘并刷新快照与代数；`apply_preview_toml` 只刷新内存不落盘。宿主检测线程通过 `ConfigWatcher` 观察代数变化拉取新快照；跟随线程同样以 `ConfigWatcher` 拉取，但由检测线程状态变化（颜色、鼠标目标命中、提权切换）与配置提交主动 `notify_follower` 唤醒，不再靠轮询代数发现变更，实现热更新（悬浮窗样式、鼠标目标、托盘显隐、日志级别、语言同步）。
- **四语资源**：默认配置模板与注释在 `rust_indicator/assets/config.{zh,en,ja,ko}.toml`，新增配置键必须四份同步（单测会检查模板无缺项）；设置窗口文案在 `gui/locale.rs`，托盘/对话框文案在 `i18n.rs`，同样需四语补齐。
- **DPI（`dpi.rs`）**：启动即升 `PER_MONITOR_AWARE_V2`。`rect_to_physical` 区分 PM-Aware 窗口（`ClientToScreen` 直转）与 System/Unaware 窗口（按所在屏 DPI 缩放客户区偏移）。

### 5. 图形设置窗口（`gui/` + `ipc.rs`）

- **进程与生命周期**：托盘左键或菜单「设置」调用 `ipc::toggle_or_spawn_settings`——已有窗口则切换显隐，否则以 `--settings` 拉起子进程；`Local\ime_indicator_settings` 互斥锁保证设置窗单实例，冷启动期另有 1 秒 spawn 冷却防连点双开。设置进程不初始化 logger、不抢宿主单实例锁。宿主已常驻时再次运行 exe（无参数）会置位命名事件 `Local\ime_indicator_show_settings`（内核对象，不受 UIPI 完整性级别限制，提权宿主也能收到）后退出，由宿主监听线程置前/拉起设置窗口（托盘左键才是切换显隐）——托盘图标被隐藏后仍可借此唤出界面，且设置子进程继承宿主权限、IPC 不降级；带 `restart` 参数的启动仍按原逻辑等待旧宿主释放锁。
- **关闭语义**：用户 Alt+F4 / 关闭按钮 / Esc 默认仅隐藏，进程常驻，托盘可再唤出；宿主退出时向其存活窗口投递携带魔数 `HOST_QUIT_WPARAM` 的 `WM_CLOSE`，设置窗据此真正退出。若宿主已不在（`Local\ime_indicator_instance` 不可打开），关闭即退出——没有托盘入口可以唤回。
- **IPC（`WM_COPYDATA`）**：`PreviewToml`（内存预览）、`ReloadDisk`（从磁盘重载）、`RestartHost`、`RestartHostElevated`（宿主侧触发 UAC）。设置窗 HWND 发布到 `Local\ime_indicator_settings_hwnd` 供置前/显隐/退出关闭查询。命令用 `SendMessageTimeoutW`（1s 超时），返回 `Sent` / `HostNotFound` / `SendRejected` 三态；提权宿主会因 UIPI 拒绝低权限设置窗的消息，界面须区分提示。
- **配置草稿同步（`gui/sync.rs`）**：设置窗持有 `draft` 与 `initial`。离散修改（开关、增删项、选项）立即 `save_config` 落盘并通知宿主；连续修改（滑块、数字框、调色盘、舞台拖拽）30ms 节流发 `PreviewToml`，停止 350ms 后防抖落盘。窗口隐藏/退出前 `flush_if_dirty`，保证不丢改动。侧栏底部显示「已保存 / 预览中」并可在有改动时一键还原。
- **页面**：`gui/pages/` 下为「指示器」（双路实时预览舞台、语言色表、大小/偏移、触发光标）、「自动切换」（关闭/原生/英文三段式与进程名单）、「探测规则」（按 exe 定制光标探测方法顺序 + `ime_comp` 注入名单）、「系统」（开机自启、托盘、语言、日志级别、采样间隔、重启宿主）、「关于」（更新、使用说明、友链）。页面只产出 `PageChange` / `PageOutcome`，不直接碰 IPC。
- **拖动拾取（`gui/picker.rs`）**：`SetCapture` 主窗 → 每 16ms `GetCursorPos` → `WindowFromPoint` → 跳过自身进程与 DWM cloaked 幽灵窗 → `GetAncestor(GA_ROOT)` → 解析 exe 名 → cpui 叠加窗画描边与信息（不在目标窗口 DC 上落笔）。松手按发起拾取的输入框写回，Esc 取消。
- **窗口外壳（`gui/win_frame.rs`）**：cpui/winit 无边框窗口 + Win32 轻量子类化处理 `WM_NCCALCSIZE` / `WM_NCHITTEST`（边缘缩放、标题栏拖动、最小化/最大化/关闭按钮），并同步 DWM 圆角与暗色模式。主窗依赖 `WS_CAPTION` 识别，不能取「线程内首个可见窗口」——会命中 winit 内部消息窗。
- **自动更新（`updater.rs`）**：请求 GitHub `releases/latest`，直连失败回退 `gh-proxy.org`；只接受以 `.exe` 结尾的 release 资产。下载到 `<exe>.new`，把当前 exe 改名为 `<exe>.old*`，再把新文件改名为当前 exe；下次启动 `cleanup_old_exe` 清理旧备份。下载完成由「关于」页通知宿主重启。

## 发布与参考文档

- **发版**：无 CI。同步更新 `rust_indicator/Cargo.toml` 的 `version` 并提交「版本 vX.Y.Z」，随后编译 release exe 手动上传至 GitHub Releases。release 资产名必须以 `.exe` 结尾——「关于」页自动更新只挑选第一个 `.exe` 附件；版本号显示取自 Cargo 版本。
- **设计文档**：
  - `docs/superpowers/specs/2026-09-18-caret-editable-check-design.md`（只读文档门控设计）
  - `docs/superpowers/specs/2026-11-29-ime-comp-in-methods-design.md`（`ime_comp` 纳入 `methods` 调序设计）
  - `docs/superpowers/specs/2026-12-06-window-picker-design.md`（拖动拾取程序名）
  - `docs/HOOK注入取位方案.md`（微信 4.x 空输入框远线程 HOOK 调研）
  - `docs/调研-language-indicator多语言与低延迟机制.md`（多语言与探测机制调研）
- **源码注释原则**：各模块头部与关键分支含大量「实测结论」注释（如 CUAS 假镜像、GDI 对象泄漏、假 caret 坐标特征等），**修改任何 Win32 逻辑前务必先读对应模块注释，不要推翻已验证的实测结论**。
