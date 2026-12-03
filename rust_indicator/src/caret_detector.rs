//! 文本光标位置检测模块 - 多级检测策略


use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::CUIAutomation;
use windows::Win32::UI::Accessibility::IUIAutomation;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GUITHREADINFO, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::Interface;

// ============================================================================
// 常量定义
// ============================================================================

/// MSAA OBJID_CARET 常量
const OBJID_CARET: u32 = 0xFFFFFFF8u32;

/// accState 状态位：不可见
const STATE_SYSTEM_INVISIBLE: u32 = 0x8000;

/// IID_IAccessible GUID: {618736e0-3c3d-11cf-810c-00aa00389b71}
const IID_IACCESSIBLE: u128 = 0x618736e0_3c3d_11cf_810c_00aa00389b71;

// ============================================================================
// 类型定义
// ============================================================================

/// 光标位置信息 (x, y, height)
pub type CaretPos = (i32, i32, i32);

/// 检测来源
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionSource {
    GuiInfo,
    MsaaCaret,
    UiaSelection,
    UiaEmptyEdit,
    ImeComp,
    None,
}

impl DetectionSource {
    /// 从配置名解析（配置里用 snake_case）
    fn from_name(s: &str) -> Option<Self> {
        match s {
            "gui_info" => Some(DetectionSource::GuiInfo),
            "msaa_caret" => Some(DetectionSource::MsaaCaret),
            "uia_selection" => Some(DetectionSource::UiaSelection),
            "ime_comp" => Some(DetectionSource::ImeComp),
            "uia_empty_edit" => Some(DetectionSource::UiaEmptyEdit),
            _ => None,
        }
    }

    /// UIA 推断类来源：位置从可访问性树推断，可能把只读正文推断成有位置，
    /// 需过只读文档门控；gui_info/msaa_caret 报真实系统插入符，天然免疫
    pub fn is_uia_inferred(self) -> bool {
        matches!(self, DetectionSource::UiaSelection | DetectionSource::UiaEmptyEdit)
    }
}

// ============================================================================
// CaretDetector 实现
// ============================================================================

/// 文本光标检测器
pub struct CaretDetector {
    automation: Option<IUIAutomation>,
    pub last_source: DetectionSource,
    /// GuiInfo 位置保持：上次 GuiInfo 命中时的（焦点窗口，位置）。选中文字等
    /// 场景下应用会临时销毁系统插入符，GuiInfo 的「失明」是假阴性，同焦点
    /// 窗口内沿用最后位置。仅限 GuiInfo——MSAA/UIA 的 None 是真阴性（焦点
    /// 离开仍报旧位置的历史坑），对它们保持会把旧球冻结在原地
    last_gui_hold: Option<(HWND, CaretPos)>,
}

impl CaretDetector {
    /// 创建新的检测器
    pub fn new() -> Self {
        // 初始化 COM 和 UI Automation
        let automation = unsafe {
            // 初始化 COM (忽略错误，可能已经初始化)
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

            // 创建 UI Automation 实例
            CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()
        };

        Self {
            automation,
            last_source: DetectionSource::None,
            last_gui_hold: None,
        }
    }

