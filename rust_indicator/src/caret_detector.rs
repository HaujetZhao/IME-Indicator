//! 文本光标位置检测模块 - 多级检测策略与只读门控收口

use std::time::Instant;

use log::{debug, log_enabled, Level};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId, GUITHREADINFO,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_GETFONT,
};

use crate::ime_comp::{ImeCompClient, ImeCompPos};
use crate::logger::{dlog, log_slow, log_slow_detail};
use crate::win_ctx::{send_message_timeout, ForegroundSnapshot};

/// MSAA OBJID_CARET 常量
const OBJID_CARET: u32 = 0xFFFFFFF8u32;

/// accState 状态位：不可见
const STATE_SYSTEM_INVISIBLE: u32 = 0x8000;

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
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "gui_info" => Some(DetectionSource::GuiInfo),
            "msaa_caret" => Some(DetectionSource::MsaaCaret),
            "uia_selection" => Some(DetectionSource::UiaSelection),
            "ime_comp" => Some(DetectionSource::ImeComp),
            "uia_empty_edit" => Some(DetectionSource::UiaEmptyEdit),
            _ => None,
        }
    }

    /// 转为配置名（与 `from_name` 互逆）
    pub fn as_str(&self) -> &'static str {
        match self {
            DetectionSource::GuiInfo => "gui_info",
            DetectionSource::MsaaCaret => "msaa_caret",
            DetectionSource::UiaSelection => "uia_selection",
            DetectionSource::ImeComp => "ime_comp",
            DetectionSource::UiaEmptyEdit => "uia_empty_edit",
            DetectionSource::None => "none",
        }
    }

    /// UIA 推断类来源：位置从可访问性树推断，可能把只读正文推断成有位置，
    /// 需过只读文档门控；gui_info/msaa_caret 报真实系统插入符，天然免疫
    fn is_uia_inferred(self) -> bool {
        matches!(
            self,
            DetectionSource::UiaSelection | DetectionSource::UiaEmptyEdit
        )
    }
}

/// 单拍光标探测完整结果（对调用方隐藏探测来源与只读门控内部规则）
#[derive(Debug, Clone, Copy)]
pub struct CaretProbe {
    pub pos: Option<CaretPos>,
    pub source: DetectionSource,
    pub readonly_doc: bool,
    pub focus_hwnd: Option<HWND>,
}

impl CaretProbe {
    /// 处于可编辑输入位置时的坐标（位置有效且不在只读文档中）
    pub fn editable_pos(&self) -> Option<CaretPos> {
        (!self.readonly_doc).then_some(self.pos).flatten()
    }

    /// 处于可编辑输入位置时的焦点句柄
    pub fn editable_focus(&self) -> Option<HWND> {
        if self.editable_pos().is_some() {
            self.focus_hwnd
        } else {
            None
        }
    }
}

/// 文本光标检测器（检测线程独占持有，管理 UIA COM 与 `ImeCompClient` 生命周期）
pub struct CaretDetector {
    com_initialized: bool,
    automation: Option<IUIAutomation>,
    ime_comp: ImeCompClient,
    /// GuiInfo 位置保持：上次 GuiInfo 命中时的（焦点窗口，位置）。选中文字等
    /// 场景下应用会临时销毁系统插入符，GuiInfo 的「失明」是假阴性，同焦点
    /// 窗口内沿用最后位置。仅限 GuiInfo——MSAA/UIA 的 None 是真阴性（焦点
    /// 离开仍报旧位置的历史坑），对它们保持会把旧球冻结在原地
    last_gui_hold: Option<(HWND, CaretPos)>,
}

impl Drop for CaretDetector {
    fn drop(&mut self) {
        self.automation = None;
        if self.com_initialized {
            unsafe { CoUninitialize() };
        }
    }
}

