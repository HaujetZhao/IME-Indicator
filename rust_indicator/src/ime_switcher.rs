//! IME 自动切换状态机与切换消息下发
//!
//! 原理（与 demo_ime_switch.py 验证一致）：对 `ImmGetDefaultIMEWnd(焦点窗口)`
//! 发 `WM_IME_CONTROL`。有效原生态 = open=1 且 conv 含 NATIVE，缺一不可，
//! 所以两条消息必须一起压。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;

use crate::config;
use crate::win_ctx::{send_message_timeout, ForegroundSnapshot};

const WM_IME_CONTROL: u32 = 0x283;
const IMC_GETCONVERSIONMODE: usize = 0x1;
const IMC_SETCONVERSIONMODE: usize = 0x2;
const IMC_SETOPENSTATUS: usize = 0x6;
const IME_SWITCH_TIMEOUT_MS: u32 = 600;

/// 自动切换开关（托盘菜单切换，检测循环读取）
static AUTO: AtomicBool = AtomicBool::new(false);

/// 程序启动时按配置设定初始状态（运行时的开关仍归托盘菜单管）
pub fn init(enable: bool) {
    AUTO.store(enable, Ordering::SeqCst);
}

pub fn auto_enabled() -> bool {
    AUTO.load(Ordering::SeqCst)
}

pub fn toggle_auto() -> bool {
    let v = !auto_enabled();
    AUTO.store(v, Ordering::SeqCst);
    v
}

/// 自动切换状态机（检测线程独占持有，与同一拍前台快照绑定）
pub struct AutoSwitcher {
    last_hwnd: Option<usize>,
}

impl AutoSwitcher {
    pub const fn new() -> Self {
        Self { last_hwnd: None }
    }

    /// 按单拍快照与可编辑焦点句柄推进状态机；若触发切换则对同快照目标下发 IME 控制消息，
    /// 返回 `Some(target)`（true=切原生 / false=切英文），否则返回 `None`。
    pub fn update(
        &mut self,
        snap: Option<&ForegroundSnapshot>,
        editable_focus: Option<HWND>,
        enter_native: bool,
    ) -> Option<bool> {
        let Some(ctx) = snap else {
            // 无前台窗口（锁屏/桌面切换）时静默复位，不向空桌面发消息
            step_autoswitch(&mut self.last_hwnd, None, false, enter_native);
            return None;
        };

        let app_allows = ctx
            .exe
            .as_deref()
            .is_none_or(|exe| config::get().autoswitch.allows(exe));
        // 唯一可靠的「纯英文键盘、无 IME」信号是主语言 0x009（覆盖全部 en-* 地区；
        // ImmIsIME 实测对英文键盘也返回 True，不可用；微信英文态 open=0 也与英文键盘相同）。
        // 日语、韩语等其他 IME 照常放行。
        let is_en_layout = ctx.primary_lang == 0x009;
        let app_ok = auto_enabled() && app_allows && !is_en_layout;

        let cur_hwnd = if app_ok {
            editable_focus
                .filter(|h| !h.0.is_null())
                .map(|h| h.0 as usize)
        } else {
            None
        };

        let target = step_autoswitch(&mut self.last_hwnd, cur_hwnd, app_ok, enter_native)?;
        press_on(ctx, target);
        Some(target)
    }
}

/// 对目标窗口的默认 IME 窗口发 WM_IME_CONTROL，返回回读结果
fn ime_ctl(ime_wnd: HWND, imc: usize, value: usize) -> Option<usize> {
    send_message_timeout(ime_wnd, WM_IME_CONTROL, imc, value as isize, IME_SWITCH_TIMEOUT_MS)
}

fn resolve_ime_wnd(ctx: &ForegroundSnapshot) -> HWND {
    unsafe {
        let ime_wnd = ImmGetDefaultIMEWnd(ctx.ime_focus_hwnd);
        if !ime_wnd.0.is_null() {
            return ime_wnd;
        }
        if ctx.ime_focus_hwnd != ctx.fore {
            return ImmGetDefaultIMEWnd(ctx.fore);
        }
        HWND::default()
    }
}

fn press_on(ctx: &ForegroundSnapshot, native: bool) {
    let ime_wnd = resolve_ime_wnd(ctx);
    if ime_wnd.0.is_null() {
        return;
    }
    // 原生语言（中/日/韩）：open+conv 一起压（新版微软拼音会忽略单发 SETOPENSTATUS(1)，缺一不可）；
    // 英文：只压 open=0——微信输入法的真开关就是 openstatus（其英文态 conv 不变），
    // conv 只是 CUAS 假镜像，压了也白压
    if native {
        if ime_ctl(ime_wnd, IMC_SETOPENSTATUS, 1).is_none() {
            return;
        }
        if let Some(conv) = ime_ctl(ime_wnd, IMC_GETCONVERSIONMODE, 0) {
            ime_ctl(ime_wnd, IMC_SETCONVERSIONMODE, (conv & !3) | 1);
        }
    } else {
        ime_ctl(ime_wnd, IMC_SETOPENSTATUS, 0);
    }
}

/// 自动切换状态机单步推进：追踪上次处于输入框时的焦点窗口句柄（`None` 表示不在输入框）。
/// 返回 `Some(target)` 表示需要执行一次输入法切换（true=切原生 / false=切英文），
/// `None` 表示保持现状（或静默复位）。
pub fn step_autoswitch(
    last_hwnd: &mut Option<usize>,
    cur_hwnd: Option<usize>,
    app_ok: bool,
    enter_native: bool,
) -> Option<bool> {
    if cur_hwnd == *last_hwnd {
        return None;
    }
    *last_hwnd = cur_hwnd;
    app_ok.then_some(cur_hwnd.is_some() && enter_native)
}

#[cfg(test)]
mod tests {
    use super::step_autoswitch;

    #[test]
    fn test_autoswitch_cross_window_and_manual_keep() {
        let mut state = None;

        // 1. 不在输入框内，保持静默
        assert_eq!(step_autoswitch(&mut state, None, true, true), None);

        // 2. 进入窗口 1 的输入框 -> 自动切原生
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));

        // 3. 留在窗口 1（即使手动切英文或同窗口内切输入框）-> 不重复强推
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), None);

        // 4. 跨窗口直接聚焦到窗口 2 的输入框 -> 触发自动切原生
        assert_eq!(step_autoswitch(&mut state, Some(200), true, true), Some(true));

        // 5. 离开窗口 2 的输入框 -> 切英文
        assert_eq!(step_autoswitch(&mut state, None, true, true), Some(false));

        // 6. 进入窗口 1 后直接切到受限程序（app_ok = false, cur_hwnd = None）-> 静默复位不动作
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));
        assert_eq!(step_autoswitch(&mut state, None, false, true), None);
        assert_eq!(state, None);

        // 7. 从受限程序回到窗口 1 的输入框 -> 重新触发切原生
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));
    }
}