    /// 当前焦点元素（UIA），拿不到返回 None
    fn focused_element(&self) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
        unsafe { self.automation.as_ref()?.GetFocusedElement().ok() }
    }

    /// 当前焦点窗口句柄（优先 GUITHREADINFO.hwndFocus，回退前台窗口）
    pub fn current_focus_hwnd(&self) -> usize {
        focus_hwnd().map_or(0, |h| h.0 as usize)
    }

    /// 可见性线（黑名单制）：只在确认焦点位于"不可输入的位置"时返回 true。
    /// 目前已知唯一误显示来源是浏览器网页正文——焦点元素是只读 Document
    /// （ValuePattern.IsReadOnly == true）；Word (_WwG) 无 ValuePattern，
    /// 须再查 TextPattern.DocumentRange 的 IsReadOnlyAttribute（实测为 false）。
    /// 其余类型（Edit、按钮、终端……）与任何查询失败都按不隐藏处理，默认显示。
    pub fn focus_is_readonly_document(&self) -> bool {
        use windows::Win32::UI::Accessibility::UIA_DocumentControlTypeId;
        let Some(focused) = self.focused_element() else {
            return false;
        };
        let is_document = (unsafe { focused.CurrentControlType() })
            .map_or(false, |t| t == UIA_DocumentControlTypeId);
        is_document && element_is_readonly(&focused)
    }

    /// 核心：按配置管线检测光标位置
    pub fn get_caret_pos(&mut self) -> Option<CaretPos> {
        self.detect()
    }

    /// 多级检测：按当前前台程序命中的 methods 顺序依次尝试（ime_comp 也是正式一员，
    /// 不列入 = 不启用；注入本身另受 [ime_comp] match/exclude 名单门控），
    /// 全败就做 GuiInfo 位置保持（假阴性补偿）
    fn detect(&mut self) -> Option<CaretPos> {
        let exe = crate::ime_switcher::foreground_exe().unwrap_or_default();
        for name in crate::config::caret_methods_for(&exe) {
            let Some(method) = DetectionSource::from_name(name) else { continue };
            let pos = match method {
                DetectionSource::GuiInfo => self.get_pos_via_gui_info(),
                DetectionSource::MsaaCaret => self.get_pos_via_msaa_caret(),
                DetectionSource::UiaSelection => self.get_pos_via_uia_selection(),
                DetectionSource::ImeComp => self.get_pos_via_ime_comp(),
                DetectionSource::UiaEmptyEdit => self.get_pos_via_uia_empty_edit(),
                DetectionSource::None => None,
            };
            if let Some(pos) = pos {
                self.last_source = method;
                // GuiInfo 命中记录保持点；其余来源 None 是真阴性证据，清掉旧点
                self.last_gui_hold = (method == DetectionSource::GuiInfo)
                    .then(|| focus_hwnd())
                    .flatten()
                    .map(|hwnd| (hwnd, pos));
                return Some(pos);
            }
        }

        // 全败：GuiInfo 假阴性补偿（见 last_gui_hold 字段注释）
        if let Some(pos) = self.hold_gui_caret() {
            self.last_source = DetectionSource::GuiInfo;
            return Some(pos);
        }

        self.last_source = DetectionSource::None;
        None
    }

    /// 位置保持判定：焦点窗口没变且焦点仍是可编辑元素时沿用最后位置；
    /// 窗口变了（真离开）、焦点落进只读 Document（同窗口内点到只读区）
    /// 或拿不到焦点窗口，都视为真失明，清空。只读复查是 UIA COM 调用，
    /// 只在 methods 全败的拍子上发生
    fn hold_gui_caret(&mut self) -> Option<CaretPos> {
        let (last_hwnd, pos) = self.last_gui_hold?;
        if focus_hwnd() == Some(last_hwnd) && !self.focus_is_readonly_document() {
            return Some(pos);
        }
        self.last_gui_hold = None;
        None
    }

    /// 通过 GetGUIThreadInfo 获取光标位置
    fn get_pos_via_gui_info(&self) -> Option<CaretPos> {
        unsafe {
            let mut gui_info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };

            if GetGUIThreadInfo(0, &mut gui_info).is_ok() {
                if !gui_info.hwndCaret.0.is_null() {
                    // Tk 等自管焦点的框架在非输入态切回窗口时,会在客户区 (0,0)
                    // 留一个 1x1 的占位 caret,这不是真实的文本插入点
                    let rc = &gui_info.rcCaret;
                    if rc.left == 0
                        && rc.top == 0
                        && rc.right - rc.left <= 1
                        && rc.bottom - rc.top <= 1
                    {
                        return None;
                    }
                    let pt = POINT {
                        x: gui_info.rcCaret.left,
                        y: gui_info.rcCaret.top,
                    };
                    // rcCaret 的高度是插入符位图高:有的程序(微信、Tk)只建 1x1 的
                    // 标记插入符,rcCaret.top 只是插入点顶部。行高取位图高与焦点
                    // 窗口字体行高中较大者(IME 候选框定位用的也是字体行高),
                    // Notepad++ 等报真实行高的不受影响。高度与坐标同空间,一并换算。
                    let (pt, caret_h) = crate::dpi::rect_to_physical(
                        gui_info.hwndCaret,
                        pt,
                        gui_info.rcCaret.bottom - gui_info.rcCaret.top,
                    );
                    let font_h = font_height(gui_info.hwndFocus).unwrap_or(caret_h);
                    // Listary 等程序的前台线程还养着一个隐藏/最小化的控制台
                    // 窗口（ConsoleWindowClass），conhost 为它维护的系统 caret
                    // 最小化时落到 (-32000,-31944) 占位坐标，rcCaret 尺寸正常
                    // （h=28），1x1 过滤拦不住，会冒充前台插入符压过后面的路。
                    // 不变量：真实插入符必在虚拟屏幕内（多屏负坐标也在其中），
                    // 屏幕外坐标一律视为非 caret
                    let (vx, vy) =
                        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
                    let (vw, vh) =
                        (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                    if pt.x < vx || pt.y < vy || pt.x >= vx + vw || pt.y >= vy + vh {
                        return None;
                    }
                    return Some((pt.x, pt.y, caret_h.max(font_h)));
                }
            }
        }
        None
    }

    /// 通过 MSAA OBJID_CARET 获取光标位置（VS Code 支持，浏览器不提供此对象）
    fn get_pos_via_msaa_caret(&mut self) -> Option<CaretPos> {
        use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
        use windows::core::GUID;
        use windows::core::VARIANT;

        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }

            // 使用模块级常量 IID_IACCESSIBLE
            let iid_iaccessible = GUID::from_u128(IID_IACCESSIBLE);

            // 尝试获取 OBJID_CARET 的 IAccessible 接口
            let mut p_acc: Option<IAccessible> = None;
            let result = AccessibleObjectFromWindow(
                hwnd,
                OBJID_CARET,
                &iid_iaccessible,
                &mut p_acc as *mut _ as *mut *mut std::ffi::c_void,
            );

            if result.is_err() {
                return None;
            } else if p_acc.is_none() {
                return None;
            }

            let acc = p_acc.unwrap();
            // 调用 accLocation 获取位置
            let mut x: i32 = 0;
            let mut y: i32 = 0;
            let mut w: i32 = 0;
            let mut h: i32 = 0;

            // CHILDID_SELF = VARIANT with VT_I4 value 0
            // 使用 from(0i32) 创建 VT_I4 类型的 VARIANT
            let var_child = VARIANT::from(0i32);

            match acc.accLocation(&mut x, &mut y, &mut w, &mut h, &var_child) {
                Ok(_) => {
                    // Chromium（VS Code/Electron）焦点离开文本后此对象仍报旧位置，
                    // 但会把自身标成 INVISIBLE——以状态位判定 caret 是否真的存在
                    let state = acc
                        .get_accState(&var_child)
                        .ok()
                        .and_then(|v| u32::try_from(&v).ok())
                        .unwrap_or(0);
                    let invisible = state & STATE_SYSTEM_INVISIBLE != 0;
                    if invisible || (x == 0 && y == 0) {
                        return None;
                    }
                    // 有选区时 caret 对象矩形覆盖整个选区（光标在选区末尾），取右缘
                    Some((x + w, y, h))
                }
                Err(_) => None,
            }
        }
    }

    /// 通过 UIA TextPattern 选区矩形获取光标位置（自绘控件兜底，如 Listary、WinUI）。
    /// 这类控件无系统光标：msaa_caret 对其恒报 INVISIBLE 零矩形；
    /// 而 TextPattern.GetSelection 无选区时提供方可能返回整段文本的矩形，
    /// 光标在文本末尾，故取右缘。
    /// Windows Terminal / WinUI 等按 UIA 规范把无选区报成光标处的退化区间，
    /// 规范要求退化区间包围盒为空——此时先向后扩成一个字符格取包围盒（NVDA 同款）；
    /// 若光标在文本末尾导致向后扩格为空，则将起点向前退 1 个字符取末格右缘。
    fn get_pos_via_uia_selection(&self) -> Option<CaretPos> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextPattern, IUIAutomationTextRange, TextPatternRangeEndpoint_Start,
            TextUnit_Character, UIA_TextPatternId,
        };

        /// 从包围盒 SAFEARRAY 取首段或末段 4 个 double（l,t,w,h），不足 4 个返回 None
        fn extract_rect(
            range: &IUIAutomationTextRange,
            prefer_last: bool,
        ) -> Option<(i32, i32, i32, i32)> {
            use windows::Win32::System::Ole::{
                SafeArrayAccessData, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
            };
            let rects = unsafe { range.GetBoundingRectangles() }.ok()?;
            let arr = unsafe { &*rects };
            let (lower, upper) = unsafe {
                (
                    SafeArrayGetLBound(arr, 1).ok()?,
                    SafeArrayGetUBound(arr, 1).ok()?,
                )
            };
            let len = (upper - lower + 1) as usize;
            if len < 4 {
                return None;
            }
            let mut p = std::ptr::null_mut();
            unsafe { SafeArrayAccessData(arr, &mut p) }.ok()?;
            let base = if prefer_last { (len / 4 - 1) * 4 } else { 0 };
            let rect = unsafe {
                let d = std::slice::from_raw_parts(p as *const f64, len);
                let r = (
                    d[base] as i32,
                    d[base + 1] as i32,
                    d[base + 2] as i32,
                    d[base + 3] as i32,
                );
                let _ = SafeArrayUnaccessData(arr);
                r
            };
            Some(rect)
        }

        let Some(focused) = self.focused_element() else {
            return None;
        };
        unsafe {
            let pattern = focused
                .GetCurrentPattern(UIA_TextPatternId)
                .ok()?
                .cast::<IUIAutomationTextPattern>()
                .ok()?;
            let selection = pattern.GetSelection().ok()?;
            if selection.Length().ok()? == 0 {
                return None;
            }
            let range: IUIAutomationTextRange = selection.GetElement(0).ok()?;
            if let Some((l, t, w, h)) = extract_rect(&range, true) {
                return Some((l + w, t, h));
            }

            let forward = range.Clone().ok()?;
            if forward.ExpandToEnclosingUnit(TextUnit_Character).is_ok() {
                if let Some((l, t, w, h)) = extract_rect(&forward, false) {
                    // 扩出的格子夹住光标的某一边：规范提供方(WT)格子从光标处起始，
                    // 左缘即插入点；微信(Qt)扩到光标前一个字符格，插入点在该格右缘
                    let diff = forward
                        .CompareEndpoints(
                            TextPatternRangeEndpoint_Start,
                            &range,
                            TextPatternRangeEndpoint_Start,
                        )
                        .ok()?;
                    return Some((if diff == 0 { l } else { l + w }, t, h));
                }
            }

            // 光标位于文本末尾时向后扩格为空（WinUI 搜索框/地址栏常见），
            // 将起点向前退 1 个字符并取最后一个包围盒的右缘
            let backward = range.Clone().ok()?;
            let moved = backward
                .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
                .ok()?;
            if moved < 0 {
                if let Some((l, t, w, h)) = extract_rect(&backward, true) {
                    return Some((l + w, t, h));
                }
            }
            None
        }
    }

    /// 空文档兜底：可编辑控件（Edit/Document 且非只读）在其余来源全部
    /// 拿不到位置时，报控件左上角。微信(Qt) 空输入框不通过任何接口
    /// 暴露光标——选区/GetCaretRange 扩格均空、无系统插入符（ImTip 同样
    /// 失灵）；有字后 uia_selection 已能取到字符格，本档只在空态补位。
    fn get_pos_via_uia_empty_edit(&self) -> Option<CaretPos> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextPattern, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
            UIA_TextPatternId,
        };

        let Some(focused) = self.focused_element() else {
            return None;
        };
        unsafe {
            let ctype = focused.CurrentControlType().ok()?;
            if ctype != UIA_EditControlTypeId && ctype != UIA_DocumentControlTypeId {
                return None;
            }
            // 只读正文（浏览器网页）不在其列；Word/contenteditable 等
            // 非只读 Document 在其余来源全空时同样补位到左上角
            if element_is_readonly(&focused) {
                return None;
            }
            // 若支持 TextPattern 且文档非空，说明只是选区矩形临时取不到（如 Word
            // 光标滚出视口），不应误报控件左上角
            if let Ok(tp) = focused
                .GetCurrentPattern(UIA_TextPatternId)
                .and_then(|p| p.cast::<IUIAutomationTextPattern>())
            {
                if let Ok(text) = tp.DocumentRange().and_then(|r| r.GetText(2)) {
                    let s = text.to_string();
                    if !s.trim_matches('\r').is_empty() {
                        return None;
                    }
                }
            }
            let rect = focused.CurrentBoundingRectangle().ok()?;
            // 行高取焦点窗口字体行高；自绘窗口（如 Qt）退到系统 UI 字体行高
            let mut gi = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let height = GetGUIThreadInfo(0, &mut gi)
                .ok()
                .and_then(|_| font_height(gi.hwndFocus))
                .unwrap_or(20);
            // 边距按微信空输入框实测调定（2026-11-29）：x 无边距，y +8（96 DPI
            // 逻辑像素，按所在屏 DPI 缩放）。
            // 第二个应用需要不同边距时再考虑做进配置
            let scale = crate::dpi::monitor_dpi(rect.left, rect.top) as f32 / 96.0;
            Some((rect.left, rect.top + (8.0 * scale).round() as i32, height))
        }
    }

    /// 注入路（ime_comp）：进程内 IME 组合窗位置。
    /// - 若应用通过 CANDIDATEFORM 给出比组合窗更靠下的行底（如 ArcMD）：
    ///   `raw.2 = Some(cand_y - y)`，此时 `raw.(0,1)` 即行顶，直接连同真实行高换算；
    /// - 否则（如 GPUI/Zed，`cand_y == y`）：`raw.2 = None`，`raw.1` 为行垂直中心，
    ///   减半个焦点窗口字体行高对齐其余各路的 (top, height) 语义。
    /// 换算复用 dpi.rs：物理 = 焦点窗口客户区物理原点 + 偏移 × 缩放。
    /// 窗口句柄优先取 GUITHREADINFO.hwndFocus（适配多子窗口 Win32/D2D 应用），
    /// 拿不到再退回 GetForegroundWindow（单窗口自绘如 GPUI/Zed 两者相同）。
    fn get_pos_via_ime_comp(&self) -> Option<CaretPos> {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        unsafe {
            let hwnd = focus_hwnd()?;
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let (raw_x, raw_y, line_h) = crate::ime_comp::comp_pos(hwnd, pid)?;
            let (pos, h) = match line_h {
                Some(raw_h) => {
                    let (pt, h) =
                        crate::dpi::rect_to_physical(hwnd, POINT { x: raw_x, y: raw_y }, raw_h);
                    ((pt.x, pt.y), h)
                }
                None => {
                    let (pt, _) =
                        crate::dpi::rect_to_physical(hwnd, POINT { x: raw_x, y: raw_y }, 0);
                    let h = font_height(hwnd).unwrap_or(20);
                    ((pt.x, pt.y - h / 2), h)
                }
            };
            crate::ime_comp::dlog(format!(
                "[ime_comp] 命中 hwnd=0x{:x} 客户区=({raw_x},{raw_y}) 物理=({},{}) 行高={h} cand_h={line_h:?}",
                hwnd.0 as usize, pos.0, pos.1
            ));
            Some((pos.0, pos.1, h))
        }
    }
}

