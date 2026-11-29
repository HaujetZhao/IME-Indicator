//! IME 切换模块 - 远程切换目标窗口的中/英输入状态
//!
//! 原理（与 demo_ime_switch.py 验证一致）：对 `ImmGetDefaultIMEWnd(焦点窗口)`
//! 发 `WM_IME_CONTROL`。有效中文态 = open=1 且 conv 含 NATIVE，缺一不可，
//! 所以两条消息必须一起压。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, SendMessageTimeoutW,
    GUITHREADINFO, SMTO_ABORTIFHUNG,
};

const WM_IME_CONTROL: u32 = 0x283;
const IMC_GETCONVERSIONMODE: usize = 0x1;
const IMC_SETCONVERSIONMODE: usize = 0x2;
const IMC_SETOPENSTATUS: usize = 0x6;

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

/// 进程名（小写，取完整路径末段）。权限不够（如提权进程，UIPI 实测结论）拿不到 → None。
/// 项目级能力：自动切换与 ime_comp 注入通道的名单过滤都靠它喂进程名
pub(crate) fn process_exe(pid: u32) -> Option<String> {
    unsafe {
        use windows::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let hprocess = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(hprocess, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len)
            .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(hprocess);
        ok.then(|| {
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_lowercase()
        })
    }
}

/// 前台进程名（按前台窗口句柄缓存，每次前台切换才真正查一次）
pub(crate) fn foreground_exe() -> Option<String> {
    static CACHE: std::sync::Mutex<(usize, Option<String>)> = std::sync::Mutex::new((0, None));
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

        let hwnd = GetForegroundWindow();
        let key = hwnd.0 as usize;
        let mut cache = CACHE.lock().unwrap();
        if key != 0 && cache.0 == key {
            return cache.1.clone();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let name = process_exe(pid);
        if key != 0 {
            *cache = (key, name.clone());
        }
        name
    }
}

/// 前台程序是否允许自动切换（按配置的 match/exclude 过滤；查不到进程名时默认允许）
pub fn app_allows() -> bool {
    let Some(exe) = foreground_exe() else { return true };
    crate::config::autoswitch_allows(&exe)
}

/// 获取当前焦点窗口（与 ime_detector::get_focused_window 同逻辑）
fn focused_window() -> HWND {
    unsafe {
        let fore = GetForegroundWindow();
        if fore.0.is_null() {
            return HWND::default();
        }
        let tid = GetWindowThreadProcessId(fore, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut info).is_ok() && !info.hwndFocus.0.is_null() {
            return info.hwndFocus;
        }
        fore
    }
}

/// 对目标窗口的默认 IME 窗口发 WM_IME_CONTROL，返回回读结果
fn ime_ctl(hwnd: HWND, imc: usize, value: usize) -> Option<usize> {
    unsafe {
        let ime_wnd = ImmGetDefaultIMEWnd(hwnd);
        if ime_wnd.0.is_null() {
            return None;
        }
        let mut result: usize = 0;
        let ok = SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            WPARAM(imc),
            LPARAM(value as isize),
            SMTO_ABORTIFHUNG,
            600,
            Some(&mut result),
        );
        if ok.0 != 0 {
            Some(result)
        } else {
            None
        }
    }
}

/// 前台线程键盘布局是否英文语言（唯一可靠的「纯英文键盘、无 IME」信号：
/// hkl=04090409 lang=0409；ImmIsIME 实测对英文键盘也返回 True，不可用；
/// open/conv 也区分不了——微信输入法英文态 open=0 与英文键盘相同）。
/// 只排除英文（主语言 0x009，覆盖 0409/0809/0C09 等全部 en-* 地区），
/// 日语、韩语等其他 IME 照常放行
pub fn foreground_lang_en() -> bool {
    unsafe {
        let fore = GetForegroundWindow();
        if fore.0.is_null() {
            return false;
        }
        let tid = GetWindowThreadProcessId(fore, None);
        let lang = GetKeyboardLayout(tid).0 as usize as u32 & 0xFFFF;
        lang & 0x3FF == 0x009
    }
}

fn press(hwnd: HWND, chinese: bool) {
    // 中文：open+conv 一起压（新版微软拼音会忽略单发 SETOPENSTATUS(1)，缺一不可）；
    // 英文：只压 open=0——微信输入法的真开关就是 openstatus（其英文态 conv 不变），
    // conv 只是 CUAS 假镜像，压了也白压
    if chinese {
        ime_ctl(hwnd, IMC_SETOPENSTATUS, 1);
        let conv = ime_ctl(hwnd, IMC_GETCONVERSIONMODE, 0).unwrap_or(0);
        ime_ctl(hwnd, IMC_SETCONVERSIONMODE, (conv & !3) | 1);
    } else {
        ime_ctl(hwnd, IMC_SETOPENSTATUS, 0);
    }
}

/// 立即对当前焦点窗口生效（自动切换用，此时目标窗口就在前台）。
/// 英文键盘布局下没有 IME 可切，直接跳过
pub fn apply(chinese: bool) {
    if foreground_lang_en() {
        return;
    }
    press(focused_window(), chinese);
}

/// 自动切换状态机单步推进：追踪上次处于输入框时的焦点窗口句柄（`None` 表示不在输入框）。
/// 返回 `Some(target)` 表示需要执行一次输入法切换，`None` 表示保持现状（或静默复位）。
pub fn step_autoswitch(
    last_hwnd: &mut Option<usize>,
    cur_hwnd: Option<usize>,
    app_ok: bool,
    enter_cn: bool,
) -> Option<bool> {
    if cur_hwnd == *last_hwnd {
        return None;
    }
    *last_hwnd = cur_hwnd;
    app_ok.then_some(cur_hwnd.is_some() && enter_cn)
}

#[cfg(test)]
mod tests {
    use super::step_autoswitch;

    #[test]
    fn test_autoswitch_cross_window_and_manual_keep() {
        let mut state = None;

        // 1. 不在输入框内，保持静默
        assert_eq!(step_autoswitch(&mut state, None, true, true), None);

        // 2. 进入窗口 1 的输入框 -> 自动切中文
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));

        // 3. 留在窗口 1（即使手动切英文或同窗口内切输入框）-> 不重复强推
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), None);

        // 4. 跨窗口直接聚焦到窗口 2 的输入框 -> 触发自动切中文
        assert_eq!(step_autoswitch(&mut state, Some(200), true, true), Some(true));

        // 5. 离开窗口 2 的输入框 -> 切英文
        assert_eq!(step_autoswitch(&mut state, None, true, true), Some(false));

        // 6. 进入窗口 1 后直接切到受限程序（app_ok = false, cur_hwnd = None）-> 静默复位不动作
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));
        assert_eq!(step_autoswitch(&mut state, None, false, true), None);
        assert_eq!(state, None);

        // 7. 从受限程序回到窗口 1 的输入框 -> 重新触发切中文
        assert_eq!(step_autoswitch(&mut state, Some(100), true, true), Some(true));
    }
}
