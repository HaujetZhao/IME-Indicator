//! Win32 前台上下文快照与跨进程基础设施
//!
//! 统一收口各模块共用的前台窗口快照、焦点 HWND、PID/进程名缓存、
//! 带超时的跨进程消息发送及宽字符转换，避免每拍重复查 Win32。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, GetKeyboardLayout, VK_CAPITAL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, SendMessageTimeoutW,
    GUITHREADINFO, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT,
};

/// IME 控制消息与转换模式位（供状态探测与自动切换共用）
pub const WM_IME_CONTROL: u32 = 0x283;
pub const IMC_GETCONVERSIONMODE: usize = 0x1;
pub const IMC_SETCONVERSIONMODE: usize = 0x2;
pub const IMC_GETOPENSTATUS: usize = 0x5;
pub const IMC_SETOPENSTATUS: usize = 0x6;
pub const IME_CMODE_NATIVE: u32 = 0x0001;

/// 当前可执行文件所在目录（config.toml、latest.log、注入 payload 均落于此）
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 检测大写锁定（CapsLock）是否处于开启状态
pub fn caps_lock_on() -> bool {
    unsafe { (GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0 }
}

/// 转为以 `\0` 结尾的 UTF-16 缓冲区（供 Win32 W 版本 API 使用）
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 将任意 `OsStr`（如文件路径）转为以 `\0` 结尾的 UTF-16 缓冲区
pub fn os_to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// 按 PID 取小写进程文件名（如 `"notepad.exe"`）。
/// 权限不足（UIPI 提权进程）或进程已退出时返回 `None`。
pub fn process_exe(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let hprocess = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            hprocess,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(hprocess);
        (ok && len > 0).then(|| {
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_lowercase()
        })
    }
}

/// 带超时的跨进程消息发送（目标挂起或线程退出时立即中止，避免冻住检测线程）
pub fn send_message_timeout(
    hwnd: HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
    timeout_ms: u32,
) -> Option<usize> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut result: usize = 0;
        let ret = SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            timeout_ms,
            Some(&mut result),
        );
        (ret.0 != 0).then_some(result)
    }
}

/// 按 `(hwnd, pid)` 复合键缓存进程名，避免 HWND 数值被内核复用后串台，也不缓存瞬态失败的 `None`
fn cached_foreground_exe(hwnd: HWND, pid: u32) -> Option<String> {
    static CACHE: Mutex<(usize, u32, Option<String>)> = Mutex::new((0, 0, None));
    if hwnd.0.is_null() || pid == 0 {
        return None;
    }
    let key = hwnd.0 as usize;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.0 == key && cache.1 == pid {
        return cache.2.clone();
    }
    let name = process_exe(pid);
    if name.is_some() {
        *cache = (key, pid, name.clone());
    }
    name
}

/// 单拍前台窗口快照：一轮检测只采集一次，各下游共享同一时刻的窗口与布局状态
#[derive(Debug, Clone)]
pub struct ForegroundSnapshot {
    pub fore: HWND,
    pub tid: u32,
    pub exe: Option<String>,
    /// `GUITHREADINFO.hwndFocus`，为空时回退 `fore`（供光标探测与自动切换标识使用）
    pub focus_hwnd: HWND,
    /// `GUITHREADINFO.hwndFocus -> hwndActive -> fore`（供 IME 控制窗口查找使用）
    pub ime_focus_hwnd: HWND,
    pub langid: u16,
    pub primary_lang: u16,
}

impl ForegroundSnapshot {
    /// 采集当前前台窗口快照；无前台窗口（锁屏/桌面切换）或布局无效时返回 `None`
    pub fn capture() -> Option<Self> {
        unsafe {
            let fore = GetForegroundWindow();
            if fore.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(fore, Some(&mut pid));
            if tid == 0 {
                return None;
            }
            let hkl = GetKeyboardLayout(tid);
            if hkl.0.is_null() {
                return None;
            }
            let langid = (hkl.0 as usize & 0xFFFF) as u16;
            if langid == 0 {
                return None;
            }

            let mut gui_info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let (focus_hwnd, ime_focus_hwnd) = if GetGUIThreadInfo(tid, &mut gui_info).is_ok() {
                let focus = if !gui_info.hwndFocus.0.is_null() {
                    gui_info.hwndFocus
                } else {
                    fore
                };
                let ime_focus = if !gui_info.hwndFocus.0.is_null() {
                    gui_info.hwndFocus
                } else if !gui_info.hwndActive.0.is_null() {
                    gui_info.hwndActive
                } else {
                    fore
                };
                (focus, ime_focus)
            } else {
                (fore, fore)
            };

            let exe = cached_foreground_exe(fore, pid);
            Some(Self {
                fore,
                tid,
                exe,
                focus_hwnd,
                ime_focus_hwnd,
                langid,
                primary_lang: langid & 0x3FF,
            })
        }
    }

    /// 查找焦点窗口关联的默认 IME 窗口；`ime_focus_hwnd` 查不到时回退 `fore`
    pub fn default_ime_wnd(&self) -> HWND {
        unsafe {
            let ime_wnd = ImmGetDefaultIMEWnd(self.ime_focus_hwnd);
            if !ime_wnd.0.is_null() {
                return ime_wnd;
            }
            if self.ime_focus_hwnd != self.fore {
                return ImmGetDefaultIMEWnd(self.fore);
            }
            HWND::default()
        }
    }
}
