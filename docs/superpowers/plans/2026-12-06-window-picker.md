# 探测页拖动取程序名 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在光标探测页右栏流水线顶部提供一颗可拖出的靶心，拖到任意窗口上实时高亮并显示 exe 名，松手后结果可一键复制。

**Architecture:** 新增 `gui/picker.rs` 承载拾取状态与 Win32 取样；`SettingsApp` 持有 `Picker` 并在 `ui()` 中按窗口分流：主窗口负责取样与入口，独立叠加窗负责描边和信息条。Win32 只做取点与取进程名，绘制全部走 cpui。

**Tech Stack:** Rust、cpui（立即模式 GUI）、windows 0.58。

**测试说明：** 本项目 Win32 逻辑无自动化测试（见 AGENTS.md「验收边界」）；纯逻辑换算与状态机加单元测试，视觉效果由用户实测验收。

---

### Task 1: picker 状态与取样

**Files:**
- Create: `rust_indicator/src/gui/picker.rs`
- Modify: `rust_indicator/src/gui/mod.rs`（`mod picker;`）
- Test: `rust_indicator/src/gui/picker.rs`（`#[cfg(test)]`）

- [ ] **Step 1: 定义状态与纯逻辑**

```rust
pub struct Target {
    pub hwnd: isize,
    pub rect: (i32, i32, i32, i32), // 物理像素 左/上/右/下
    pub pid: u32,
    pub exe: Option<String>,
}

#[derive(Default)]
pub struct Picker {
    pub active: bool,
    pub target: Option<Target>,
    pub result: Option<String>,
}
```

纯逻辑：`physical_to_logical(v: i32, dpi: u32) -> f32 { v as f32 * 96.0 / dpi as f32 }`，加单测（96→原值、144→2/3）。

- [ ] **Step 2: Win32 取样**

```rust
pub fn sample(&mut self) {
    let mut pt = POINT::default();
    unsafe { let _ = GetCursorPos(&mut pt); }
    let mut hwnd = unsafe { WindowFromPoint(pt) };
    if hwnd.0.is_null() { self.target = None; return; }
    hwnd = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let cloaked = /* DwmGetWindowAttribute(DWMWA_CLOAKED) */;
    if cloaked != 0 { self.target = None; return; }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    if pid == std::process::id() { self.target = None; return; }
    // hwnd 未变时沿用缓存，避免每拍 OpenProcess
    if self.target.as_ref().is_some_and(|t| t.hwnd == hwnd.0 as isize) { return; }
    let rect = extended_frame_rect(hwnd);
    let exe = crate::win_ctx::process_exe(pid);
    self.target = Some(Target { hwnd: hwnd.0 as isize, rect, pid, exe });
}
```

- [ ] **Step 3: 物理→逻辑换算辅助**

`pub fn logical_rect(target: &Target) -> (f32, f32, f32, f32)`：用 `dpi::window_monitor_dpi(HWND(target.hwnd))` 换算。

- [ ] **Step 4: 编译**

Run: `cd rust_indicator && cargo check`
Expected: 通过。

- [ ] **Step 5: 提交**

```bash
git add rust_indicator/src/gui/picker.rs rust_indicator/src/gui/mod.rs
git commit -m "feat(gui): 新增窗口拾取状态与 Win32 取样"
```

---

### Task 2: 叠加窗渲染

**Files:**
- Modify: `rust_indicator/src/gui/picker.rs`

- [ ] **Step 1: overlay options 与窗口 key**

```rust
pub fn overlay_window() -> cpui::Window { cpui::Window::named("window_picker") }

pub fn overlay_options() -> cpui::Options {
    cpui::Options::new("IME Indicator Picker")
        .size(16, 16)
        .decorations(false).transparent(true).click_through(true)
        .always_on_top(true).skip_taskbar(true).focused(false)
}
```

- [ ] **Step 2: render_overlay**

