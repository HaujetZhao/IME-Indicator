# -*- coding: utf-8 -*-
"""端到端实测：设置窗口隐藏而非退出。
1. 拉起宿主+设置 → 2. 托盘「设置」(WM_COMMAND IDM_SETTINGS) 切换：可见→隐藏（进程存活）
→ 3. 再切换：隐藏→恢复可见 → 4. 隐藏态下宿主退出 → 设置进程仍被联动带走。
"""
import ctypes
import subprocess
import sys
import time
from ctypes import wintypes

user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32

WM_CLOSE = 0x0010
WM_COMMAND = 0x0111
IDM_SETTINGS = 1000
SYNCHRONIZE = 0x00100000
WAIT_TIMEOUT = 0x102

user32.FindWindowW.restype = wintypes.HWND
user32.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
user32.IsWindowVisible.restype = wintypes.BOOL
user32.IsWindowVisible.argtypes = [wintypes.HWND]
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


def tray_settings(tray):
    user32.PostMessageW(tray, WM_COMMAND, IDM_SETTINGS, 0)


def wait_gone(pid, timeout_s):
    h = kernel32.OpenProcess(SYNCHRONIZE, False, pid)
    if not h:
        return True
    return kernel32.WaitForSingleObject(h, timeout_s * 1000) != WAIT_TIMEOUT


def visible(hwnd):
    return bool(user32.IsWindowVisible(ctypes.c_void_p(hwnd)))


EXE = sys.argv[1]
host = subprocess.Popen([EXE])
time.sleep(2)
settings = subprocess.Popen([EXE, "--settings"])
time.sleep(3)

tray = user32.FindWindowW("IMETrayWindowClass", "IME Indicator Tray")
assert tray, "找不到托盘隐藏窗口"
hwnd = read_shm_hwnd()
assert hwnd and visible(hwnd), "设置窗口未处于可见初始态"
assert settings.poll() is None
print(f"host pid={host.pid} settings pid={settings.pid} hwnd={hwnd:#x} 可见")

# 切换一：可见 → 隐藏，进程必须存活
tray_settings(tray)
time.sleep(1)
assert not visible(hwnd), "托盘「设置」未将窗口隐藏"
assert settings.poll() is None, "隐藏后设置进程退出了（应为常驻）"
print("切换一：窗口已隐藏，进程存活")

# 切换二：隐藏 → 恢复可见
tray_settings(tray)
time.sleep(1)
assert visible(hwnd), "托盘「设置」未将隐藏窗口唤出"
assert settings.poll() is None
print("切换二：窗口恢复可见，进程存活")

# Alt+F4（WM_CLOSE 直达设置窗口）→ 仅隐藏，进程存活
user32.PostMessageW(ctypes.c_void_p(hwnd), WM_CLOSE, 0, 0)
time.sleep(1)
assert not visible(hwnd), "Alt+F4 未将窗口隐藏"
assert settings.poll() is None, "Alt+F4 后设置进程退出了（应为常驻）"
print("Alt+F4：窗口隐藏，进程存活")

# Alt+F4 隐藏后托盘仍可唤出
tray_settings(tray)
time.sleep(1)
assert visible(hwnd), "托盘「设置」未唤出 Alt+F4 隐藏的窗口"
print("托盘唤出 Alt+F4 隐藏的窗口：正常")

# 隐藏态下宿主退出 → 设置进程仍被带走
tray_settings(tray)
time.sleep(1)
assert not visible(hwnd)
user32.PostMessageW(tray, WM_CLOSE, 0, 0)
assert wait_gone(host.pid, 10), "宿主未退出"
assert wait_gone(settings.pid, 10), "隐藏态下设置进程未随宿主退出"
print("PASS: 显隐开关与 Alt+F4 均为隐藏，宿主退出仍联动关闭")
