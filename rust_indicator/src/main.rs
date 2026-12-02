#![windows_subsystem = "windows"]

mod autostart;
mod caret_detector;
mod config;
mod cursor_detector;
mod dpi;
mod i18n;
mod ime_comp;
mod ime_detector;
mod ime_switcher;
mod logger;
mod overlay;
mod tray;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use log::debug;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, POINT};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, LoadIconW, IDI_APPLICATION};

use caret_detector::{CaretDetector, CaretPos, DetectionSource};
use cursor_detector::CursorDetector;
use ime_detector::{caps_lock_on, detect_input_lang, ImeTracker, LangCode};
use overlay::IndicatorOverlay;
use tray::TrayManager;

fn main() {
    // 日志先于一切初始化：单实例检测的退出原因也要进文件。
    // 同步写（Mutex<File>），不用非阻塞 writer——日志按变化节流，量太小不值一套后台线程
    logger::init();

    // 单实例：双开会有两个托盘图标/指示球；ime_comp 的命名共享段与注入缓存
    // 都是进程内的，双开会让目标进程驻留两个 worker 互踩同一段。
    // 重启路（托盘菜单）带 "restart" 参数：旧实例 spawn 完新进程才 quit，
    // 新实例在这里等旧实例退出（互斥锁名消失）再继续，上限 5s 防卡死。
    // 命名互斥锁故意不关，随进程退出由内核释放
    let waiting_restart = std::env::args().nth(1).is_some_and(|a| a == "restart");
    let restart_deadline = Instant::now() + Duration::from_secs(5);
    unsafe {
        let mutex = loop {
            let mutex = CreateMutexW(None, false, w!("Local\\ime_indicator_instance"))
                .unwrap_or_else(|e| panic!("单实例锁创建失败：{e}"));
            if GetLastError() != ERROR_ALREADY_EXISTS {
                break mutex;
            }
            if !waiting_restart || Instant::now() >= restart_deadline {
                log::error!("IME 指示器已在运行（看托盘），本实例退出");
                std::process::exit(0);
            }
            let _ = CloseHandle(mutex);
            std::thread::sleep(Duration::from_millis(50));
        };
        // HANDLE 无 Drop（不会误关），随作用域丢弃即可，锁归内核管理
        let _ = mutex;
    }

    // 初始化 GDI+ (IndicatorOverlay 内部会处理，但这里为了可能需要的图标加载，我们显示初始化)
    // 实际上 IndicatorOverlay::new 内部会调用 GdiplusStartup

    // 配置高 DPI 感知
    set_dpi_awareness();

    // 自动切换的初始开关来自配置（运行时由托盘菜单切换）
    ime_switcher::init(config::autoswitch_enable());

    // 设置运行状态
    let running = Arc::new(AtomicBool::new(true));
    let shared = Arc::new(SharedState {
        running: running.clone(),
        color: AtomicU32::new(0),
        mouse_on_target: AtomicBool::new(false),
    });

    // 鼠标跟随线程：轻量循环（GetCursorPos + 重绘），与阻塞型检测隔离
    if config::mouse_enable() {
        let s = shared.clone();
        thread::spawn(move || run_mouse_follower(s));
    }

    // 检测线程：caret 检测、状态判断、IME 读写（内含可能阻塞的跨进程 COM）
    let s_clone = shared.clone();
    thread::spawn(move || {
        run_detector_loop(s_clone);
    });

    // 主线程：根据配置决定是否创建系统托盘
    unsafe {
        // 先手动初始化一下 GDI+，因为托盘图标加载可能需要它
        let mut token = 0;
        let input = windows::Win32::Graphics::GdiPlus::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let _ = windows::Win32::Graphics::GdiPlus::GdiplusStartup(&mut token, &input, std::ptr::null_mut());

        if config::tray_enable() {
            // 尝试加载图标
            let h_instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            // 这里的 1 对应 resource.rc 中的 ID
            let mut icon = LoadIconW(h_instance, windows::core::PCWSTR(1 as _)).unwrap_or_else(|_| {
                LoadIconW(None, IDI_APPLICATION).unwrap()
            });
            
            // 1. 尝试从可执行文件同目录加载外部 icon.png (允许用户自定义)
            let mut loaded = false;
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(dir) = exe_path.parent() {
                    let external_icon = dir.join("icon.png");
                    if let Some(h) = TrayManager::load_icon_from_file(&external_icon) {
                        icon = h;
                        loaded = true;
                    }
                }
            }

            // 2. 如果没找到外部图标，使用内嵌在 EXE 资源中的 ICO (ID 为 1)
            if !loaded {
                // 我们在 main 顶部已经尝试加载了基于资源的 icon，此处保持逻辑一致。
                // 实际上由于 main 已经做好了，这里直接传进去即可。
            }

            let tray = TrayManager::new(icon);
            
            // 这将阻塞直到用户退出（主窗口收到 WM_QUIT）
            tray.run_message_loop();
            
            // 退出后清理
            running.store(false, Ordering::SeqCst);
            tray.destroy();
        } else {
            // 不创建托盘，主线程进入等待循环
            // 用户只能通过任务管理器结束进程
            while running.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        
        windows::Win32::Graphics::GdiPlus::GdiplusShutdown(token);
    }
}