```rust
pub fn render_overlay(ui: &mut Ui<'_>, picker: &Picker) {
    if !picker.active { ui.close_window(); return; }
    let Some(target) = &picker.target else { ui.close_window(); return; };
    let (x, y, w, h) = logical_rect(target);
    ui.set_window_position(x - MARGIN, y - MARGIN);
    ui.set_window_size(w + MARGIN * 2.0, h + MARGIN * 2.0);
    ui.canvas(Sizing::FILL, Sizing::FILL).paint(|p| {
        let (cw, ch) = p.size();
        let t = p.theme();
        // 2px 描边
        let border = Rect::new(MARGIN, MARGIN, cw - MARGIN * 2.0, ch - MARGIN * 2.0);
        p.stroke_rect(border, 2.0, t.accent); // 若无 stroke_rect，用四条 line 拼
        // 信息条
        p.rounded(Rect::new(MARGIN + 6.0, MARGIN + 6.0, 160.0, 22.0), 6.0, t.background.alpha(0.92));
        p.text(Font::ui(t.font_size_sm), (MARGIN + 14.0, MARGIN + 11.0), label, t.foreground);
    });
    ui.request_repaint_after(Duration::from_millis(16));
}
```

`label` 为 exe 名、`PID {pid} · 无法读取程序名` 或「未识别到程序」。

- [ ] **Step 3: 编译**

Run: `cd rust_indicator && cargo check`
Expected: 通过。

---

### Task 3: 页面入口

**Files:**
- Modify: `rust_indicator/src/gui/pages/detection.rs`
- Modify: `rust_indicator/src/gui/pages/detection.rs` 的 `render` 签名（传入 `&mut Picker`）

- [ ] **Step 1: 在流水线顶部增加入口行**

靶心按钮文案来自 locale；`response.pressed()` 时 `picker.start()` 并 `ui.open_window(overlay_window(), overlay_options())`。有结果时显示 `result` 和复制按钮（`ui.copy_text` + toast）。

- [ ] **Step 2: 拾取期间主窗口刷新**

在 `SettingsApp::ui` 主窗口分支渲染页面之后：

```rust
if self.picker.active {
    if self.picker.tick() { /* 松手结束 */ }
    ui.set_cursor(CursorIcon::Crosshair);
    ui.request_repaint_after(Duration::from_millis(16));
}
```

`tick()`：`sample()` 后读 `GetAsyncKeyState(VK_LBUTTON)`，松开则 `active=false`，把 `target.exe` 写进 `result`。

- [ ] **Step 3: 编译**

Run: `cd rust_indicator && cargo check`
Expected: 通过。

---

### Task 4: 窗口分流与 Esc 优先级

**Files:**
- Modify: `rust_indicator/src/gui/mod.rs`

- [ ] **Step 1: `App::ui` 首部分流**

```rust
if ui.window() == picker::overlay_window() {
    picker::render_overlay(ui, &self.picker);
    return;
}
```

- [ ] **Step 2: Esc 优先级**

`finish_frame` 的 Esc 分支前：若 `self.picker.active`，仅 `self.picker.cancel()`，不隐藏设置窗。

- [ ] **Step 3: 编译**

Run: `cd rust_indicator && cargo check`
Expected: 通过。

---

### Task 5: 文案

**Files:**
- Modify: `rust_indicator/src/gui/locale.rs`

- [ ] **Step 1: 四语言新增字段**

`picker_hint`（拖动靶心到目标窗口）、`picker_copy`（复制）、`picker_no_target`（未识别到程序）、`picker_admin_target`（无法读取程序名（可能以管理员运行））、`picker_exit`（进程已退出）、`toast_copied`（已复制）。

- [ ] **Step 2: 编译**

Run: `cd rust_indicator && cargo check`
Expected: 通过。

---

### Task 6: 测试与构建

- [ ] **Step 1: 单测**

Run: `cd rust_indicator && cargo test`
Expected: 全部通过。

- [ ] **Step 2: 发布前构建（含嵌套 payload_ime）**

Run: `cd rust_indicator && cargo build`
Expected: 通过。

- [ ] **Step 3: 提交**

```bash
git add -A
git commit -m "feat(gui): 探测页拖动取程序名工具"
```
