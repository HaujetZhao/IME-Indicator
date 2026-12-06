//! 鼠标光标形状检测模块
//!
//! 判定规则（阈值制）：系统规范光标的共享句柄都是 0x10003 一类的小规范值
//! （0x00010001~0x0001000F）；自绘光标程序（如 Photoshop）的句柄是运行时分配
//! 的大值且每次启动都不同。句柄大于阈值的一律视为自定义光标，显示指示器；
//! 系统光标则按配置的 target_cursors 决定。
//!
//! 实测补充（Firefox 视频全屏隐藏鼠标）：
//! Firefox 在 CSS `cursor: none` 时仍保持 `CURSOR_SHOWING`，但会切换为一个
//! 运行时创建的 48x48 单色全透明光标（AND 掩码全白、XOR 掩码全黑）。
//! 因此对自定义光标需检查位图像素是否全透明，全透明则视为隐藏不显示指示器。
//!
//! 指示球锚点：系统光标热点常位于图形几何中心（如 I-Beam），直接对齐热点会让
//! 指示球压住光标本身。锚点统一以 I-Beam 位图的可见像素包围盒底部中心为基准，
//! 启动时计算一次并应用于所有光标样式（含自定义光标），使指示球相对热点的位置
//! 不随当前光标形状跳动。
//! 实测（Win10 19045，168 DPI）：`GetIconInfo` 返回 48x48 位图且与 `SM_CXCURSOR`
//! 同尺寸，热点也在同一坐标系内，故偏移直接按位图像素使用，无需再做 DPI 换算；
//! I-Beam 锚点为 (3, 14)。

use std::collections::{HashMap, HashSet};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, ICONINFO,
};

/// 系统共享光标句柄上限（规范值最大约 0x1000F），超过即视为程序自绘光标。
/// 注意用 usize 比较：自绘句柄常带满高位（如 0xffffffffae3916a1），按 isize 会成负数
const SYSTEM_HANDLE_MAX: usize = 0x20000;

/// IDC_IBEAM：所有光标样式共用的指示球锚点基准
const IBEAM_CURSOR_ID: u32 = 32513;

/// 透明光标检测结果缓存上限，防止长时间运行积累失效句柄
const TRANSPARENT_CACHE_CAP: usize = 256;

/// 光标位图度量：可见性判定与指示球锚点
#[derive(Clone, Copy)]
struct CursorMetrics {
    /// 位图是否全透明（没有任何可见像素）
    transparent: bool,
    /// 可见像素包围盒底部中心相对热点的偏移（位图物理像素）
    anchor: (i32, i32),
}

impl CursorMetrics {
    /// GDI 读取失败时的保守回退：视为非透明，锚点取热点
    const FALLBACK: Self = Self {
        transparent: false,
        anchor: (0, 0),
    };
}

/// 鼠标形状检测器
pub struct CursorDetector {
    /// 当前配置的光标 ID 列表，用于热更新比对
    target_cursor_ids: Vec<u32>,
    /// 配置指定的目标光标句柄（系统光标里哪几个要显示指示器）
    target_cursor_handles: HashSet<usize>,
    /// 自定义光标句柄 -> 是否全透明（避免每 100ms 重复读 GDI 位图）
    transparent_cache: HashMap<usize, bool>,
}

