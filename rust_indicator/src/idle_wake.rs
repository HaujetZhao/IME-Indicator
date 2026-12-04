//! 系统级活动监听与事件驱动真休眠控制器（Raw Input + SetWinEventHook）
//!
//! 在独立隐藏消息窗口线程上监听全局键鼠原始输入（`RIDEV_INPUTSINK`）以及前景/焦点切换事件，
//! 使检测线程与鼠标跟随线程在用户静默时彻底让出 CPU，并在新活动到来瞬间零延迟唤醒。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use log::{debug, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, TranslateMessage, EVENT_OBJECT_FOCUS,
    EVENT_SYSTEM_FOREGROUND, HWND_MESSAGE, MSG, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_APP, WM_INPUT, WNDCLASSEXW,
};

use crate::win_ctx::to_wide;

/// 自定义退出消息：通知隐藏消息窗口线程退出 `GetMessageW` 循环
const WM_APP_QUIT: u32 = WM_APP + 1;

/// 自动复位内核事件句柄的 `Send + Sync` 包装，析构时自动 `CloseHandle`
struct SyncEvent(HANDLE);

unsafe impl Send for SyncEvent {}
unsafe impl Sync for SyncEvent {}

impl SyncEvent {
    fn new_auto_reset() -> Self {
        let handle = unsafe { CreateEventW(None, false, false, None) }.unwrap_or_default();
        Self(handle)
    }
}

impl Drop for SyncEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

/// 休眠等待结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// 被活动事件唤醒，或进入休眠前二次校验发现已恢复活跃
    Woken,
    /// 等待超时（无新活动）
    TimedOut,
    /// 控制器已关闭
    Shutdown,
}

/// 跨线程共享的唤醒状态与零系统调用节流原语
struct WakeState {
    last_activity_ms: AtomicU64,
    detector_sleeping: AtomicBool,
    mouse_sleeping: AtomicBool,
    detector_event: SyncEvent,
    mouse_event: SyncEvent,
    shutdown_requested: AtomicBool,
}

impl WakeState {
    fn new() -> Self {
        Self {
            last_activity_ms: AtomicU64::new(unsafe { GetTickCount64() }),
            detector_sleeping: AtomicBool::new(false),
            mouse_sleeping: AtomicBool::new(false),
            detector_event: SyncEvent::new_auto_reset(),
            mouse_event: SyncEvent::new_auto_reset(),
            shutdown_requested: AtomicBool::new(false),
        }
    }

    fn is_idle(&self, threshold_ms: u64) -> bool {
        let now = unsafe { GetTickCount64() };
        let last = self.last_activity_ms.load(Ordering::Acquire);
        now.saturating_sub(last) >= threshold_ms
    }

    /// 活动通知：更新时间戳；仅当目标线程确实处于休眠态时才触发 `SetEvent`，
    /// 避免活跃期高频鼠标移动产生多余的系统调用。
    fn notify_activity(&self) {
        let now = unsafe { GetTickCount64() };
        self.last_activity_ms.store(now, Ordering::Release);
        if self.detector_sleeping.swap(false, Ordering::AcqRel) && !self.detector_event.0.is_invalid()
        {
            unsafe {
                let _ = SetEvent(self.detector_event.0);
            }
        }
        if self.mouse_sleeping.swap(false, Ordering::AcqRel) && !self.mouse_event.0.is_invalid() {
            unsafe {
                let _ = SetEvent(self.mouse_event.0);
            }
        }
    }

    /// 进入休眠等待（含防 lost-wakeup 二次校验）：
    /// 1. 清除可能残留的旧信号，避免上一次临界唤醒遗留导致虚假醒来；
    /// 2. 先置 `sleeping = true`（`SeqCst`），再二次校验 `is_idle` 与 `shutdown_requested`；
    /// 3. 确认仍处于空闲且未关闭后才阻塞在 `WaitForSingleObject`；醒来后立即复位 `sleeping = false`。
    fn wait_for(
        &self,
        sleeping_flag: &AtomicBool,
        event: HANDLE,
        threshold_ms: u64,
        timeout_ms: u32,
    ) -> WaitOutcome {
        if self.shutdown_requested.load(Ordering::SeqCst) {
            return WaitOutcome::Shutdown;
        }
        if event.is_invalid() {
            return WaitOutcome::Woken;
        }

        unsafe {
            let _ = ResetEvent(event);
        }
        sleeping_flag.store(true, Ordering::SeqCst);

        if self.shutdown_requested.load(Ordering::SeqCst) {
            sleeping_flag.store(false, Ordering::SeqCst);
            return WaitOutcome::Shutdown;
        }
        if !self.is_idle(threshold_ms) {
            sleeping_flag.store(false, Ordering::SeqCst);
            return WaitOutcome::Woken;
        }

        let wait_res = unsafe { WaitForSingleObject(event, timeout_ms) };
        sleeping_flag.store(false, Ordering::SeqCst);

        if self.shutdown_requested.load(Ordering::SeqCst) {
            WaitOutcome::Shutdown
        } else if wait_res == WAIT_OBJECT_0 {
            WaitOutcome::Woken
        } else if wait_res == WAIT_TIMEOUT {
            WaitOutcome::TimedOut
        } else {
            WaitOutcome::Woken
        }
    }
}

