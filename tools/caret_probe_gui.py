# /// script
# requires-python = ">=3.10"
# dependencies = [
#     "uiautomation",
# ]
# ///
# -*- coding: utf-8 -*-
"""五路光标位置实时探针（GUI 版）。

对应 rust_indicator/src/caret_detector.rs 的五种检测方法：
1. gui_info      : GetGUIThreadInfo + DPI 物理坐标换算 + font_height
2. msaa_caret    : AccessibleObjectFromWindow(OBJID_CARET) + accLocation + get_accState
3. uia_selection : UIA TextPattern.GetSelection + 退化区间扩格 + CompareEndpoints
4. ime_comp      : 只读共享段 Local\\ime_indicator_comp_{pid}（需 Rust 版已注入 payload_ime.dll）
5. uia_empty_edit: UIA Edit/Document 非只读空控件左上角兜底

用法：
    uv run tools/caret_probe_gui.py
"""

import ctypes
from ctypes import POINTER, byref, sizeof, wintypes
from dataclasses import dataclass
import threading
import time
import tkinter as tk
from tkinter import scrolledtext, ttk

import uiautomation as auto

auto.uiautomation.DEBUG_SEARCH_TIME = False
auto.uiautomation.DEBUG_GET_PATTERN = False

# ============================================================================
# Win32 常量、结构体与 DLL 绑定
# ============================================================================

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32
oleacc = ctypes.windll.oleacc
oleaut32 = ctypes.windll.oleaut32
imm32 = ctypes.windll.imm32
shcore = ctypes.windll.shcore
kernel32 = ctypes.windll.kernel32

FILE_MAP_READ = 0x0004

OBJID_CARET = 0xFFFFFFF8
STATE_SYSTEM_INVISIBLE = 0x8000
WM_GETFONT = 0x0031
SPI_GETNONCLIENTMETRICS = 0x0029
VT_I4 = 3
WM_IME_CONTROL = 0x0283
IMC_GETCONVERSIONMODE = 0x0001
IMC_GETOPENSTATUS = 0x0005
IME_CMODE_NATIVE = 0x0001
SMTO_ABORTIFHUNG = 0x0002
MDT_EFFECTIVE_DPI = 0
MONITOR_DEFAULTTONEAREST = 2
DPI_AWARENESS_PER_MONITOR_AWARE = 2

# {618736e0-3c3d-11cf-810c-00aa00389b71}
IID_IACCESSIBLE = (ctypes.c_ubyte * 16)(
    0xE0, 0x36, 0x87, 0x61, 0x3D, 0x3C, 0xCF, 0x11,
    0x81, 0x0C, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
)


class RECT(ctypes.Structure):
    _fields_ = [
        ("left", wintypes.LONG),
        ("top", wintypes.LONG),
        ("right", wintypes.LONG),
        ("bottom", wintypes.LONG),
    ]


class GUITHREADINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("flags", wintypes.DWORD),
        ("hwndActive", wintypes.HWND),
        ("hwndFocus", wintypes.HWND),
        ("hwndCapture", wintypes.HWND),
        ("hwndMenuOwner", wintypes.HWND),
        ("hwndMoveSize", wintypes.HWND),
        ("hwndCaret", wintypes.HWND),
        ("rcCaret", RECT),
    ]


class LOGFONTW(ctypes.Structure):
    _fields_ = [
        ("lfHeight", wintypes.LONG),
        ("lfWidth", wintypes.LONG),
        ("lfEscapement", wintypes.LONG),
        ("lfOrientation", wintypes.LONG),
        ("lfWeight", wintypes.LONG),
        ("lfItalic", wintypes.BYTE),
        ("lfUnderline", wintypes.BYTE),
        ("lfStrikeOut", wintypes.BYTE),
        ("lfCharSet", wintypes.BYTE),
        ("lfOutPrecision", wintypes.BYTE),
        ("lfClipPrecision", wintypes.BYTE),
        ("lfQuality", wintypes.BYTE),
        ("lfPitchAndFamily", wintypes.BYTE),
        ("lfFaceName", wintypes.WCHAR * 32),
    ]


class TEXTMETRICW(ctypes.Structure):
    _fields_ = [
        ("tmHeight", wintypes.LONG),
        ("tmAscent", wintypes.LONG),
        ("tmDescent", wintypes.LONG),
        ("tmInternalLeading", wintypes.LONG),
        ("tmExternalLeading", wintypes.LONG),
        ("tmAveCharWidth", wintypes.LONG),
        ("tmMaxCharWidth", wintypes.LONG),
        ("tmWeight", wintypes.LONG),
        ("tmOverhang", wintypes.LONG),
        ("tmDigitizedAspectX", wintypes.LONG),
        ("tmDigitizedAspectY", wintypes.LONG),
        ("tmFirstChar", wintypes.WCHAR),
        ("tmLastChar", wintypes.WCHAR),
        ("tmDefaultChar", wintypes.WCHAR),
        ("tmBreakChar", wintypes.WCHAR),
        ("tmItalic", wintypes.BYTE),
        ("tmUnderlined", wintypes.BYTE),
        ("tmStruckOut", wintypes.BYTE),
        ("tmPitchAndFamily", wintypes.BYTE),
        ("tmCharSet", wintypes.BYTE),
    ]


