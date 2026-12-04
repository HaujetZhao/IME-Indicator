//! 设置窗口主题与 ARGB / `cpui::Color` 颜色转换工具

use cpui::{Color, Theme};

const ACCENT_BLUE: u32 = 0x2563EB;
const CONTROL_RADIUS: f32 = 8.0;

/// 构建设置窗口的亮色与暗色主题（圆角 `8.0`，强调色 `#2563EB`）
pub fn themes() -> (Theme, Theme) {
    let accent = Color::hex(ACCENT_BLUE);
    (
        Theme::light().with_accent(accent).with_radius(CONTROL_RADIUS),
        Theme::dark().with_accent(accent).with_radius(CONTROL_RADIUS),
    )
}

/// 将内部 `0xAARRGGBB` 转为 `cpui::Color`（各通道归一化到 `0.0..=1.0`）
pub fn argb_to_cpui(argb: u32) -> Color {
    let a = ((argb >> 24) & 0xFF) as f32 / 255.0;
    let r = ((argb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((argb >> 8) & 0xFF) as f32 / 255.0;
    let b = (argb & 0xFF) as f32 / 255.0;
    Color { r, g, b, a }
}

/// 将 `cpui::Color` 四舍五入打包回 `0xAARRGGBB`
pub fn cpui_to_argb(c: Color) -> u32 {
    let pack = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (pack(c.a) << 24) | (pack(c.r) << 16) | (pack(c.g) << 8) | pack(c.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_themes_tokens() {
        let (light, dark) = themes();
        assert!(!light.is_dark());
        assert!(dark.is_dark());
        assert_eq!(light.radius, 8.0);
        assert_eq!(dark.radius, 8.0);
        assert_eq!(light.accent, Color::hex(0x2563EB));
        assert_eq!(dark.accent, Color::hex(0x2563EB));
    }

    #[test]
    fn test_argb_cpui_roundtrip() {
        let samples = [
            0x0000_0000,
            0x0100_0000,
            0xDDA0_A0A0,
            0xDD00_77FF,
            0xDDFF_7800,
            0xDDE9_1E63,
            0xDD00_C48C,
            0xFFFF_FFFF,
            0x8012_3456,
        ];
        for argb in samples {
            assert_eq!(cpui_to_argb(argb_to_cpui(argb)), argb);
        }

        // 全通道 0..=255 逐级往返无精度丢失
        for v in 0u32..=255 {
            let argb = (v << 24) | (v << 16) | (v << 8) | v;
            assert_eq!(cpui_to_argb(argb_to_cpui(argb)), argb);
        }
    }

    #[test]
    fn test_cpui_to_argb_clamps_out_of_range() {
        let c = Color {
            r: 1.5,
            g: -0.2,
            b: 0.5,
            a: 2.0,
        };
        assert_eq!(cpui_to_argb(c), 0xFF_FF_00_80);
    }
}
