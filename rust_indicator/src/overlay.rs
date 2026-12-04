//! GDI+ 全局守护与透明分层悬浮窗渲染模块

use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateFromHDC, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics,
    GdipFillEllipse, GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup,
    GdiplusStartupInput, GpBrush, GpGraphics, GpSolidFill, PixelOffsetModeHalf,
    SmoothingModeAntiAlias,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassExW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOW,
    ULW_ALPHA, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::dpi::monitor_dpi;
use crate::win_ctx::to_wide;

/// 进程级 GDI+ 生命周期守护：全进程仅初始化与释放一次，避免每个窗口反复计数开关
pub struct GdiplusGuard {
    token: usize,
}

impl GdiplusGuard {
    pub fn init() -> Self {
        unsafe {
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                DebugEventCallback: 0,
                SuppressBackgroundThread: false.into(),
                SuppressExternalCodecs: false.into(),
            };
            let mut token: usize = 0;
            if GdiplusStartup(&mut token, &input, null_mut()).0 != 0 {
                token = 0;
            }
            Self { token }
        }
    }
}

impl Drop for GdiplusGuard {
    fn drop(&mut self) {
        if self.token != 0 {
            unsafe { GdiplusShutdown(self.token) };
            self.token = 0;
        }
    }
}

/// BLENDFUNCTION 结构体
#[repr(C)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

const AC_SRC_OVER: u8 = 0x00;
const AC_SRC_ALPHA: u8 = 0x01;
/// 静止时兜底重绘周期，防止 Win11 DWM / 驱动 MPO 静止合成异常导致透明圆点变方块
const IDLE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// 透明画布四周留白（物理像素）：防止 GDI+ 抗锯齿外溢与半像素映射截断右/下边缘，同时容纳亚像素偏移
const CANVAS_PAD: i32 = 2;

/// 指示器悬浮窗（由所属工作线程独占持有，负责自身窗口显隐、渲染与消息泵）
pub struct IndicatorOverlay {
    hwnd: HWND,
    size: f32,
    offset_x: f32,
    offset_y: f32,
    shown: bool,
    last_state: Option<(i32, i32, u32, i32)>,
    last_render: Option<Instant>,
}

impl IndicatorOverlay {
    /// 创建新的悬浮窗（调用前须由 `GdiplusGuard` 初始化 GDI+）
    pub fn new(name: &str, size: f32, offset_x: f32, offset_y: f32) -> Self {
        let size = size.clamp(1.0, 512.0);
        let hwnd = Self::create_window(name, size);
        Self {
            hwnd,
            size,
            offset_x,
            offset_y,
            shown: false,
            last_state: None,
            last_render: None,
        }
    }

