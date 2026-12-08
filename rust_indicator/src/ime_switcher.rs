//! IME 自动切换状态机与切换方式下发
//!
//! 三种切换方式：
//! - `ime`：对 `ImmGetDefaultIMEWnd(焦点窗口)` 发 `WM_IME_CONTROL`（与 demo_ime_switch.py 验证一致）。
//!   有效原生态 = open=1 且 conv 含 NATIVE，缺一不可，所以两条消息必须一起压。
//! - `shift` / `ctrl_space`：模拟一次 Shift 或 Ctrl+空格 按键，用于只响应这些按键翻转的输入法。
//!   按键是翻转而非置位，真正注入前必须用 `toggle_needed` 比对当时的真实语言，避免把已在目标态的语言翻走。

use log::debug;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYBD_EVENT_FLAGS, KEYBDINPUT, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_SHIFT, VK_SPACE,
};

use crate::ime_detector::LangCode;
use crate::win_ctx::{
    send_message_timeout, ForegroundSnapshot, IMC_GETCONVERSIONMODE, IMC_SETCONVERSIONMODE,
    IMC_SETOPENSTATUS, WM_IME_CONTROL,
};

const IME_SWITCH_TIMEOUT_MS: u32 = 600;

/// 自动切换状态机（检测线程独占持有，与同一拍前台快照绑定）
pub struct AutoSwitcher {
    last_hwnd: Option<usize>,
}

impl AutoSwitcher {
    pub const fn new() -> Self {
        Self { last_hwnd: None }
    }

    /// 按单拍快照、可编辑焦点句柄与开关/名单状态推进状态机；若触发切换则返回
    /// `Some((target, ctx))`（true=切原生 / false=切英文，ctx 为本拍快照），否则返回 `None`。
    /// 本函数只做决策，不下发任何切换动作，由调用方按配置的切换方式执行。
    pub fn update<'a>(
        &mut self,
        snap: Option<&'a ForegroundSnapshot>,
        editable_focus: Option<HWND>,
        enabled: bool,
        app_allows: bool,
        enter_native: bool,
    ) -> Option<(bool, &'a ForegroundSnapshot)> {
        let Some(ctx) = snap else {
            // 无前台窗口（锁屏/桌面切换）时静默复位，不向空桌面发消息
            step_autoswitch(&mut self.last_hwnd, None, false, enter_native);
            return None;
        };

        // 唯一可靠的「纯英文键盘、无 IME」信号是主语言 0x009（覆盖全部 en-* 地区；
        // ImmIsIME 实测对英文键盘也返回 True，不可用；微信英文态 open=0 也与英文键盘相同）。
        // 日语、韩语等其他 IME 照常放行。
        let is_en_layout = ctx.primary_lang == 0x009;
        let app_ok = enabled && app_allows && !is_en_layout;

        let cur_hwnd = if app_ok {
            editable_focus
                .filter(|h| !h.0.is_null())
                .map(|h| h.0 as usize)
        } else {
            None
        };

        let target = step_autoswitch(&mut self.last_hwnd, cur_hwnd, app_ok, enter_native)?;
        Some((target, ctx))
    }
}

/// 对目标窗口的默认 IME 窗口发 WM_IME_CONTROL，返回回读结果
fn ime_ctl(ime_wnd: HWND, imc: usize, value: usize) -> Option<usize> {
    send_message_timeout(ime_wnd, WM_IME_CONTROL, imc, value as isize, IME_SWITCH_TIMEOUT_MS)
}

/// 对目标快照的焦点窗口下发 WM_IME_CONTROL（native=true 切原生，false 切英文）
pub fn apply_ime_message(ctx: &ForegroundSnapshot, native: bool) {
    let ime_wnd = ctx.default_ime_wnd();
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

/// 把设置窗当前焦点的输入法压回原生：`ime` 方式切英文只把 `open` 置 0，
/// 部分输入法（如豆包）不响应 Shift 翻转，只能靠 IME 消息把 open 与 conv 一起压回来。
/// 设置窗切方法时调用，目标即设置窗自身的前台焦点。
pub fn reset_native_foreground() {
    if let Some(snap) = ForegroundSnapshot::capture() {
        apply_ime_message(&snap, true);
    }
}

/// 按键翻转方式（Shift / Ctrl+空格）是翻转而非置位：必须先用实际探测到的语言判断是否真的需要翻，
/// 否则会把已处于目标态的语言翻走（目标原生却已是中文，或目标英文却已是英文）。
pub fn toggle_needed(target_native: bool, current: LangCode) -> bool {
    if target_native {
        current == LangCode::EN
    } else {
        current != LangCode::EN
    }
}

/// 构造一次按键事件（`keyup` 为 true 时抬起）
fn key_input(vk: VIRTUAL_KEY, keyup: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if keyup {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    }
}

fn send_keys(inputs: &[INPUT]) {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        // 前台为提权窗口时 UIPI 会静默丢弃注入（与「提权程序恒显英文」同源），留痕便于现场排查
        debug!(
            "[ime_switcher] 按键注入仅 {sent}/{} 个事件，可能被 UIPI 拦截",
            inputs.len()
        );
    }
}

/// 模拟一次 Shift 按下+抬起，用于只响应 Shift 翻转的输入法
pub fn simulate_shift() {
    send_keys(&[key_input(VK_SHIFT, false), key_input(VK_SHIFT, true)]);
}

/// 模拟一次 Ctrl+空格 按下+抬起，用于只响应该组合键翻转的输入法
pub fn simulate_ctrl_space() {
    send_keys(&[
        key_input(VK_CONTROL, false),
        key_input(VK_SPACE, false),
        key_input(VK_SPACE, true),
        key_input(VK_CONTROL, true),
    ]);
}

/// 生成「左键松开后执行」的按键翻转任务：重新确认焦点未变，再按当时的真实语言决定是否翻。
/// 不在决策时冻结方向——按键是翻转，按住期间焦点或语言都可能再变，
/// 冻结方向会把新输入框翻成错误状态且状态机不会重试。
/// 任务由监听线程在松手时执行；`probe_lang` 最坏两次 80ms 超时，会短暂延迟该线程的活动唤醒，
/// 相对「按住期间按键被应用当作 Shift/Ctrl+Click」的代价可以接受。
pub fn make_toggle_task(
    target_native: bool,
    expected_focus: HWND,
    toggle: fn(),
) -> Box<dyn FnOnce() + Send> {
    // HWND 不是 Send，闭包只捕获其整数值；转换收在这里，调用方不必拆 HWND 内部表示
    let expected_focus = expected_focus.0 as isize;
    Box::new(move || {
        let Some(snap) = ForegroundSnapshot::capture() else {
            return;
        };
        // 焦点已再次迁移：旧决策已过期，交给后续决策重新处理
        if snap.focus_hwnd.0 as isize != expected_focus {
            return;
        }
        if let Some(current) = crate::ime_detector::probe_lang(&snap)
            && toggle_needed(target_native, current)
        {
            toggle();
        }
    })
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
    use super::{step_autoswitch, toggle_needed};
    use crate::ime_detector::LangCode;

    #[test]
    fn test_toggle_needed_only_flips_away_from_target() {
        assert!(toggle_needed(true, LangCode::EN));
        assert!(!toggle_needed(true, LangCode::ZH));
        assert!(!toggle_needed(false, LangCode::EN));
        assert!(toggle_needed(false, LangCode::ZH));
    }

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
