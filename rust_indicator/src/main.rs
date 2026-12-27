#![windows_subsystem = "windows"]

mod autostart;
mod caret_detector;
mod config;
mod cursor_detector;
mod dpi;
mod frame_pacer;
mod gui;
mod i18n;
mod idle_wake;
mod ime_comp;
mod ime_detector;
mod ime_switcher;
mod ipc;
mod logger;
mod overlay;
mod tray;
mod updater;
mod win_ctx;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use log::debug;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, INFINITE};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetCursorPos, LoadIconW, HICON, IDI_APPLICATION,
};

use caret_detector::{CaretDetector, CaretPos, DetectionSource};
use config::SwitchMethod;
use cursor_detector::CursorDetector;
use idle_wake::{ActivityMonitor, WaitOutcome};
use ime_detector::{ImeDetector, LangCode};
use ime_switcher::AutoSwitcher;
use logger::log_slow_detail;
use overlay::{GdiplusGuard, IndicatorOverlay};
use tray::{TrayActions, TrayManager};
use win_ctx::{caps_lock_on, exe_dir, ForegroundSnapshot};

const RESTART_ARG: &str = "restart";
/// 静默判定阈值（毫秒）：无键鼠输入及窗口/焦点切换超过该时长后进入事件驱动真休眠
const IDLE_THRESHOLD_MS: u64 = 1500;

fn main() {
    // 0. 设置子进程入口：独占设置窗口互斥锁，避免双开设置窗
    // （不初始化 logger，避免与宿主进程竞争写入 latest.log）
    if std::env::args().any(|a| a == ipc::SETTINGS_ARG) {
        run_settings_process();
        return;
    }

    // 1. 先抢单实例锁，避免双开或重启瞬间的日志文件竞争
    let restarting = std::env::args().nth(1).is_some_and(|a| a == RESTART_ARG);
    let _instance_mutex = match acquire_single_instance_lock(restarting) {
        Some(h) => h,
        // 已有宿主常驻后台时，置位命名事件请宿主唤出设置窗口后退出：
        // 托盘图标被隐藏后用户仍能靠再次运行 exe 唤回界面；且宿主（可能提权）拉起的
        // 设置子进程继承其权限，IPC 不被 UIPI 降级。重启等待进程不得发信号，
        // 否则旧宿主未退出就被拉起设置窗，重启就断了。
        None => {
            if !restarting {
                ipc::signal_show_settings();
            }
            return;
        }
    };
    updater::cleanup_old_exe();

    // 2. 加载配置，再显式初始化日志、语言、GDI+ 全局守护与高 DPI 感知
    let cfg = config::get();
    logger::init(&cfg.log.level, &exe_dir());
    i18n::set_lang(&cfg.tray.language);
    let _gdiplus = GdiplusGuard::init();
    set_dpi_awareness();
    // I-Beam 位图底部中心相对热点的偏移：所有光标样式共用的固定基准，线程启动前算一次
    let mouse_anchor = cursor_detector::ibeam_anchor();

    // 3. 启动活动监听器、跟随线程与检测线程（必须隔离：跨进程 UIA COM 阻塞不得冻住鼠标跟随）
    let monitor = Arc::new(ActivityMonitor::new());
    let auto_switch = Arc::new(AtomicBool::new(cfg.autoswitch.enable));
    let shared = Arc::new(SharedState {
        running: AtomicBool::new(true),
        auto_switch: auto_switch.clone(),
        color: AtomicU32::new(0),
        mouse_on_target: AtomicBool::new(false),
        foreground_elevated: AtomicBool::new(false),
    });

    // 鼠标跟随线程常驻启动：`[mouse] enable` 支持热更新，禁用态由线程自身降级休眠
    let mouse_thread = {
        let s = shared.clone();
        let m = monitor.clone();
        thread::spawn(move || run_mouse_follower(s, m, mouse_anchor))
    };
    let detector_thread = {
        let s = shared.clone();
        let m = monitor.clone();
        thread::spawn(move || run_detector_loop(s, m))
    };
    // 双击唤醒监听：再次运行 exe 时由本线程唤出/切换设置窗口
    let show_settings_thread = {
        let s = shared.clone();
        thread::spawn(move || ipc::watch_show_settings(&s.running))
    };

    // 4. 主线程：始终创建隐藏消息窗口承载跨进程 IPC，按配置动态增删托盘图标
    let (icon, custom_owned) = load_tray_icon();
    let auto_switch_ipc = auto_switch.clone();
    let tray_enable = Arc::new(AtomicBool::new(cfg.tray.enable));
    let tray_enable_ipc = tray_enable.clone();
    let monitor_ipc = monitor.clone();
    let actions = TrayActions {
        auto_switch,
        tray_enable,
        config_path: config::get_config_path(),
        restart_arg: RESTART_ARG,
        autostart_enabled: autostart::is_enabled,
        autostart_elevated: autostart::is_elevated,
        toggle_autostart: toggle_autostart_ui,
        open_settings: ipc::toggle_or_spawn_settings,
        on_ipc_command: Box::new(move |cmd| match cmd {
            ipc::IpcCommand::PreviewToml(toml) => match config::apply_preview_toml(&toml) {
                Some(commit) => {
                    sync_runtime_on_commit(
                        commit,
                        &auto_switch_ipc,
                        &tray_enable_ipc,
                        &monitor_ipc,
                    );
                    true
                }
                None => false,
            },
            ipc::IpcCommand::ReloadDisk => {
                let commit = config::reload_from_disk();
                sync_runtime_on_commit(commit, &auto_switch_ipc, &tray_enable_ipc, &monitor_ipc);
                true
            }
            ipc::IpcCommand::RestartHost => false,
            // 与 RestartHost 一样由托盘 WM_COPYDATA 分支直接处理，不会落到此处
            ipc::IpcCommand::RestartHostElevated => false,
        }),
    };
    let mut tray = TrayManager::new(icon, actions);
    tray.run_message_loop();
    shared.running.store(false, Ordering::SeqCst);
    tray.destroy();
    if custom_owned {
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }

    // 5. 通知休眠中的工作线程醒来并等待完成 Overlay 与 CaretDetector(ImeCompClient) 析构后，再关闭 GDI+
    shared.running.store(false, Ordering::SeqCst);
    monitor.shutdown();
    let _ = detector_thread.join();
    let _ = mouse_thread.join();
    let _ = show_settings_thread.join();
}

