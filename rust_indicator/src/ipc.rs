//! 跨进程 IPC 与设置窗口单实例控制

use std::mem::size_of;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SW_HIDE, SW_RESTORE,
    WM_CLOSE, WM_COPYDATA,
};

pub const SETTINGS_ARG: &str = "--settings";
pub const TRAY_WINDOW_CLASS: PCWSTR = w!("IMETrayWindowClass");
pub const TRAY_WINDOW_TITLE: PCWSTR = w!("IME Indicator Tray");

const CMD_PREVIEW_TOML: usize = 1;
const CMD_RELOAD_DISK: usize = 2;
const CMD_RESTART_HOST: usize = 3;
const CMD_RESTART_HOST_ELEVATED: usize = 4;
const SETTINGS_HWND_SHM: PCWSTR = w!("Local\\ime_indicator_settings_hwnd");
const SETTINGS_INSTANCE_MUTEX: PCWSTR = w!("Local\\ime_indicator_settings");
/// 托盘宿主的单实例互斥体：设置窗用它判断宿主是否还活着。
pub const HOST_INSTANCE_MUTEX: PCWSTR = w!("Local\\ime_indicator_instance");
const SETTINGS_SPAWN_COOLDOWN: Duration = Duration::from_millis(1000);
/// 「唤出设置窗口」命名事件：宿主常驻时再次运行 exe 通过置位它请宿主切换设置窗显隐。
/// 走内核对象而非窗口消息：提权宿主收不到低完整性进程的 `WM_COPYDATA`（UIPI），
/// 命名事件不受完整性级别限制。宿主拉起的设置子进程继承宿主权限，IPC 不再降级。
const SHOW_SETTINGS_EVENT: PCWSTR = w!("Local\\ime_indicator_show_settings");

/// 持有设置进程创建的文件映射句柄，确保设置窗口存活期间命名共享内存不被内核回收
static SETTINGS_SHM_HANDLE: Mutex<Option<isize>> = Mutex::new(None);
/// 记录最近一次拉起 `--settings` 子进程时间，避免冷启动完成前重复点击导致双开
static LAST_SETTINGS_SPAWN: Mutex<Option<Instant>> = Mutex::new(None);

/// 设置进程向后台托盘进程发送的 IPC 命令
pub enum IpcCommand {
    PreviewToml(String),
    ReloadDisk,
    RestartHost,
    RestartHostElevated,
}

/// 发送预览 TOML 文本给后台主进程（仅刷新内存配置，不写盘）
pub fn send_preview_toml(toml: &str) -> bool {
    send_copydata(CMD_PREVIEW_TOML, toml.as_bytes()) == IpcSend::Sent
}

/// 通知后台主进程从磁盘重新加载配置
pub fn send_reload_disk() -> bool {
    send_copydata(CMD_RELOAD_DISK, &[]) == IpcSend::Sent
}

/// 设置进程向宿主发送命令的结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcSend {
    Sent,
    /// 托盘窗口不存在：宿主未运行
    HostNotFound,
    /// 托盘窗口存在但消息被拒：宿主为提权进程时，UIPI 拒绝低权限进程的消息
    SendRejected,
}

/// 通知后台托盘主进程重启自身
pub fn send_restart_host() -> IpcSend {
    send_copydata(CMD_RESTART_HOST, &[])
}

/// 通知后台托盘主进程以管理员身份重启自身（宿主侧触发 UAC）
pub fn send_restart_host_elevated() -> IpcSend {
    send_copydata(CMD_RESTART_HOST_ELEVATED, &[])
}

fn send_copydata(cmd: usize, payload: &[u8]) -> IpcSend {
    unsafe {
        let Ok(hwnd) = FindWindowW(TRAY_WINDOW_CLASS, TRAY_WINDOW_TITLE) else {
            return IpcSend::HostNotFound;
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
        if SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            1000,
            None,
        )
        .0 != 0
        {
            IpcSend::Sent
        } else {
            IpcSend::SendRejected
        }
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
        CMD_RESTART_HOST_ELEVATED => Some(IpcCommand::RestartHostElevated),
        _ => None,
    }
}