impl CaretDetector {
    pub fn new(dll_dir: std::path::PathBuf) -> Self {
        let (com_initialized, automation, class, timeout_ok) = unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            // 优先 CUIAutomation8 以支持配置短事务超时（默认 20s 会拖死检测线程）
            let mut class = "none";
            let mut timeout_ok = false;
            let auto: Option<IUIAutomation> = CoCreateInstance::<_, IUIAutomation>(
                &CUIAutomation8,
                None,
                CLSCTX_ALL,
            )
            .ok()
            .inspect(|a| {
                class = "CUIAutomation8";
                if let Ok(a2) = a.cast::<IUIAutomation2>() {
                    timeout_ok = a2.SetTransactionTimeout(300).is_ok();
                }
            })
            .or_else(|| {
                let a = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok();
                if a.is_some() {
                    class = "CUIAutomation";
                }
                a
            });
            (com_ok, auto, class, timeout_ok)
        };
        debug!(
            "[uia] 客户端初始化 com_ok={com_initialized} 实现={class} 事务超时300ms={timeout_ok} 对象={}",
            automation.is_some()
        );

        Self {
            com_initialized,
            automation,
            ime_comp: ImeCompClient::new(dll_dir),
            last_gui_hold: None,
        }
    }

    /// 仅探测位置（供 B 段 50ms 追踪刷新使用，无需重跑只读文档外部日志）
    pub fn detect_pos(
        &mut self,
        snap: Option<&ForegroundSnapshot>,
        methods: &[DetectionSource],
        ime_comp_allowed: bool,
    ) -> Option<CaretPos> {
        self.probe(snap, methods, ime_comp_allowed).editable_pos()
    }

    /// 单拍完整探测：按传入管线顺序依次尝试，并内聚完成假阴性保持与只读文档门控
    pub fn probe(
        &mut self,
        snap: Option<&ForegroundSnapshot>,
        methods: &[DetectionSource],
        ime_comp_allowed: bool,
    ) -> CaretProbe {
        let Some(snap) = snap else {
            self.last_gui_hold = None;
            return CaretProbe {
                pos: None,
                source: DetectionSource::None,
                readonly_doc: false,
                focus_hwnd: None,
            };
        };

        // 单拍内缓存 UIA 焦点元素，避免 uia_selection / uia_empty_edit / 只读门控重复跨进程查找
        let mut cached_focus: Option<Option<IUIAutomationElement>> = None;

        for &method in methods {
            let started = Instant::now();
            let pos = match method {
                DetectionSource::GuiInfo => self.get_pos_via_gui_info(snap),
                DetectionSource::MsaaCaret => self.get_pos_via_msaa_caret(snap),
                DetectionSource::UiaSelection => {
                    self.get_pos_via_uia_selection(&mut cached_focus)
                }
                DetectionSource::ImeComp => self.get_pos_via_ime_comp(snap, ime_comp_allowed),
                DetectionSource::UiaEmptyEdit => {
                    self.get_pos_via_uia_empty_edit(snap, &mut cached_focus)
                }
                DetectionSource::None => None,
            };
            log_slow_detail(
                "方法",
                started,
                || format!("来源={} 命中={}", method.as_str(), pos.is_some()),
            );
            if let Some(pos) = pos {
                self.last_gui_hold = (method == DetectionSource::GuiInfo)
                    .then_some((snap.focus_hwnd, pos));
                // 只读文档门控：仅约束 UIA 推断类来源，gui_info/msaa_caret 报真实系统插入符不受限
                let readonly_doc = method.is_uia_inferred()
                    && self.is_focused_readonly_document(&mut cached_focus);
                return CaretProbe {
                    pos: Some(pos),
                    source: method,
                    readonly_doc,
                    focus_hwnd: Some(snap.focus_hwnd),
                };
            }
        }

        // 全败：GuiInfo 假阴性补偿
        if let Some(pos) = self.hold_gui_caret(snap, &mut cached_focus) {
            return CaretProbe {
                pos: Some(pos),
                source: DetectionSource::GuiInfo,
                readonly_doc: false,
                focus_hwnd: Some(snap.focus_hwnd),
            };
        }

        CaretProbe {
            pos: None,
            source: DetectionSource::None,
            readonly_doc: false,
            focus_hwnd: Some(snap.focus_hwnd),
        }
    }

    fn focused_element<'a>(
        &self,
        cache: &'a mut Option<Option<IUIAutomationElement>>,
    ) -> Option<&'a IUIAutomationElement> {
        let entry = cache.get_or_insert_with(|| unsafe {
            let started = Instant::now();
            let focused = self.automation.as_ref()?.GetFocusedElement().ok();
            log_slow("GetFocusedElement", started);
            focused
        });
        entry.as_ref()
    }

    /// 黑名单制只读文档门控：仅在明确确认焦点为只读 Document 时返回 `true`，查询失败默认返回 `false`
    fn is_focused_readonly_document(
        &self,
        cache: &mut Option<Option<IUIAutomationElement>>,
    ) -> bool {
        use windows::Win32::UI::Accessibility::UIA_DocumentControlTypeId;
        let Some(focused) = self.focused_element(cache) else {
            return false;
        };
        let is_document = (unsafe { focused.CurrentControlType() }) == Ok(UIA_DocumentControlTypeId);
        is_document && element_is_readonly(focused, false)
    }

    /// 位置保持判定：焦点窗口没变且未落入只读 Document 时沿用最后位置
    fn hold_gui_caret(
        &mut self,
        snap: &ForegroundSnapshot,
        cache: &mut Option<Option<IUIAutomationElement>>,
    ) -> Option<CaretPos> {
        let (last_hwnd, pos) = self.last_gui_hold?;
        if snap.focus_hwnd == last_hwnd && !self.is_focused_readonly_document(cache) {
            return Some(pos);
        }
        self.last_gui_hold = None;
        None
    }

    /// 通过 GetGUIThreadInfo 获取光标位置
    fn get_pos_via_gui_info(&self, snap: &ForegroundSnapshot) -> Option<CaretPos> {
        unsafe {
            let mut gui_info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };

            if GetGUIThreadInfo(snap.tid, &mut gui_info).is_ok() && !gui_info.hwndCaret.0.is_null() {
                let rc = &gui_info.rcCaret;
                if rc.right < rc.left || rc.bottom < rc.top {
                    return None;
                }
                // Tk 等自管焦点的框架在非输入态切回窗口时，会在客户区 (0,0) 留一个 1x1 占位 caret
                if rc.left == 0 && rc.top == 0 && rc.right - rc.left <= 1 && rc.bottom - rc.top <= 1 {
                    return None;
                }
                let pt = POINT { x: rc.left, y: rc.top };
                let raw_h = rc.bottom - rc.top;
                let (pt, caret_h) = crate::dpi::rect_to_physical(gui_info.hwndCaret, pt, raw_h);
                let font_hwnd = if !gui_info.hwndFocus.0.is_null() {
                    gui_info.hwndFocus
                } else {
                    gui_info.hwndCaret
                };
                let font_h = font_height(font_hwnd).unwrap_or(caret_h);

                // 过滤最小化/隐藏窗口（如 ConsoleWindowClass）落到 (-32000,-31944) 的占位 caret
                if !in_virtual_screen(pt.x, pt.y) {
                    return None;
                }
                return Some((pt.x, pt.y, caret_h.max(font_h).max(1)));
            }
        }
        None
    }

    /// 通过 MSAA OBJID_CARET 获取光标位置（VS Code 支持，浏览器不提供此对象）
    fn get_pos_via_msaa_caret(&self, snap: &ForegroundSnapshot) -> Option<CaretPos> {
        use windows::core::VARIANT;
        use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};

        unsafe {
            let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
            let result = AccessibleObjectFromWindow(
                snap.fore,
                OBJID_CARET,
                &IAccessible::IID,
                &mut raw,
            );
            if result.is_err() || raw.is_null() {
                return None;
            }
            let acc = IAccessible::from_raw(raw);

            let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
            let var_child = VARIANT::from(0i32);
            if acc.accLocation(&mut x, &mut y, &mut w, &mut h, &var_child).is_err() {
                return None;
            }
            if w < 0 || h < 0 || (w == 0 && h == 0) {
                return None;
            }
            // Chromium（VS Code/Electron）焦点离开文本后标成 INVISIBLE，以此判定是否真存在
            let state = acc
                .get_accState(&var_child)
                .ok()
                .and_then(|v| u32::try_from(&v).ok())
                .unwrap_or(0);
            if state & STATE_SYSTEM_INVISIBLE != 0 || (x == 0 && y == 0) {
                return None;
            }
            let right_x = x.saturating_add(w);
            if !in_virtual_screen(right_x, y) {
                return None;
            }
            Some((right_x, y, h.max(1)))
        }
    }

    /// 通过 UIA TextPattern 选区矩形获取光标位置（自绘控件兜底，如 Listary、WinUI）
    fn get_pos_via_uia_selection(
        &self,
        cache: &mut Option<Option<IUIAutomationElement>>,
    ) -> Option<CaretPos> {
        use windows::Win32::System::Com::SAFEARRAY;
        use windows::Win32::System::Ole::{
            SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
            SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
        };
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextPattern, IUIAutomationTextRange, TextPatternRangeEndpoint_Start,
            TextUnit_Character, UIA_TextPatternId,
        };

        struct SafeArrayGuard {
            ptr: *mut SAFEARRAY,
            locked: bool,
        }
        impl Drop for SafeArrayGuard {
            fn drop(&mut self) {
                if !self.ptr.is_null() {
                    unsafe {
                        if self.locked {
                            let _ = SafeArrayUnaccessData(self.ptr);
                        }
                        let _ = SafeArrayDestroy(self.ptr);
                    }
                }
            }
        }

        fn extract_rect(
            range: &IUIAutomationTextRange,
            prefer_last: bool,
        ) -> Option<(i32, i32, i32, i32)> {
            let started = Instant::now();
            let rects = unsafe { range.GetBoundingRectangles() }
                .inspect_err(|err| {
                    log_slow_detail(
                        "uia_selection.GetBoundingRectangles 失败",
                        started,
                        || format!("err={err:?}"),
                    )
                })
                .ok()?;
            if rects.is_null() {
                return None;
            }
            let mut guard = SafeArrayGuard {
                ptr: rects,
                locked: false,
            };
            unsafe {
                if SafeArrayGetDim(rects) != 1
                    || SafeArrayGetElemsize(rects) != std::mem::size_of::<f64>() as u32
                {
                    return None;
                }
                let lower = SafeArrayGetLBound(rects, 1).ok()?;
                let upper = SafeArrayGetUBound(rects, 1).ok()?;
                let count = (upper as i64) - (lower as i64) + 1;
                if count < 4 {
                    return None;
                }
                let len = count as usize;
                log_slow_detail(
                    "uia_selection.GetBoundingRectangles",
                    started,
                    || format!("矩形数={}", len / 4),
                );

                let mut p = std::ptr::null_mut();
                SafeArrayAccessData(rects, &mut p).ok()?;
                if p.is_null() {
                    return None;
                }
                guard.locked = true;

                let base = if prefer_last { (len / 4 - 1) * 4 } else { 0 };
                let d = std::slice::from_raw_parts(p as *const f64, len);
                let vals = &d[base..base + 4];
                if !vals.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let (l, t, w, h) = (
                    vals[0] as i32,
                    vals[1] as i32,
                    vals[2] as i32,
                    vals[3] as i32,
                );
                if w < 0 || h < 0 || (w == 0 && h == 0) {
                    return None;
                }
                Some((l, t, w, h))
            }
        }

        let focused = self.focused_element(cache)?;
        // 身份字段只在 debug 级别查询，平时省掉三趟跨进程属性读取；dlog 按内容变化去重
        if log_enabled!(Level::Debug) {
            unsafe {
                if let (Ok(pid), Ok(ct), Ok(cls)) = (
                    focused.CurrentProcessId(),
                    focused.CurrentControlType(),
                    focused.CurrentClassName(),
                ) {
                    dlog(format!(
                        "[uia] 焦点元素 pid={pid} 类型=0x{:x} 类名={}",
                        ct.0,
                        cls.to_string()
                    ));
                }
            }
        }
        unsafe {
            let started = Instant::now();
            let pattern_res = focused.GetCurrentPattern(UIA_TextPatternId);
            log_slow("uia_selection.GetCurrentPattern", started);
            let pattern = pattern_res
                .ok()?
                .cast::<IUIAutomationTextPattern>()
                .ok()?;

            let started = Instant::now();
            let selection_res = pattern.GetSelection();
            log_slow("uia_selection.GetSelection", started);
            let selection = selection_res.ok()?;

            let started = Instant::now();
            let len_res = selection.Length();
            log_slow("uia_selection.Length", started);
            if len_res.ok()? == 0 {
                return None;
            }

            let started = Instant::now();
            let range_res = selection.GetElement(0);
            log_slow("uia_selection.GetElement", started);
            let range: IUIAutomationTextRange = range_res.ok()?;
            if let Some((l, t, w, h)) = extract_rect(&range, true) {
                return Some((l.saturating_add(w), t, h.max(1)));
            }

            let forward = range.Clone().ok()?;
            let started = Instant::now();
            let expanded = forward.ExpandToEnclosingUnit(TextUnit_Character);
            log_slow("uia_selection.ExpandToEnclosingUnit", started);
            if expanded.is_ok() {
                if let Some((l, t, w, h)) = extract_rect(&forward, false) {
                    let diff = forward
                        .CompareEndpoints(
                            TextPatternRangeEndpoint_Start,
                            &range,
                            TextPatternRangeEndpoint_Start,
                        )
                        .ok()?;
                    let x = if diff == 0 { l } else { l.saturating_add(w) };
                    return Some((x, t, h.max(1)));
                }
            }

            // 光标位于文本末尾时向后扩格为空，将起点向前退 1 个字符并取末格右缘。
            // Chromium/CEF 例外：实测 Steam 库页面该回退格的包围盒查询挂起 622ms 后
            // 返回 0x80131505，且超时不取消对端计算，会把 steamwebhelper 的 a11y
            // 线程打满（窗口未响应），故这类 provider 直接放弃
            // 类名读不到时同样放弃这次风险回退：宁可无位置，也不触发对端挂起
            let class = focused.CurrentClassName().ok()?.to_string();
            if class.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND") {
                return None;
            }
            let backward = range.Clone().ok()?;
            let moved = backward
                .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
                .ok()?;
            if moved < 0 {
                if let Some((l, t, w, h)) = extract_rect(&backward, true) {
                    return Some((l.saturating_add(w), t, h.max(1)));
                }
            }
            None
        }
    }

    /// 空文档兜底：可编辑控件（Edit/Document 且非只读）在其余来源全败时补控件左上角
    fn get_pos_via_uia_empty_edit(
        &self,
        snap: &ForegroundSnapshot,
        cache: &mut Option<Option<IUIAutomationElement>>,
    ) -> Option<CaretPos> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextPattern, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
            UIA_TextPatternId,
        };

        let focused = self.focused_element(cache)?;
        unsafe {
            let ctype = focused.CurrentControlType().ok()?;
            if ctype != UIA_EditControlTypeId && ctype != UIA_DocumentControlTypeId {
                return None;
            }
            // 保守模式：不确定是否只读时不主动补位，避免只读控件误显示
            if element_is_readonly(focused, true) {
                return None;
            }
            if let Ok(tp) = focused
                .GetCurrentPattern(UIA_TextPatternId)
                .and_then(|p| p.cast::<IUIAutomationTextPattern>())
            {
                if let Ok(text) = tp.DocumentRange().and_then(|r| r.GetText(2)) {
                    if !text.to_string().trim_matches('\r').is_empty() {
                        return None;
                    }
                }
            }
            let rect = focused.CurrentBoundingRectangle().ok()?;
            if rect.right <= rect.left || rect.bottom <= rect.top {
                return None;
            }
            let height = font_height(snap.focus_hwnd).unwrap_or(20).max(1);
            let scale = crate::dpi::monitor_dpi(rect.left, rect.top) as f32 / 96.0;
            Some((
                rect.left,
                rect.top.saturating_add((8.0 * scale).round() as i32),
                height,
            ))
        }
    }

    /// 注入路（ime_comp）：进程内 IME 组合/候选窗位置
    fn get_pos_via_ime_comp(&mut self, snap: &ForegroundSnapshot, allowed: bool) -> Option<CaretPos> {
        let hwnd = snap.focus_hwnd;
        let mut pid = 0u32;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if tid == 0 || pid == 0 {
            return None;
        }
        let sample = self
            .ime_comp
            .comp_pos(hwnd, pid, snap.exe.as_deref(), allowed)?;
        let (raw_x, raw_y, pos, h, kind) = match sample {
            ImeCompPos::Composition { x, y, line_h } => {
                let (pos, h) = match line_h {
                    Some(raw_h) => {
                        let (pt, h) =
                            crate::dpi::rect_to_physical(hwnd, POINT { x, y }, raw_h);
                        ((pt.x, pt.y), h.max(1))
                    }
                    None => {
                        // Zed 实测组合窗 y 含半行高（行垂直中心），回退到行顶
                        let (pt, _) = crate::dpi::rect_to_physical(hwnd, POINT { x, y }, 0);
                        let h = font_height(hwnd).unwrap_or(20).max(1);
                        ((pt.x, pt.y.saturating_sub(h / 2)), h)
                    }
                };
                (x, y, pos, h, "composition")
            }
            ImeCompPos::Candidate { x, y } => {
                // WezTerm Builtin：候选窗 ptCurrentPos = 光标原点，勿减半行
                let (pt, _) = crate::dpi::rect_to_physical(hwnd, POINT { x, y }, 0);
                let h = font_height(hwnd).unwrap_or(20).max(1);
                (x, y, (pt.x, pt.y), h, "candidate")
            }
        };
        dlog(format!(
            "[ime_comp] 命中 hwnd=0x{:x} kind={kind} 客户区=({raw_x},{raw_y}) 物理=({},{}) 行高={h}",
            hwnd.0 as usize, pos.0, pos.1
        ));
        // ptCurrentPos 是插入符左边缘，球心须取插入符视觉中心：右移半宽。
        // 自绘应用插入符惯例厚 2 逻辑像素，半宽 1 逻辑像素按屏 DPI 缩放
        // ponytail: 厚度按 2 逻辑像素估，若遇更粗的再议
        let half_caret_w = (crate::dpi::monitor_dpi(pos.0, pos.1) as f32 / 96.0)
            .round()
            .max(1.0) as i32;
        Some((pos.0 + half_caret_w, pos.1, h))
    }
}

