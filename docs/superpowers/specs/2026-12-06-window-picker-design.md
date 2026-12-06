# 探测页「拖动取程序名」小工具设计（2026-12-06）

## 背景与目标

光标探测页按程序名配置探测流水线，用户往往不知道目标程序的 exe 名。目标：在右栏流水线顶部提供一颗可拖出的靶心，拖到任意窗口上，实时高亮该窗口并显示其 exe 名，松手后结果留在页面、可一键复制。只显示与复制，不写入任何名单。

## 参考实现

- **Procmon**：工具栏靶心 `TBN_BEGINDRAG` → `SetCapture` 主窗口 + 自定义靶心光标 → `WM_MOUSEMOVE` 里 `WindowFromPoint` → `GetWindowDC` + `R2_NOT` 直接在目标窗口上画反色框 → 松手取 PID 加 Include 过滤。拖动中不显示文字、不开叠加窗。
- **Window Detective**：`SetCapture` + 自定义 PNG 靶心光标；`WS_EX_LAYERED | WS_EX_TRANSPARENT` 叠加窗 `SetWindowRgn` 挖洞只留边框；实时 InfoPane 贴目标窗口边缘显示信息。

本设计取两者之长：Procmon 的拖出 + 捕获交互，Window Detective 的叠加窗 + 贴边信息；描边改用 cpui 叠加窗，不在目标窗口 DC 上绘制。

## 交互

1. 位置：右栏流水线顶部一行，左侧靶心按钮；有结果时右侧显示 exe 名与复制按钮。
2. 按下靶心进入拾取态，光标切准星，叠加窗打开。
3. 拖动中每 16ms 刷新：取鼠标下窗口 → 过滤自身进程 → 解析 PID/exe 与视觉矩形 → 叠加窗跟随并绘制描边与 exe 名。
4. 松手：退出拾取态，叠加窗关闭；有效目标写入结果区；无效则保持原结果并 toast 提示。
5. Esc 取消，不写结果。
6. 「复制」把结果写入剪贴板并 toast。

## 架构

新增 `rust_indicator/src/gui/picker.rs`：

- `Picker { active: bool, target: Option<Target>, result: Option<String> }`
- `Target { hwnd: HWND, rect: RECT, exe: Option<String> }`
- `sample()`：`GetCursorPos` → `WindowFromPoint` → 本进程 PID 跳过 → `GetAncestor(GA_ROOT)` → `DWMWA_CLOAKED` 跳过 → `GetWindowThreadProcessId` → `process_exe`。
- 仅在 `hwnd` 变化时重查 exe，避免每拍 `OpenProcess`。
- 松手判定读 `GetAsyncKeyState(VK_LBUTTON)` 物理键状态，不依赖 cpui 的输入帧。

`SettingsApp` 持有 `Picker`（主窗口与叠加窗共享同一实例）。`SettingsApp::ui` 首部按 `ui.window()` 分流：

- **主窗口**：现有渲染；拾取开始时 `open_window(Window::named("window_picker"), ...)`；拾取期间每帧 `sample()`、`set_cursor(CursorIcon::Crosshair)`、`request_repaint_after(16ms)`。
- **叠加窗**（`Window::named("window_picker")`）：读取 `Picker` 定位自身、绘制描边与信息条、`request_repaint_after(16ms)`；`!active` 时 `close_window()`。

拾取期间的 Esc 必须优先取消拾取，不能落到 `finish_frame` 现有的「Esc 隐藏设置窗」分支——两处判断顺序在实现时固定为先 picker 后窗口。

`pages/detection.rs` 在 `render_method_pipeline` 顶部调用 `picker::render_entry(ui, picker, strings)`。`locale.rs` 增加靶心提示、复制、未识别、提权无法读取、进程已退出文案。

## 叠加窗

- `Options::new(...).decorations(false).transparent(true).click_through(true).always_on_top(true).skip_taskbar(true).focused(false)`
- 尺寸 = 视觉矩形 + 描边余量；位置 = 左上 − 余量。
- 视觉矩形用 `DWMWA_EXTENDED_FRAME_BOUNDS`，失败退回 `GetWindowRect`。
- 物理→逻辑按目标所在显示器 DPI 换算，复用 `dpi.rs`。
- 绘制 2px 描边；信息条贴目标左上内侧，越界按显示器工作区翻到外侧并夹取。
- 点击穿透让 `WindowFromPoint` 跳过叠加窗；仍保留自身 PID 过滤兜底。

## 坐标与 DPI

`GetCursorPos` / `WindowFromPoint` / `GetWindowRect` 均为物理像素；cpui 的 `set_window_position` / `set_window_size` 为逻辑像素。换算按目标窗口所在屏的缩放，混合 DPI 下不做逐屏分段。

## 边界

- 自身进程：PID 等于当前进程 → 视为无目标。
- DWM cloaked（UWP 幽灵窗）：`DWMWA_CLOAKED != 0` 跳过。
- 挂起幽灵窗：`HungWindowFromGhostWindow` 映射后再取 PID（取 PID 失败时尝试）。
- 提权目标：`process_exe` 返回 `None` → 显示 `PID {pid}` 与「无法读取程序名（可能以管理员运行）」。
- 落空：保持上一次结果，toast「未识别到程序」。
- Esc：取消拾取，不写结果。

## 不做

- 不写入自动切换或 `ime_comp` 名单（用户确认只要显示 + 复制）。
- 不显示类名、句柄、尺寸等额外字段。
- 不做自定义 PNG 靶心光标，使用系统准星。
- 不做 Procmon 式直接绘制目标窗口 DC。
- 不新开取样线程；取样在 UI 帧内完成。

## 验收

- `cargo test`、`cargo build`（`build.rs` 会嵌套构建 `payload_ime`）。
- 用户实测：拖出后准星是否保持；松手是否误点目标程序；描边是否贴合窗口（含多屏不同缩放）；信息条是否越界；自身窗口、桌面、提权程序的表现；复制是否写入剪贴板；Esc 是否取消。若准星或捕获在实测中不可靠，退回「同线程 Win32 helper 窗口持有 capture」的方案。

## 改动面

- 新增 `rust_indicator/src/gui/picker.rs`
- `gui/mod.rs`：`SettingsApp` 增加 `picker` 字段、`ui()` 窗口分流、叠加窗分支
- `gui/pages/detection.rs`：流水线顶部入口
- `gui/locale.rs`：文案
- `dpi.rs`：物理→逻辑换算（如缺）
- `Cargo.toml`：`WindowFromPoint` 所需 feature 已开，无需新增
