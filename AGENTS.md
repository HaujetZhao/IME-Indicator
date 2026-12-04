# AGENTS.md

Windows 输入法多语言与大写锁定状态指示工具：在文本光标与鼠标指针旁以彩色小点提示当前输入语言（ISO 639-1 语言码）及 `caps` 大写锁定状态，并支持按程序名单自动切换原生语言/英文。

仓库含两个实现：`rust_indicator/`（主力，所有新功能与修复只进此目录）与 `python_indicator/`（早期原型，仅作 Win32 调用参考）。

## 构建、测试与排查

以下命令均在 `rust_indicator/` 目录下执行：

```powershell
cargo run              # 调试运行（windows 子系统无控制台输出）
cargo build --release  # 发布构建（单 exe，开启 LTO）
cargo test             # 纯逻辑单测（覆盖 config.rs 与 ime_switcher.rs）
```

- **嵌套构建**：`build.rs` 会自动以 release 模式嵌套构建 `payload_ime/` 并通过 `IMECOMP_DLL` 环境变量由 `include_bytes!` 内嵌进主程序（`Cargo.toml` 的 `default-members` 刻意排除了 `payload_ime`）。
- **运行日志**：无控制台输出；排查问题时将 exe 同目录 `config.toml` 的 `[log] level` 设为 `"debug"`，日志写入 exe 同目录 `latest.log`（单文件追加，启动时超 1MB 自动重建）。轮询类日志按「内容变化才打」收口，不会刷屏。
- **Win32 行为探针**：Win32 相关逻辑（光标探测、IME 读写、悬浮窗）无自动化测试，改动前/后结合 `tools/` 探针验证：
  - `tools/caret_probe_gui.py`：与 `caret_detector.rs` 探测路径对应的实时 GUI 探针（`uv run --with uiautomation python -u tools/caret_probe_gui.py`）
  - `tools/ime_switch_test.py`：复刻 `ime_switcher.rs` 切换逻辑，用于测试第三方输入法
- **验收边界**：UI 视觉与动态跟随体验由用户本人实测验收，代理不替代验收。

## 架构与模块地图

### 线程模型（`main.rs`）

程序由三个职责隔离的线程构成，线程间仅通过 `SharedState`（`running: AtomicBool`、`color: AtomicU32`、`mouse_on_target: AtomicBool`，其中 `color == 0` 表示隐藏）通信：

1. **主线程**：托盘消息循环（`tray.rs`，`Shell_NotifyIconW`）。
2. **检测线程（`run_detector_loop`）**：每 `100ms` 读取输入语言与 CapsLock 状态（`resolve_color`）→ 判定并执行自动切换 → 跑光标探测管线 → 更新光标指示球；期间每 `50ms` 复用新鲜光标位置刷新一次 overlay。
3. **跟随线程（`run_mouse_follower`）**：每 `10ms` 轮询 `GetCursorPos` 并结合 `SharedState` 控制鼠标指示球显隐与位置。

> **硬约束**：检测线程与跟随线程**不能合并**。跨进程 COM（UIA 探测）可能阻塞数百毫秒，合线程会直接冻住鼠标跟随。

### 模块职责

| 模块 | 职责 |
| :--- | :--- |
| `main.rs` | 线程编排、`SharedState`、`resolve_color`（`caps` 高优覆盖语言色） |
| `caret_detector.rs` | 五路光标探测管线与只读文档门控 |
| `cursor_detector.rs` | 鼠标指针形状识别（I-Beam 等目标光标） |
| `ime_detector.rs` | 键盘布局语言码提取、CJK IME 原生/英文态探测、`ImeTracker` 防抖、`caps_lock_on` |
| `ime_switcher.rs` | 进入/离开输入框的自动切换状态机与 Win32 IME 消息下发 |
| `ime_comp.rs` & `payload_ime/` | 针对自绘应用的 DLL 注入通道与共享内存读取 |
| `dpi.rs` | `PER_MONITOR_AWARE_V2` 下的多屏物理坐标与字高换算 |
| `overlay.rs` | GDI+ 分层窗口绘制与位置更新（按上次状态缓存跳过重复重绘） |
| `config.rs` | 零依赖 TOML 解析、模板合并与 `parse_and_repair` 校验回退 |
| `tray.rs` / `logger.rs` | 系统托盘菜单与极简文件日志 |

## 关键设计与硬约束

### 1. 光标检测管线（`caret_detector.rs`）

按 `config.toml` 中 `[caret] methods` 的配置顺序依次尝试（不列入即不启用）：

1. `gui_info`：`GetGUIThreadInfo.hwndCaret`，过滤 `(0,0)` 的 `1x1` 占位 caret 及虚拟屏幕外坐标，覆盖记事本等原生控件。
2. `msaa_caret`：`AccessibleObjectFromWindow(OBJID_CARET)`，结合 `INVISIBLE` 状态位过滤 Chromium 失焦残留，覆盖 VS Code / Edge。
3. `uia_selection`：UIA TextPattern `GetSelection` 包围盒取右缘；无选区时将退化区间扩一个字符格，并用 `CompareEndpoints` 区分插入点在格左缘还是右缘，覆盖 Listary 自绘控件与 Windows Terminal。
4. `ime_comp`：注入目标进程读取 IME 组合/候选窗坐标（见下节），覆盖 Zed、WezTerm 等自绘应用。
5. `uia_empty_edit`：可编辑 Edit/Document 且前路全空时返回控件左上角，兜底微信空输入框。