fn in_virtual_screen(x: i32, y: i32) -> bool {
    unsafe {
        let (vx, vy) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        let (vw, vh) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        x >= vx && y >= vy && x < vx.saturating_add(vw) && y < vy.saturating_add(vh)
    }
}

/// 窗口字体的行高。返回**物理像素**高度，调用方不得再缩放。
fn font_height(hwnd: HWND) -> Option<i32> {
    use windows::Win32::Graphics::Gdi::{
        CreateFontIndirectW, DeleteObject, GetDC, GetTextMetricsW, ReleaseDC, SelectObject, HFONT,
        TEXTMETRICW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        SystemParametersInfoW,
    };

    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        // 使用带超时消息发送，避免目标窗口挂起时永久阻塞检测线程
        let font = send_message_timeout(hwnd, WM_GETFONT, 0, 0, 100).unwrap_or(0);
        let (hfont, created): (HFONT, bool) = if font != 0 {
            (HFONT(font as *mut _), false)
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
            let created_font = CreateFontIndirectW(&ncm.lfMessageFont);
            if created_font.is_invalid() {
                return None;
            }
            (created_font, true)
        };

        let hdc = GetDC(hwnd);
        if hdc.is_invalid() {
            if created {
                let _ = DeleteObject(hfont);
            }
            return None;
        }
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
        if created {
            let sys = GetDpiForSystem();
            let dpi = crate::dpi::window_monitor_dpi(hwnd);
            return Some((tm.tmHeight as f32 * dpi as f32 / sys.max(96) as f32).round() as i32);
        }
        Some((tm.tmHeight as f32 * crate::dpi::dpi_scale(hwnd)).round() as i32)
    }
}

/// 判断 UIA 元素是否只读：
/// 1. 优先查 ValuePattern.IsReadOnly；
/// 2. 无 ValuePattern（或查询失败）时查 TextPattern.DocumentRange.IsReadOnlyAttribute；
/// 3. 均无明确结论时按 `default_readonly` 返回（门控层传 false，空编辑兜底传 true）。
fn element_is_readonly(el: &IUIAutomationElement, default_readonly: bool) -> bool {
    use windows::Win32::UI::Accessibility::{
        IUIAutomationTextPattern, IUIAutomationValuePattern, UIA_IsReadOnlyAttributeId,
        UIA_TextPatternId, UIA_ValuePatternId,
    };
    unsafe {
        if let Ok(vp) = el
            .GetCurrentPattern(UIA_ValuePatternId)
            .and_then(|p| p.cast::<IUIAutomationValuePattern>())
        {
            if let Ok(ro) = vp.CurrentIsReadOnly() {
                return ro.as_bool();
            }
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
        default_readonly
    }
}
