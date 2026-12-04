//! Win32 前台上下文快照与跨进程基础设施
//!
//! 统一收口各模块共用的前台窗口快照、焦点 HWND、PID/进程名缓存、
//! 带超时的跨进程消息发送及宽字符转换，避免每拍重复查 Win32。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, GetKeyboardLayout, VK_CAPITAL};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, SendMessageTimeoutW,
    GUITHREADINFO, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SW_SHOW,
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

/// 调用系统默认关联程序打开文件或目录
pub fn shell_open(path: &Path) {
    let path_w = os_to_wide(path.as_os_str());
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            SW_SHOW,
        );
    }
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

/// 读取进程令牌的提权标志（`TokenElevation`）
unsafe fn query_token_elevated(token: HANDLE) -> Option<bool> {
    let mut elev = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    }
    .is_ok();
    ok.then_some(elev.TokenIsElevated != 0)
}

/// 检测当前进程自身是否已以管理员权限运行（已提权时不存在 UIPI 拦截）
fn is_self_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let elevated = query_token_elevated(token).unwrap_or(false);
        let _ = CloseHandle(token);
        elevated
    })
}

/// 查询目标 PID 是否为相对当前进程的高权限/受保护进程；进程已退出等瞬态失败返回 `None`
fn query_process_elevated(pid: u32) -> Option<bool> {
    unsafe {
        let hprocess = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(e) => {
                return (e.code() == ERROR_ACCESS_DENIED.to_hresult()).then_some(true);
            }
        };
        let mut token = HANDLE::default();
        let res = match OpenProcessToken(hprocess, TOKEN_QUERY, &mut token) {
            Ok(()) => {
                let elevated = query_token_elevated(token);
                let _ = CloseHandle(token);
                elevated
            }
            Err(e) => (e.code() == ERROR_ACCESS_DENIED.to_hresult()).then_some(true),
        };
        let _ = CloseHandle(hprocess);
        res
    }
}

/// 检测目标窗口所属进程是否相对当前进程处于高权限/受保护状态（存在 UIPI 拦截风险）。
/// 按 `(hwnd, pid)` 复合键缓存稳定结果，不缓存瞬态失败。
fn is_process_elevated_for_ui(hwnd: HWND, pid: u32) -> bool {
    static CACHE: Mutex<(usize, u32, bool)> = Mutex::new((0, 0, false));
    if is_self_elevated() || hwnd.0.is_null() || pid == 0 {
        return false;
    }
    let key = hwnd.0 as usize;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.0 == key && cache.1 == pid {
        return cache.2;
    }
    match query_process_elevated(pid) {
        Some(elevated) => {
            *cache = (key, pid, elevated);
            elevated
        }
        None => false,
    }
}

/// 单拍前台窗口快照：一轮检测只采集一次，各下游共享同一时刻的窗口与布局状态
#[derive(Debug, Clone)]
pub struct ForegroundSnapshot {
    pub fore: HWND,
    pub tid: u32,
    pub exe: Option<String>,
    /// 目标窗口所属进程是否相对当前进程处于高权限/受保护状态（已提权自身运行或非提权目标均为 `false`）
    pub elevated: bool,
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
            let elevated = is_process_elevated_for_ui(fore, pid);
            Some(Self {
                fore,
                tid,
                exe,
                elevated,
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
