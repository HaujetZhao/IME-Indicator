//! 跨进程 IPC 与设置窗口单实例控制

use std::mem::size_of;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, INVALID_HANDLE_VALUE,
    LPARAM, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentThreadId, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, FindWindowW, IsWindow, IsWindowVisible, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SW_RESTORE, WM_COPYDATA,
};

pub const SETTINGS_ARG: &str = "--settings";
pub const TRAY_WINDOW_CLASS: PCWSTR = w!("IMETrayWindowClass");
pub const TRAY_WINDOW_TITLE: PCWSTR = w!("IME Indicator Tray");

const CMD_PREVIEW_TOML: usize = 1;
const CMD_RELOAD_DISK: usize = 2;
const CMD_RESTART_HOST: usize = 3;
const SETTINGS_HWND_SHM: PCWSTR = w!("Local\\ime_indicator_settings_hwnd");
const SETTINGS_INSTANCE_MUTEX: PCWSTR = w!("Local\\ime_indicator_settings");
const SETTINGS_SPAWN_COOLDOWN: Duration = Duration::from_millis(1000);

/// 持有设置进程创建的文件映射句柄，确保设置窗口存活期间命名共享内存不被内核回收
static SETTINGS_SHM_HANDLE: Mutex<Option<isize>> = Mutex::new(None);
/// 记录最近一次拉起 `--settings` 子进程时间，避免冷启动完成前重复点击导致双开
static LAST_SETTINGS_SPAWN: Mutex<Option<Instant>> = Mutex::new(None);

/// 设置进程向后台托盘进程发送的 IPC 命令
pub enum IpcCommand {
    PreviewToml(String),
    ReloadDisk,
    RestartHost,
}

/// 发送预览 TOML 文本给后台主进程（仅刷新内存配置，不写盘）
pub fn send_preview_toml(toml: &str) -> bool {
    send_copydata(CMD_PREVIEW_TOML, toml.as_bytes())
}

/// 通知后台主进程从磁盘重新加载配置
pub fn send_reload_disk() -> bool {
    send_copydata(CMD_RELOAD_DISK, &[])
}

/// 通知后台托盘主进程重启自身
pub fn send_restart_host() -> bool {
    send_copydata(CMD_RESTART_HOST, &[])
}

fn send_copydata(cmd: usize, payload: &[u8]) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(TRAY_WINDOW_CLASS, TRAY_WINDOW_TITLE) else {
            return false;
        };
        let cds = COPYDATASTRUCT {
            dwData: cmd,
            cbData: payload.len() as u32,
            lpData: if payload.is_empty() {
                std::ptr::null_mut()
            } else {
                payload.as_ptr() as *mut _
            },
        };
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            1000,
            None,
        )
        .0 != 0
    }
}

/// 从 `WM_COPYDATA` 的 `lparam` 解包并校验跨进程 IPC 命令
///
/// # Safety
/// 调用方须确保在目标窗口消息循环内处理有效 `WM_COPYDATA` 消息时调用。
pub unsafe fn decode_copydata(lparam: LPARAM) -> Option<IpcCommand> {
    if lparam.0 == 0 {
        return None;
    }
    let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
    match cds.dwData {
        CMD_PREVIEW_TOML => {
            let bytes = if cds.cbData == 0 {
                &[]
            } else if !cds.lpData.is_null() {
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
            } else {
                return None;
            };
            std::str::from_utf8(bytes)
                .ok()
                .map(|s| IpcCommand::PreviewToml(s.to_string()))
        }
        CMD_RELOAD_DISK => Some(IpcCommand::ReloadDisk),
        CMD_RESTART_HOST => Some(IpcCommand::RestartHost),
        _ => None,
    }
}

/// 若当前线程已存在可见窗口，将其 `HWND` 发布到共享内存供置前查询
pub fn publish_current_thread_window() -> bool {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                *(lparam.0 as *mut isize) = hwnd.0 as isize;
                return BOOL(0);
            }
            BOOL(1)
        }
    }

    let mut found: isize = 0;
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_proc),
            LPARAM(&mut found as *mut isize as isize),
        );
    }
    if found == 0 {
        return false;
    }
    publish_settings_hwnd(found);
    true
}

/// 将设置窗口 `HWND` 发布到命名共享内存 `Local\ime_indicator_settings_hwnd`（供置前查询，不依赖窗口标题）
pub fn publish_settings_hwnd(hwnd: isize) {
    unsafe {
        let mut guard = SETTINGS_SHM_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
        let mapping = match *guard {
            Some(raw) => HANDLE(raw as *mut _),
            None => {
                let Ok(h) = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    size_of::<isize>() as u32,
                    SETTINGS_HWND_SHM,
                ) else {
                    return;
                };
                *guard = Some(h.0 as isize);
                h
            }
        };
        let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, size_of::<isize>()).Value;
        if !view.is_null() {
            std::ptr::write_volatile(view as *mut isize, hwnd);
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view });
        }
    }
}

/// 若已有设置窗口存活则恢复并置前，返回是否成功命中
pub fn focus_existing_settings_window() -> bool {
    unsafe {
        let Ok(mapping) = OpenFileMappingW(FILE_MAP_READ.0, false, SETTINGS_HWND_SHM) else {
            return false;
        };
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, size_of::<isize>()).Value;
        let raw_hwnd = if !view.is_null() {
            let val = std::ptr::read_volatile(view as *const isize);
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view });
            val
        } else {
            0
        };
        let _ = CloseHandle(mapping);

        if raw_hwnd == 0 {
            return false;
        }
        let hwnd = HWND(raw_hwnd as *mut _);
        if IsWindow(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            return true;
        }
        false
    }
}

fn is_settings_process_running() -> bool {
    unsafe {
        let Ok(mutex) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, SETTINGS_INSTANCE_MUTEX)
        else {
            return false;
        };
        let _ = CloseHandle(mutex);
        true
    }
}

/// 优先置前已打开的设置窗口；否则防抖拉起 `--settings` 子进程
pub fn open_or_focus_settings() {
    if focus_existing_settings_window() {
        return;
    }
    if is_settings_process_running() {
        return;
    }
    let mut last_spawn = LAST_SETTINGS_SPAWN
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if last_spawn.is_some_and(|t| now.duration_since(t) < SETTINGS_SPAWN_COOLDOWN) {
        return;
    }
    *last_spawn = Some(now);
    drop(last_spawn);

    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg(SETTINGS_ARG).spawn();
    }
}

/// 抢占 `--settings` 独立单实例互斥锁；若已被占用则尝试置前已有设置窗口并返回 `None`
pub fn acquire_settings_instance_lock() -> Option<HANDLE> {
    unsafe {
        let Ok(mutex) = CreateMutexW(None, false, SETTINGS_INSTANCE_MUTEX) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            focus_existing_settings_window();
            return None;
        }
        Some(mutex)
    }
}