thread_local! {
    /// 监听线程局部持有 `WakeState`：
    /// `WINEVENT_OUTOFCONTEXT` 回调与 `HWND_MESSAGE` 窗口过程均固定运行在该线程上，
    /// 通过 `thread_local!` 访问可避免全局静态指针与跨线程生命周期风险。
    static LOCAL_WAKE: RefCell<Option<Arc<WakeState>>> = const { RefCell::new(None) };
}

fn notify_from_thread_local() {
    LOCAL_WAKE.with(|cell| {
        if let Some(ref wake) = *cell.borrow() {
            wake.notify_activity();
        }
    });
}

/// 系统级活动监听器：管理隐藏消息窗口线程、Raw Input 与 WinEventHook 生命周期
pub struct ActivityMonitor {
    wake: Arc<WakeState>,
    msg_hwnd: Arc<AtomicIsize>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ActivityMonitor {
    /// 启动后台活动监听线程并等待隐藏消息窗口与钩子初始化完成
    pub fn new() -> Self {
        let wake = Arc::new(WakeState::new());
        let msg_hwnd = Arc::new(AtomicIsize::new(0));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);

        let wake_bg = wake.clone();
        let hwnd_bg = msg_hwnd.clone();
        let handle = thread::spawn(move || {
            run_listener_thread(wake_bg, hwnd_bg, ready_tx);
        });
        let _ = ready_rx.recv();

        Self {
            wake,
            msg_hwnd,
            thread: Mutex::new(Some(handle)),
        }
    }

    /// 判断自上次系统活动以来是否已静默超过 `threshold_ms` 毫秒
    pub fn is_idle(&self, threshold_ms: u64) -> bool {
        self.wake.is_idle(threshold_ms)
    }

    /// 检测线程进入休眠等待
    pub fn wait_detector(&self, threshold_ms: u64, timeout_ms: u32) -> WaitOutcome {
        self.wake.wait_for(
            &self.wake.detector_sleeping,
            self.wake.detector_event.0,
            threshold_ms,
            timeout_ms,
        )
    }

    /// 鼠标跟随线程进入休眠等待
    pub fn wait_mouse(&self, threshold_ms: u64, timeout_ms: u32) -> WaitOutcome {
        self.wake.wait_for(
            &self.wake.mouse_sleeping,
            self.wake.mouse_event.0,
            threshold_ms,
            timeout_ms,
        )
    }

