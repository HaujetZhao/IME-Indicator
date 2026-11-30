//! 输入语言与 IME 状态探测模块
//!
//! 两层解耦：
//! 1. GetKeyboardLayout(tid) + GetLocaleInfoW(LOCALE_SISO639LANGNAME) 提取标准 ISO 639-1 语言码；
//! 2. 对中日韩（zh/ja/ko）等带 IME 状态的布局，再通过 ImmGetDefaultIMEWnd + WM_IME_CONTROL
//!    区分原生输入态与英文态（英文态统一归为 "en"），并保留 IMC_GETOPENSTATUS 检查以规避
//!    微信等应用下的 CUAS 假镜像问题。

use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyState, VK_CAPITAL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, SendMessageTimeoutW,
    GUITHREADINFO, SMTO_ABORTIFHUNG,
};

/// IME 控制消息
const WM_IME_CONTROL: u32 = 0x283;
const IMC_GETCONVERSIONMODE: usize = 0x1;
const IMC_GETOPENSTATUS: usize = 0x5;
const IME_CMODE_NATIVE: u32 = 0x0001;

/// Windows 主语言 ID（PRIMARYLANGID）
const LANG_CHINESE: u16 = 0x04;
const LANG_JAPANESE: u16 = 0x11;
const LANG_KOREAN: u16 = 0x12;

/// IME 消息超时（ms）：兼顾响应速度与跨进程阻塞容忍
const IME_QUERY_TIMEOUT_MS: u32 = 80;
/// 同窗口偶发超时/脏值时的连续容错次数（超过后回落英文态）
const MAX_CONSECUTIVE_FAILURES: u8 = 5;

/// 紧凑语言码（2~4 字节小写 ASCII）
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct LangCode([u8; 4]);

impl LangCode {
    pub const EN: Self = Self(*b"en\0\0");
    pub const ZH: Self = Self(*b"zh\0\0");

    pub fn from_ascii(s: &str) -> Self {
        let mut buf = [0u8; 4];
        for (i, b) in s.bytes().take(4).enumerate() {
            buf[i] = b.to_ascii_lowercase();
        }
        Self(buf)
    }

    pub fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(4);
        std::str::from_utf8(&self.0[..len]).unwrap_or("en")
    }
}

/// IME 探测防抖状态。调用方（检测线程）独占持有，无并发
pub struct ImeTracker {
    /// 防抖键：前台窗口句柄 + 键盘布局，任一变化即重置防抖
    last_fore: usize,
    last_langid: u16,
    last_good: Option<LangCode>,
    failures: u8,
    /// langid → 基础语言码缓存：布局不切换时免每拍 GetLocaleInfoW
    base_langid: u16,
    base_code: LangCode,
}

impl ImeTracker {
    pub const fn new() -> Self {
        Self {
            last_fore: 0,
            last_langid: 0,
            last_good: None,
            failures: 0,
            base_langid: 0,
            base_code: LangCode::EN,
        }
    }
}

/// 前台窗口上下文：句柄、所属线程、键盘布局语言（HKL 低 16 位）及其主语言。
/// 语言探测（本模块）与 IME 切换（ime_switcher）共用的取数管线
pub(crate) struct ForegroundCtx {
    pub fore: HWND,
    pub tid: u32,
    pub langid: u16,
    pub primary: u16,
}

/// 取前台窗口上下文；无前台窗口或线程 id 拿不到时返回 None
pub(crate) fn foreground_ctx() -> Option<ForegroundCtx> {
    unsafe {
        let fore = GetForegroundWindow();
        if fore.0.is_null() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fore, None);
        if tid == 0 {
            return None;
        }
        let langid = (GetKeyboardLayout(tid).0 as usize & 0xFFFF) as u16;
        Some(ForegroundCtx { fore, tid, langid, primary: langid & 0x3FF })
    }
}

/// 获取当前焦点窗口（优先 hwndFocus -> hwndActive -> fore_hwnd）
pub(crate) fn get_focused_window(fore_hwnd: HWND, tid: u32) -> HWND {
    unsafe {
        let mut gui_info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gui_info).is_ok() {
            if !gui_info.hwndFocus.0.is_null() {
                return gui_info.hwndFocus;
            }
            if !gui_info.hwndActive.0.is_null() {
                return gui_info.hwndActive;
            }
        }
        fore_hwnd
    }
}

/// 带超时的消息发送
fn send_message_timeout(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Option<usize> {
    unsafe {
        let mut result: usize = 0;
        let ret = SendMessageTimeoutW(
            hwnd,
            msg,
            windows::Win32::Foundation::WPARAM(wparam),
            windows::Win32::Foundation::LPARAM(lparam),
            SMTO_ABORTIFHUNG,
            IME_QUERY_TIMEOUT_MS,
            Some(&mut result),
        );
        if ret.0 != 0 {
            Some(result)
        } else {
            None
        }
    }
}

/// 从 LANGID 提取 ISO 639-1 小写语言码（如 "zh" / "en" / "ja" / "ko" / "de"）
fn langid_to_code(langid: u16) -> LangCode {
    let mut buf = [0u16; 16];
    let len = unsafe { GetLocaleInfoW(langid as u32, LOCALE_SISO639LANGNAME, Some(&mut buf)) };
    if len > 1 {
        let s = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return LangCode::from_ascii(trimmed);
        }
    }
    match langid & 0x3FF {
        LANG_CHINESE => LangCode::ZH,
        LANG_JAPANESE => LangCode::from_ascii("ja"),
        LANG_KOREAN => LangCode::from_ascii("ko"),
        _ => LangCode::EN,
    }
}

