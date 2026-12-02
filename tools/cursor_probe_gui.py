# 鼠标光标状态实时置顶探针（Tkinter GUI）
# 用法：uv run python tools/cursor_probe_gui.py
import ctypes
import ctypes.wintypes as wt
import tkinter as tk
from tkinter import scrolledtext
import time

u32 = ctypes.windll.user32
k32 = ctypes.windll.kernel32
gdi32 = ctypes.windll.gdi32

CURSOR_SHOWING = 0x00000001
CURSOR_SUPPRESSED = 0x00000002
SYSTEM_HANDLE_MAX = 0x20000
IDC_IBEAM = 32513


class CURSORINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", wt.DWORD),
        ("flags", wt.DWORD),
        ("hCursor", wt.HANDLE),
        ("ptScreenPos", wt.POINT),
    ]


class ICONINFO(ctypes.Structure):
    _fields_ = [
        ("fIcon", wt.BOOL),
        ("xHotspot", wt.DWORD),
        ("yHotspot", wt.DWORD),
        ("hbmMask", wt.HBITMAP),
        ("hbmColor", wt.HBITMAP),
    ]


class BITMAP(ctypes.Structure):
    _fields_ = [
        ("bmType", wt.LONG),
        ("bmWidth", wt.LONG),
        ("bmHeight", wt.LONG),
        ("bmWidthBytes", wt.LONG),
        ("bmPlanes", wt.WORD),
        ("bmBitsPixel", wt.WORD),
        ("bmBits", ctypes.c_void_p),
    ]


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wt.DWORD),
        ("biWidth", wt.LONG),
        ("biHeight", wt.LONG),
        ("biPlanes", wt.WORD),
        ("biBitCount", wt.WORD),
        ("biCompression", wt.DWORD),
        ("biSizeImage", wt.DWORD),
        ("biXPelsPerMeter", wt.LONG),
        ("biYPelsPerMeter", wt.LONG),
        ("biClrUsed", wt.DWORD),
        ("biClrImportant", wt.DWORD),
    ]


u32.GetCursorInfo.argtypes = [ctypes.POINTER(CURSORINFO)]
u32.GetCursorInfo.restype = wt.BOOL
u32.GetIconInfo.argtypes = [wt.HANDLE, ctypes.POINTER(ICONINFO)]
u32.GetIconInfo.restype = wt.BOOL
u32.LoadCursorW.argtypes = [wt.HINSTANCE, ctypes.c_void_p]
u32.LoadCursorW.restype = wt.HANDLE
u32.GetDC.argtypes = [wt.HWND]
u32.GetDC.restype = wt.HDC
u32.ReleaseDC.argtypes = [wt.HWND, wt.HDC]
u32.ReleaseDC.restype = ctypes.c_int

gdi32.GetObjectW.argtypes = [wt.HANDLE, ctypes.c_int, ctypes.c_void_p]
gdi32.GetObjectW.restype = ctypes.c_int
gdi32.GetDIBits.argtypes = [
    wt.HDC,
    wt.HBITMAP,
    wt.UINT,
    wt.UINT,
    ctypes.c_void_p,
    ctypes.POINTER(BITMAPINFOHEADER),
    wt.UINT,
]
gdi32.GetDIBits.restype = ctypes.c_int
gdi32.DeleteObject.argtypes = [wt.HANDLE]
gdi32.DeleteObject.restype = wt.BOOL


def get_ibeam_handle() -> int:
    h = u32.LoadCursorW(None, ctypes.c_void_p(IDC_IBEAM))
    return int(h or 0)


def foreground_info() -> tuple[str, str]:
    hwnd = u32.GetForegroundWindow()
    if not hwnd:
        return "无", ""
    pid = wt.DWORD()
    u32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    name = "?"
    h = k32.OpenProcess(0x1000, False, pid)
    if h:
        buf = ctypes.create_unicode_buffer(512)
        size = wt.DWORD(512)
        if k32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(size)):
            name = buf.value.rsplit("\\", 1)[-1]
        k32.CloseHandle(h)
    cls_buf = ctypes.create_unicode_buffer(128)
    u32.GetClassNameW(hwnd, cls_buf, 128)
    return f"{name}#{pid.value}", cls_buf.value