class NONCLIENTMETRICSW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.UINT),
        ("iBorderWidth", ctypes.c_int),
        ("iScrollWidth", ctypes.c_int),
        ("iScrollHeight", ctypes.c_int),
        ("iCaptionWidth", ctypes.c_int),
        ("iCaptionHeight", ctypes.c_int),
        ("lfCaptionFont", LOGFONTW),
        ("iSmCaptionWidth", ctypes.c_int),
        ("iSmCaptionHeight", ctypes.c_int),
        ("lfSmCaptionFont", LOGFONTW),
        ("iMenuWidth", ctypes.c_int),
        ("iMenuHeight", ctypes.c_int),
        ("lfMenuFont", LOGFONTW),
        ("lfStatusFont", LOGFONTW),
        ("lfMessageFont", LOGFONTW),
        ("iPaddedBorderWidth", ctypes.c_int),
    ]


class VARIANT(ctypes.Structure):
    # 64 位 Windows 下 VARIANT 为 24 字节，vt 在前 2 字节，数据在偏移 8 处
    _fields_ = [
        ("vt", wintypes.WORD),
        ("wReserved1", wintypes.WORD),
        ("wReserved2", wintypes.WORD),
        ("wReserved3", wintypes.WORD),
        ("llVal", ctypes.c_longlong),
        ("pvRecord", ctypes.c_void_p),
    ]


user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetGUIThreadInfo.argtypes = [wintypes.DWORD, POINTER(GUITHREADINFO)]
user32.GetGUIThreadInfo.restype = wintypes.BOOL
user32.ClientToScreen.argtypes = [wintypes.HWND, POINTER(wintypes.POINT)]
user32.ClientToScreen.restype = wintypes.BOOL
user32.GetDC.argtypes = [wintypes.HWND]
user32.GetDC.restype = ctypes.c_void_p
user32.ReleaseDC.argtypes = [wintypes.HWND, ctypes.c_void_p]
user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SendMessageW.restype = ctypes.c_void_p
user32.SendMessageTimeoutW.argtypes = [
    wintypes.HWND,
    wintypes.UINT,
    wintypes.WPARAM,
    wintypes.LPARAM,
    wintypes.UINT,
    wintypes.UINT,
    POINTER(ctypes.c_size_t),
]
user32.SendMessageTimeoutW.restype = ctypes.c_ssize_t
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
imm32.ImmGetDefaultIMEWnd.argtypes = [wintypes.HWND]
imm32.ImmGetDefaultIMEWnd.restype = wintypes.HWND
gdi32.SelectObject.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
gdi32.SelectObject.restype = ctypes.c_void_p
gdi32.GetTextMetricsW.argtypes = [ctypes.c_void_p, POINTER(TEXTMETRICW)]
gdi32.GetTextMetricsW.restype = wintypes.BOOL
gdi32.CreateFontIndirectW.argtypes = [POINTER(LOGFONTW)]
gdi32.CreateFontIndirectW.restype = ctypes.c_void_p
gdi32.DeleteObject.argtypes = [ctypes.c_void_p]
oleacc.AccessibleObjectFromWindow.argtypes = [
    wintypes.HWND,
    wintypes.DWORD,
    POINTER(ctypes.c_ubyte * 16),
    POINTER(ctypes.c_void_p),
]
# 用 wintypes.LONG 接收 HRESULT：ctypes.HRESULT 遇到负值（E_FAIL 等）会直接抛 OSError
oleacc.AccessibleObjectFromWindow.restype = wintypes.LONG
oleaut32.VariantClear.argtypes = [POINTER(VARIANT)]

# IUnknown::Release = vtable[2]
_IAccessibleRelease = ctypes.WINFUNCTYPE(wintypes.ULONG, ctypes.c_void_p)
# IAccessible::get_accState = vtable[14]
_IAccessibleGetState = ctypes.WINFUNCTYPE(
    wintypes.LONG, ctypes.c_void_p, VARIANT, POINTER(VARIANT)
)
# IAccessible::accLocation = vtable[22]
_IAccessibleAccLocation = ctypes.WINFUNCTYPE(
    wintypes.LONG,
    ctypes.c_void_p,
    POINTER(wintypes.LONG),
    POINTER(wintypes.LONG),
    POINTER(wintypes.LONG),
    POINTER(wintypes.LONG),
    VARIANT,
)


# ============================================================================
# 四路光标探测逻辑（对齐 rust_indicator/src/caret_detector.rs）
# ============================================================================

@dataclass(frozen=True)
class ProbeResult:
    pos: tuple[int, int, int] | None
    detail: str


def window_class(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, buf, 256)
    return buf.value


def window_title(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(hwnd, buf, 256)
    return buf.value


# ---- DPI 换算（对齐 rust_indicator/src/dpi.rs）----

user32.GetWindowDpiAwarenessContext.restype = ctypes.c_void_p
user32.GetAwarenessFromDpiAwarenessContext.argtypes = [ctypes.c_void_p]
user32.GetAwarenessFromDpiAwarenessContext.restype = wintypes.UINT
user32.GetDpiForWindow.argtypes = [wintypes.HWND]
user32.GetDpiForWindow.restype = wintypes.UINT
user32.GetWindowRect.argtypes = [wintypes.HWND, POINTER(RECT)]
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, POINTER(wintypes.DWORD)]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD

kernel32.OpenFileMappingW.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.LPCWSTR]
kernel32.OpenFileMappingW.restype = wintypes.HANDLE
kernel32.MapViewOfFile.argtypes = [
    wintypes.HANDLE,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
    ctypes.c_size_t,
]
kernel32.MapViewOfFile.restype = ctypes.c_void_p
kernel32.UnmapViewOfFile.argtypes = [ctypes.c_void_p]
kernel32.UnmapViewOfFile.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.CloseHandle.restype = wintypes.BOOL


class CompShm(ctypes.Structure):
    """对应 rust_indicator/payload_ime/src/shm.rs 中的 CompShm。"""

    _fields_ = [
        ("hwnd", ctypes.c_uint64),
        ("seq", ctypes.c_uint32),
        ("status", ctypes.c_uint32),
        ("pt_x", ctypes.c_int32),
        ("pt_y", ctypes.c_int32),
        ("style", ctypes.c_uint32),
        ("err", ctypes.c_uint32),
        ("cand_ok", ctypes.c_uint32),
        ("cand_style", ctypes.c_uint32),
        ("cand_x", ctypes.c_int32),
        ("cand_y", ctypes.c_int32),
    ]


IME_COMP_STATUS = {
    0: "ST_IDLE",
    1: "ST_OK",
    2: "ST_NO_HIMC",
    3: "ST_FAIL",
}


def monitor_dpi(x: int, y: int) -> int:
    """指定屏幕坐标所在显示器的有效 DPI（取不到时按 96）。"""
    hmon = user32.MonitorFromPoint(wintypes.POINT(x, y), MONITOR_DEFAULTTONEAREST)
    dx, dy = wintypes.UINT(), wintypes.UINT()
    if shcore.GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, byref(dx), byref(dy)) != 0:
        return 96
    return dx.value


def dpi_scale(hwnd: int) -> float:
    """目标窗口坐标相对物理屏幕的缩放系数。Per-Monitor Aware 恒 1.0；
    System/Unaware 窗口的坐标按其基准 DPI 虚拟化，物理值 = 坐标 × (所在屏DPI / 基准DPI)。"""
    if not hwnd:
        return 1.0
    ctx = user32.GetWindowDpiAwarenessContext(hwnd)
    if user32.GetAwarenessFromDpiAwarenessContext(ctx) == DPI_AWARENESS_PER_MONITOR_AWARE:
        return 1.0
    wr = RECT()
    user32.GetWindowRect(hwnd, byref(wr))
    dpi_w = user32.GetDpiForWindow(hwnd)
    return monitor_dpi(wr.left, wr.top) / max(dpi_w, 96)


def rect_to_physical(hwnd: int, pt: wintypes.POINT, h: int) -> tuple[int, int, int]:
    """目标窗口坐标空间的插入点与高度 → 物理屏幕。位置与高度同源同系数。"""
    f = dpi_scale(hwnd)
    if f == 1.0:
        p = wintypes.POINT(pt.x, pt.y)
        user32.ClientToScreen(hwnd, byref(p))
        return p.x, p.y, h
    wr = RECT()
    user32.GetWindowRect(hwnd, byref(wr))
    return (
        round(wr.left + pt.x * f),
        round(wr.top + pt.y * f),
        round(h * f),
    )


def font_height(hwnd: int | None) -> int | None:
    """窗口字体的行高，返回**物理像素**高度，调用方不得再缩放。
    无字体（自绘框架）时回退系统 UI 字体 (lfMessageFont)。"""
    if not hwnd:
        return None
    hfont = user32.SendMessageW(hwnd, WM_GETFONT, 0, 0)
    created = False
    if not hfont:
        ncm = NONCLIENTMETRICSW()
        ncm.cbSize = sizeof(NONCLIENTMETRICSW)
        if not user32.SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, byref(ncm), 0):
            return None
        hfont = gdi32.CreateFontIndirectW(byref(ncm.lfMessageFont))
        if not hfont:
            return None
        created = True

    hdc = user32.GetDC(hwnd)
    old = gdi32.SelectObject(hdc, hfont)
    tm = TEXTMETRICW()
    ok = gdi32.GetTextMetricsW(hdc, byref(tm))
    gdi32.SelectObject(hdc, old)
    user32.ReleaseDC(hwnd, hdc)
    if created:
        gdi32.DeleteObject(hfont)
    if not ok:
        return None
    # 统一换算为物理高度（对齐 rust font_height）：
    # - WM_GETFONT：度量在窗口坐标空间，按窗口基准 DPI 换算
    # - 兜底：NONCLIENTMETRICS 基准是系统 DPI，按所在屏 DPI 换算
    if created:
        wr = RECT()
        user32.GetWindowRect(hwnd, byref(wr))
        return round(tm.tmHeight * monitor_dpi(wr.left, wr.top) / max(user32.GetDpiForSystem(), 96))
    return round(tm.tmHeight * dpi_scale(hwnd))