/// 脏值白名单校验：部分 IME 焦点切换瞬间会返回溢出未定义位的脏值（如 0x0FBB），
/// 不在本语言合法位集内的一律判脏，交调用方的防抖层兜底
fn is_plausible_conversion_mode(primary_lang: u16, mode: u32) -> bool {
    // 常见合法转换位：NATIVE(0x1) | KATAKANA(0x2) | FULLSHAPE(0x8) | ROMAN(0x10) |
    // CHARCODE(0x20) | HANJACONVERT(0x40) | SOFTKBD(0x80) | NOCONVERSION(0x100) |
    // EUDC(0x200) | SYMBOL(0x400) | FIXED(0x800)
    let allowed: u32 = match primary_lang {
        LANG_CHINESE => 0x0489,  // NATIVE | FULLSHAPE | SOFTKBD | SYMBOL
        LANG_KOREAN => 0x0049,   // NATIVE | FULLSHAPE | HANJACONVERT
        LANG_JAPANESE => 0x001B, // NATIVE | KATAKANA | FULLSHAPE | ROMAN
        _ => 0x0FFF, // 调用点已按中日韩门控，此臂仅为穷尽性兜底
    };
    (mode & !allowed) == 0
}

/// 探测 IME 窗口的实际输入语言；None = 探测失败（超时或脏值），交调用方防抖
fn probe_ime_lang(ime_hwnd: HWND, primary: u16, base_code: LangCode) -> Option<LangCode> {
    // 必须保留 IMC_GETOPENSTATUS：微信英文态下 CONVERSIONMODE 仍带 NATIVE 位（CUAS 假镜像）
    if send_message_timeout(ime_hwnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0)? == 0 {
        return Some(LangCode::EN);
    }
    let conv = send_message_timeout(ime_hwnd, WM_IME_CONTROL, IMC_GETCONVERSIONMODE, 0)? as u32;
    if !is_plausible_conversion_mode(primary, conv) {
        return None;
    }
    Some(if conv & IME_CMODE_NATIVE != 0 { base_code } else { LangCode::EN })
}

/// 检测大写锁定（CapsLock）是否处于开启状态
pub fn caps_lock_on() -> bool {
    unsafe { (GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0 }
}

/// 探测当前前台窗口的实际输入语言（所有 IME 的英文态统一归为 LangCode::EN）
pub fn detect_input_lang(tracker: &mut ImeTracker) -> LangCode {
    let Some(ctx) = foreground_ctx() else {
        return LangCode::EN;
    };

    let base_code = if tracker.base_langid == ctx.langid {
        tracker.base_code
    } else {
        let code = langid_to_code(ctx.langid);
        tracker.base_langid = ctx.langid;
        tracker.base_code = code;
        code
    };

    // 非中日韩布局均为纯键盘直输，无需查 IME 窗口
    if ctx.primary != LANG_CHINESE && ctx.primary != LANG_JAPANESE && ctx.primary != LANG_KOREAN {
        tracker.last_fore = ctx.fore.0 as usize;
        tracker.last_langid = ctx.langid;
        tracker.last_good = Some(base_code);
        tracker.failures = 0;
        return base_code;
    }

    let focus_hwnd = get_focused_window(ctx.fore, ctx.tid);
    let mut ime_hwnd = unsafe { ImmGetDefaultIMEWnd(focus_hwnd) };
    if ime_hwnd.0.is_null() && focus_hwnd != ctx.fore {
        ime_hwnd = unsafe { ImmGetDefaultIMEWnd(ctx.fore) };
    }

    let probed = if ime_hwnd.0.is_null() {
        None
    } else {
        probe_ime_lang(ime_hwnd, ctx.primary, base_code)
    };

    let fore_key = ctx.fore.0 as usize;
    if tracker.last_fore != fore_key || tracker.last_langid != ctx.langid {
        tracker.last_fore = fore_key;
        tracker.last_langid = ctx.langid;
        tracker.last_good = None;
        tracker.failures = 0;
    }

    match probed {
        Some(code) => {
            tracker.last_good = Some(code);
            tracker.failures = 0;
            code
        }
        None => {
            tracker.failures = tracker.failures.saturating_add(1);
            if tracker.failures <= MAX_CONSECUTIVE_FAILURES {
                if let Some(prev) = tracker.last_good {
                    return prev;
                }
            }
            LangCode::EN
        }
    }
}
