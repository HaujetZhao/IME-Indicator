//! 系统级活动监听与事件驱动真休眠控制器（Raw Input + SetWinEventHook）
//!
//! 在独立隐藏消息窗口线程上监听全局键鼠原始输入（`RIDEV_INPUTSINK`）以及前景/焦点切换事件，
//! 使检测线程与鼠标跟随线程在用户静默时彻底让出 CPU，并在新活动到来瞬间零延迟唤醒。
//! 同一线程从 Raw Input 维护鼠标左键闸门：按下期间投递的任务挂起，松开时取出执行，
//! 供「等左键松开再注入按键」这类不能与点击叠加的动作使用。闸门跟踪默认关闭，
//! 由检测线程按运行期配置开启（仅按键翻转方式需要），其余时候不解码鼠标事件。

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
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RegisterRawInputDevices,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, TranslateMessage, EVENT_OBJECT_FOCUS,
    EVENT_SYSTEM_FOREGROUND, HWND_MESSAGE, MSG, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_INPUT, WNDCLASSEXW,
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

/// 左键松开闸门：按下期间投递的任务挂起，松开时由监听线程取出执行
#[derive(Default)]
struct LeftReleaseGate {
    down: bool,
    pending: Option<Box<dyn FnOnce() + Send>>,
}

/// 跨线程共享的唤醒状态与零系统调用节流原语
struct WakeState {
    last_activity_ms: AtomicU64,
    detector_sleeping: AtomicBool,
    detector_event: SyncEvent,
    /// 跟随线程专用自动复位事件：仅用于把阻塞中的等待者从内核态唤醒，
    /// 通知先到的情形由 `follower_pending` 记录并在下一次等待开头消费
    follower_event: SyncEvent,
    /// 跟随线程待消费的唤醒请求：高频输入只置此标志，不产生系统调用
    follower_pending: AtomicBool,
    /// 跟随线程正在/即将阻塞在 `WaitForSingleObject(follower_event)`
    follower_waiting: AtomicBool,
    /// 跟随线程当前是否真正需要输入唤醒（隐藏/非活跃时为假，普通输入不置 pending）
    follower_active: AtomicBool,
    shutdown_requested: AtomicBool,
    left_release: Mutex<LeftReleaseGate>,
    /// 是否解析 Raw Input 维护左键闸门；仅按键翻转方式（Shift / Ctrl+空格）需要，其余时候跳过 GetRawInputData
    track_left_release: AtomicBool,
}

impl WakeState {
    fn new() -> Self {
        Self {
            last_activity_ms: AtomicU64::new(unsafe { GetTickCount64() }),
            detector_sleeping: AtomicBool::new(false),
            detector_event: SyncEvent::new_auto_reset(),
            follower_event: SyncEvent::new_auto_reset(),
            follower_pending: AtomicBool::new(false),
            follower_waiting: AtomicBool::new(false),
            follower_active: AtomicBool::new(false),
            shutdown_requested: AtomicBool::new(false),
            left_release: Mutex::new(LeftReleaseGate::default()),
            track_left_release: AtomicBool::new(false),
        }
    }

    /// 开关左键闸门跟踪；关闭时清掉按下状态与挂起任务，避免重新开启后补发过期动作
    fn set_left_release_tracking(&self, enabled: bool) {
        if self.track_left_release.swap(enabled, Ordering::AcqRel) == enabled {
            return;
        }
        if !enabled {
            let mut gate = self.left_release.lock().unwrap_or_else(|e| e.into_inner());
            gate.down = false;
            gate.pending = None;
        }
    }