def probe_gui_info() -> ProbeResult:
    gi = GUITHREADINFO(cbSize=sizeof(GUITHREADINFO))
    if not user32.GetGUIThreadInfo(0, byref(gi)):
        return ProbeResult(None, "GetGUIThreadInfo 失败")
    if not gi.hwndCaret:
        return ProbeResult(None, f"无 hwndCaret flags=0x{gi.flags:X}")

    r = gi.rcCaret
    caret_w = r.right - r.left
    caret_h = r.bottom - r.top
    # Tk 等框架在非输入态切回窗口时会在客户区 (0,0) 建 1x1 占位 caret
    if r.left == 0 and r.top == 0 and caret_w <= 1 and caret_h <= 1:
        return ProbeResult(
            None,
            f"忽略(0,0)占位 caret hwnd=0x{gi.hwndCaret:X}({window_class(gi.hwndCaret)}) "
            f"flags=0x{gi.flags:X} rc=({r.left},{r.top},{r.right},{r.bottom})",
        )

    pt = wintypes.POINT(r.left, r.top)
    # 高度与坐标同空间，一并换算（对齐 rust dpi::rect_to_physical）
    scale = dpi_scale(gi.hwndCaret)
    x, y, caret_h_phys = rect_to_physical(gi.hwndCaret, pt, caret_h)
    font_h = font_height(gi.hwndFocus)
    h = max(caret_h_phys, font_h if font_h is not None else caret_h_phys)
    return ProbeResult(
        (x, y, h),
        f"hwnd=0x{gi.hwndCaret:X}({window_class(gi.hwndCaret)}) flags=0x{gi.flags:X} "
        f"rc=({r.left},{r.top},{caret_w}x{caret_h}) scale={scale:g} font_h={font_h}",
    )


def probe_msaa_caret(hwnd: int) -> ProbeResult:
    if not hwnd:
        return ProbeResult(None, "无前台窗口")

    p_acc = ctypes.c_void_p()
    hr = oleacc.AccessibleObjectFromWindow(
        hwnd, OBJID_CARET, byref(IID_IACCESSIBLE), byref(p_acc)
    )
    if hr != 0 or not p_acc:
        return ProbeResult(None, f"AccessibleObjectFromWindow 失败 hr=0x{hr & 0xFFFFFFFF:08X}")

    vtable = ctypes.cast(p_acc, POINTER(POINTER(ctypes.c_void_p))).contents
    release = _IAccessibleRelease(vtable[2])
    try:
        acc_location = _IAccessibleAccLocation(vtable[22])
        get_state = _IAccessibleGetState(vtable[14])

        x, y, w, h = wintypes.LONG(), wintypes.LONG(), wintypes.LONG(), wintypes.LONG()
        var_child = VARIANT(vt=VT_I4, llVal=0)
        hr = acc_location(p_acc, byref(x), byref(y), byref(w), byref(h), var_child)
        if hr != 0:
            return ProbeResult(None, f"accLocation 失败 hr=0x{hr & 0xFFFFFFFF:08X}")

        var_state = VARIANT()
        state = 0
        if get_state(p_acc, var_child, byref(var_state)) == 0:
            if var_state.vt == VT_I4:
                state = var_state.llVal & 0xFFFFFFFF
            oleaut32.VariantClear(byref(var_state))

        invisible = bool(state & STATE_SYSTEM_INVISIBLE)
        if invisible or (x.value == 0 and y.value == 0):
            reason = "INVISIBLE" if invisible else "零坐标"
            return ProbeResult(None, f"{reason} raw=({x.value},{y.value}) {w.value}x{h.value}")

        return ProbeResult(
            (x.value + w.value, y.value, h.value),
            f"raw=({x.value},{y.value}) size={w.value}x{h.value} state=0x{state:X}",
        )
    finally:
        release(p_acc)


def probe_uia_selection(focused: auto.Control | None) -> ProbeResult:
    if not focused:
        return ProbeResult(None, "无焦点元素")
    try:
        pattern = focused.GetPattern(auto.PatternId.TextPattern)
        if not pattern:
            return ProbeResult(None, "无 TextPattern")
        selection = pattern.GetSelection()
        if not selection:
            return ProbeResult(None, "GetSelection 为空")

        text_range = selection[0]
        rects = text_range.GetBoundingRectangles()
        if rects:
            r = rects[0]
            return ProbeResult((r.left + r.width(), r.top, r.height()), "直接选区包围盒右缘")

        caret = text_range.Clone()
        if not text_range.ExpandToEnclosingUnit(auto.TextUnit.Character, waitTime=0):
            return ProbeResult(None, "退化区间 ExpandToEnclosingUnit 失败")
        rects = text_range.GetBoundingRectangles()
        if not rects:
            return ProbeResult(None, "扩格后包围盒仍空")
        r = rects[0]
        diff = text_range.textRange.CompareEndpoints(
            auto.TextPatternRangeEndpoint.Start,
            caret.textRange,
            auto.TextPatternRangeEndpoint.Start,
        )
        px = r.left if diff == 0 else r.left + r.width()
        return ProbeResult((px, r.top, r.height()), f"退化区间扩格 diff={diff} cell={r.width()}x{r.height()}")
    except Exception as e:
        return ProbeResult(None, f"异常: {e}")