    /// 停止活动监听并唤醒所有可能正在休眠的工作线程（幂等，可安全重复调用）
    pub fn shutdown(&self) {
        // 必须先置 shutdown_requested（SeqCst），再 SetEvent，保证与 wait_for 的 ResetEvent 不发生竞态
        self.wake.shutdown_requested.store(true, Ordering::SeqCst);
        unsafe {
            if !self.wake.detector_event.0.is_invalid() {
                let _ = SetEvent(self.wake.detector_event.0);
            }
            if !self.wake.mouse_event.0.is_invalid() {
                let _ = SetEvent(self.wake.mouse_event.0);
            }
        }

        let raw_hwnd = self.msg_hwnd.swap(0, Ordering::AcqRel);
        if raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut std::ffi::c_void),
                    WM_APP_QUIT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }

        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for ActivityMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_listener_thread(
    wake: Arc<WakeState>,
    msg_hwnd: Arc<AtomicIsize>,
    ready_tx: mpsc::SyncSender<()>,
) {
    LOCAL_WAKE.with(|cell| {
        *cell.borrow_mut() = Some(wake);
    });

    let hwnd = unsafe { create_message_window() };
    if !hwnd.0.is_null() {
        msg_hwnd.store(hwnd.0 as isize, Ordering::Release);
        unsafe {
            register_raw_input(hwnd);
        }
    } else {
        warn!("[idle_wake] 创建 HWND_MESSAGE 隐藏窗口失败，Raw Input 监听不可用");
    }

    let fg_hook = unsafe { install_win_event_hook(EVENT_SYSTEM_FOREGROUND) };
    let focus_hook = unsafe { install_win_event_hook(EVENT_OBJECT_FOCUS) };
    debug!(
        "[idle_wake] 监听线程就绪: hwnd={:?} fg_hook={:?} focus_hook={:?}",
        hwnd.0, fg_hook.0, focus_hook.0
    );

    let _ = ready_tx.send(());

    if !hwnd.0.is_null() {
        unsafe {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe {
        if !fg_hook.is_invalid() {
            let _ = UnhookWinEvent(fg_hook);
        }
        if !focus_hook.is_invalid() {
            let _ = UnhookWinEvent(focus_hook);
        }
        if !hwnd.0.is_null() {
            let _ = DestroyWindow(hwnd);
        }
    }

    LOCAL_WAKE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

unsafe fn create_message_window() -> HWND {
    unsafe {
        let h_instance: HMODULE = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("IMEIndicator_IdleWake");

        extern "system" fn wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe {
                match msg {
                    WM_INPUT => {
                        notify_from_thread_local();
                        DefWindowProcW(hwnd, msg, wparam, lparam)
                    }
                    WM_APP_QUIT => {
                        PostQuitMessage(0);
                        LRESULT(0)
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
        }

        let wnd_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: h_instance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wnd_class);

        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            h_instance,
            None,
        )
        .unwrap_or_default()
    }
}

unsafe fn register_raw_input(hwnd: HWND) {
    let devices = [
        // 鼠标 (Generic Desktop / Mouse)
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        // 键盘 (Generic Desktop / Keyboard)
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];
    if let Err(err) = unsafe {
        RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
    } {
        warn!("[idle_wake] RegisterRawInputDevices 注册失败: {err}");
    }
}

unsafe fn install_win_event_hook(event: u32) -> HWINEVENTHOOK {
    unsafe {
        SetWinEventHook(
            event,
            event,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    }
}

extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _event_time: u32,
) {
    notify_from_thread_local();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wake_state_idle_and_notify_resets_idle() {
        let wake = WakeState::new();
        assert!(!wake.is_idle(1500));

        // 模拟 2 秒前最后一次活动
        let past = unsafe { GetTickCount64() }.saturating_sub(2000);
        wake.last_activity_ms.store(past, Ordering::Release);
        assert!(wake.is_idle(1500));

        wake.notify_activity();
        assert!(!wake.is_idle(1500));
    }

    #[test]
    fn wait_for_returns_woken_immediately_when_not_idle() {
        let wake = WakeState::new();
        let outcome = wake.wait_for(&wake.detector_sleeping, wake.detector_event.0, 1500, 1000);
        assert_eq!(outcome, WaitOutcome::Woken);
        assert!(!wake.detector_sleeping.load(Ordering::SeqCst));
    }

    #[test]
    fn wait_for_times_out_when_idle_and_uninterrupted() {
        let wake = WakeState::new();
        let past = unsafe { GetTickCount64() }.saturating_sub(2000);
        wake.last_activity_ms.store(past, Ordering::Release);

        let outcome = wake.wait_for(&wake.mouse_sleeping, wake.mouse_event.0, 1500, 20);
        assert_eq!(outcome, WaitOutcome::TimedOut);
        assert!(!wake.mouse_sleeping.load(Ordering::SeqCst));
    }

    #[test]
    fn notify_activity_wakes_sleeping_waiter() {
        let wake = Arc::new(WakeState::new());
        let past = unsafe { GetTickCount64() }.saturating_sub(2000);
        wake.last_activity_ms.store(past, Ordering::Release);

        let wake_clone = wake.clone();
        let handle = thread::spawn(move || {
            wake_clone.wait_for(&wake_clone.detector_sleeping, wake_clone.detector_event.0, 1500, 5000)
        });

        // 等子线程进入 sleeping 状态后再唤醒
        while !wake.detector_sleeping.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(2));
        }
        wake.notify_activity();

        let outcome = handle.join().unwrap();
        assert_eq!(outcome, WaitOutcome::Woken);
    }

    #[test]
    fn activity_monitor_shutdown_is_clean() {
        let monitor = ActivityMonitor::new();
        monitor.shutdown();
        // 幂等二次关闭不应阻塞或崩溃
        monitor.shutdown();
    }
}