/// 以设置窗口身份运行：已有设置窗则置前它并退出，否则在当前进程拉起 GUI
/// （不初始化 logger，避免与宿主进程竞争写入 latest.log）
fn run_settings_process() {
    let Some(_settings_mutex) = ipc::acquire_settings_instance_lock() else {
        return;
    };
    gui::run_settings_window();
}

/// 抢占单实例命名互斥锁；已有实例在运行（含高权限实例拒访）时返回 `None`。
/// `restarting` 为真时是重启流程的新进程，会在旧宿主释放锁前最多等待 5 秒。
fn acquire_single_instance_lock(restarting: bool) -> Option<windows::Win32::Foundation::HANDLE> {
    let restart_deadline = Instant::now() + Duration::from_secs(5);
    unsafe {
        loop {
            let Ok(mutex) = CreateMutexW(None, false, ipc::HOST_INSTANCE_MUTEX) else {
                return None;
            };
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Some(mutex);
            }
            let _ = CloseHandle(mutex);
            if !restarting || Instant::now() >= restart_deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// 优先加载 exe 同目录 `icon.png`，找不到再回退内嵌资源图标或系统默认图标
fn load_tray_icon() -> (HICON, bool) {
    let external = exe_dir().join("icon.png");
    if let Some(h) = TrayManager::load_icon_from_file(&external) {
        return (h, true);
    }
    unsafe {
        let h_instance = GetModuleHandleW(None).unwrap_or_default();
        let icon = LoadIconW(h_instance, PCWSTR(1 as _))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        (icon, false)
    }
}

/// 托盘切换开机自启并将底层错误映射为本地化文案
fn toggle_autostart_ui() -> Result<(), String> {
    autostart::toggle()
        .map(|_| ())
        .map_err(|err| i18n::autostart_error_message(&err))
}

/// 配置提交后联动刷新运行期日志级别、界面语言、托盘开关及自动切换开关，并唤醒跟随线程应用新样式
fn sync_runtime_on_commit(
    commit: config::ConfigCommit,
    auto_switch: &AtomicBool,
    tray_enable: &AtomicBool,
    monitor: &ActivityMonitor,
) {
    if !commit.changed {
        return;
    }
    logger::set_level(&commit.current.log.level);
    i18n::set_lang(&commit.current.tray.language);
    if commit.current.autoswitch.enable != commit.prev.autoswitch.enable {
        auto_switch.store(commit.current.autoswitch.enable, Ordering::SeqCst);
    }
    if commit.current.tray.enable != commit.prev.tray.enable {
        tray_enable.store(commit.current.tray.enable, Ordering::SeqCst);
    }
    monitor.notify_follower();
}

/// 线程间共享状态（主线程托盘 / 检测线程 / 跟随线程）
struct SharedState {
    running: AtomicBool,
    auto_switch: Arc<AtomicBool>,
    /// 当前语言在 [colors] 配置的 ARGB 颜色；0 = 未配置（指示器隐藏）
    color: AtomicU32,
    /// 鼠标是否悬在目标光标上（可见性 = 本值 && color != 0，由跟随线程判定）
    mouse_on_target: AtomicBool,
    /// 前台是否为高权限/受保护窗口（UIPI 会拦截低权限全局钩子事件，此时暂停事件休眠保持活跃轮询）
    foreground_elevated: AtomicBool,
}

/// 线程内配置版本观察者：按 generation 变化拉取最新配置快照
struct ConfigWatcher {
    last_gen: u64,
    cfg: Arc<config::Config>,
}

impl ConfigWatcher {
    fn new() -> Self {
        Self {
            last_gen: config::generation(),
            cfg: config::get(),
        }
    }

    fn refresh(&mut self) -> bool {
        let cur_gen = config::generation();
        if cur_gen == self.last_gen {
            return false;
        }
        self.last_gen = cur_gen;
        self.cfg = config::get();
        true
    }
}

/// 鼠标跟随线程：输入事件驱动唤醒 + 按显示刷新帧节拍合并更新。
/// 一帧最多渲染一次；高频输入在等帧期间只在事件上留信号，下一帧统一读取最新光标位置。
fn run_mouse_follower(
    shared: Arc<SharedState>,
    monitor: Arc<ActivityMonitor>,
    anchor: (i32, i32),
) {
    let mut watcher = ConfigWatcher::new();
    let mut overlay = IndicatorOverlay::new(
        "Mouse",
        watcher.cfg.mouse.size,
        watcher.cfg.mouse.offset_x,
        watcher.cfg.mouse.offset_y,
    );
    let frame = frame_pacer::frame_interval();
    let timer = frame_pacer::HighResolutionTimer::new();
    let mut schedule = frame_pacer::FrameSchedule::new(frame);
    // vblank 相位对齐（实验）：不可用或被 `IME_VSYNC_ALIGN=0` 禁用时整体走固定帧节拍
    let mut vblank = frame_pacer::VBlankClock::new();
    let mut vsync_target: Option<u64> = None;
    if vblank.is_enabled() {
        debug!("[mouse] 节拍模式=vsync margin={}us", vblank.margin_us());
    } else {
        debug!("[mouse] 节拍模式=固定帧节拍（DWM 时序不可用或已禁用对齐）");
    }
    let mut dirty = true;

    while shared.running.load(Ordering::SeqCst) {
        if watcher.refresh() {
            overlay.update_style(
                watcher.cfg.mouse.size,
                watcher.cfg.mouse.offset_x,
                watcher.cfg.mouse.offset_y,
            );
            dirty = true;
        }
        let color = shared.color.load(Ordering::SeqCst);
        let active = watcher.cfg.mouse.enable
            && shared.mouse_on_target.load(Ordering::SeqCst)
            && color != 0;
        // 只有活跃时才需要普通输入唤醒；隐藏/非活跃时只等状态变化、配置提交或退出
        monitor.set_follower_active(active);
        overlay.set_visible(active);
        // UIPI 会拦截低权限全局钩子，提权窗口下的 Raw Input 事件不可靠，保持按帧节拍轮询
        let elevated = shared.foreground_elevated.load(Ordering::Relaxed);

        if active && (dirty || elevated) {
            if vblank.is_enabled() {
                // 本帧目标尚未到点：睡到 vblank 前 margin，再回循环顶部重新评估状态
                if let Some(target) = vsync_target {
                    let now_ticks = vblank.qpc_now();
                    if target > now_ticks {
                        vblank.wait_until(&timer, target);
                        continue;
                    }
                }
            } else if let Some(deadline) = schedule.deadline() {
                let now = Instant::now();
                if deadline > now {
                    timer.wait(deadline - now);
                    continue;
                }
            }
            let mut pt = POINT::default();
            let at = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let at = Instant::now();
                overlay.update(pt.x + anchor.0, pt.y + anchor.1, color, 0);
                at
            } else {
                // 采样失败也要推进节拍，避免在同一 deadline 上死循环重试
                Instant::now()
            };
            overlay.pump_messages();
            if vblank.is_enabled() {
                let now_ticks = vblank.qpc_now();
                vsync_target = vblank.next_target(now_ticks);
                if vsync_target.is_none() {
                    // DWM 运行期变得不可用：本帧起无缝切回固定帧节拍
                    schedule.rendered(at);
                }
            } else {
                schedule.rendered(at);
            }
            dirty = false;
            continue;
        }

        overlay.pump_messages();
        // 隐藏/非活跃时重置节拍，避免恢复显示后沿用旧节拍
        if !active {
            schedule.reset();
            vsync_target = None;
        }
        // 可见静止时按保活重绘剩余时间设超时，隐藏/非活跃时彻底挂起等事件
        let timeout = if active {
            overlay.idle_wait_timeout_ms()
        } else {
            INFINITE
        };
        match monitor.wait_follower(timeout) {
            WaitOutcome::Shutdown => break,
            WaitOutcome::TimedOut => overlay.refresh_if_needed(),
            WaitOutcome::Woken => dirty = true,
        }
    }
}

/// 检测线程状态容器：协调单拍前台快照、语言/光标探测、自动切换与悬浮窗同步
struct DetectorWorker {
    shared: Arc<SharedState>,
    monitor: Arc<ActivityMonitor>,
    watcher: ConfigWatcher,
    caret_detector: CaretDetector,
    cursor_detector: CursorDetector,
    caret_overlay: IndicatorOverlay,
    ime_detector: ImeDetector,
    switcher: AutoSwitcher,
    color: u32,
    fresh_caret_pos: Option<CaretPos>,
    last_log: (DetectionSource, Option<(i32, i32)>, bool, LangCode, String),
}

impl DetectorWorker {
    fn new(shared: Arc<SharedState>, monitor: Arc<ActivityMonitor>) -> Self {
        let watcher = ConfigWatcher::new();
        let caret_overlay = IndicatorOverlay::new(
            "Caret",
            watcher.cfg.caret.size,
            watcher.cfg.caret.offset_x,
            watcher.cfg.caret.offset_y,
        );
        let cursor_detector = CursorDetector::new(&watcher.cfg.mouse.target_cursors);
        Self {
            shared,
            monitor,
            watcher,
            caret_detector: CaretDetector::new(exe_dir()),
            cursor_detector,
            caret_overlay,
            ime_detector: ImeDetector::new(),
            switcher: AutoSwitcher::new(),
            color: 0,
            fresh_caret_pos: None,
            last_log: (
                DetectionSource::None,
                None,
                false,
                LangCode::EN,
                String::new(),
            ),
        }
    }

    /// 检查配置版本号并在变更时热刷新悬浮窗样式与光标检测目标
    fn sync_config(&mut self) {
        if !self.watcher.refresh() {
            return;
        }
        let cfg = &self.watcher.cfg;
        self.caret_overlay
            .update_style(cfg.caret.size, cfg.caret.offset_x, cfg.caret.offset_y);
        self.cursor_detector
            .update_targets(&cfg.mouse.target_cursors);
        self.monitor.notify_follower();
    }

    /// A 段（100ms）：采一次前台快照喂给各子系统，更新语言色、自动切换、悬浮窗显隐与鼠标形状
    fn tick_state(&mut self) {
        let cfg = &self.watcher.cfg;
        let snap = ForegroundSnapshot::capture();
        let old_color = self.shared.color.load(Ordering::SeqCst);
        let old_on_target = self.shared.mouse_on_target.load(Ordering::SeqCst);

        let elevated = snap.as_ref().is_some_and(|s| s.elevated);
        let elevated_changed = self
            .shared
            .foreground_elevated
            .swap(elevated, Ordering::Relaxed)
            != elevated;
        if elevated_changed {
            if elevated {
                debug!("[idle] 前台为高权限窗口，暂停事件休眠");
            } else {
                debug!("[idle] 前台已切回普通窗口，恢复事件休眠");
            }
        }

        let lang = self.ime_detector.detect(snap.as_ref());
        self.color = resolve_color(cfg, lang);
        // 先发布颜色，跟随线程不必等后续跨进程 UIA COM 返回
        self.shared.color.store(self.color, Ordering::SeqCst);

        let exe = snap.as_ref().and_then(|s| s.exe.as_deref()).unwrap_or("");
        let auto = self.shared.auto_switch.load(Ordering::SeqCst);
        // 按键翻转方式对应的发送动作；IME 消息方式为 None
        let key_toggle: Option<fn()> = match cfg.autoswitch.method {
            SwitchMethod::ImeMessage => None,
            SwitchMethod::SimulateShift => Some(ime_switcher::simulate_shift),
            SwitchMethod::CtrlSpace => Some(ime_switcher::simulate_ctrl_space),
        };
        // 左键闸门只在按键翻转方式下有用，其余方式不解码 Raw Input 鼠标事件
        self.monitor
            .set_left_release_tracking(auto && key_toggle.is_some());
        let probe = if cfg.caret.enable || auto {
            let (methods, ime_comp_allowed) = caret_probe_args(cfg, snap.as_ref());
            let started = Instant::now();
            let probe = self
                .caret_detector
                .probe(snap.as_ref(), methods, ime_comp_allowed);
            log_slow_detail(
                "A 段 probe",
                started,
                || format!("程序={exe} 来源={}", probe.source.as_str()),
            );
            Some(probe)
        } else {
            None
        };

        let editable_pos = probe.as_ref().and_then(|p| p.editable_pos());
        let editable_focus = probe.as_ref().and_then(|p| p.editable_focus());

        let source = probe.as_ref().map_or(DetectionSource::None, |p| p.source);
        let readonly = probe.as_ref().is_some_and(|p| p.readonly_doc);
        let raw_xy = probe.as_ref().and_then(|p| p.pos).map(|p| (p.0, p.1));
        let log_key = (source, raw_xy, readonly, lang, exe.to_string());
        if log_key != self.last_log {
            self.last_log = log_key;
            debug!(
                "[caret] 程序={exe} 来源={source:?} 位置={raw_xy:?} 只读={readonly} 语言={} auto={auto}",
                lang.as_str(),
            );
        }

        let app_allows = snap
            .as_ref()
            .and_then(|s| s.exe.as_deref())
            .is_none_or(|e| cfg.autoswitch.allows(e));
        if let Some((target, ctx)) = self.switcher.update(
            snap.as_ref(),
            editable_focus,
            auto,
            app_allows,
            cfg.autoswitch.enter_native(),
        ) {
            if let Some(toggle) = key_toggle {
                // 方向在松手执行时按真实状态再判：按键是翻转，按住期间焦点/语言都可能再变
                self.monitor.post_on_left_release(
                    ime_switcher::make_toggle_task(target, ctx.focus_hwnd, toggle),
                );
            } else {
                ime_switcher::apply_ime_message(ctx, target);
                let lang = if target {
                    self.ime_detector.detect(snap.as_ref())
                } else {
                    LangCode::EN
                };
                self.color = resolve_color(cfg, lang);
                self.shared.color.store(self.color, Ordering::SeqCst);
            }
        }

        let should_caret = cfg.caret.enable && editable_pos.is_some() && self.color != 0;
        self.caret_overlay.set_visible(should_caret);

        let target_cursor = self.cursor_detector.should_show_indicator();
        self.shared
            .mouse_on_target
            .store(target_cursor, Ordering::SeqCst);

        // 只在对外可见状态实际变化时唤醒跟随线程，避免 100ms 节拍无条件 SetEvent
        if elevated_changed
            || target_cursor != old_on_target
            || self.shared.color.load(Ordering::SeqCst) != old_color
        {
            self.monitor.notify_follower();
        }

        self.fresh_caret_pos = if cfg.caret.enable { editable_pos } else { None };
    }

    /// B 段（50ms）：复用 A 段同拍结果或按需补探光标位置，驱动悬浮窗渲染与消息排空
    fn tick_caret(&mut self) {
        if self.caret_overlay.is_visible() {
            let pos = self.fresh_caret_pos.take().or_else(|| {
                let snap = ForegroundSnapshot::capture();
                let (methods, ime_comp_allowed) = caret_probe_args(&self.watcher.cfg, snap.as_ref());
                let started = Instant::now();
                let pos = self
                    .caret_detector
                    .detect_pos(snap.as_ref(), methods, ime_comp_allowed);
                let exe = snap.as_ref().and_then(|s| s.exe.as_deref()).unwrap_or("");
                log_slow_detail(
                    "B 段 detect_pos",
                    started,
                    || format!("程序={exe} 命中={}", pos.is_some()),
                );
                pos
            });
            if let Some((x, y, h)) = pos {
                self.caret_overlay.update(x, y, self.color, h);
            }
        }
        self.caret_overlay.pump_messages();
    }
}

/// 从当前前景快照解析本拍光标探测管线与 `ime_comp` 准入标志
fn caret_probe_args<'a>(
    cfg: &'a config::Config,
    snap: Option<&ForegroundSnapshot>,
) -> (&'a [DetectionSource], bool) {
    let exe = snap.and_then(|s| s.exe.as_deref());
    (
        cfg.caret_methods_for(exe.unwrap_or("")),
        exe.is_some_and(|e| cfg.ime_comp.allows(e)),
    )
}

