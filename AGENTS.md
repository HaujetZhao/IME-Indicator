# AGENTS.md

Windows 输入法中英状态指示工具：在光标/鼠标旁显示彩色小点（中文橙、英文蓝），支持按程序名单自动切换中英。仓库含两个实现：`rust_indicator/`（主力，推荐）与 `python_indicator/`（旧版参考，只读参考价值，新功能只进 Rust 版）。

## 常用命令

```powershell
# 开发调试（在 rust_indicator/ 目录下）。程序无控制台输出（windows 子系统），
# 日志写 exe 同目录 ime_indicator.log，排查时把 config.toml 的 [log] level 开到 "debug"
cargo run

# 发布编译（单 exe 约 300KB，release profile 开了 lto）
cargo build --release

# 测试（仅覆盖 config.rs 的纯逻辑：TOML 解析/模板合并/glob 匹配）
cargo test
```

Win32 相关代码（光标检测、IME 读写、overlay）**没有自动化测试**，验证靠手工 + `tools/` 探针：

- `tools/caret_probe_gui.py`：四路光标实时 GUI 探针，与 `caret_detector.rs` 四种方法一一对应，改检测逻辑必用。用法 `uv run --with uiautomation python -u tools/caret_probe_gui.py`
- `tools/ime_switch_test.py`：tkinter 两按钮，复刻 `ime_switcher.rs` 的 press 逻辑，测第三方输入法（如豆包）用
- 各探针的实测结论已沉淀进 src 行内注释和 git commit message，改动前先看对应注释

UI/动态画面的体验验收由用户本人来做，代理不做。

## 架构

### 线程模型（main.rs）

- **主线程**：托盘消息循环（`tray.rs`，Shell_NotifyIconW）
- **检测线程**（`run_detector_loop`，每 100ms）：读 IME 状态 → 自动切换判定 → 四路光标探测 → 更新光标球；其中每 50ms 复用新鲜光标坐标刷一次 overlay
- **跟随线程**（`run_mouse_follower`，每 10ms）：`GetCursorPos` 显隐鼠标球
- 线程间只通过 `SharedState` 三个 AtomicBool 通信，两个 overlay 各归各线程所有——**不能合并成一个线程**：跨进程 COM（UIA 探测）会阻塞几百毫秒，合线程会冻住鼠标跟随

### 光标检测管线（caret_detector.rs）

按 `config.toml` `[caret] methods` 顺序（默认即优先级，不列入 = 不启用）：

1. `gui_info`：`GetGUIThreadInfo.hwndCaret`——过滤 (0,0) 1x1 占位 caret（Tk/微信），覆盖记事本等原生控件
2. `msaa_caret`：`AccessibleObjectFromWindow(OBJID_CARET)` + INVISIBLE 位判定（Chromium 焦点离开后仍报旧位置），覆盖 VS Code/Edge
3. `uia_selection`：UIA TextPattern `GetSelection` 包围盒取右缘；无选区时退化区间扩一个字符格（NVDA 同款），用 `CompareEndpoints` 判插入点在格左缘还是右缘。覆盖 Listary 自绘控件、Windows Terminal（WT 无 TextPattern2）
4. `ime_comp`：注入读目标进程内 IME 组合窗（见下节），覆盖 Zed 等自绘应用
5. `uia_empty_edit`：可编辑 Edit/Document 其余全空时报控件左上角，覆盖微信空输入框

**只读文档门控**（`focus_is_readonly_document`）：只闸住 `uia_selection`/`uia_empty_edit` 两路（UIA 推断类），浏览器只读网页会误报；`gui_info`/`msaa_caret` 报的是真实系统插入符，不受闸（否则 conhost 被误杀）。设计演进见 `docs/superpowers/specs/2026-09-18-caret-editable-check-design.md`。

### 注入检测路（ime_comp.rs + payload_ime/）