/// 跟随线程与检测线程之间共享的状态
struct SharedState {
    running: Arc<AtomicBool>,
    /// 当前语言在 [colors] 配置的 ARGB 颜色；0 = 未配置（指示器隐藏）
    color: AtomicU32,
    /// 鼠标是否悬在目标光标上（可见性 = 本值 && color != 0，由跟随线程判定）
    mouse_on_target: AtomicBool,
}

fn run_mouse_follower(shared: Arc<SharedState>) {
    // 鼠标 overlay 归跟随线程所有：跟随是轻活（GetCursorPos + 重绘，微秒级），
    // 不与检测线程（跨进程 COM，可能被目标程序拖住几百毫秒）绑在一个线程里，
    // 否则点击等焦点切换瞬间 COM 阻塞会把跟随一起冻住
    let overlay = IndicatorOverlay::new(
        "Mouse",
        config::mouse_size(),
        config::mouse_offset_x(),
        config::mouse_offset_y(),
    );
    let mut shown = false;
    while shared.running.load(Ordering::SeqCst) {
        let color = shared.color.load(Ordering::SeqCst);
        let active = shared.mouse_on_target.load(Ordering::SeqCst) && color != 0;
        if active != shown {
            shown = active;
            if active {
                overlay.show();
            } else {
                overlay.hide();
            }
        }
        if active {
            let mut pt = POINT::default();
            unsafe {
                if GetCursorPos(&mut pt).is_ok() {
                    overlay.update(pt.x, pt.y, color, 0);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(config::mouse_track_poll_interval_ms()));
    }
}

fn run_detector_loop(shared: Arc<SharedState>) {
    // 初始化检测器
    let mut caret_detector = CaretDetector::new();
    let mut cursor_detector = CursorDetector::new(config::mouse_target_cursors());

    // caret 悬浮窗归检测线程所有
    let caret_overlay = if config::caret_enable() {
        Some(IndicatorOverlay::new(
            "Caret",
            config::caret_size(),
            config::caret_offset_x(),
            config::caret_offset_y(),
        ))
    } else {
        None
    };

    let state_interval = Duration::from_millis(config::state_poll_interval_ms());
    let caret_track_interval = Duration::from_millis(config::caret_track_interval_ms());

    let mut last_state_check_time = Instant::now();
    let mut last_caret_track_time = Instant::now();
    let mut caret_active = false;
    let mut last_auto_hwnd: Option<usize> = None;
    // IME 探测防抖状态：检测线程唯一调用方，独占持有免锁
    let mut ime_tracker = ImeTracker::new();
    // 当前语言颜色（0 = 未配置）：A 段更新，B 段刷新 caret overlay 直接复用
    let mut color = 0u32;
    // A 段刚检测完的光标位置，B 段直接复用，避免同一拍重跑检测管线
    let mut fresh_caret_pos: Option<CaretPos> = None;
    // 调试日志：六元组（含前台程序名）有变化才打，不刷屏——切程序必打一条
    let mut last_log = (
        DetectionSource::None,
        None::<(i32, i32)>,
        false,
        false,
        LangCode::EN,
        String::new(),
    );

    // 主线程负责消息循环，子线程负责检测
    while shared.running.load(Ordering::SeqCst) {
        let now = Instant::now();

        // A. 状态检测 (100ms)
        if now.duration_since(last_state_check_time) >= state_interval {
            let lang = detect_input_lang(&mut ime_tracker);
            color = resolve_color(lang);
            // store 在 COM 检测之前：跟随线程不必等跨进程 COM 返回
            shared.color.store(color, Ordering::SeqCst);

            let auto = ime_switcher::auto_enabled();
            // app 过滤 + ENG 纯键盘布局（无 IME 可切）都不动作，只静默复位。
            // 不能用 ime_open() 挡：微信等输入法英文态 open=0，会把自己切出的英文态挡死
            let app_ok = auto && ime_switcher::app_allows() && !ime_switcher::foreground_lang_en();
            let caret_pos = if config::caret_enable() || auto {
                caret_detector.get_caret_pos()
            } else {
                None
            };
            // 只读文档判定（UIA COM）：只约束 UIA 推断类来源——它们会把浏览器
            // 只读网页正文报成有位置。gui_info/msaa_caret 报的是真实系统插入符，
            // 本身就是「可输入」的实据，不受此闸（conhost 的 Text Area 也是
            // 只读 Document，会被误杀）。两处判断共用
            let readonly_doc = caret_pos.is_some()
                && caret_detector.last_source.is_uia_inferred()
                && caret_detector.focus_is_readonly_document();

            let in_text = app_ok && caret_pos.is_some() && !readonly_doc;
            let exe = ime_switcher::foreground_exe().unwrap_or_default();
            let log_key = (
                caret_detector.last_source,
                caret_pos.map(|p| (p.0, p.1)),
                readonly_doc,
                in_text,
                lang,
                exe.clone(),
            );
            if log_key != last_log {
                last_log = log_key;
                debug!(
                    "[caret] 程序={exe} 来源={:?} 位置={:?} 只读={readonly_doc} 显示={in_text} 语言={} app_ok={app_ok}",
                    caret_detector.last_source,
                    caret_pos.map(|p| (p.0, p.1)),
                    lang.as_str(),
                );
            }

            // 自动切换：进入输入框按 enter_native 配置切原生，离开切英文。
            // 追踪「是否在输入框 + 当前焦点窗口句柄」，只在进入、离开或跨窗口直接切入另一输入框时动作一次：
            // 同窗口内保持不强推，避免顶掉用户在输入框里的手动 Shift 切换；
            // 受限程序（match/exclude 拒绝）里不动作，只静默复位，完全不碰它的输入法
            let cur_hwnd = in_text.then(|| caret_detector.current_focus_hwnd());
            if let Some(target) = ime_switcher::step_autoswitch(
                &mut last_auto_hwnd,
                cur_hwnd,
                app_ok,
                config::autoswitch_enter_native(),
            ) {
                ime_switcher::apply(target);
                let lang = if target { detect_input_lang(&mut ime_tracker) } else { LangCode::EN };
                color = resolve_color(lang);
                shared.color.store(color, Ordering::SeqCst);
            }

            let has_color = color != 0;

            // Caret 状态判断
            if config::caret_enable() {
                if let Some(ref overlay) = caret_overlay {
                    // 可见性线（黑名单制）：位置有、焦点不在只读正文中、且当前语言在 [colors] 里配置了颜色才显示
                    let should_caret = caret_pos.is_some() && !readonly_doc && has_color;
                    if should_caret != caret_active {
                        caret_active = should_caret;
                        if caret_active {
                            overlay.show();
                        } else {
                            overlay.hide();
                        }
                    }
                }
            }

            // Mouse 状态判断（可见性门控由跟随线程按共享状态自行判定）
            if config::mouse_enable() {
                let target_cursor = cursor_detector.should_show_indicator();
                shared.mouse_on_target.store(target_cursor, Ordering::SeqCst);
            }

            last_state_check_time = now;
            fresh_caret_pos = caret_pos;
        }

        // B. 追踪文本光标（独立周期，优先复用 A 段同拍结果）
        if now.duration_since(last_caret_track_time) >= caret_track_interval {
            last_caret_track_time = now;
            if config::caret_enable() && caret_active {
                if let Some(ref overlay) = caret_overlay {
                    let pos = fresh_caret_pos.take().or_else(|| caret_detector.get_caret_pos());
                    if let Some((x, y, h)) = pos {
                        if color != 0 {
                            overlay.update(x, y, color, h);
                        }
                    }
                }
            }
        }

        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 解析最终显示颜色：大写锁定开启且 [colors] 配置了 `caps` 时高优覆盖，否则按语言查表（0 = 不显示）
fn resolve_color(lang: LangCode) -> u32 {
    caps_lock_on()
        .then(|| config::color_for_lang("caps"))
        .flatten()
        .or_else(|| config::color_for_lang(lang.as_str()))
        .unwrap_or(0)
}

/// 设置高 DPI 感知（Per-Monitor V2，Win10 1703+）
fn set_dpi_awareness() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
}