def focus_hwnd(fore_hwnd: int) -> int:
    """优先取 GUITHREADINFO.hwndFocus，回退前景窗口（对齐 rust focus_hwnd）。"""
    gi = GUITHREADINFO(cbSize=sizeof(GUITHREADINFO))
    if user32.GetGUIThreadInfo(0, byref(gi)) and gi.hwndFocus:
        return gi.hwndFocus
    return fore_hwnd


def probe_ime_comp(fore_hwnd: int) -> ProbeResult:
    """只读读取 Rust 版注入 DLL 写入的共享段 Local\\ime_indicator_comp_{pid}。"""
    hwnd = focus_hwnd(fore_hwnd)
    if not hwnd:
        return ProbeResult(None, "无焦点窗口")

    pid = wintypes.DWORD(0)
    user32.GetWindowThreadProcessId(hwnd, byref(pid))
    if not pid.value:
        return ProbeResult(None, f"获取 PID 失败 hwnd=0x{hwnd:X}")

    sec_name = f"Local\\ime_indicator_comp_{pid.value}"
    hmap = kernel32.OpenFileMappingW(FILE_MAP_READ, False, sec_name)
    if not hmap:
        return ProbeResult(None, f"未注入 (无共享段 {sec_name})")

    view = None
    try:
        view = kernel32.MapViewOfFile(hmap, FILE_MAP_READ, 0, 0, sizeof(CompShm))
        if not view:
            return ProbeResult(None, f"MapViewOfFile 失败 ({sec_name})")

        shm = CompShm.from_address(view)
        snapshot = None
        for _ in range(4):
            seq1 = shm.seq
            if seq1 & 1:
                time.sleep(0.005)
                continue
            shm_hwnd = shm.hwnd
            status = shm.status
            pt_x = shm.pt_x
            pt_y = shm.pt_y
            style = shm.style
            err = shm.err
            cand_ok = shm.cand_ok
            cand_style = shm.cand_style
            cand_x = shm.cand_x
            cand_y = shm.cand_y
            seq2 = shm.seq
            if seq1 == seq2:
                snapshot = (seq1, shm_hwnd, status, pt_x, pt_y, style, err, cand_ok, cand_style, cand_x, cand_y)
                break
            time.sleep(0.005)

        if snapshot is None:
            return ProbeResult(None, "seqlock 连续撞写，本轮跳过")

        seq, shm_hwnd, status, pt_x, pt_y, style, err, cand_ok, cand_style, cand_x, cand_y = snapshot
        status_name = IME_COMP_STATUS.get(status, f"UNKNOWN({status})")
        if seq == 0:
            return ProbeResult(None, f"已映射 {sec_name}，等待采样 (seq=0)")
        if shm_hwnd != hwnd:
            return ProbeResult(
                None,
                f"焦点未同步 shm_hwnd=0x{shm_hwnd:X} != focus=0x{hwnd:X} status={status_name}",
            )
        # 与 rust ime_comp::resolve_sample 对齐：优先显式定位 composition，否则 candidate
        CFS_POSITIONED = 0x0001 | 0x0002 | 0x0020
        CFS_CAND_POSITIONED = CFS_POSITIONED | 0x0040 | 0x0080
        cand_info = f"cand=({cand_x},{cand_y}) cs=0x{cand_style:X}" if cand_ok else "cand=None"
        comp_positioned = status == 1 and (style & CFS_POSITIONED) != 0
        cand_positioned = bool(cand_ok) and (cand_style & CFS_CAND_POSITIONED) != 0
        if comp_positioned or (status == 1 and not cand_positioned):
            if cand_ok and cand_y > pt_y:
                px, py, h = rect_to_physical(hwnd, wintypes.POINT(pt_x, pt_y), cand_y - pt_y)
                pos = (px, py, h)
            else:
                px, py, _ = rect_to_physical(hwnd, wintypes.POINT(pt_x, pt_y), 0)
                h = font_height(hwnd) or 20
                pos = (px, py - h // 2, h)
            src = "comp"
        elif cand_positioned:
            px, py, _ = rect_to_physical(hwnd, wintypes.POINT(cand_x, cand_y), 0)
            h = font_height(hwnd) or 20
            pos = (px, py, h)  # WezTerm Builtin：candidate y 已是单元格顶边
            src = "cand"
        else:
            return ProbeResult(
                None,
                f"hwnd=0x{hwnd:X} status={status_name} style=0x{style:X} err={err} | {cand_info}",
            )
        return ProbeResult(
            pos,
            f"pid={pid.value} hwnd=0x{hwnd:X} src={src} client=({pt_x},{pt_y}) style=0x{style:X} h={h} | {cand_info}",
        )
    finally:
        if view:
            kernel32.UnmapViewOfFile(view)
        kernel32.CloseHandle(hmap)


def probe_uia_empty_edit(focused: auto.Control | None) -> ProbeResult:
    if not focused:
        return ProbeResult(None, "无焦点元素")
    try:
        ctype = focused.ControlType
        if ctype not in (auto.ControlType.EditControl, auto.ControlType.DocumentControl):
            return ProbeResult(None, f"非 Edit/Document ({focused.ControlTypeName})")

        readonly = focused.GetPropertyValue(auto.PropertyId.ValueIsReadOnlyProperty)
        if not isinstance(readonly, bool) or readonly:
            return ProbeResult(None, f"只读或未知 (IsReadOnly={readonly!r})")

        rect = focused.BoundingRectangle
        gi = GUITHREADINFO(cbSize=sizeof(GUITHREADINFO))
        height = 20
        if user32.GetGUIThreadInfo(0, byref(gi)):
            fh = font_height(gi.hwndFocus)
            if fh is not None:
                height = fh

        # 边距 y +8 为 96 DPI 逻辑像素，按所在屏 DPI 缩放（对齐 rust uia_empty_edit）
        margin = round(8 * monitor_dpi(rect.left, rect.top) / 96)
        return ProbeResult(
            (rect.left, rect.top + margin, height),
            f"{focused.ControlTypeName} rect=({rect.left},{rect.top},{rect.width()}x{rect.height()})",
        )
    except Exception as e:
        return ProbeResult(None, f"异常: {e}")


def focus_is_readonly_document(focused: auto.Control | None) -> tuple[bool, str]:
    """对应 Rust CaretDetector::focus_is_readonly_document。"""
    if not focused:
        return False, "无焦点元素"
    try:
        if focused.ControlType != auto.ControlType.DocumentControl:
            return False, f"非 Document ({focused.ControlTypeName})"
        vp = focused.GetValuePattern()
        if vp is None:
            return True, "Document 无 ValuePattern"
        ro = bool(vp.IsReadOnly)
        return ro, f"Document IsReadOnly={ro}"
    except Exception as e:
        return False, f"查询失败 ({e})"


def _send_ime_control(ime_hwnd: int, cmd: int) -> int | None:
    res = ctypes.c_size_t(0)
    ok = user32.SendMessageTimeoutW(
        ime_hwnd, WM_IME_CONTROL, cmd, 0, SMTO_ABORTIFHUNG, 500, byref(res)
    )
    return res.value if ok else None


def probe_chinese_mode(fore_hwnd: int) -> tuple[bool, str]:
    """对应 Rust ime_detector::is_chinese_mode。"""
    if not fore_hwnd:
        return False, "无前台窗口"
    tid = user32.GetWindowThreadProcessId(fore_hwnd, None)
    gi = GUITHREADINFO(cbSize=sizeof(GUITHREADINFO))
    target_hwnd = fore_hwnd
    if user32.GetGUIThreadInfo(tid, byref(gi)):
        if gi.hwndFocus:
            target_hwnd = gi.hwndFocus
        elif gi.hwndActive:
            target_hwnd = gi.hwndActive

    ime_hwnd = imm32.ImmGetDefaultIMEWnd(target_hwnd)
    if not ime_hwnd:
        return False, "无 IME 窗口"

    open_status = _send_ime_control(ime_hwnd, IMC_GETOPENSTATUS)
    if not open_status:
        return False, f"open={open_status}"

    conv_mode = _send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE)
    if conv_mode is None:
        return False, f"open={open_status} conv=None"

    is_cn = bool(conv_mode & IME_CMODE_NATIVE)
    return is_cn, f"open={open_status} conv=0x{conv_mode:X}"