/// 加载系统共享光标；ID 超出规范值范围或加载失败时返回 `None`
fn load_cursor(id: u32) -> Option<HCURSOR> {
    if id == 0 || id > u16::MAX as u32 {
        return None;
    }
    unsafe {
        LoadCursorW(HINSTANCE::default(), PCWSTR(id as usize as *const u16))
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

fn load_cursor_handles(ids: &[u32]) -> HashSet<usize> {
    ids.iter()
        .filter_map(|&cid| load_cursor(cid))
        .map(|h| h.0 as usize)
        .collect()
}

/// I-Beam 位图底部中心相对热点的偏移（物理像素），所有光标样式共用。
/// 需在设置高 DPI 感知之后调用一次。
pub fn ibeam_anchor() -> (i32, i32) {
    load_cursor(IBEAM_CURSOR_ID)
        .and_then(read_cursor_metrics)
        .map_or((0, 0), |metrics| metrics.anchor)
}

impl CursorDetector {
    /// 创建新的检测器
    pub fn new(target_cursor_ids: &[u32]) -> Self {
        Self {
            target_cursor_ids: target_cursor_ids.to_vec(),
            target_cursor_handles: load_cursor_handles(target_cursor_ids),
            transparent_cache: HashMap::new(),
        }
    }

    /// 运行期更新目标光标 ID 列表（仅当列表变更时重新加载系统光标句柄）
    pub fn update_targets(&mut self, ids: &[u32]) {
        if ids != self.target_cursor_ids.as_slice() {
            self.target_cursor_ids = ids.to_vec();
            self.target_cursor_handles = load_cursor_handles(ids);
        }
    }

    /// 当前光标是否应显示鼠标指示器：
    /// 必须处于可见态（CURSOR_SHOWING）；自定义光标（句柄大于阈值）且非全透明时显示；
    /// 系统光标按配置名单显示。
    pub fn should_show_indicator(&mut self) -> bool {
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                flags: CURSOR_SHOWING,
                hCursor: HCURSOR::default(),
                ptScreenPos: Default::default(),
            };
            if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
                return false;
            }
            let handle = ci.hCursor.0 as usize;
            if handle > SYSTEM_HANDLE_MAX {
                return !self.is_custom_cursor_transparent(ci.hCursor);
            }
            self.target_cursor_handles.contains(&handle)
        }
    }

    /// 检查自定义光标是否为全透明（带按句柄缓存）
    fn is_custom_cursor_transparent(&mut self, h_cursor: HCURSOR) -> bool {
        let key = h_cursor.0 as usize;
        if let Some(&cached) = self.transparent_cache.get(&key) {
            return cached;
        }
        let transparent = read_cursor_metrics(h_cursor).is_some_and(|metrics| metrics.transparent);
        if self.transparent_cache.len() >= TRANSPARENT_CACHE_CAP {
            self.transparent_cache.clear();
        }
        self.transparent_cache.insert(key, transparent);
        transparent
    }
}

/// RAII 释放 `GetIconInfo` 返回的掩码/彩色位图，避免 GDI 对象泄漏
struct IconInfoGuard(ICONINFO);

impl Drop for IconInfoGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.0.hbmMask.is_invalid() {
                let _ = DeleteObject(self.0.hbmMask);
            }
            if !self.0.hbmColor.is_invalid() {
                let _ = DeleteObject(self.0.hbmColor);
            }
        }
    }
}

/// RAII 释放桌面 HDC
struct DesktopDcGuard(HDC);

impl Drop for DesktopDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(HWND::default(), self.0);
            }
        }
    }
}

/// 读取位图在 32bpp top-down BGRA 下的全部像素
fn read_dib_pixels(hdc: HDC, hbm: HBITMAP, w: i32, h: i32) -> Option<Vec<u32>> {
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
        return None;
    }
    let count = (w as usize).checked_mul(h as usize)?;
    let mut buf = vec![0u32; count];
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let rows = unsafe {
        GetDIBits(
            hdc,
            hbm,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    (rows == h).then_some(buf)
}

/// 读取位图尺寸 `(width, abs_height)`
fn bitmap_size(hbm: HBITMAP) -> Option<(i32, i32)> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbm,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    (got != 0).then_some((bm.bmWidth, bm.bmHeight.abs()))
}

