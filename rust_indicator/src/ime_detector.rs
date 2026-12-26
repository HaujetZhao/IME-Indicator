//! 输入语言与 IME 状态探测模块
//!
//! 两层解耦：
//! 1. ForegroundSnapshot.langid + GetLocaleInfoW(LOCALE_SISO639LANGNAME) 提取标准 ISO 639-1 语言码；
//! 2. 对中日韩（zh/ja/ko）等带 IME 状态的布局，再通过 ImmGetDefaultIMEWnd + WM_IME_CONTROL
//!    区分原生输入态与英文态（英文态统一归为 "en"），并保留 IMC_GETOPENSTATUS 检查以规避
//!    微信等应用下的 CUAS 假镜像问题（open==0 仍带 NATIVE 位）。
//!    open 恒为 0 却由 CONVERSIONMODE 控制中英的 IME（小狼毫等），在观测到 open==0 期间
//!    NATIVE 位翻转后改按 conv 判定，直到 open 恢复为 1 或切换窗口/布局后重置。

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
    /// open==0 时是否已由 CONVERSIONMODE 接管判定（观测到 NATIVE 位翻转后置位）
    conv_takeover: bool,
    /// open==0 期间上一拍的 NATIVE 位，用于观测翻转
    last_native: Option<bool>,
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
            conv_takeover: false,
            last_native: None,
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

        // 前台窗口/布局变化时，防抖与「conv 接管」状态一并重置，再探测本拍
        let fore_key = ctx.fore.0 as usize;
        if self.last_fore != fore_key || self.last_langid != ctx.langid {
            self.last_fore = fore_key;
            self.last_langid = ctx.langid;
            self.last_good = None;
            self.failures = 0;
            self.conv_takeover = false;
            self.last_native = None;
        }

        let probed = match probe_ime_state(ctx) {
            Some(state) => self.resolve_state(state, base_code),
            None => None,
        };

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

    /// 把一拍原始状态解析为语言码：
    /// open==1 按 conv 判定；open==0 默认英文（微信 CUAS 假镜像），
    /// 但在 open 持续为 0 期间观测到 NATIVE 位翻转，说明该 IME 由 conv 控制中英（小狼毫），
    /// 此后改按 conv 判定，直到 open 恢复为 1 或窗口/布局切换（由 detect 重置）。
    fn resolve_state(&mut self, state: ImeState, base_code: LangCode) -> Option<LangCode> {
        let native = state.conv.map(|m| m & IME_CMODE_NATIVE != 0);
        if state.open {
            self.conv_takeover = false;
            self.last_native = None;
            return lang_from_state(state, base_code);
        }
        let Some(native) = native else {
            return if self.conv_takeover {
                None
            } else {
                Some(LangCode::EN)
            };
        };
        if self.last_native.is_some_and(|prev| prev != native) {
            self.conv_takeover = true;
        }
        self.last_native = Some(native);
        Some(native_code(self.conv_takeover && native, base_code))
    }
}

/// 无跨拍状态判定：open==1 按 conv 的 NATIVE 位，open==0 判英文（CUAS 假镜像默认）
fn lang_from_state(state: ImeState, base_code: LangCode) -> Option<LangCode> {
    if !state.open {
        return Some(LangCode::EN);
    }
    Some(native_code(state.conv? & IME_CMODE_NATIVE != 0, base_code))
}

/// NATIVE 位为真取基础语言码，否则英文
fn native_code(native: bool, base_code: LangCode) -> LangCode {
    if native {
        base_code
    } else {
        LangCode::EN
    }
}

/// 探测快照对应的 IME 原始状态：无 IME 窗口返回 None
fn probe_ime_state(ctx: &ForegroundSnapshot) -> Option<ImeState> {
    let ime_hwnd = ctx.default_ime_wnd();
    if ime_hwnd.0.is_null() {
        return None;
    }
    read_ime_state(ime_hwnd, ctx.primary_lang)
}

