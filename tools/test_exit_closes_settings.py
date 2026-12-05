# -*- coding: utf-8 -*-
"""端到端实测：宿主退出时设置子进程随之一同关闭。
1. 拉起宿主 → 2. 拉起 --settings 子进程 → 3. 校验共享内存发布的是真实设置窗口
→ 4. 向托盘隐藏窗口投 WM_CLOSE（与托盘菜单退出同路径）→ 5. 断言两个进程均已退出。
"""
import ctypes
import subprocess
import sys
import time
from ctypes import wintypes

user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32

WM_CLOSE = 0x0010
SYNCHRONIZE = 0x00100000
WAIT_TIMEOUT = 0x102

user32.FindWindowW.restype = wintypes.HWND
user32.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
user32.GetClassNameW.restype = ctypes.c_int
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.PostMessageW.restype = wintypes.BOOL
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, ctypes.c_size_t, ctypes.c_ssize_t]
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.WaitForSingleObject.restype = wintypes.DWORD
kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
kernel32.OpenFileMappingW.restype = wintypes.HANDLE
kernel32.OpenFileMappingW.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.LPCWSTR]
kernel32.MapViewOfFile.restype = ctypes.c_void_p
kernel32.MapViewOfFile.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, ctypes.c_size_t]
kernel32.UnmapViewOfFile.argtypes = [ctypes.c_void_p]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

FILE_MAP_READ = 0x0004


def read_shm_hwnd():
    m = kernel32.OpenFileMappingW(FILE_MAP_READ, False, "Local\\ime_indicator_settings_hwnd")
    if not m:
        return 0
    view = kernel32.MapViewOfFile(m, FILE_MAP_READ, 0, 0, ctypes.sizeof(ctypes.c_ssize_t))
    val = 0
    if view:
        val = ctypes.c_ssize_t.from_address(view).value
        kernel32.UnmapViewOfFile(view)
    kernel32.CloseHandle(m)
    return val


def window_pid(hwnd):
    pid = wintypes.DWORD(0)
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    return pid.value


def wait_gone(pid, timeout_s):
    h = kernel32.OpenProcess(SYNCHRONIZE, False, pid)
    if not h:
        return True
    return kernel32.WaitForSingleObject(h, timeout_s * 1000) != WAIT_TIMEOUT


EXE = sys.argv[1]
host = subprocess.Popen([EXE])
time.sleep(2)
settings = subprocess.Popen([EXE, "--settings"])
time.sleep(3)

tray = user32.FindWindowW("IMETrayWindowClass", "IME Indicator Tray")
assert tray, "找不到托盘隐藏窗口，宿主未正常启动"
assert settings.poll() is None, "设置进程启动后即退出，前置失败"

hwnd = ctypes.c_void_p(read_shm_hwnd())
assert hwnd, "共享内存里没有设置窗口 HWND"
cls = ctypes.create_unicode_buffer(64)
user32.GetClassNameW(hwnd, cls, 64)
print(f"host pid={host.pid} settings pid={settings.pid} shm hwnd={hwnd.value:#x} class={cls.value!r} owner_pid={window_pid(hwnd)}")
assert window_pid(hwnd) == settings.pid, "共享内存发布的 HWND 不属于设置进程"
assert cls.value != "Winit Thread Event Target", "发布的仍是 winit 内部消息窗"

user32.PostMessageW(tray, WM_CLOSE, 0, 0)

assert wait_gone(host.pid, 10), "宿主未在 10s 内退出"
assert wait_gone(settings.pid, 10), "设置进程未随宿主退出"
print("PASS: 宿主退出后设置窗口随之关闭")
