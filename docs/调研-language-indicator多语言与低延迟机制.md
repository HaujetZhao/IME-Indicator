# `crencirs/language-indicator` 多语言与低延迟机制调研

本文整理自对参考仓库 `E:\repos-ref\language-indicator` 的源码调研，重点梳理其在**多语言 / 键盘布局感知**与**低延迟事件驱动**两方面的设计思路，以及落地到本项目 `rust_indicator` 时的兼容约束。

---

## 一、键盘布局（HKL）与多语言 / IME 状态感知

### 1. 参考项目的实现链路

参考项目将「语言探测」与「IME 转换模式探测」解耦为两层：

1. **键盘布局与语言探测（`src/core/input_language_probe.cpp`）**
   - 对当前前台窗口 `fg` 调用 `GetWindowThreadProcessId(fg, nullptr)` 取线程 `tid`，再调用 `GetKeyboardLayout(tid)` 获取目标线程的 `HKL`（不能传 `0`，否则只返回自身线程布局）。
   - 通过 `LOWORD(layout)` 提取 `LANGID`，`PRIMARYLANGID(langid)` 提取主语言（如 `LANG_CHINESE`、`LANG_KOREAN`、`LANG_JAPANESE`）。
   - 调用 `GetLocaleInfoW(MAKELCID(langid, SORT_DEFAULT), LOCALE_SISO639LANGNAME, ...)` 获取 ISO 639-1 语言码并转为大写标签（如 `ZH`、`EN`、`JA`、`KO`）。

2. **焦点控件优先的 IME 转换模式查询（`src/core/ime_mode_probe.cpp`）**
   - 通过 `GetGUIThreadInfo(tid, &gti)` 取 `gti.hwndFocus`，优先对焦点子控件调用 `ImmGetDefaultIMEWnd(target)`，失败时再回退到顶层前台窗口 `fg`。
   - 发送 `SendMessageTimeoutW(ime, WM_IME_CONTROL, IMC_GETCONVERSIONMODE, 0, SMTO_ABORTIFHUNG | SMTO_NORMAL, 80, &mode)`，超时控制在 **80ms**。

3. **按主语言解析与瞬态脏值过滤（`src/core/indicator_label.cpp` / `ime_mode_tracker.cpp`）**
   - **主语言分流**：
     - 中文（`LANG_CHINESE`）：依据 `IME_CMODE_NATIVE` 区分中文 / 英文（`ZH-中` / `ZH-A`）。
     - 韩文（`LANG_KOREAN`）：依据 `IME_CMODE_NATIVE` 区分韩文 / 英文（`KO-가` / `KO-A`）。
     - 日文（`LANG_JAPANESE`）：结合 `IME_CMODE_NATIVE`、`IME_CMODE_KATAKANA`、`IME_CMODE_FULLSHAPE` 区分平假名 / 片假名 / 半角片假名 / 全角英数 / 半角英数。
     - 纯键盘布局或无 IME 窗口：仅展示语言本身（如 `EN`、`ZH`）。
   - **脏值白名单校验（`IsPlausibleConversionMode`）**：焦点切换瞬间部分 IME 窗口会返回全位脏值（实测如 `0x0FBB`），按主语言允许的位掩码做白名单校验，非法值直接丢弃。
   - **连续容错防抖（`ImeModeTracker`）**：前台窗口切换时清缓存；同窗口内若偶发超时或脏值，最多连续容忍 `kFailuresBeforeGiveUp = 5` 次并沿用上次合法值（`last_good_`），超过阈值后再回落失败态，避免指示器闪烁。

### 2. 迁移到本项目的注意事项

- **必须保留 `IMC_GETOPENSTATUS` 检查**：参考项目只查询了 `IMC_GETCONVERSIONMODE`，但本项目在微信英文态实测存在 CUAS 假镜像（`CONVERSIONMODE` 仍带 `NATIVE` 位，只有 `IMC_GETOPENSTATUS == 0` 才真实反映英文态），因此不可去掉 `IMC_GETOPENSTATUS`。
- **UI 形态待定**：本项目当前为纯彩色小圆点，若要区分多语言及子状态（如 `ZH-中` / `ZH-A` / `EN` / `JA-あ` / `KO-가`），需决定采用「多色映射」还是新增「文字胶囊」渲染模式。

---

## 二、低延迟事件驱动与异步架构

### 1. 参考项目的混合驱动模型

参考项目采用 **「窄范围 `SetWinEventHook` + 100ms 兜底定时器 + 异步 STA Worker」**，未使用 TSF 回调或全局键盘钩子：

1. **窄范围 `SetWinEventHook`（`src/core/win_event_watcher.cpp`）**
   - 使用 `WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS` 监听 4 类低开销事件：
     - `EVENT_SYSTEM_FOREGROUND`（前台窗口切换）
     - `EVENT_SYSTEM_MOVESIZESTART` ~ `EVENT_SYSTEM_MOVESIZEEND`（窗口移动 / 缩放）
     - `EVENT_OBJECT_FOCUS`（控件焦点切换）
     - `EVENT_OBJECT_TEXTSELECTIONCHANGED`（`0x8014`，WinUI / Chromium / Electron 文本光标移动触发）
   - **刻意不监听 `EVENT_OBJECT_LOCATIONCHANGE`**：鼠标移动会高频触发该事件，实测会使空载 CPU 升至约 1.3%；传统 Win32 光标移动改由 100ms 轮询中的 `GetGUIThreadInfo` 廉价覆盖。
   - 回调内不做业务逻辑，只向宿主窗口 `PostMessageW` 投递唤醒消息。

2. **节流、保底与无变化跳过（`src/core/state_engine.cpp`）**
   - **最小刷新间隔**：收到 WinEvent 唤醒时置位 `caret_dirty_ = true`，若距上次执行不足 `40ms` 则节流跳过，防止单次按键连发事件导致抖动或高负载。
   - **100ms 兜底定时器**：捕获不发出 WinEvent 的场景（如传统 Win32 光标移动、输入法快捷键切换）。
   - **跨进程 COM 异步 Worker（`src/core/caret_worker.cpp`）**：
     - `GetGUIThreadInfo` 等纯本地/零阻塞调用在主检测循环同步执行。
     - 耗时的跨进程 MSAA / UIA COM 调用交给独立 STA Worker 线程；主循环不等待 COM 返回，仅在 `caret_dirty_` 为真或距上次唤醒超过 `400ms` 时才唤醒 Worker，其余周期直接读缓存（超过 `250ms` 标为 `stale`）。
   - **无变化跳过渲染**：文本与光标矩形均未变化时不触发 `SetWindowPos` / 重绘。

### 2. 对本项目的改进启示

- **事件唤醒替代纯轮询**：当前 `rust_indicator/src/main.rs` 的检测线程完全依靠 `state_poll_interval_ms = 100ms` 与 `caret_track_interval_ms = 50ms` 轮询；引入上述 4 个 `SetWinEventHook` 事件并在 `run_detector_loop` 通过条件变量 / 事件句柄立即唤醒（保留 40ms 节流与 100ms 兜底），可将切窗/切焦点/WinUI 光标移动的感知延迟压低到一帧内。
- **COM 与状态检测解耦**：目前 `run_detector_loop` 内部串行执行 IME 查询（`SendMessageTimeoutW` 超时 500ms）和跨进程 UIA 探测，可考虑将 IME 超时缩至 `80ms`（配合脏值/超时防抖），并将 UIA/MSAA 探测进一步与状态检测解耦，避免单次 COM 卡顿拖慢状态刷新。