def inspect_cursor_bitmap(h_cursor: int) -> str:
    """检查光标位图是否全透明，返回简短描述。"""
    if not h_cursor:
        return "空句柄"
    ii = ICONINFO()
    if not u32.GetIconInfo(wt.HANDLE(h_cursor), ctypes.byref(ii)):
        return "GetIconInfo失败"

    try:
        hdc = u32.GetDC(None)
        if not hdc:
            return "GetDC失败"
        try:
            # 1. 有彩色位图时（常见 32bpp 带 Alpha 通道）
            if ii.hbmColor:
                bm = BITMAP()
                if gdi32.GetObjectW(ii.hbmColor, ctypes.sizeof(bm), ctypes.byref(bm)) == 0:
                    return "Color读取失败"
                w, h = bm.bmWidth, abs(bm.bmHeight)
                if w <= 0 or h <= 0:
                    return f"Color空({w}x{h})"
                bmi = BITMAPINFOHEADER()
                bmi.biSize = ctypes.sizeof(BITMAPINFOHEADER)
                bmi.biWidth = w
                bmi.biHeight = -h  # top-down
                bmi.biPlanes = 1
                bmi.biBitCount = 32
                bmi.biCompression = 0  # BI_RGB
                buf = (ctypes.c_uint32 * (w * h))()
                rows = gdi32.GetDIBits(hdc, ii.hbmColor, 0, h, buf, ctypes.byref(bmi), 0)
                if rows == 0:
                    return "Color GetDIBits失败"
                # 32bpp BGRA：高 8 位是 Alpha；若全部为 0，需要结合 AND mask 判断是否全透明
                non_zero_alpha = sum(1 for px in buf if (px >> 24) != 0)
                non_zero_rgb = sum(1 for px in buf if (px & 0x00FFFFFF) != 0)
                if non_zero_alpha > 0:
                    return f"Color({w}x{h}, 有Alpha像素:{non_zero_alpha})"
                if non_zero_rgb > 0:
                    return f"Color({w}x{h}, 无Alpha/有RGB:{non_zero_rgb})"
                # Alpha 和 RGB 全为 0 时，再看 Mask：AND mask 全 1（白色）表示完全透出背景（透明）
                if ii.hbmMask:
                    return f"Color全0 + {_check_and_mask(hdc, ii.hbmMask, w, h, has_color=True)}"
                return f"Color({w}x{h}, 全0透明)"

            # 2. 单色光标（仅 hbmMask，高度为 2*h：上半 AND mask，下半 XOR mask）
            if ii.hbmMask:
                bm = BITMAP()
                if gdi32.GetObjectW(ii.hbmMask, ctypes.sizeof(bm), ctypes.byref(bm)) == 0:
                    return "Mask读取失败"
                w, h_total = bm.bmWidth, abs(bm.bmHeight)
                h = h_total // 2 if h_total >= 2 else h_total
                return _check_and_mask(hdc, ii.hbmMask, w, h, has_color=False)

            return "无位图"
        finally:
            u32.ReleaseDC(None, hdc)
    finally:
        if ii.hbmMask:
            gdi32.DeleteObject(ii.hbmMask)
        if ii.hbmColor:
            gdi32.DeleteObject(ii.hbmColor)


def _check_and_mask(hdc, hbm_mask, w: int, h: int, has_color: bool) -> str:
    """检查单色掩码：AND 全 1（白色）且（无彩色图时）XOR 全 0（黑色）= 完全透明。"""
    if w <= 0 or h <= 0:
        return f"Mask空({w}x{h})"
    total_h = h if has_color else h * 2
    bmi = BITMAPINFOHEADER()
    bmi.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bmi.biWidth = w
    bmi.biHeight = -total_h
    bmi.biPlanes = 1
    bmi.biBitCount = 32
    bmi.biCompression = 0
    buf = (ctypes.c_uint32 * (w * total_h))()
    rows = gdi32.GetDIBits(hdc, hbm_mask, 0, total_h, buf, ctypes.byref(bmi), 0)
    if rows == 0:
        return "Mask GetDIBits失败"
    and_slice = buf[: w * h]
    and_non_white = sum(1 for px in and_slice if (px & 0x00FFFFFF) != 0x00FFFFFF)
    if has_color:
        return f"Mask({w}x{h}, 非白AND:{and_non_white})" if and_non_white else f"全透明({w}x{h})"
    xor_slice = buf[w * h : w * h * 2]
    xor_non_black = sum(1 for px in xor_slice if (px & 0x00FFFFFF) != 0)
    if and_non_white == 0 and xor_non_black == 0:
        return f"单色全透明({w}x{h})"
    return f"单色({w}x{h}, 非白AND:{and_non_white}, 非黑XOR:{xor_non_black})"


def format_flags(flags: int) -> str:
    parts = []
    if flags & CURSOR_SHOWING:
        parts.append("SHOWING")
    if flags & CURSOR_SUPPRESSED:
        parts.append("SUPPRESSED")
    if not parts:
        parts.append("HIDDEN(0)")
    return f"{flags:#x} ({'|'.join(parts)})"


