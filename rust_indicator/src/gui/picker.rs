//! 拖动靶心取目标窗口程序名：拾取状态、Win32 取样与叠加窗渲染。
//!
//! 取样链路：`GetCursorPos` → `WindowFromPoint` → `GetAncestor(GA_ROOT)` →
//! `GetWindowThreadProcessId` → `process_exe`。自身进程与 DWM cloaked 幽灵窗一律跳过。
//! 绘制全部走 cpui 叠加窗，不在目标窗口 DC 上落笔。

use std::mem::size_of;
use std::time::Duration;

use cpui::{Font, Options, Rect, Sizing, Ui, Window};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, GetWindowRect, GetWindowThreadProcessId, IDC_CROSS,
    LoadCursorW, SetCursor, WindowFromPoint,
};

use crate::win_ctx::process_exe;

use super::locale::GuiStrings;

/// 描边与外扩余量（逻辑像素）：叠加窗比目标矩形每边多出这么多
const MARGIN: f32 = 6.0;
/// 拾取期间的刷新间隔；松手由物理键状态判定，不依赖鼠标事件
const TICK: Duration = Duration::from_millis(16);

/// 拾取中：让主窗口子类化在 `WM_SETCURSOR` 里压住准星（winit 默认会改回箭头）
fn set_picking(active: bool) {
    super::win_frame::set_cross_cursor_override(active);
}

/// 显式捕获到主窗口：拖出窗口后鼠标消息（含 WM_SETCURSOR）仍回到这里，准星才留得住
fn capture_main_window() {
    let hwnd = super::win_frame::find_current_thread_window();
    if hwnd != 0 {
        unsafe { let _ = SetCapture(HWND(hwnd as *mut _)); }
    }
}

fn release_capture() {
    unsafe { let _ = ReleaseCapture(); }
}

/// 叠加窗的窗口 key
pub fn overlay_window() -> Window {
    Window::named("window_picker")
}

fn overlay_options() -> Options {
    Options::new("IME Indicator Picker")
        .size(16, 16)
        // 先在屏幕外打开，等首帧拿到目标再移过去，避免左上角闪一下
        .position(-10000, -10000)
        .decorations(false)
        .transparent(true)
        .click_through(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
}

#[derive(Clone)]
struct Target {
    hwnd: HWND,
    rect: RECT,
    dpi: u32,
    pid: u32,
    exe: Option<String>,
}

/// 落空原因，渲染入口时按语言取文案
#[derive(Clone, Copy)]
pub enum Hint {
    NoTarget,
    Unreadable(u32),
}

#[derive(Default)]
pub struct Picker {
    pub active: bool,
    target: Option<Target>,
    pub result: Option<String>,
    pub hint: Option<Hint>,
}

impl Picker {
    /// 按下靶心：进入拾取态并打开叠加窗
    pub fn start(&mut self, ui: &mut Ui<'_>) {
        self.active = true;
        self.target = None;
        self.hint = None;
        set_picking(true);
        capture_main_window();
        if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_CROSS) } {
            unsafe {
                SetCursor(cursor);
            }
        }
        ui.open_window(overlay_window(), overlay_options());
    }

    /// 每帧取样；物理左键抬起即结算
    pub fn tick(&mut self) {
        self.sample();
        if !left_button_down() {
            self.finish();
        }
    }

    /// Esc 取消：保留上一次结果
    pub fn cancel(&mut self) {
        self.active = false;
        self.target = None;
        set_picking(false);
        release_capture();
    }

    fn finish(&mut self) {
        self.active = false;
        set_picking(false);
        release_capture();
        match self.target.take() {
            Some(target) => match target.exe {
                Some(exe) => {
                    self.result = Some(exe);
                    self.hint = None;
                }
                None => {
                    self.result = None;
                    self.hint = Some(Hint::Unreadable(target.pid));
                }
            },
            None => {
                self.result = None;
                self.hint = Some(Hint::NoTarget);
            }
        }
    }

    fn sample(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            self.target = None;
            return;
        }

        let mut hwnd = unsafe { WindowFromPoint(pt) };
        if hwnd.0.is_null() {
            self.target = None;
            return;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if !root.0.is_null() {
            hwnd = root;
        }
        if is_cloaked(hwnd) {
            self.target = None;
            return;
        }

        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() {
            self.target = None;
            return;
        }

        // 目标未变时沿用缓存，避免每拍 OpenProcess
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.hwnd.0 == hwnd.0)
        {
            return;
        }

        self.target = Some(Target {
            hwnd,
            rect: visual_rect(hwnd),
            dpi: crate::dpi::window_monitor_dpi(hwnd),
            pid,
            exe: process_exe(pid),
        });
    }
}