    /// 左键松开后执行任务：未按下时立即执行；按下则挂起，后到任务替换先到任务（latest wins）。
    /// 跟踪开启时另以物理按键复核：WM_INPUT 的按下事件可能尚未被本线程处理（监听线程正被上一个
    /// 挂起任务阻塞，或闸门跟踪在本次按下之后才开启），仅凭闸门会漏判为已松手。跟踪关闭时不复核——
    /// 此时收不到松开事件，挂起必然悬死，立即执行才是唯一能走通的路。
    pub fn post_on_left_release(&self, task: Box<dyn FnOnce() + Send>) {
        let mut gate = self.left_release.lock().unwrap_or_else(|e| e.into_inner());
        let tracking = self.track_left_release.load(Ordering::Acquire);
        if gate.down || (tracking && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0) {
            gate.down = true;
            debug!("[idle_wake] 左键按下中，切换任务挂起到松开后执行");
            gate.pending = Some(task);
        } else {
            drop(gate);
            task();
        }
    }

    /// 依据 Raw Input 按钮标志更新闸门；松开时取出挂起任务交还调用方，在锁外执行。
    /// 按下与松开可能出现在同一条上报里，先记录按下再处理松开，不能因按下提前返回。
    fn note_mouse_flags(&self, flags: u32) -> Option<Box<dyn FnOnce() + Send>> {
        let down = flags & RI_MOUSE_LEFT_BUTTON_DOWN != 0;
        let up = flags & RI_MOUSE_LEFT_BUTTON_UP != 0;
        if !down && !up {
            return None;
        }
        let mut gate = self.left_release.lock().unwrap_or_else(|e| e.into_inner());
        if down {
            gate.down = true;
        }
        if !up {
            return None;
        }
        gate.down = false;
        let task = gate.pending.take();
        if task.is_some() {
            debug!("[idle_wake] 左键已松开，执行挂起的切换任务");
        }
        task
    }

    fn is_idle(&self, threshold_ms: u64) -> bool {
        let now = unsafe { GetTickCount64() };
        let last = self.last_activity_ms.load(Ordering::Acquire);
        now.saturating_sub(last) >= threshold_ms
    }

    /// 活动通知：更新时间戳并唤醒检测/跟随线程。检测线程仅在休眠态才置事件；
    /// 跟随线程只在其真正需要输入唤醒时才被通知，避免隐藏/非活跃时被高频输入反复唤醒。
    fn notify_activity(&self) {
        let now = unsafe { GetTickCount64() };
        self.last_activity_ms.store(now, Ordering::Release);
        if self.detector_sleeping.swap(false, Ordering::AcqRel) && !self.detector_event.0.is_invalid()
        {
            unsafe {
                let _ = SetEvent(self.detector_event.0);
            }
        }
        self.notify_follower_input();
    }

    /// 置位跟随线程唤醒请求（状态变化、配置提交、shutdown 必须总是触发，不受 active 门控）：
    /// 先置 pending 合并高频通知；只有跟随线程确实阻塞在等待上才做一次 `SetEvent` 系统调用。
    /// 生产者与消费者的竞态由 `follower_waiting` 的原子交换 + 消费者置位后复查 pending 保证不丢唤醒。
    fn notify_follower(&self) {
        self.follower_pending.store(true, Ordering::SeqCst);
        if self.follower_waiting.swap(false, Ordering::AcqRel)
            && !self.follower_event.0.is_invalid()
        {
            unsafe {
                let _ = SetEvent(self.follower_event.0);
            }
        }
    }

    /// 输入触发的跟随唤醒：仅在跟随线程当前活跃（指示器可见且启用）时才通知
    fn notify_follower_input(&self) {
        if self.follower_active.load(Ordering::Acquire) {
            self.notify_follower();
        }
    }

    /// 开关跟随线程的输入唤醒门控
    fn set_follower_active(&self, active: bool) {
        self.follower_active.store(active, Ordering::Release);
    }