/// 当前前台焦点窗口句柄：优先取 GUITHREADINFO.hwndFocus（多子窗口应用），
/// 拿不到再退回 GetForegroundWindow（单窗口自绘应用）。两者皆空返回 None。
fn focus_hwnd() -> Option<HWND> {
    unsafe {
        let mut gi = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let hwnd = if GetGUIThreadInfo(0, &mut gi).is_ok() && !gi.hwndFocus.0.is_null() {
            gi.hwndFocus
        } else {
            GetForegroundWindow()
        };
        // GetForegroundWindow 是外部边界，可返回 null
        (!hwnd.0.is_null()).then_some(hwnd)
    }
}

impl Default for CaretDetector {
    fn default() -> Self {
        Self::new()
    }
}

/// 窗口字体的行高。返回**物理像素**高度,调用方不得再缩放。窗口未设置字体
/// (自绘框架)时用系统 UI 字体(NONCLIENTMETRICS.lfMessageFont,即 tkinter
/// 默认字体对应的 Segoe UI)。
fn font_height(hwnd: HWND) -> Option<i32> {
    use windows::Win32::Graphics::Gdi::{
        CreateFontIndirectW, DeleteObject, GetDC, GetTextMetricsW, ReleaseDC, SelectObject, HFONT,
        TEXTMETRICW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        SystemParametersInfoW, WM_GETFONT,
    };

    unsafe {
        let font = SendMessageW(hwnd, WM_GETFONT, None, None);
        // WM_GETFONT 返回 0(自绘窗口)时需自建字体,用完必须删除,
        // 否则每 10ms 泄漏一个 GDI 对象,约 100 秒顶满进程上限
        let (hfont, created): (HFONT, bool) = if font.0 != 0 {
            (HFONT(font.0 as *mut _), false)
        } else {
            let mut ncm = NONCLIENTMETRICSW::default();
            ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                ncm.cbSize,
                Some(&mut ncm as *mut _ as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .ok()?;
            (
                HFONT(CreateFontIndirectW(&ncm.lfMessageFont).0),
                true,
            )
        };
        let hdc = GetDC(hwnd);
        let old = SelectObject(hdc, hfont);
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(hdc, &mut tm).as_bool();
        SelectObject(hdc, old);
        ReleaseDC(hwnd, hdc);
        if created {
            let _ = DeleteObject(hfont);
        }
        if !ok {
            return None;
        }
        // 两条路径的度量基准不同,统一换算成物理高度后返回,调用方不再缩放:
        // - WM_GETFONT:字体随目标窗口,度量在窗口坐标空间,按窗口基准 DPI 换算
        // - 兜底:NONCLIENTMETRICS 基准是系统 DPI(本进程 PMv2 拿到的值按系统
        //   DPI 报;微信 Qt 等自绘窗口 WM_GETFONT 返回 0 走此路)。不换算时行高
        //   虚大(168 基准报 28,96 DPI 屏上真实行高 19),指示点被顶到行底之下
        if created {
            let sys = GetDpiForSystem();
            let dpi = crate::dpi::window_monitor_dpi(hwnd);
            return Some((tm.tmHeight as f32 * dpi as f32 / sys.max(96) as f32).round() as i32);
        }
        Some((tm.tmHeight as f32 * crate::dpi::dpi_scale(hwnd)).round() as i32)
    }
}

/// 判断 UIA 元素是否只读：
/// 1. 优先查 ValuePattern.IsReadOnly（浏览器网页正文返回 true，普通输入框返回 false）；
/// 2. 无 ValuePattern 时（如 Word `_WwG`）查 TextPattern.DocumentRange 的 IsReadOnlyAttribute；
/// 3. 均无或不支持（返回 ReservedNotSupportedValue）则按只读兜底，避免未知控件误显示。
fn element_is_readonly(el: &windows::Win32::UI::Accessibility::IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::{
        IUIAutomationTextPattern, IUIAutomationValuePattern, UIA_IsReadOnlyAttributeId,
        UIA_TextPatternId, UIA_ValuePatternId,
    };
    unsafe {
        if let Ok(vp) = el
            .GetCurrentPattern(UIA_ValuePatternId)
            .and_then(|p| p.cast::<IUIAutomationValuePattern>())
        {
            return matches!(vp.CurrentIsReadOnly(), Ok(ro) if ro.as_bool());
        }
        if let Ok(tp) = el
            .GetCurrentPattern(UIA_TextPatternId)
            .and_then(|p| p.cast::<IUIAutomationTextPattern>())
        {
            if let Ok(ro) = tp
                .DocumentRange()
                .and_then(|r| r.GetAttributeValue(UIA_IsReadOnlyAttributeId))
                .and_then(|v| bool::try_from(&v))
            {
                return ro;
            }
        }
        true
    }
}