fn left_button_down() -> bool {
    (unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000) != 0
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// 视觉边界：Win10 的 `GetWindowRect` 含不可见的缩放边框，DWM 扩展边框更贴视觉
fn visual_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    }
    rect
}

/// 物理像素 → cpui 逻辑像素（按目标窗口所在屏的 DPI）
fn to_logical(v: i32, dpi: u32) -> f32 {
    v as f32 * 96.0 / dpi.max(96) as f32
}

fn label(picker: &Picker, strings: &GuiStrings) -> String {
    match &picker.target {
        Some(target) => match &target.exe {
            Some(exe) => exe.clone(),
            None => format!("PID {} · {}", target.pid, strings.picker_admin_target),
        },
        None => strings.picker_no_target.to_string(),
    }
}

/// 叠加窗内容：目标描边 + 贴左上内侧的 exe 名
pub fn render_overlay(ui: &mut Ui<'_>, picker: &Picker, strings: &GuiStrings) {
    if !picker.active {
        ui.close_window();
        return;
    }

    // 叠加窗每帧也会渲染；若不设准星，cpui 会把它的默认光标设回来，覆盖主窗口的准星
    ui.set_cursor(cpui::CursorIcon::Crosshair);

    let Some(target) = &picker.target else {
        // 暂无目标：收起窗口，避免上一次的描边留在屏幕上
        ui.set_window_size(1.0, 1.0);
        ui.request_repaint_after(TICK);
        return;
    };

    let (x, y) = (
        to_logical(target.rect.left, target.dpi),
        to_logical(target.rect.top, target.dpi),
    );
    let w = to_logical(target.rect.right - target.rect.left, target.dpi);
    let h = to_logical(target.rect.bottom - target.rect.top, target.dpi);

    ui.set_window_position(x - MARGIN, y - MARGIN);
    ui.set_window_size(w + MARGIN * 2.0, h + MARGIN * 2.0);

    let text = label(picker, strings);
    ui.canvas(Sizing::FILL, Sizing::FILL).paint(|p| {
        let (cw, ch) = p.size();
        let (accent, background, foreground, font_size) = {
            let theme = p.theme();
            (
                theme.accent,
                theme.background,
                theme.foreground,
                theme.font_size_sm,
            )
        };
        let color = accent;
        let (l, t) = (MARGIN, MARGIN);
        let (r, b) = (cw - MARGIN, ch - MARGIN);

        p.line((l, t), (r, t), 2.0, color);
        p.line((r, t), (r, b), 2.0, color);
        p.line((r, b), (l, b), 2.0, color);
        p.line((l, b), (l, t), 2.0, color);

        let font = Font::ui(font_size);
        let box_w = (p.measure(font, &text) + 16.0).min(cw - MARGIN * 2.0 - 12.0);
        p.rounded(
            Rect::new(MARGIN + 6.0, MARGIN + 6.0, box_w, 22.0),
            6.0,
            background.alpha(0.92),
        );
        p.text(font, (MARGIN + 14.0, MARGIN + 11.0), &text, foreground);
    });

    ui.request_repaint_after(TICK);
}

/// 流水线顶部的入口行：靶心 + 最近结果/提示 + 复制
pub fn render_entry(ui: &mut Ui<'_>, picker: &mut Picker, strings: &GuiStrings) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        let resp = ui
            .button(strings.picker_hint)
            .icon(cpui::IconName::Locate)
            .outline()
            .small()
            .response();
        if resp.hovered() {
            ui.set_cursor(cpui::CursorIcon::Pointer);
        }
        if resp.pressed() && !picker.active {
            picker.start(ui);
        }

        if let Some(exe) = &picker.result {
            ui.spacer();
            ui.text(exe).mono().text_sm();
            if super::components::clickable_button(ui, |ui| {
                ui.button(strings.picker_copy)
                    .icon(cpui::IconName::Copy)
                    .ghost()
                    .small()
            }) {
                ui.copy_text(exe);
                ui.toast(strings.toast_copied).success();
            }
        } else if let Some(hint) = picker.hint {
            ui.spacer();
            match hint {
                Hint::NoTarget => {
                    ui.text(strings.picker_no_target).text_sm().muted();
                }
                Hint::Unreadable(pid) => {
                    ui.text(format_args!("PID {pid} · {}", strings.picker_admin_target))
                        .text_sm()
                        .muted();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_pixels_at_100_percent() {
        assert_eq!(to_logical(100, 96), 100.0);
    }

    #[test]
    fn logical_pixels_at_150_percent() {
        assert_eq!(to_logical(150, 144), 100.0);
    }
}
