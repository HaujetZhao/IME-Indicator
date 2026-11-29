//! 坐标系与 DPI 换算：混合 DPI 多屏下，把各来源窗口坐标统一换算为物理屏幕坐标

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor, GetDpiForWindow,
    GetWindowDpiAwarenessContext, MDT_EFFECTIVE_DPI, DPI_AWARENESS_PER_MONITOR_AWARE,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

/// 指定屏幕坐标所在显示器的有效 DPI（取不到时按 96）
pub fn monitor_dpi(x: i32, y: i32) -> u32 {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut dpi = 96u32;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi);
        dpi
    }
}

/// 目标窗口坐标相对物理屏幕的缩放系数。Per-Monitor Aware 恒 1.0；
/// System/Unaware 窗口的坐标按其基准 DPI 虚拟化（基准：System=系统 DPI，
/// Unaware=96，GetDpiForWindow 直接给出），挪到不同 DPI 的屏上时
/// 物理值 = 窗口坐标 × (所在屏DPI / 基准DPI)
pub fn dpi_scale(hwnd: HWND) -> f32 {
    unsafe {
        let ctx = GetWindowDpiAwarenessContext(hwnd);
        if GetAwarenessFromDpiAwarenessContext(ctx) == DPI_AWARENESS_PER_MONITOR_AWARE {
            return 1.0;
        }
        let mut wrect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wrect);
        monitor_dpi(wrect.left, wrect.top) as f32 / GetDpiForWindow(hwnd).max(96) as f32
    }
}

/// 目标窗口坐标空间的插入点 (x, y) 与高度 h → 物理屏幕矩形。位置与高度同源
/// 同系数，调用方不必分开换算。PM-Aware 窗口坐标已是物理，ClientToScreen 直转；
/// 其余窗口坐标被虚拟化，ClientToScreen 只加窗口物理原点、不缩放偏移量
/// （副屏 Scintilla 实测），须自行按比例缩放
pub fn rect_to_physical(hwnd: HWND, pt: POINT, h: i32) -> (POINT, i32) {
    let f = dpi_scale(hwnd);
    if f == 1.0 {
        unsafe {
            let mut pt = pt;
            let _ = ClientToScreen(hwnd, &mut pt);
            return (pt, h);
        }
    }
    unsafe {
        let mut wrect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wrect);
        (
            POINT {
                x: wrect.left + (pt.x as f32 * f).round() as i32,
                y: wrect.top + (pt.y as f32 * f).round() as i32,
            },
            (h as f32 * f) as i32,
        )
    }
}