**触发边界**：`methods` 里列入 `ime_comp` 才启用；轮到该路尝试且前台进程命中 `[ime_comp] match` 名单（默认 `zed.exe`）才注入——GPUI/Zed 自绘应用常规检测全灭，唯一可靠位置在目标进程内的 IME 组合窗（CFS_POINT，焦点窗口客户区坐标，y 含半行高）。名单是注入安全边界，与 methods 顺序两层独立。注入失败静默返回 None，杀软可能拦截。

**常驻模型**：payload_ime.dll（cdylib，经 build.rs 嵌套构建并 `include_bytes!` 内嵌）注入一次即常驻目标进程，每 50ms 按指示器写入的 hwnd 采样 `ImmGetContext` 直连读（跨线程直连可行性已验证：与挂 `WH_CALLWNDPROC` 钩子读到的坐标完全一致，实测结论沉淀在 `ime_comp.rs` 与 `payload_ime/src/lib.rs` 头注释；`WM_IME_CONTROL` 通道不携带位置，不可用）；指示器侧每拍 `WaitForSingleObject` 验活（缓存按目标 pid 存多条，多目标互不重注），目标死亡内核自动回收、句柄置有信号触发重注入，payload 靠同一句柄当退出哨兵，`FreeLibraryAndExitThread` 自卸载。共享段按目标进程命名 `Local\ime_indicator_comp_{pid}`，双侧经 `#[path]` 引同一布局文件（`payload_ime/src/shm.rs`，奇偶 seqlock 原子协议），改布局两侧同步重编。

### 日志（tracing）

`[log] level`（默认 error）控制写 exe 同目录 `ime_indicator.log` 的级别（off/error/warn/info/debug/trace，单文件追加，启动时超 1MB 删掉重写）。日志来源靠消息前缀定位（`[ime_comp]`、`[caret]`），初始化时 `with_target(false)`；`WorkerGuard` 活满整个进程，退出路径需显式 drop 后再 exit 才 flush 干净。轮询型日志（`ime_comp` 的 dlog、main 的 `last_log`）按「内容变化才打」收口，debug 级别不刷盘。

### IME 读写

- 读（`ime_detector.rs`）：`ImmGetDefaultIMEWnd` + `WM_IME_CONTROL` 问 `IMC_GETOPENSTATUS`/`IMC_GETCONVERSIONMODE`，NATIVE 位 = 中文
- 写（`ime_switcher.rs`）：切中文必须 open=1 和 conv=NATIVE **一起压**（新版微软拼音忽略单发）；切英文只压 open=0（微信英文态 conv 是 CUAS 假镜像）。ENG 纯英文键盘布局用 `GetKeyboardLayout` 主语言判定（`ImmIsIME` 实测不可用）

### 多屏 DPI（dpi.rs）

进程启动即升 `PER_MONITOR_AWARE_V2`。核心是 `rect_to_physical`：PM-Aware 窗口 `ClientToScreen` 直转；System/Unaware 窗口坐标被系统虚拟化，须按所在屏 DPI 自行缩放（物理 = 客户区原点 + 偏移 × 屏DPI/窗口基准DPI）。`font_height` 两条度量路径基准不同，统一换算物理像素。

## 配置

`config.toml` 在 **exe 同目录**（开发时即 `target/debug/config.toml`），不存在则生成带注释模板。加载逻辑在 `config.rs`：零依赖自写 TOML 解析 + 模板合并（缺失键补默认回写，模板外旧键丢弃）。注意 `rust_indicator/config.toml` 已被 gitignore。

## 发布（手动流程）

无 CI。发版同步改 `Cargo.toml` `version` + git commit「版本 vX.Y.Z」，GitHub Releases 手动传 exe（README 指向 latest 直链）。托盘「关于」对话框版本号动态取自 Cargo 版本。

## 文档与坑

- `docs/HOOK注入取位方案.md`：微信 4.x 空输入框四条检测链全失效的调研，HOOK 注入路线（InputTip/GetCaretPosEx 的 shellcode 远线程注入）已验证可行、暂缓产品化
- 本项目注释密度高，多为「实测结论」体（微信 CUAS 假镜像、GDI 对象泄漏教训、DPI 换算等）——**改代码前先读对应模块的注释**，别推翻实测结论
