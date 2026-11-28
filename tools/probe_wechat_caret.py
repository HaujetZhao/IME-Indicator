# -*- coding: utf-8 -*-
"""探针：微信输入框空态 vs 有字态，四路光标来源并测。

A gui_info（GetGUIThreadInfo）B msaa（OBJID_CARET）
C uia 选区（原始 + ExpandToEnclosingUnit 扩格，WT 同款）
D uia TextPattern2 GetCaretRange

用法：`uv run --with uiautomation python -u tools/probe_wechat_caret.py`
在微信聊天输入框：先空态点进去，再打一个字，观察各路输出。
"""
import ctypes
import time
from ctypes import wintypes

import uiautomation as auto

user32 = ctypes.windll.user32
oleacc = ctypes.windll.oleacc
kernel32 = ctypes.windll.kernel32

OBJID_CARET = 0xFFFFFFF8
IID_IAccessible = (ctypes.c_ubyte * 16)(
    0xE0, 0x36, 0x87, 0x61, 0x3D, 0x11, 0xCF, 0x81,
    0x0C, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
)


class VARIANT(ctypes.Structure):
    _fields_ = [("vt", ctypes.c_ushort), ("reserved", ctypes.c_ubyte * 6),
                ("lVal", ctypes.c_long)]


class RECT(ctypes.Structure):
    _fields_ = [("left", wintypes.LONG), ("top", wintypes.LONG),
                ("right", wintypes.LONG), ("bottom", wintypes.LONG)]


class GUITHREADINFO(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.DWORD), ("flags", wintypes.DWORD),
                ("hwndActive", wintypes.HWND), ("hwndFocus", wintypes.HWND),
                ("hwndCapture", wintypes.HWND), ("hwndMenuOwner", wintypes.HWND),
                ("hwndMoveSize", wintypes.HWND), ("hwndCaret", wintypes.HWND),
                ("rcCaret", RECT)]


AccLocation = ctypes.WINFUNCTYPE(
    wintypes.LONG, ctypes.c_void_p,
    ctypes.POINTER(wintypes.LONG), ctypes.POINTER(wintypes.LONG),
    ctypes.POINTER(wintypes.LONG), ctypes.POINTER(wintypes.LONG),
    VARIANT,
)
var_child = VARIANT(vt=3)


def read_gui_info():
    gi = GUITHREADINFO(cbSize=ctypes.sizeof(GUITHREADINFO))
    if not user32.GetGUIThreadInfo(0, ctypes.byref(gi)):
        return "A gui_info: 调用失败"
    if not gi.hwndCaret:
        return "A gui_info: 无 hwndCaret"
    r = gi.rcCaret
    pt = wintypes.POINT(r.left, r.top)
    user32.ClientToScreen(gi.hwndCaret, ctypes.byref(pt))
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(gi.hwndCaret, buf, 256)
    return f"A gui_info: carethwnd=0x{gi.hwndCaret:X}({buf.value}) ({pt.x},{pt.y}) {r.right-r.left}x{r.bottom-r.top}"


def read_msaa():
    hwnd = user32.GetForegroundWindow()
    p_acc = ctypes.c_void_p()
    hr = oleacc.AccessibleObjectFromWindow(
        hwnd, OBJID_CARET, ctypes.byref(IID_IAccessible), ctypes.byref(p_acc)
    )
    if hr != 0 or not p_acc:
        return f"B msaa: 失败 hr=0x{hr & 0xFFFFFFFF:08X}"
    acc = ctypes.cast(p_acc, ctypes.POINTER(ctypes.c_void_p))
    vtable = ctypes.cast(acc[0], ctypes.POINTER(ctypes.c_void_p))
    func = AccLocation(vtable[10])
    x, y, w, h = (wintypes.LONG() for _ in range(4))
    hr = func(p_acc, ctypes.byref(x), ctypes.byref(y), ctypes.byref(w), ctypes.byref(h), var_child)
    if hr != 0:
        return f"B msaa: accLocation 失败 hr=0x{hr & 0xFFFFFFFF:08X}"
    return f"B msaa: ({x.value},{y.value}) {w.value}x{h.value}"


def fmt_rects(rects):
    return [f"({r.left},{r.top},{r.width}x{r.height})" if r else "None" for r in rects]


def read_uia():
    c = auto.GetFocusedControl()
    if not c:
        return "C/D uia: 无焦点元素"
    cls = c.ClassName
    pat = c.GetPattern(auto.PatternId.TextPattern)
    c_part = f"C uia_sel[{cls}]:"
    d_part = f"D caret2[{cls}]:"
    if not pat:
        return f"{c_part} 无 TextPattern\n{d_part} 无 TextPattern2 前提"
    parts_c, parts_d = [], []
    for r in pat.GetSelection():
        raw = fmt_rects(r.GetBoundingRectangles())
        exp = r.Clone()
        exp.ExpandToEnclosingUnit(auto.TextUnit.Character)
        expd = fmt_rects(exp.GetBoundingRectangles())
        parts_c.append(f"raw={raw} 扩格={expd} text={r.GetText(30)!r}")
    if not parts_c:
        parts_c = ["无选区"]
    pat2 = c.GetPattern(auto.PatternId.TextPattern2)
    if not pat2:
        parts_d = ["无 TextPattern2"]
    else:
        try:
            cr, backwards = pat2.GetCaretRange()
            rects = fmt_rects(cr.GetBoundingRectangles()) if cr else []
            exp = cr.Clone()
            exp.ExpandToEnclosingUnit(auto.TextUnit.Character)
            expd = fmt_rects(exp.GetBoundingRectangles())
            parts_d.append(f"caret={rects} 扩格={expd} backwards={backwards} text={cr.GetText(30)!r}")
        except Exception as e:
            parts_d.append(f"GetCaretRange 异常: {e}")
    return f"{c_part} {'; '.join(parts_c)}\n{d_part} {'; '.join(parts_d)}"


last = None
while True:
    lines = [read_gui_info(), read_msaa(), read_uia()]
    cur = "\n".join(lines)
    if cur != last:
        last = cur
        print(f"[{time.strftime('%H:%M:%S')}]\n{cur}", flush=True)
    kernel32.Sleep(200)