/// 无缓存、无防抖地探测一次快照的真实语言；供延迟执行前确认（按键翻转一次错误就不可恢复）。
/// open==0 一律判英文：本函数无跨拍状态，无法观测 conv 翻转。
pub fn probe_lang(ctx: &ForegroundSnapshot) -> Option<LangCode> {
    let base_code = langid_to_code(ctx.langid);
    if !is_cjk_layout(ctx.primary_lang) {
        return Some(base_code);
    }
    let state = probe_ime_state(ctx)?;
    lang_from_state(state, base_code)
}

/// 一拍 IME 原始状态：open 必须读到，conv 读失败或脏值时为 None
struct ImeState {
    open: bool,
    conv: Option<u32>,
}

/// 读取一拍 IME 窗口状态；open==1 时 conv 不合法视为探测失败（交防抖），
/// open==0 时 conv 仅用于翻转观测，缺失不改变默认英文判定。
fn read_ime_state(ime_hwnd: HWND, primary: u16) -> Option<ImeState> {
    let open =
        send_message_timeout(ime_hwnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0, IME_QUERY_TIMEOUT_MS)?
            != 0;
    let conv = send_message_timeout(
        ime_hwnd,
        WM_IME_CONTROL,
        IMC_GETCONVERSIONMODE,
        0,
        IME_QUERY_TIMEOUT_MS,
    )
    .map(|v| v as u32)
    .filter(|&m| is_plausible_conversion_mode(primary, m));
    if open && conv.is_none() {
        return None;
    }
    Some(ImeState { open, conv })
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

/// 脏值白名单校验：部分 IME 焦点切换瞬间会返回溢出未定义位的脏值，
/// 不在本语言合法位集内的一律判脏，交调用方的防抖层兜底。
/// 小狼毫 0.18.0（纯 TSF）等中文 IME 常驻返回 ROMAN/CHARCODE/NOCONVERSION/EUDC/FIXED 等标准位
/// （如 0x0C10/0x0C11、0x0CA1、0x0700/0x0701、0x0581、0x00A0），故中文放宽至全部已定义位（不含保留位 0x0004）。
fn is_plausible_conversion_mode(primary_lang: u16, mode: u32) -> bool {
    // 常见合法转换位：NATIVE(0x1) | KATAKANA(0x2) | FULLSHAPE(0x8) | ROMAN(0x10) |
    // CHARCODE(0x20) | HANJACONVERT(0x40) | SOFTKBD(0x80) | NOCONVERSION(0x100) |
    // EUDC(0x200) | SYMBOL(0x400) | FIXED(0x800)
    let allowed: u32 = match primary_lang {
        LANG_CHINESE => 0x0FFB,  // 全部标准 IME_CMODE_* 位（排除未定义位 0x0004 与高位脏值）
        LANG_KOREAN => 0x0049,   // NATIVE | FULLSHAPE | HANJACONVERT
        LANG_JAPANESE => 0x001B, // NATIVE | KATAKANA | FULLSHAPE | ROMAN
        _ => 0x0FFF,             // 调用点已按中日韩门控，此臂仅为穷尽性兜底
    };
    (mode & !allowed) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(open: bool, conv: Option<u32>) -> ImeState {
        ImeState { open, conv }
    }

    /// 小狼毫类 IME：open 恒 0、由 conv 控制中英。首拍无法与假镜像区分，
    /// 观测到 NATIVE 位翻转后接管判定。
    #[test]
    fn open_zero_takeover_after_native_flip() {
        let mut d = ImeDetector::new();
        // 中文态：open==0 且 conv 带 NATIVE，首拍仍判英文
        assert_eq!(
            d.resolve_state(state(false, Some(0x401)), LangCode::ZH),
            Some(LangCode::EN)
        );
        // 切英文：NATIVE 位翻转 → 接管，判英文
        assert_eq!(
            d.resolve_state(state(false, Some(0x400)), LangCode::ZH),
            Some(LangCode::EN)
        );
        // 再切回中文：按 conv 判 zh
        assert_eq!(
            d.resolve_state(state(false, Some(0x401)), LangCode::ZH),
            Some(LangCode::ZH)
        );
    }

    /// 微信类假镜像：open==1 恢复后接管状态复位，之后 open==0 重新从默认英文开始
    #[test]
    fn open_one_resets_takeover() {
        let mut d = ImeDetector::new();
        d.resolve_state(state(false, Some(0x401)), LangCode::ZH);
        d.resolve_state(state(false, Some(0x400)), LangCode::ZH);
        assert!(d.conv_takeover);
        // open 恢复 → 复位并按 conv 判定
        assert_eq!(
            d.resolve_state(state(true, Some(0x401)), LangCode::ZH),
            Some(LangCode::ZH)
        );
        assert!(!d.conv_takeover);
        // 再次 open==0：不沿用旧观测
        assert_eq!(
            d.resolve_state(state(false, Some(0x401)), LangCode::ZH),
            Some(LangCode::EN)
        );
    }

    /// 微信假镜像：open==0 期间从未翻转，始终判英文
    #[test]
    fn stale_conv_never_takes_over() {
        let mut d = ImeDetector::new();
        for _ in 0..10 {
            assert_eq!(
                d.resolve_state(state(false, Some(0x401)), LangCode::ZH),
                Some(LangCode::EN)
            );
        }
    }

    /// conv 读不到：未接管时按旧行为判英文，接管后交防抖
    #[test]
    fn missing_conv_falls_back() {
        let mut d = ImeDetector::new();
        assert_eq!(
            d.resolve_state(state(false, None), LangCode::ZH),
            Some(LangCode::EN)
        );
        d.resolve_state(state(false, Some(0x401)), LangCode::ZH);
        d.resolve_state(state(false, Some(0x400)), LangCode::ZH);
        assert!(d.conv_takeover);
        assert_eq!(d.resolve_state(state(false, None), LangCode::ZH), None);
        assert_eq!(d.resolve_state(state(true, None), LangCode::ZH), None);
    }

    /// 小狼毫 0.18.0（纯 TSF）实测常驻带 ROMAN/CHARCODE/NOCONVERSION/EUDC/FIXED 等标准位
    #[test]
    fn chinese_conversion_mode_accepts_standard_flags_and_rejects_garbage() {
        for valid in [0x0C10, 0x0C11, 0x0CA1, 0x0700, 0x0701, 0x0581, 0x0D00, 0x00A0, 0x0100, 0x0001] {
            assert!(
                is_plausible_conversion_mode(LANG_CHINESE, valid),
                "expected 0x{valid:X} to be accepted"
            );
        }
        for invalid in [0x0004, 0x1000, 0x1001, 0xFFFF, u32::MAX] {
            assert!(
                !is_plausible_conversion_mode(LANG_CHINESE, invalid),
                "expected 0x{invalid:X} to be rejected"
            );
        }
    }

    /// 放宽中文白名单后，open==1 且带高位标准位时应能正确追踪 NATIVE 翻转
    #[test]
    fn open_one_tracks_native_with_extended_chinese_flags() {
        let mut d = ImeDetector::new();
        assert_eq!(
            d.resolve_state(state(true, Some(0x0C11)), LangCode::ZH),
            Some(LangCode::ZH)
        );
        assert_eq!(
            d.resolve_state(state(true, Some(0x0C10)), LangCode::ZH),
            Some(LangCode::EN)
        );
        assert_eq!(
            d.resolve_state(state(true, Some(0x0701)), LangCode::ZH),
            Some(LangCode::ZH)
        );
        assert_eq!(
            d.resolve_state(state(true, Some(0x0700)), LangCode::ZH),
            Some(LangCode::EN)
        );
    }
}