@dataclass(frozen=True)
class VisibilityDecision:
    source: str
    has_pos: bool
    is_uia_inferred: bool
    focus_readonly_doc: bool
    focus_readonly_detail: str
    readonly_doc: bool
    chinese_mode: bool
    chinese_detail: str
    should_caret_cn: bool
    should_caret_en: bool


def evaluate_visibility(
    fore_hwnd: int,
    focused: auto.Control | None,
    results: dict[str, ProbeResult],
) -> VisibilityDecision:
    source = "none"
    has_pos = False
    for key, _ in METHODS:
        if results[key].pos is not None:
            source = key
            has_pos = True
            break

    is_uia_inferred = source in ("uia_selection", "uia_empty_edit")
    focus_ro, focus_ro_detail = focus_is_readonly_document(focused)
    readonly_doc = has_pos and is_uia_inferred and focus_ro
    chinese_mode, chinese_detail = probe_chinese_mode(fore_hwnd)

    in_editable = has_pos and not readonly_doc
    return VisibilityDecision(
        source=source,
        has_pos=has_pos,
        is_uia_inferred=is_uia_inferred,
        focus_readonly_doc=focus_ro,
        focus_readonly_detail=focus_ro_detail,
        readonly_doc=readonly_doc,
        chinese_mode=chinese_mode,
        chinese_detail=chinese_detail,
        should_caret_cn=in_editable and chinese_mode,
        should_caret_en=in_editable,
    )


# ============================================================================
# Tkinter 实时监控界面
# ============================================================================

METHODS = [
    ("gui_info", "1. gui_info"),
    ("msaa_caret", "2. msaa_caret"),
    ("uia_selection", "3. uia_selection"),
    ("ime_comp", "4. ime_comp"),
    ("uia_empty_edit", "5. uia_empty_edit"),
]


