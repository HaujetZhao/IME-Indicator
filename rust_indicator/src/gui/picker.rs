//! 拖动取目标窗口程序名：拾取状态、Win32 取样与叠加窗渲染。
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
    GA_ROOT, GetAncestor, GetCursorPos, GetWindowRect, GetWindowThreadProcessId, WindowFromPoint,
};

use crate::win_ctx::process_exe;

use super::locale::GuiStrings;
use super::Destination;

/// 描边与外扩余量（逻辑像素）：叠加窗比目标矩形每边多出这么多
const MARGIN: f32 = 6.0;
/// 拾取期间的刷新间隔；松手由物理键状态判定，不依赖鼠标事件
const TICK: Duration = Duration::from_millis(16);

/// 显式捕获主窗口：拖出窗口后鼠标消息（含 WM_SETCURSOR）仍回到主窗口子类化，准星才留得住
fn capture_main_window() {
    let hwnd = super::win_frame::main_window_hwnd();
    unsafe {
        let _ = SetCapture(HWND(hwnd as *mut _));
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

/// 一次拾取的结论；由 `tick` 直接返回给设置窗主帧
pub enum Outcome {
    Picked {
        exe: String,
        destination: Destination,
    },
    NoTarget,
    Unreadable(u32),
}

/// 进行中的拾取；`Some` 即拾取态
struct ActivePick {
    destination: Destination,
    target: Option<Target>,
}

#[derive(Default)]
pub struct Picker {
    active: Option<ActivePick>,
}

impl Picker {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// 按下加号：进入拾取态并打开叠加窗（拾取中重复调用为空操作）
    pub fn start(&mut self, ui: &mut Ui<'_>, destination: Destination) {
        if self.active.is_some() {
            return;
        }
        self.active = Some(ActivePick {
            destination,
            target: None,
        });
        super::win_frame::set_cross_cursor_override(true);
        capture_main_window();
        ui.open_window(overlay_window(), overlay_options());
    }

    /// 每帧取样；物理左键抬起即结算并返回结论
    pub fn tick(&mut self) -> Option<Outcome> {
        let mut pick = self.active.take()?;
        pick.sample();
        if left_button_down() {
            self.active = Some(pick);
            return None;
        }
        self.end();
        Some(match pick.target {
            Some(target) => match target.exe {
                Some(exe) => Outcome::Picked {
                    exe,
                    destination: pick.destination,
                },
                None => Outcome::Unreadable(target.pid),
            },
            None => Outcome::NoTarget,
        })
    }

    /// Esc 取消：不产生结论
    pub fn cancel(&mut self) {
        self.active = None;
        self.end();
    }

    /// 收起拾取态：撤准星、放捕获
    fn end(&mut self) {
        super::win_frame::set_cross_cursor_override(false);
        release_capture();
    }
}

impl ActivePick {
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
    v as f32 * 96.0 / dpi as f32
}

/// 取不到进程名时的说明：带 PID 便于排查是哪个进程
pub(super) fn unreadable_text(pid: u32, strings: &GuiStrings) -> String {
    format!("PID {pid} · {}", strings.picker_admin_target)
}

fn target_label(target: &Target, strings: &GuiStrings) -> String {
    match &target.exe {
        Some(exe) => exe.clone(),
        None => unreadable_text(target.pid, strings),
    }
}

/// 叠加窗内容：目标描边 + 贴左上内侧的 exe 名
pub fn render_overlay(ui: &mut Ui<'_>, picker: &Picker, strings: &GuiStrings) {
    let Some(pick) = &picker.active else {
        ui.close_window();
        return;
    };

    // 叠加窗每帧也会渲染；若不设准星，cpui 会把它的默认光标设回来，覆盖主窗口的准星
    ui.set_cursor(cpui::CursorIcon::Crosshair);

    let Some(target) = &pick.target else {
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

    // 信息条跟着鼠标走：叠加窗原点在目标矩形外扩 MARGIN 处
    let mut pt = POINT {
        x: target.rect.left,
        y: target.rect.top,
    };
    let _ = unsafe { GetCursorPos(&mut pt) };
    let cursor = (
        to_logical(pt.x - target.rect.left, target.dpi) + MARGIN,
        to_logical(pt.y - target.rect.top, target.dpi) + MARGIN,
    );

    let text = target_label(target, strings);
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
        let bar_h = 22.0;
        let box_w = (p.measure(font, &text) + 16.0).min(cw - MARGIN * 2.0 - 12.0);
        // 贴在光标右下；贴近窗口边缘时收进可视区
        let bx = (cursor.0 + 8.0)
            .min((cw - MARGIN - box_w).max(MARGIN))
            .max(MARGIN);
        let by = (cursor.1 + 8.0)
            .min((ch - MARGIN - bar_h).max(MARGIN))
            .max(MARGIN);
        p.rounded(Rect::new(bx, by, box_w, bar_h), 6.0, background.alpha(0.92));
        p.text(font, (bx + 8.0, by + 5.0), &text, foreground);
    });

    ui.request_repaint_after(TICK);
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
