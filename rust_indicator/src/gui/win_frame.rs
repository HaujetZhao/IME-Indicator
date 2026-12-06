//! 无边框设置窗口的 Win32 轻量子类化与 DWM 窗口控制底座

use std::mem::{size_of, transmute};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWCP_ROUND,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, EnumThreadWindows, GetWindowLongW, GetWindowRect, IDC_CROSS,
    IsZoomed, LoadCursorW, PostMessageW, SetCursor, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWLP_WNDPROC, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, WM_CLOSE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_SETCURSOR,
    WNDPROC, WS_CAPTION,
};

const BORDER_HIT_DIP: f32 = 6.0;

static SUBCLASSED_HWND: AtomicIsize = AtomicIsize::new(0);
static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static CROSS_CURSOR_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// 请求把主窗口的光标压成系统准星（拾取类交互用）；关闭后由 winit 恢复默认
pub fn set_cross_cursor_override(on: bool) {
    CROSS_CURSOR_OVERRIDE.store(on, Ordering::Relaxed);
}

/// 已安装无边框子类的设置主窗 `HWND`；尚未安装时为 0
pub fn main_window_hwnd() -> isize {
    SUBCLASSED_HWND.load(Ordering::Acquire)
}

/// 查找当前 UI 线程的主应用窗口 `HWND`（不要求已可见，便于首帧显示前完成无边框初始化）
pub fn find_current_thread_window() -> isize {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CAPTION.0) != 0 {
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
    found
}

/// 为设置窗口安装自定义无边框子类与 Win11 圆角/阴影（幂等，仅安装一次）
pub fn install_custom_frame(hwnd: isize) {
    if hwnd == 0 || SUBCLASSED_HWND.load(Ordering::Acquire) == hwnd {
        return;
    }

    let hwnd_win = HWND(hwnd as *mut _);
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd_win,
            GWLP_WNDPROC,
            custom_wnd_proc as *const () as usize as isize,
        );
        if prev == 0 {
            return;
        }
        ORIG_WNDPROC.store(prev, Ordering::Release);
        SUBCLASSED_HWND.store(hwnd, Ordering::Release);

        // Win11 圆角与 1px 顶部玻璃扩展以保留系统阴影
        let corner = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            size_of::<u32>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd_win, &raw const margins);

        // 触发 WM_NCCALCSIZE 立即生效
        let _ = SetWindowPos(
            hwnd_win,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// 最小化窗口
pub fn minimize(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_MINIMIZE);
    }
}

/// 隐藏窗口（进程常驻；托盘菜单「设置」可再唤出）
pub fn hide(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
    }
}

/// 投递普通 `WM_CLOSE`，让关闭按钮与 Alt+F4 走同一条 `close_requested` 路径
pub fn post_close(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// 切换最大化与还原状态
pub fn toggle_maximize(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let cmd = if is_maximized(hwnd) {
        SW_RESTORE
    } else {
        SW_MAXIMIZE
    };
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), cmd);
    }
}

/// 查询窗口当前是否处于最大化状态
pub fn is_maximized(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsZoomed(HWND(hwnd as *mut _)).as_bool() }
}

/// 同步 DWM 沉浸暗色模式属性，保持系统阴影与动画观感协调
pub fn update_dwm_dark_mode(hwnd: isize, dark: bool) {
    if hwnd == 0 {
        return;
    }
    let val = BOOL::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const val).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

unsafe extern "system" fn custom_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCALCSIZE if wparam.0 != 0 => {
                // 最大化时系统外框超出屏幕边界，按 DPI 边框尺寸内缩客户区
                if IsZoomed(hwnd).as_bool() {
                    let dpi = dpi_for_window(hwnd);
                    let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    let frame_x = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
                    let frame_y = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
                    let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                    params.rgrc[0].left += frame_x;
                    params.rgrc[0].right -= frame_x;
                    params.rgrc[0].top += frame_y;
                    params.rgrc[0].bottom -= frame_y;
                }
                return LRESULT(0);
            }
            WM_NCHITTEST if !IsZoomed(hwnd).as_bool() => {
                if let Some(hit) = border_hit_test(hwnd, lparam) {
                    return LRESULT(hit as isize);
                }
            }
            // 拾取时鼠标被捕获在主窗口，WM_SETCURSOR 也发到这里；压住准星不让 winit 改回箭头
            WM_SETCURSOR if CROSS_CURSOR_OVERRIDE.load(Ordering::Relaxed) => {
                if let Ok(cursor) = LoadCursorW(None, IDC_CROSS) {
                    SetCursor(cursor);
                }
                return LRESULT(1);
            }
            // 宿主退出专用魔数 WM_CLOSE：标记后仍透传给 cpui 走 close_requested 落盘退出；
            // 普通 WM_CLOSE（Alt+F4，wparam=0）不在此拦截，由 close_requested 仅隐藏
            WM_CLOSE if wparam.0 == crate::ipc::HOST_QUIT_WPARAM => {
                crate::ipc::note_host_quit();
            }
            WM_NCDESTROY => {
                let orig = ORIG_WNDPROC.swap(0, Ordering::AcqRel);
                SUBCLASSED_HWND.store(0, Ordering::Release);
                return call_orig(orig, hwnd, msg, wparam, lparam);
            }
            _ => {}
        }

        let orig = ORIG_WNDPROC.load(Ordering::Acquire);
        call_orig(orig, hwnd, msg, wparam, lparam)
    }
}

unsafe fn call_orig(
    orig: isize,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if orig == 0 {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let proc: WNDPROC = transmute(orig);
        CallWindowProcW(proc, hwnd, msg, wparam, lparam)
    }
}

unsafe fn dpi_for_window(hwnd: HWND) -> u32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { 96 } else { dpi }
    }
}

unsafe fn border_hit_test(hwnd: HWND, lparam: LPARAM) -> Option<u32> {
    unsafe {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let dpi = dpi_for_window(hwnd);
        let border = ((BORDER_HIT_DIP * dpi as f32) / 96.0).round().max(1.0) as i32;
        let left = x < rect.left + border;
        let right = x >= rect.right - border;
        let top = y < rect.top + border;
        let bottom = y >= rect.bottom - border;

        match (left, right, top, bottom) {
            (true, _, true, _) => Some(HTTOPLEFT),
            (_, true, true, _) => Some(HTTOPRIGHT),
            (true, _, _, true) => Some(HTBOTTOMLEFT),
            (_, true, _, true) => Some(HTBOTTOMRIGHT),
            (true, _, _, _) => Some(HTLEFT),
            (_, true, _, _) => Some(HTRIGHT),
            (_, _, true, _) => Some(HTTOP),
            (_, _, _, true) => Some(HTBOTTOM),
            _ => None,
        }
    }
}