    /// 跟随线程等待输入/状态变化：支持 `INFINITE`，返回后先判关闭再区分唤醒与超时。
    /// 无丢唤醒协议：先消费 pending，未命中再置 `follower_waiting` 并复查 pending
    /// （覆盖通知发生在检查与置位之间的竞态），确认无关闭后才进入内核等待。
    fn wait_follower(&self, timeout_ms: u32) -> WaitOutcome {
        if self.shutdown_requested.load(Ordering::SeqCst) {
            return WaitOutcome::Shutdown;
        }
        if self.follower_pending.swap(false, Ordering::AcqRel) {
            self.follower_waiting.store(false, Ordering::SeqCst);
            return WaitOutcome::Woken;
        }
        self.follower_waiting.store(true, Ordering::SeqCst);
        if self.shutdown_requested.load(Ordering::SeqCst) {
            self.follower_waiting.store(false, Ordering::SeqCst);
            return WaitOutcome::Shutdown;
        }
        if self.follower_pending.swap(false, Ordering::AcqRel) {
            self.follower_waiting.store(false, Ordering::SeqCst);
            return WaitOutcome::Woken;
        }
        let wait_res = unsafe { WaitForSingleObject(self.follower_event.0, timeout_ms) };
        self.follower_waiting.store(false, Ordering::SeqCst);
        let pending = self.follower_pending.swap(false, Ordering::AcqRel);
        if self.shutdown_requested.load(Ordering::SeqCst) {
            WaitOutcome::Shutdown
        } else if wait_res == WAIT_OBJECT_0 || pending || wait_res != WAIT_TIMEOUT {
            WaitOutcome::Woken
        } else {
            WaitOutcome::TimedOut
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

    /// 左键松开后执行任务（未按下时立即执行），供检测线程延后按键翻转切换
    pub fn post_on_left_release(&self, task: Box<dyn FnOnce() + Send>) {
        self.wake.post_on_left_release(task);
    }

    /// 开关左键闸门跟踪；仅按键翻转方式需要，关闭时不再解码 Raw Input 鼠标按钮
    pub fn set_left_release_tracking(&self, enabled: bool) {
        self.wake.set_left_release_tracking(enabled);
    }

    /// 跟随线程等待输入/状态变化或超时（`timeout_ms` 可为 `INFINITE`）
    pub fn wait_follower(&self, timeout_ms: u32) -> WaitOutcome {
        self.wake.wait_follower(timeout_ms)
    }

    /// 主动唤醒跟随线程（检测线程状态变化、配置提交时调用，不受 active 门控）
    pub fn notify_follower(&self) {
        self.wake.notify_follower();
    }

    /// 设置跟随线程是否需要输入唤醒；隐藏/非活跃时普通输入不再打扰它
    pub fn set_follower_active(&self, active: bool) {
        self.wake.set_follower_active(active);
    }

    /// 停止活动监听并唤醒所有可能正在休眠的工作线程（幂等，可安全重复调用）
    pub fn shutdown(&self) {
        // 必须先置 shutdown_requested（SeqCst），再 SetEvent，保证与 wait_for 的 ResetEvent 不发生竞态
        self.wake.shutdown_requested.store(true, Ordering::SeqCst);
        unsafe {
            if !self.wake.detector_event.0.is_invalid() {
                let _ = SetEvent(self.wake.detector_event.0);
            }
        }
        self.wake.notify_follower();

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

/// 从 `WM_INPUT` 的 lParam 解析鼠标左键状态变化；松手时返回挂起任务
fn left_release_task_from_raw_input(lparam: LPARAM) -> Option<Box<dyn FnOnce() + Send>> {
    LOCAL_WAKE.with(|cell| {
        let borrowed = cell.borrow();
        let wake = borrowed.as_ref()?;
        // 未启用按键翻转方式时不解码原始输入，省掉每个 WM_INPUT 一次 GetRawInputData
        if !wake.track_left_release.load(Ordering::Acquire) {
            return None;
        }
        let flags = raw_mouse_button_flags(lparam)?;
        wake.note_mouse_flags(flags)
    })
}

/// 读取 Raw Input 中的鼠标按钮标志；失败或非鼠标设备返回 `None`
fn raw_mouse_button_flags(lparam: LPARAM) -> Option<u32> {
    let mut raw = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let ret = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut core::ffi::c_void),
            RID_INPUT,
            Some(&mut raw as *mut RAWINPUT as *mut core::ffi::c_void),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    // u32::MAX 表示读取失败；这是外部输入边界，校验后忽略
    if ret == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    Some(u32::from(unsafe {
        raw.data.mouse.Anonymous.Anonymous.usButtonFlags
    }))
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
                        if let Some(task) = left_release_task_from_raw_input(lparam) {
                            task();
                        }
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

        let outcome = wake.wait_for(&wake.detector_sleeping, wake.detector_event.0, 1500, 20);
        assert_eq!(outcome, WaitOutcome::TimedOut);
        assert!(!wake.detector_sleeping.load(Ordering::SeqCst));
    }

    #[test]
    fn notify_follower_wakes_wait_follower() {
        let monitor = Arc::new(ActivityMonitor::new());
        let waiter = monitor.clone();
        let handle = thread::spawn(move || waiter.wait_follower(5000));
        thread::sleep(Duration::from_millis(20));
        monitor.notify_follower();
        assert_eq!(handle.join().unwrap(), WaitOutcome::Woken);
    }

    #[test]
    fn notify_activity_wakes_follower_without_reset() {
        // 活跃态下通知先到、等待后发起：pending 保留唤醒请求，等待立即返回而非丢失
        let wake = WakeState::new();
        wake.set_follower_active(true);
        wake.notify_activity();
        assert_eq!(wake.wait_follower(5000), WaitOutcome::Woken);
    }

    #[test]
    fn inactive_input_notify_does_not_wake_follower() {
        let wake = WakeState::new();
        wake.notify_follower_input();
        assert!(!wake.follower_pending.load(Ordering::SeqCst));
        assert_eq!(wake.wait_follower(20), WaitOutcome::TimedOut);
    }

    #[test]
    fn active_input_notify_wakes_blocked_follower() {
        let wake = Arc::new(WakeState::new());
        wake.set_follower_active(true);
        let waiter = wake.clone();
        let handle = thread::spawn(move || waiter.wait_follower(5000));
        thread::sleep(Duration::from_millis(20));
        wake.notify_follower_input();
        assert_eq!(handle.join().unwrap(), WaitOutcome::Woken);
    }

    #[test]
    fn pending_notify_returns_immediately_and_merges_bursts() {
        let wake = WakeState::new();
        wake.notify_follower();
        wake.notify_follower();
        let started = std::time::Instant::now();
        assert_eq!(wake.wait_follower(5000), WaitOutcome::Woken);
        assert!(started.elapsed() < Duration::from_millis(500), "pending 命中应不进入内核等待");
        // 连续通知合并为一次唤醒，下一次等待正常超时
        wake.notify_follower();
        wake.notify_follower();
        assert_eq!(wake.wait_follower(5000), WaitOutcome::Woken);
        assert_eq!(wake.wait_follower(20), WaitOutcome::TimedOut);
    }

    #[test]
    fn shutdown_wakes_inactive_follower() {
        let wake = Arc::new(WakeState::new());
        let waiter = wake.clone();
        let handle = thread::spawn(move || waiter.wait_follower(5000));
        thread::sleep(Duration::from_millis(20));
        wake.shutdown_requested.store(true, Ordering::SeqCst);
        wake.notify_follower();
        assert_eq!(handle.join().unwrap(), WaitOutcome::Shutdown);
    }

    #[test]
    fn shutdown_wakes_wait_follower() {
        let monitor = Arc::new(ActivityMonitor::new());
        let waiter = monitor.clone();
        // 真实桌面活动可能置位跟随事件导致先返回 Woken，持续等待直到关闭置位
        let handle = thread::spawn(move || loop {
            match waiter.wait_follower(5000) {
                WaitOutcome::Woken => continue,
                outcome => break outcome,
            }
        });
        thread::sleep(Duration::from_millis(20));
        monitor.shutdown();
        assert_eq!(handle.join().unwrap(), WaitOutcome::Shutdown);
    }

    #[test]
    fn wait_follower_times_out_without_events() {
        let wake = WakeState::new();
        assert_eq!(wake.wait_follower(20), WaitOutcome::TimedOut);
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
    fn post_on_left_release_runs_immediately_without_tracking() {
        let wake = WakeState::new();
        let hit = Arc::new(AtomicBool::new(false));
        let flag = hit.clone();
        wake.post_on_left_release(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(hit.load(Ordering::SeqCst));
    }

    #[test]
    fn post_on_left_release_defers_until_button_up() {
        let wake = WakeState::new();
        wake.note_mouse_flags(RI_MOUSE_LEFT_BUTTON_DOWN);

        let hit = Arc::new(AtomicBool::new(false));
        let flag = hit.clone();
        wake.post_on_left_release(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(!hit.load(Ordering::SeqCst), "按下期间不应执行");

        let task = wake
            .note_mouse_flags(RI_MOUSE_LEFT_BUTTON_UP)
            .expect("松手时应取出挂起任务");
        assert!(!hit.load(Ordering::SeqCst), "取出任务本身不应执行");
        task();
        assert!(hit.load(Ordering::SeqCst));
    }

    #[test]
    fn down_and_up_in_same_event_releases_pending_task() {
        let wake = WakeState::new();
        wake.note_mouse_flags(RI_MOUSE_LEFT_BUTTON_DOWN);

        let hit = Arc::new(AtomicBool::new(false));
        let flag = hit.clone();
        wake.post_on_left_release(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(!hit.load(Ordering::SeqCst), "按下期间不应执行");

        let task = wake
            .note_mouse_flags(RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_LEFT_BUTTON_UP)
            .expect("同一上报含松开时应取出挂起任务");
        task();
        assert!(hit.load(Ordering::SeqCst));
    }

    #[test]
    fn post_on_left_release_latest_task_wins_while_button_down() {
        let wake = WakeState::new();
        wake.note_mouse_flags(RI_MOUSE_LEFT_BUTTON_DOWN);

        let first = Arc::new(AtomicBool::new(false));
        let first_flag = first.clone();
        wake.post_on_left_release(Box::new(move || first_flag.store(true, Ordering::SeqCst)));

        let second = Arc::new(AtomicBool::new(false));
        let second_flag = second.clone();
        wake.post_on_left_release(Box::new(move || second_flag.store(true, Ordering::SeqCst)));

        let task = wake
            .note_mouse_flags(RI_MOUSE_LEFT_BUTTON_UP)
            .expect("松手时应取出挂起任务");
        task();
        assert!(!first.load(Ordering::SeqCst), "后到任务应替换先到任务");
        assert!(second.load(Ordering::SeqCst));
    }

    #[test]
    fn disabling_tracking_clears_pending_switch() {
        let wake = WakeState::new();
        wake.set_left_release_tracking(true);
        wake.note_mouse_flags(RI_MOUSE_LEFT_BUTTON_DOWN);

        let hit = Arc::new(AtomicBool::new(false));
        let flag = hit.clone();
        wake.post_on_left_release(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(!hit.load(Ordering::SeqCst), "按下期间不应执行");

        wake.set_left_release_tracking(false);
        wake.set_left_release_tracking(true);
        assert!(
            wake.note_mouse_flags(RI_MOUSE_LEFT_BUTTON_UP).is_none(),
            "重新开启后不应补发过期任务"
        );
        assert!(!hit.load(Ordering::SeqCst));
    }

    #[test]
    fn activity_monitor_shutdown_is_clean() {
        let monitor = ActivityMonitor::new();
        monitor.shutdown();
        // 幂等二次关闭不应阻塞或崩溃
        monitor.shutdown();
    }
}