/// 将设置窗口 `HWND` 发布到命名共享内存 `Local\ime_indicator_settings_hwnd`（供置前与退出关闭查询，不依赖窗口标题）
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

/// 从共享内存读回存活的设置窗口 `HWND`；设置进程未启动或窗口已销毁时返回 `None`
fn read_settings_hwnd() -> Option<HWND> {
    unsafe {
        let Ok(mapping) = OpenFileMappingW(FILE_MAP_READ.0, false, SETTINGS_HWND_SHM) else {
            return None;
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

        let hwnd = HWND(raw_hwnd as *mut _);
        IsWindow(hwnd).as_bool().then_some(hwnd)
    }
}

/// 若已有设置窗口存活则恢复并置前，返回是否成功命中
pub fn focus_existing_settings_window() -> bool {
    let Some(hwnd) = read_settings_hwnd() else {
        return false;
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// 托盘菜单「设置」开关：窗口可见且未最小化则隐藏，否则恢复并置前；返回是否命中存活窗口
fn toggle_settings_window() -> bool {
    let Some(hwnd) = read_settings_hwnd() else {
        return false;
    };
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        } else {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    true
}

/// 宿主投递 `WM_CLOSE` 时携带的魔数 `wparam`（该参数闲置，DefWindowProc 忽略）：
/// 区分「随宿主退出」与「用户 Alt+F4 仅隐藏」。设置窗口子类化 wndproc 收到即置位进程内标志。
pub const HOST_QUIT_WPARAM: usize = 0x494D_4551; // "IMEQ"

static HOST_QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// 由设置窗口子类化 wndproc 在收到宿主魔数 `WM_CLOSE` 时标记
pub fn note_host_quit() {
    HOST_QUIT_REQUESTED.store(true, Ordering::SeqCst);
}

/// 设置侧查询：宿主是否要求随行退出
pub fn shutdown_requested() -> bool {
    HOST_QUIT_REQUESTED.load(Ordering::SeqCst)
}

/// 托盘宿主是否仍在运行：宿主不在时设置窗没有可唤回的入口，关闭就该退出而非隐藏。
pub fn host_running() -> bool {
    unsafe {
        let Ok(mutex) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, HOST_INSTANCE_MUTEX) else {
            return false;
        };
        let _ = CloseHandle(mutex);
        true
    }
}

/// 宿主退出时向存活的设置窗口投递带魔数的 `WM_CLOSE`，令其随宿主真正退出
/// （异步投递，不阻塞退出收尾）。仅退出路径调用：宿主重启须保留设置窗——
/// 其「系统」页的「重启宿主」触发后仍留在窗口内提示结果。
pub fn close_settings_window() {
    if let Some(hwnd) = read_settings_hwnd() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(HOST_QUIT_WPARAM), LPARAM(0));
        }
    }
}

/// 置位「唤出设置窗口」事件；宿主未运行（事件不存在）时静默返回
pub fn signal_show_settings() {
    unsafe {
        if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, SHOW_SETTINGS_EVENT) {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
    }
}

/// 宿主侧监听线程：阻塞等待唤出请求，收到即置前/拉起设置窗口；`running` 为假时退出
pub fn watch_show_settings(running: &AtomicBool) {
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, SHOW_SETTINGS_EVENT) else {
            return;
        };
        while running.load(Ordering::SeqCst) {
            if WaitForSingleObject(event, 500) == WAIT_OBJECT_0 {
                show_or_spawn_settings();
            }
        }
        let _ = CloseHandle(event);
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

/// 托盘菜单「设置」：切换已打开设置窗口的显隐；无存活窗口则防抖拉起 `--settings` 子进程
pub fn toggle_or_spawn_settings() {
    if toggle_settings_window() {
        return;
    }
    spawn_settings_cooldown();
}

/// 再次运行 exe 的唤出请求：置前已有设置窗口；无存活窗口则防抖拉起
pub fn show_or_spawn_settings() {
    if focus_existing_settings_window() {
        return;
    }
    spawn_settings_cooldown();
}

/// 防抖拉起 `--settings` 子进程：冷却期内或在启动途中则跳过
fn spawn_settings_cooldown() {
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