class CaretProbeApp:
    def __init__(self, root: tk.Tk):
        self.root = root
        self.root.title("Caret Probe - 五路光标位置实时检测")
        self.root.geometry("920x710")
        self.root.attributes("-topmost", True)

        ScaleFactor = ctypes.windll.shcore.GetScaleFactorForDevice(0)
        self.root.tk.call("tk", "scaling", ScaleFactor / 75)

        self.paused = False
        self.create_widgets()
        threading.Thread(target=self.monitor_loop, daemon=True).start()

    def create_widgets(self):
        main_frame = ttk.Frame(self.root, padding="10")
        main_frame.grid(row=0, column=0, sticky=(tk.W, tk.E, tk.N, tk.S))
        self.root.columnconfigure(0, weight=1)
        self.root.rowconfigure(0, weight=1)
        main_frame.columnconfigure(0, weight=1)
        main_frame.rowconfigure(3, weight=1)

        # 顶部状态栏
        status_frame = ttk.Frame(main_frame)
        status_frame.grid(row=0, column=0, sticky=(tk.W, tk.E), pady=(0, 8))
        self.status_var = tk.StringVar(value="初始化中...")
        ttk.Label(
            status_frame, textvariable=self.status_var, relief=tk.SUNKEN, anchor=tk.W, padding=(6, 3)
        ).pack(side=tk.LEFT, fill=tk.X, expand=True)
        self.pause_btn = ttk.Button(status_frame, text="暂停", width=8, command=self.toggle_pause)
        self.pause_btn.pack(side=tk.LEFT, padx=(6, 0))

        # 四路实时坐标面板
        grid_frame = ttk.LabelFrame(main_frame, text="实时位置 (x, y, h)", padding="8")
        grid_frame.grid(row=1, column=0, sticky=(tk.W, tk.E), pady=(0, 8))
        grid_frame.columnconfigure(1, minsize=170)
        grid_frame.columnconfigure(2, weight=1)

        self.row_vars: dict[str, tuple[tk.StringVar, tk.StringVar, tk.Label]] = {}
        for idx, (key, title) in enumerate(METHODS):
            ttk.Label(grid_frame, text=title, font=("Consolas", 10, "bold"), width=18, anchor=tk.W).grid(
                row=idx, column=0, sticky=tk.W, pady=3
            )
            pos_var = tk.StringVar(value="-")
            pos_label = tk.Label(
                grid_frame,
                textvariable=pos_var,
                font=("Consolas", 11, "bold"),
                anchor=tk.W,
                fg="#888888",
            )
            pos_label.grid(row=idx, column=1, sticky=tk.W, padx=(6, 10), pady=3)

            detail_var = tk.StringVar(value="-")
            ttk.Label(grid_frame, textvariable=detail_var, font=("微软雅黑", 9), anchor=tk.W).grid(
                row=idx, column=2, sticky=(tk.W, tk.E), pady=3
            )
            self.row_vars[key] = (pos_var, detail_var, pos_label)

        # 显示判定面板
        gate_frame = ttk.LabelFrame(main_frame, text="显示判定", padding="8")
        gate_frame.grid(row=2, column=0, sticky=(tk.W, tk.E), pady=(0, 8))
        gate_frame.columnconfigure(1, minsize=170)
        gate_frame.columnconfigure(2, weight=1)

        gate_items = [
            ("source", "last_source"),
            ("is_uia_inferred", "is_uia_inferred"),
            ("focus_readonly", "focus_readonly_doc"),
            ("readonly_doc", "readonly_doc (拦截)"),
            ("chinese_mode", "chinese_mode"),
            ("should_caret", "should_caret"),
        ]
        self.gate_vars: dict[str, tuple[tk.StringVar, tk.StringVar, tk.Label]] = {}
        for idx, (key, title) in enumerate(gate_items):
            ttk.Label(gate_frame, text=title, font=("Consolas", 10, "bold"), width=20, anchor=tk.W).grid(
                row=idx, column=0, sticky=tk.W, pady=2
            )
            val_var = tk.StringVar(value="-")
            val_label = tk.Label(
                gate_frame,
                textvariable=val_var,
                font=("Consolas", 10, "bold"),
                anchor=tk.W,
                fg="#888888",
            )
            val_label.grid(row=idx, column=1, sticky=tk.W, padx=(6, 10), pady=2)

            detail_var = tk.StringVar(value="-")
            ttk.Label(gate_frame, textvariable=detail_var, font=("微软雅黑", 9), anchor=tk.W).grid(
                row=idx, column=2, sticky=(tk.W, tk.E), pady=2
            )
            self.gate_vars[key] = (val_var, detail_var, val_label)

        # 变化日志
        self.log_text = scrolledtext.ScrolledText(
            main_frame, state=tk.DISABLED, font=("Consolas", 9), wrap=tk.NONE
        )
        self.log_text.grid(row=3, column=0, sticky=(tk.W, tk.E, tk.N, tk.S))

    def toggle_pause(self):
        self.paused = not self.paused
        self.pause_btn.config(text="继续" if self.paused else "暂停")

    def append_log(self, line: str):
        self.log_text.config(state=tk.NORMAL)
        self.log_text.insert(tk.END, line + "\n")
        # 限制日志行数避免无限增长
        if int(self.log_text.index("end-1c").split(".")[0]) > 400:
            self.log_text.delete("1.0", "100.0")
        self.log_text.see(tk.END)
        self.log_text.config(state=tk.DISABLED)

    def _set_gate_row(self, key: str, value: str, detail: str, color: str):
        val_var, detail_var, val_label = self.gate_vars[key]
        val_var.set(value)
        val_label.config(fg=color)
        detail_var.set(detail)

    def apply_snapshot(
        self,
        status: str,
        results: dict[str, ProbeResult],
        decision: VisibilityDecision,
        log_line: str | None,
    ):
        self.status_var.set(status)
        for key, _ in METHODS:
            res = results[key]
            pos_var, detail_var, pos_label = self.row_vars[key]
            if res.pos is not None:
                pos_var.set(f"({res.pos[0]}, {res.pos[1]}, h={res.pos[2]})")
                pos_label.config(fg="#0A7A2F")
            else:
                pos_var.set("None")
                pos_label.config(fg="#999999")
            detail_var.set(res.detail)

        self._set_gate_row(
            "source",
            decision.source,
            f"caret_pos={'有' if decision.has_pos else '无'}",
            "#0A7A2F" if decision.has_pos else "#999999",
        )
        self._set_gate_row(
            "is_uia_inferred",
            str(decision.is_uia_inferred),
            "需过只读文档门控" if decision.is_uia_inferred else "真实插入符/无命中",
            "#C06C00" if decision.is_uia_inferred else "#666666",
        )
        self._set_gate_row(
            "focus_readonly",
            str(decision.focus_readonly_doc),
            decision.focus_readonly_detail,
            "#B00020" if decision.focus_readonly_doc else "#666666",
        )
        self._set_gate_row(
            "readonly_doc",
            str(decision.readonly_doc),
            "被门控拦截" if decision.readonly_doc else "放行",
            "#B00020" if decision.readonly_doc else "#0A7A2F",
        )
        self._set_gate_row(
            "chinese_mode",
            "True (中文)" if decision.chinese_mode else "False (英文)",
            decision.chinese_detail,
            "#0A7A2F" if decision.chinese_mode else "#666666",
        )
        self._set_gate_row(
            "should_caret",
            f"CN:{decision.should_caret_cn} | EN:{decision.should_caret_en}",
            "仅中文显示 / 开启show_en显示",
            "#0A7A2F" if decision.should_caret_cn else ("#C06C00" if decision.should_caret_en else "#999999"),
        )

        if log_line:
            self.append_log(log_line)

    def monitor_loop(self):
        last_signature = None
        last_hwnd = None

        with auto.UIAutomationInitializerInThread():
            while True:
                if self.paused:
                    time.sleep(0.1)
                    continue

                hwnd = user32.GetForegroundWindow()
                cls = window_class(hwnd) if hwnd else "-"
                title = window_title(hwnd) if hwnd else "-"
                if len(title) > 28:
                    title = title[:28] + "…"

                try:
                    focused = auto.GetFocusedControl()
                except Exception:
                    focused = None

                focus_desc = f"{focused.ControlTypeName}" if focused else "None"
                status = f"HWND=0x{hwnd or 0:X} [{cls}] {title} | Focus={focus_desc}"

                results = {
                    "gui_info": probe_gui_info(),
                    "msaa_caret": probe_msaa_caret(hwnd),
                    "uia_selection": probe_uia_selection(focused),
                    "ime_comp": probe_ime_comp(hwnd),
                    "uia_empty_edit": probe_uia_empty_edit(focused),
                }
                decision = evaluate_visibility(hwnd, focused, results)

                signature = (
                    hwnd,
                    focus_desc,
                    tuple((k, results[k].pos) for k, _ in METHODS),
                    decision.readonly_doc,
                    decision.chinese_mode,
                    decision.should_caret_cn,
                )
                log_line = None
                if signature != last_signature:
                    last_signature = signature
                    ts = time.strftime("%H:%M:%S")
                    parts = [
                        f"{k}={results[k].pos if results[k].pos else '-'}"
                        for k, _ in METHODS
                    ]
                    gate_str = (
                        f"src={decision.source} ro={decision.readonly_doc} "
                        f"cn={decision.chinese_mode} show={decision.should_caret_cn}"
                    )
                    if hwnd != last_hwnd:
                        last_hwnd = hwnd
                        log_line = f"[{ts}] >> 切换窗口 0x{hwnd or 0:X} ({cls}) {title}\n[{ts}] " + " | ".join(parts) + f" | {gate_str}"
                    else:
                        log_line = f"[{ts}] " + " | ".join(parts) + f" | {gate_str}"

                self.root.after(0, self.apply_snapshot, status, results, decision, log_line)
                time.sleep(0.08)


def main():
    ctypes.windll.shcore.SetProcessDpiAwareness(1)
    root = tk.Tk()
    CaretProbeApp(root)
    root.mainloop()


if __name__ == "__main__":
    main()
