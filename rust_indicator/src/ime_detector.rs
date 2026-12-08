//! 输入语言与 IME 状态探测模块
//!
//! 两层解耦：
//! 1. ForegroundSnapshot.langid + GetLocaleInfoW(LOCALE_SISO639LANGNAME) 提取标准 ISO 639-1 语言码；
//! 2. 对中日韩（zh/ja/ko）等带 IME 状态的布局，再通过 ImmGetDefaultIMEWnd + WM_IME_CONTROL
//!    区分原生输入态与英文态（英文态统一归为 "en"），并保留 IMC_GETOPENSTATUS 检查以规避
//!    微信等应用下的 CUAS 假镜像问题。

use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME};

use crate::win_ctx::{
    send_message_timeout, ForegroundSnapshot, IMC_GETCONVERSIONMODE, IMC_GETOPENSTATUS,
    IME_CMODE_NATIVE, WM_IME_CONTROL,
};

/// Windows 主语言 ID（PRIMARYLANGID）
const LANG_CHINESE: u16 = 0x04;
const LANG_JAPANESE: u16 = 0x11;
const LANG_KOREAN: u16 = 0x12;

/// IME 消息超时（ms）：兼顾响应速度与跨进程阻塞容忍
const IME_QUERY_TIMEOUT_MS: u32 = 80;
/// 同窗口偶发超时/脏值时的连续容错次数（超过后回落英文态）
const MAX_CONSECUTIVE_FAILURES: u8 = 5;

/// 是否带 IME 原生/英文态的中日韩布局
fn is_cjk_layout(primary_lang: u16) -> bool {
    matches!(
        primary_lang,
        LANG_CHINESE | LANG_JAPANESE | LANG_KOREAN
    )
}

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

/// 输入语言探测器（检测线程独占持有，内置基础布局缓存与连续超时防抖）
pub struct ImeDetector {
    /// 防抖键：前台窗口句柄 + 键盘布局，任一变化即重置防抖
    last_fore: usize,
    last_langid: u16,
    last_good: Option<LangCode>,
    failures: u8,
    /// langid → 基础语言码缓存：布局不切换时免每拍 GetLocaleInfoW
    base_langid: u16,
    base_code: LangCode,
}

impl ImeDetector {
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

    /// 探测当前前台窗口的实际输入语言（所有 IME 的英文态统一归为 LangCode::EN）
    pub fn detect(&mut self, snap: Option<&ForegroundSnapshot>) -> LangCode {
        let Some(ctx) = snap else {
            return LangCode::EN;
        };

        let base_code = if self.base_langid == ctx.langid {
            self.base_code
        } else {
            let code = langid_to_code(ctx.langid);
            self.base_langid = ctx.langid;
            self.base_code = code;
            code
        };

        // 非中日韩布局均为纯键盘直输，无需查 IME 窗口
        if !is_cjk_layout(ctx.primary_lang) {
            self.last_fore = ctx.fore.0 as usize;
            self.last_langid = ctx.langid;
            self.last_good = Some(base_code);
            self.failures = 0;
            return base_code;
        }

        let probed = probe_with_base(ctx, base_code);

        let fore_key = ctx.fore.0 as usize;
        if self.last_fore != fore_key || self.last_langid != ctx.langid {
            self.last_fore = fore_key;
            self.last_langid = ctx.langid;
            self.last_good = None;
            self.failures = 0;
        }

        match probed {
            Some(code) => {
                self.last_good = Some(code);
                self.failures = 0;
                code
            }
            None => {
                self.failures = self.failures.saturating_add(1);
                if self.failures <= MAX_CONSECUTIVE_FAILURES {
                    if let Some(prev) = self.last_good {
                        return prev;
                    }
                }
                LangCode::EN
            }
        }
    }
}

/// 用给定基础语言码探测快照：非 CJK 直接返回基础码；CJK 再查 IME 窗口。
/// 返回 `None` 表示探测失败或脏值，由调用方决定防抖还是放弃。
fn probe_with_base(ctx: &ForegroundSnapshot, base_code: LangCode) -> Option<LangCode> {
    if !is_cjk_layout(ctx.primary_lang) {
        return Some(base_code);
    }
    let ime_hwnd = ctx.default_ime_wnd();
    if ime_hwnd.0.is_null() {
        return None;
    }
    probe_ime_lang(ime_hwnd, ctx.primary_lang, base_code)
}

/// 无缓存、无防抖地探测一次快照的真实语言；供延迟执行前确认（Shift 翻转一次错误就不可恢复）
pub fn probe_lang(ctx: &ForegroundSnapshot) -> Option<LangCode> {
    probe_with_base(ctx, langid_to_code(ctx.langid))
}

/// 从 LANGID 提取 ISO 639-1 小写语言码（如 "zh" / "en" / "ja" / "ko" / "de"）
fn langid_to_code(langid: u16) -> LangCode {
    let mut buf = [0u16; 16];
    let len = unsafe { GetLocaleInfoW(langid as u32, LOCALE_SISO639LANGNAME, Some(&mut buf)) };
    if len > 1 {
        let end = (len as usize - 1).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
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
        _ => 0x0FFF,             // 调用点已按中日韩门控，此臂仅为穷尽性兜底
    };
    (mode & !allowed) == 0
}

/// 探测 IME 窗口的实际输入语言；None = 探测失败（超时或脏值），交调用方防抖
fn probe_ime_lang(ime_hwnd: HWND, primary: u16, base_code: LangCode) -> Option<LangCode> {
    // 必须保留 IMC_GETOPENSTATUS：微信英文态下 CONVERSIONMODE 仍带 NATIVE 位（CUAS 假镜像）
    if send_message_timeout(ime_hwnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0, IME_QUERY_TIMEOUT_MS)?
        == 0
    {
        return Some(LangCode::EN);
    }
    let conv = send_message_timeout(
        ime_hwnd,
        WM_IME_CONTROL,
        IMC_GETCONVERSIONMODE,
        0,
        IME_QUERY_TIMEOUT_MS,
    )? as u32;
    if !is_plausible_conversion_mode(primary, conv) {
        return None;
    }
    Some(if conv & IME_CMODE_NATIVE != 0 {
        base_code
    } else {
        LangCode::EN
    })
}