    fn create_window(name: &str, size: f32) -> HWND {
        unsafe {
            let h_instance: HMODULE = GetModuleHandleW(None).unwrap_or_default();
            let class_name = to_wide(&format!("IMEIndicator_{name}"));
            let window_name = to_wide(&format!("Indicator_{name}"));

            extern "system" fn wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                unsafe {
                    if msg == 0x0002 {
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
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

            let win_size = (size.clamp(1.0, 512.0).ceil() as i32)
                .saturating_mul(2)
                .saturating_add(CANVAS_PAD * 2);
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(window_name.as_ptr()),
                WS_POPUP,
                0,
                0,
                win_size,
                win_size,
                None,
                None,
                h_instance,
                None,
            )
            .unwrap_or_default()
        }
    }

    pub fn is_visible(&self) -> bool {
        self.shown
    }

    /// 切换可见状态（状态不变时零开销跳过）
    pub fn set_visible(&mut self, visible: bool) {
        if self.hwnd.0.is_null() || self.shown == visible {
            return;
        }
        self.shown = visible;
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// 热更新大小与偏移，仅当参数变化时更新并清渲染缓存触发下一拍重绘
    pub fn update_style(&mut self, size: f32, offset_x: f32, offset_y: f32) {
        let size = size.clamp(1.0, 512.0);
        if self.size != size || self.offset_x != offset_x || self.offset_y != offset_y {
            self.size = size;
            self.offset_x = offset_x;
            self.offset_y = offset_y;
            self.last_state = None;
        }
    }

    /// 更新渲染内容和屏幕位置
    pub fn update(&mut self, x: i32, y: i32, color: u32, caret_h: i32) {
        if self.hwnd.0.is_null() {
            return;
        }
        // 位置、颜色和光标高都没变且未到保活重绘周期时提前跳过，避免 10ms/50ms 轮询静止时重复重绘
        if self.last_state == Some((x, y, color, caret_h))
            && self
                .last_render
                .is_some_and(|t| t.elapsed() < IDLE_REFRESH_INTERVAL)
        {
            return;
        }
        let dpi = monitor_dpi(x, y);

        // 配置值按 96 DPI 逻辑像素定义，按所在屏 DPI 换算为物理像素（保留亚像素小数）
        let scale = dpi as f32 / 96.0;
        let diameter = (self.size * scale).clamp(1.0, 512.0);
        let radius = diameter * 0.5;
        let left_f = x as f32 + self.offset_x * scale - radius;
        let top_f = y.saturating_add(caret_h) as f32 + self.offset_y * scale - radius;

        let origin_x = left_f.floor() as i32;
        let origin_y = top_f.floor() as i32;
        let frac_x = left_f - origin_x as f32;
        let frac_y = top_f - origin_y as f32;

        // 画布：直径向上取整 + 1px 容纳 [0, 1) 亚像素偏移 + 四周 CANVAS_PAD 透明留白
        let canvas_px = (diameter.ceil() as i32 + 1 + CANVAS_PAD * 2).clamp(1, 512 + CANVAS_PAD * 2 + 1);
        let dest = POINT {
            x: origin_x.saturating_sub(CANVAS_PAD),
            y: origin_y.saturating_sub(CANVAS_PAD),
        };
        let draw_x = CANVAS_PAD as f32 + frac_x;
        let draw_y = CANVAS_PAD as f32 + frac_y;
        let ok = unsafe { self.render_layered(dest, canvas_px, draw_x, draw_y, diameter, color) };
        if ok {
            self.last_state = Some((x, y, color, caret_h));
            self.last_render = Some(Instant::now());
        } else {
            // 锁屏/桌面切换期间提交失败时清缓存，回到正常桌面后自动触发重绘
            self.last_state = None;
            self.last_render = None;
        }
    }

    /// 静止休眠期按需保活重绘：仅在悬浮窗可见、已有缓存状态且距上次渲染已满 `IDLE_REFRESH_INTERVAL` 时重绘，
    /// 防止 Win11 DWM / MPO 静止合成异常导致透明圆点变黑方块，并排空窗口消息。
    pub fn refresh_if_needed(&mut self) {
        if self.shown
            && let Some((x, y, color, caret_h)) = self.last_state
            && self
                .last_render
                .is_some_and(|t| t.elapsed() >= IDLE_REFRESH_INTERVAL)
        {
            self.update(x, y, color, caret_h);
        }
        self.pump_messages();
    }

    /// 返回静止休眠期所需的等待超时（毫秒）：
    /// 隐藏时返回 `INFINITE` 彻底挂起；可见时返回距下次保活重绘的剩余毫秒数（至少 `1ms`）。
    pub fn idle_wait_timeout_ms(&self) -> u32 {
        if !self.shown {
            return INFINITE;
        }
        match self.last_render {
            Some(t) => {
                let remaining_ms = IDLE_REFRESH_INTERVAL
                    .saturating_sub(t.elapsed())
                    .as_millis();
                u32::try_from(remaining_ms).unwrap_or(u32::MAX).max(1)
            }
            None => 1,
        }
    }

    unsafe fn render_layered(
        &self,
        dest_point: POINT,
        canvas_px: i32,
        draw_x: f32,
        draw_y: f32,
        diameter: f32,
        color: u32,
    ) -> bool {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return false;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return false;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: canvas_px,
                    biHeight: canvas_px,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut ppv_bits: *mut std::ffi::c_void = null_mut();
            let Ok(h_bitmap) =
                CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut ppv_bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return false;
            };
            if h_bitmap.is_invalid() {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return false;
            }

            let old_bitmap = SelectObject(mem_dc, h_bitmap);

            let mut graphics: *mut GpGraphics = null_mut();
            let mut drawn = GdipCreateFromHDC(mem_dc, &mut graphics).0 == 0 && !graphics.is_null();
            if drawn {
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
                let mut brush: *mut GpSolidFill = null_mut();
                if GdipCreateSolidFill(color, &mut brush).0 == 0 && !brush.is_null() {
                    let st = GdipFillEllipse(
                        graphics,
                        brush as *mut GpBrush,
                        draw_x,
                        draw_y,
                        diameter,
                        diameter,
                    );
                    drawn = st.0 == 0;
                    GdipDeleteBrush(brush as *mut GpBrush);
                } else {
                    drawn = false;
                }
            }
            if !graphics.is_null() {
                GdipDeleteGraphics(graphics);
            }

            let updated = if drawn {
                let src_point = POINT { x: 0, y: 0 };
                let size = SIZE {
                    cx: canvas_px,
                    cy: canvas_px,
                };
                let blend = BlendFunction {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: 255,
                    alpha_format: AC_SRC_ALPHA,
                };
                UpdateLayeredWindow(
                    self.hwnd,
                    screen_dc,
                    Some(&dest_point),
                    Some(&size),
                    mem_dc,
                    Some(&src_point),
                    COLORREF(0),
                    Some(&blend as *const BlendFunction as *const _),
                    ULW_ALPHA,
                )
                .is_ok()
            } else {
                false
            };

            SelectObject(mem_dc, old_bitmap);
            let _ = DeleteObject(h_bitmap);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            if updated {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            updated
        }
    }

    /// 排空本悬浮窗所属线程的消息队列（无论显示还是隐藏都应定期调用，防止阻塞系统广播）
    pub fn pump_messages(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for IndicatorOverlay {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}