/// 读取光标位图度量：是否全透明，以及可见像素包围盒底部中心相对热点的偏移。
/// 任一 GDI 调用失败时返回 `None`，由调用方按非透明、零偏移回退。
fn read_cursor_metrics(h_cursor: HCURSOR) -> Option<CursorMetrics> {
    let mut ii = ICONINFO::default();
    if unsafe { GetIconInfo(h_cursor, &mut ii) }.is_err() {
        return None;
    }
    let guard = IconInfoGuard(ii);
    let dc = DesktopDcGuard(unsafe { GetDC(HWND::default()) });
    if dc.0.is_invalid() {
        return None;
    }
    let hotspot = (guard.0.xHotspot as i32, guard.0.yHotspot as i32);

    if !guard.0.hbmColor.is_invalid() {
        let (w, h) = bitmap_size(guard.0.hbmColor)?;
        let pixels = read_dib_pixels(dc.0, guard.0.hbmColor, w, h)?;
        // 32bpp BGRA 存在非零 Alpha 或非零 RGB 即视为可见像素
        if pixels.iter().any(|&px| px != 0) {
            let visible = |x: i32, y: i32| pixels[(y as usize) * (w as usize) + x as usize] != 0;
            return Some(metrics_from(visible_anchor(w, h, hotspot, visible)));
        }
        // Alpha 与 RGB 全 0 时，仍需用 AND 掩码判断可见区域（全白 = 完全透出背景）
        if guard.0.hbmMask.is_invalid() {
            return Some(CursorMetrics {
                transparent: true,
                anchor: (0, 0),
            });
        }
        if bitmap_size(guard.0.hbmMask) != Some((w, h)) {
            return Some(CursorMetrics::FALLBACK);
        }
        let mask = read_dib_pixels(dc.0, guard.0.hbmMask, w, h)?;
        let visible = |x: i32, y: i32| {
            let px = mask[(y as usize) * (w as usize) + x as usize];
            (px & 0x00FF_FFFF) != 0x00FF_FFFF
        };
        return Some(metrics_from(visible_anchor(w, h, hotspot, visible)));
    }

    // 单色光标：仅 hbmMask，高度为 2*h（上半 AND 掩码全白 + 下半 XOR 掩码全黑 = 全透明）
    if !guard.0.hbmMask.is_invalid() {
        let (w, total_h) = bitmap_size(guard.0.hbmMask)?;
        if total_h < 2 || total_h % 2 != 0 {
            return Some(CursorMetrics::FALLBACK);
        }
        let mask = read_dib_pixels(dc.0, guard.0.hbmMask, w, total_h)?;
        let h = total_h / 2;
        let stride = w as usize;
        let (and_mask, xor_mask) = mask.split_at(stride * h as usize);
        // 可见 = 非「AND 白 + XOR 黑」，其余组合会画出黑/白/反色像素
        let visible = |x: i32, y: i32| {
            let i = (y as usize) * stride + x as usize;
            let and_white = (and_mask[i] & 0x00FF_FFFF) == 0x00FF_FFFF;
            let xor_black = (xor_mask[i] & 0x00FF_FFFF) == 0;
            !(and_white && xor_black)
        };
        return Some(metrics_from(visible_anchor(w, h, hotspot, visible)));
    }

    Some(CursorMetrics::FALLBACK)
}

/// 由包围盒偏移构造度量：无可见像素即视为全透明
fn metrics_from(anchor: Option<(i32, i32)>) -> CursorMetrics {
    CursorMetrics {
        transparent: anchor.is_none(),
        anchor: anchor.unwrap_or((0, 0)),
    }
}

/// 计算可见像素包围盒底部中心相对热点的偏移（位图像素）。
/// 像素 `x` 覆盖 `[x, x+1)`，因此包围盒横向中心为 `(min_x + max_x + 1) / 2`。
fn visible_anchor(
    w: i32,
    h: i32,
    hotspot: (i32, i32),
    visible: impl Fn(i32, i32) -> bool,
) -> Option<(i32, i32)> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for y in 0..h {
        for x in 0..w {
            if visible(x, y) {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    (min_x <= max_x).then(|| {
        let center_x2 = min_x + max_x + 1;
        let dx = ((center_x2 - 2 * hotspot.0) as f32 / 2.0).round() as i32;
        let dy = max_y + 1 - hotspot.1;
        (dx, dy)
    })
}

#[cfg(test)]
mod tests {
    use super::visible_anchor;

    #[test]
    fn anchor_is_bottom_center_of_visible_bbox() {
        // 包围盒 (1,2)-(2,3)：横向中心 (1+2+1)/2 = 2，底部 = 3+1 = 4
        let anchor = visible_anchor(4, 4, (1, 2), |x, y| matches!((x, y), (1, 2) | (2, 3)));
        assert_eq!(anchor, Some((1, 2)));
    }

    #[test]
    fn anchor_rounds_half_pixel_center() {
        // 包围盒 (1,1)-(1,1)：横向中心 1.5，四舍五入为 2；底部 = 2
        let anchor = visible_anchor(4, 4, (0, 0), |x, y| x == 1 && y == 1);
        assert_eq!(anchor, Some((2, 2)));
    }

    #[test]
    fn no_visible_pixels_has_no_anchor() {
        assert_eq!(visible_anchor(8, 8, (0, 0), |_, _| false), None);
    }
}