class CursorProbeApp:
    def __init__(self):
        # 告诉操作系统使用程序自身的 DPI 适配
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
        self.root = tk.Tk()
        scale_factor = ctypes.windll.shcore.GetScaleFactorForDevice(0)
        self.root.tk.call("tk", "scaling", scale_factor / 75)

        self.root.title("光标状态探针 (置顶)")
        self.root.attributes("-topmost", True)
        self.root.geometry("560x420+30+30")

        self.ibeam_handle = get_ibeam_handle()
        self.bitmap_cache: dict[int, str] = {}
        self.last_state_key = None

        # 顶部实时状态区
        frame = tk.Frame(self.root, padx=10, pady=8)
        frame.pack(fill=tk.X)

        self.vars = {
            "flags": tk.StringVar(value="-"),
            "hcursor": tk.StringVar(value="-"),
            "bitmap": tk.StringVar(value="-"),
            "judge": tk.StringVar(value="-"),
            "pos": tk.StringVar(value="-"),
            "fg": tk.StringVar(value="-"),
        }

        rows = [
            ("flags", "光标 flags"),
            ("hcursor", "hCursor 句柄"),
            ("bitmap", "位图像素检测"),
            ("judge", "当前规则判定"),
            ("pos", "屏幕坐标"),
            ("fg", "前台进程/类"),
        ]
        for r, (key, label) in enumerate(rows):
            tk.Label(frame, text=label + ":", anchor="w", width=14, font=("Consolas", 10, "bold")).grid(
                row=r, column=0, sticky="w", pady=2
            )
            tk.Label(frame, textvariable=self.vars[key], anchor="w", font=("Consolas", 10)).grid(
                row=r, column=1, sticky="w", pady=2
            )

        # 中部操作按钮
        btn_frame = tk.Frame(self.root, padx=10, pady=2)
        btn_frame.pack(fill=tk.X)
        self.topmost_var = tk.BooleanVar(value=True)
        tk.Checkbutton(
            btn_frame,
            text="窗口置顶",
            variable=self.topmost_var,
            command=lambda: self.root.attributes("-topmost", self.topmost_var.get()),
        ).pack(side=tk.LEFT)
        tk.Button(btn_frame, text="清空日志", command=self.clear_log).pack(side=tk.RIGHT)

        # 底部变化历史区
        self.log_box = scrolledtext.ScrolledText(self.root, font=("Consolas", 9), wrap=tk.NONE)
        self.log_box.pack(fill=tk.BOTH, expand=True, padx=10, pady=(4, 10))

        self.poll()

    def clear_log(self):
        self.log_box.delete("1.0", tk.END)

    def poll(self):
        ci = CURSORINFO()
        ci.cbSize = ctypes.sizeof(CURSORINFO)
        ok = u32.GetCursorInfo(ctypes.byref(ci))
        fg_proc, fg_cls = foreground_info()

        if ok:
            flags = int(ci.flags)
            h_cursor = int(ci.hCursor or 0)
            pos = (int(ci.ptScreenPos.x), int(ci.ptScreenPos.y))

            if h_cursor not in self.bitmap_cache:
                # 仅在遇到新句柄时检测像素（避免频繁调用），缓存上限防内存增长
                if len(self.bitmap_cache) > 256:
                    self.bitmap_cache.clear()
                self.bitmap_cache[h_cursor] = inspect_cursor_bitmap(h_cursor)
            bmp_desc = self.bitmap_cache[h_cursor]

            showing = (flags & CURSOR_SHOWING) != 0
            is_custom = h_cursor > SYSTEM_HANDLE_MAX
            is_ibeam = h_cursor == self.ibeam_handle and self.ibeam_handle != 0
            would_show = showing and (is_custom or is_ibeam)

            kind = "自定义(>0x20000)" if is_custom else ("I-Beam" if is_ibeam else "其他系统光标")
            judge_text = f"{'显示' if would_show else '隐藏'} [{kind}]"

            self.vars["flags"].set(format_flags(flags))
            self.vars["hcursor"].set(f"{h_cursor:#x}")
            self.vars["bitmap"].set(bmp_desc)
            self.vars["judge"].set(judge_text)
            self.vars["pos"].set(f"({pos[0]}, {pos[1]})")
            self.vars["fg"].set(f"{fg_proc} [{fg_cls}]")

            state_key = (flags, h_cursor, fg_proc)
            if state_key != self.last_state_key:
                self.last_state_key = state_key
                line = (
                    f"{time.strftime('%H:%M:%S')} | flags={format_flags(flags)} | "
                    f"h={h_cursor:#x} | {bmp_desc} | {judge_text} | {fg_proc}\n"
                )
                self.log_box.insert(tk.END, line)
                self.log_box.see(tk.END)
        else:
            self.vars["flags"].set("GetCursorInfo 失败")

        self.root.after(100, self.poll)

    def run(self):
        self.root.mainloop()


if __name__ == "__main__":
    CursorProbeApp().run()