fn run_detector_loop(shared: Arc<SharedState>, monitor: Arc<ActivityMonitor>) {
    let mut worker = DetectorWorker::new(shared.clone(), monitor.clone());
    let mut next_state = Instant::now();
    let mut next_caret = Instant::now();

    while shared.running.load(Ordering::SeqCst) {
        worker.sync_config();
        let state_interval = Duration::from_millis(worker.watcher.cfg.poll.state_interval_ms);
        let caret_track_interval =
            Duration::from_millis(worker.watcher.cfg.poll.caret_track_interval_ms);

        if !shared.foreground_elevated.load(Ordering::Relaxed)
            && monitor.is_idle(IDLE_THRESHOLD_MS)
        {
            let timeout = worker.caret_overlay.idle_wait_timeout_ms();
            match monitor.wait_detector(IDLE_THRESHOLD_MS, timeout) {
                WaitOutcome::Shutdown => break,
                WaitOutcome::Woken => {
                    let now = Instant::now();
                    next_state = now;
                    next_caret = now;
                }
                WaitOutcome::TimedOut => {
                    worker.caret_overlay.refresh_if_needed();
                    continue;
                }
            }
        }

        let mut now = Instant::now();
        if now >= next_state {
            worker.tick_state();
            now = Instant::now();
            next_state += state_interval;
            if next_state <= now {
                next_state = now + state_interval;
            }
        }
        if now >= next_caret {
            worker.tick_caret();
            now = Instant::now();
            next_caret += caret_track_interval;
            if next_caret <= now {
                next_caret = now + caret_track_interval;
            }
        }
        let next_wake = next_state.min(next_caret);
        if next_wake > now {
            thread::sleep(next_wake - now);
        }
    }
}

/// 解析最终显示颜色：大写锁定开启且 [colors] 配置了 `caps` 时高优覆盖，否则按语言查表（0 = 不显示）
fn resolve_color(cfg: &config::Config, lang: LangCode) -> u32 {
    caps_lock_on()
        .then(|| cfg.color_for_lang("caps"))
        .flatten()
        .or_else(|| cfg.color_for_lang(lang.as_str()))
        .unwrap_or(0)
}

/// 设置高 DPI 感知（Per-Monitor V2，Win10 1703+）
fn set_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
