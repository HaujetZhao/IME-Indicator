# -*- coding: utf-8 -*-
"""回归实测：宿主重启时设置窗口必须存活（其「重启宿主」按钮发 IPC 后还要留窗弹 toast）。
1. 拉起宿主+设置 → 2. 向托盘发 WM_COPYDATA(CMD_RESTART_HOST)（与设置页按钮同路径）
→ 3. 断言旧宿主退出、新宿主拉起、设置进程存活 → 4. 再走退出路径，断言联动关闭。
"""
import ctypes
import struct
import subprocess
import sys
import time
from ctypes import wintypes

user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32

WM_CLOSE = 0x0010
WM_COPYDATA = 0x004A
CMD_RESTART_HOST = 3
SYNCHRONIZE = 0x00100000
WAIT_TIMEOUT = 0x102

user32.FindWindowW.restype = wintypes.HWND
user32.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
user32.SendMessageTimeoutW.restype = ctypes.c_longlong
user32.SendMessageTimeoutW.argtypes = [wintypes.HWND, wintypes.UINT, ctypes.c_size_t,
                                       ctypes.c_void_p, wintypes.UINT, wintypes.UINT,
                                       ctypes.POINTER(wintypes.DWORD)]
user32.PostMessageW.restype = wintypes.BOOL
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, ctypes.c_size_t, ctypes.c_ssize_t]
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.WaitForSingleObject.restype = wintypes.DWORD
kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]

SMTO_ABORTIFHUNG = 0x0002


class COPYDATASTRUCT(ctypes.Structure):
    _fields_ = [("dwData", ctypes.c_size_t), ("cbData", wintypes.DWORD), ("lpData", ctypes.c_void_p)]


def find_tray():
    return user32.FindWindowW("IMETrayWindowClass", "IME Indicator Tray")


def send_restart(tray):
    cds = COPYDATASTRUCT(CMD_RESTART_HOST, 0, None)
    user32.SendMessageTimeoutW(tray, WM_COPYDATA, 0, ctypes.byref(cds), SMTO_ABORTIFHUNG, 3000, None)


def wait_gone(pid, timeout_s):
    h = kernel32.OpenProcess(SYNCHRONIZE, False, pid)
    if not h:
        return True
    return kernel32.WaitForSingleObject(h, timeout_s * 1000) != WAIT_TIMEOUT


def wait_tray(dead_hwnd, timeout_s):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        t = find_tray()
        if t and t != dead_hwnd:
            return t
        time.sleep(0.2)
    return 0


EXE = sys.argv[1]
host = subprocess.Popen([EXE])
time.sleep(2)
settings = subprocess.Popen([EXE, "--settings"])
time.sleep(3)

tray = find_tray()
assert tray, "找不到托盘隐藏窗口"
assert settings.poll() is None, "设置进程前置失败"
print(f"host pid={host.pid} settings pid={settings.pid} tray={tray:#x}")

send_restart(tray)

assert wait_gone(host.pid, 15), "旧宿主未在 15s 内退出"
assert settings.poll() is None, "重启过程中设置进程被误关"
new_tray = wait_tray(tray, 15)
assert new_tray, "新宿主未在 15s 内拉起托盘窗口"
print(f"旧宿主已退出，新宿主 tray={new_tray:#x}，设置窗口存活")

user32.PostMessageW(new_tray, WM_CLOSE, 0, 0)
assert wait_gone(settings.pid, 10), "新宿主退出后设置进程未联动关闭"
print("PASS: 重启保留设置窗口，退出联动关闭")