- **只读文档门控**（`focus_is_readonly_document`）：仅闸住 UIA 推断类（`uia_selection`、`uia_empty_edit`）以防浏览器只读页面误报；**不能**闸 `gui_info` / `msaa_caret`（真实系统插入符，否则 conhost 等会被误杀）。

### 2. 注入通道（`ime_comp.rs` + `payload_ime/`）

- **双重安全边界**：需同时满足 `[caret] methods` 包含 `ime_comp` **且**前台进程命中 `[ime_comp] match`（默认 `zed.exe`、`wezterm-gui.exe`）才会触发注入；注入失败静默返回 `None`（可能被杀软拦截）。
- **常驻与回收模型**：`payload_ime.dll` 注入一次即常驻目标进程，每 `50ms` 按指示器写入的 HWND 直连采样 `ImmGetContext`；指示器每拍用 `WaitForSingleObject` 验活（按 PID 缓存多目标），目标退出时内核句柄置有信号，payload 借同一哨兵句柄 `FreeLibraryAndExitThread` 自卸载。
- **共享内存协议**：命名段 `Local\ime_indicator_comp_{pid}`，双侧通过 `#[path]` 共用 `payload_ime/src/shm.rs`（奇偶 seqlock 原子协议）；**修改内存布局必须双侧同步重编**。
- **坐标语义**：优先显式定位的 composition（Zed / WezTerm `System` preedit，y 为行中心）；否则回退显式定位的 candidate（WezTerm 默认 Builtin 写入的 `CFS_EXCLUDE`，y 为单元格顶边）。

### 3. 输入语言、CapsLock 与自动切换（`ime_detector.rs` / `ime_switcher.rs`）

- **语言探测两层解耦**：先由 `GetKeyboardLayout` + `GetLocaleInfoW(LOCALE_SISO639LANGNAME)` 取 ISO 639-1 语言码（`ImeTracker` 缓存布局并做连续超时防抖）；对中日韩（`zh`/`ja`/`ko`）等 IME 布局再经 `ImmGetDefaultIMEWnd` + `WM_IME_CONTROL`（`IMC_GETOPENSTATUS` / `IMC_GETCONVERSIONMODE`）以 `IME_CMODE_NATIVE` 区分原生输入态与英文态（英文态统一归为 `en`）。
- **切换实测约束**：
  - 切原生语言（`enter = "native"`）必须将 `open = 1` 与 `conv = NATIVE` **同时压入**（新版微软拼音会忽略单发）。
  - 切英文仅压 `open = 0`（微信英文态下 `conv` 为 CUAS 假镜像）。
  - 纯英文键盘布局按 `GetKeyboardLayout` 主语言 `0x009` 判定跳过（`ImmIsIME` 实测不可靠）。

### 4. 配置与多屏 DPI

- **配置（`config.rs`）**：`config.toml` 位于 exe 同目录（开发时在 `target/debug/config.toml`，`rust_indicator/config.toml` 已被 gitignore）。`[colors]` 为动态字典段，只要用户配置存在非空 `[colors]` 段即原文透传，不强制补回用户注释/删除的键；其余段缺失键补默认并回写，模板外旧键丢弃，无效值由 `parse_and_repair` 回退默认并回写。
- **DPI（`dpi.rs`）**：启动即升 `PER_MONITOR_AWARE_V2`。`rect_to_physical` 区分 PM-Aware 窗口（`ClientToScreen` 直转）与 System/Unaware 窗口（按所在屏 DPI 缩放客户区偏移）。

## 发布与参考文档

- **发版**：无 CI。同步更新 `rust_indicator/Cargo.toml` 的 `version` 并提交「版本 vX.Y.Z」，随后编译 release exe 手动上传至 GitHub Releases（托盘「关于」版本号取自 Cargo 版本）。
- **设计文档**：
  - `docs/superpowers/specs/2026-09-18-caret-editable-check-design.md`（只读文档门控设计）
  - `docs/superpowers/specs/2026-11-29-ime-comp-in-methods-design.md`（`ime_comp` 纳入 `methods` 调序设计）
  - `docs/HOOK注入取位方案.md`（微信 4.x 空输入框远线程 HOOK 调研）
  - `docs/调研-language-indicator多语言与低延迟机制.md`（多语言与探测机制调研）
- **源码注释原则**：各模块头部与关键分支含大量「实测结论」注释（如 CUAS 假镜像、GDI 对象泄漏、假 caret 坐标特征等），**修改任何 Win32 逻辑前务必先读对应模块注释，不要推翻已验证的实测结论**。
