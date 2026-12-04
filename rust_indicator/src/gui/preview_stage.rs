//! 双路实时交互舞台：顶部语言胶囊切换 + 左右半区 2x 放大预览与相对拖拽偏移

use std::collections::HashMap;

use cpui::{Color, CursorIcon, Font, Painter, Rect, Sizing, Ui};

use crate::config::Config;

use super::locale::{preset_lang_name, GuiStrings};
use super::theme::argb_to_cpui;

/// 固定顺序的核心状态语言键
pub const CORE_LANGS: &[&str] = &["caps", "en", "zh", "ja", "ko"];

const STAGE_HEIGHT: f32 = 136.0;
const PREVIEW_SCALE: f32 = 2.0;
const DISABLED_ALPHA: f32 = 0.35;
const OFFSET_MIN: i32 = -4096;
const OFFSET_MAX: i32 = 4096;

/// 舞台本帧拖拽修改结果
#[derive(Debug, Clone, Copy, Default)]
pub struct StageDrag {
    pub caret: bool,
    pub mouse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragSide {
    Caret,
    Mouse,
}

#[derive(Debug, Clone, Copy, Default)]
struct DragState {
    side: Option<DragSide>,
    last_pos: (f32, f32),
    acc_x: f32,
    acc_y: f32,
}

/// 按固定核心顺序 + 排序后的自定义语言码汇总所有状态键（含已暂时停用但仍在缓存中的自定义键）
pub fn collect_lang_keys(
    colors: &HashMap<String, u32>,
    color_cache: &HashMap<String, u32>,
) -> Vec<String> {
    let mut keys: Vec<String> = CORE_LANGS.iter().map(|s| (*s).to_string()).collect();
    let mut extras: Vec<String> = colors
        .keys()
        .chain(color_cache.keys())
        .filter(|k| !CORE_LANGS.contains(&k.as_str()))
        .cloned()
        .collect();
    extras.sort();
    extras.dedup();
    keys.extend(extras);
    keys
}

/// 渲染双路实时交互舞台（状态胶囊栏 + 136px 高可拖拽预览画布）
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    color_cache: &HashMap<String, u32>,
    preview_lang: &mut String,
    strings: &GuiStrings,
) -> StageDrag {
    let lang_keys = collect_lang_keys(&draft.colors, color_cache);
    if !lang_keys.iter().any(|k| k == preview_lang) {
        *preview_lang = lang_keys.first().cloned().unwrap_or_else(|| "zh".to_string());
    }

    render_lang_capsules(ui, draft, preview_lang, &lang_keys, strings);

    let active_color = draft.colors.get(preview_lang.as_str()).copied().map(argb_to_cpui);
    let caret_cfg = draft.caret.clone();
    let mouse_cfg = draft.mouse.clone();

    let resp = ui
        .column()
        .w_fill()
        .bordered()
        .rounded_lg()
        .overflow_hidden()
        .children(|ui| {
            ui.canvas(Sizing::FILL, STAGE_HEIGHT).paint(|p| {
                paint_stage(p, &caret_cfg, &mouse_cfg, active_color, strings);
            })
        });

    ui.grab(&resp);
    handle_stage_drag(ui, &resp, draft)
}

fn render_lang_capsules(
    ui: &mut Ui<'_>,
    draft: &Config,
    preview_lang: &mut String,
    lang_keys: &[String],
    strings: &GuiStrings,
) {
    let t = ui.theme();
    ui.flow().w_fill().gap(6).children(|ui| {
        for code in lang_keys {
            ui.key(code.as_str(), |ui| {
                let selected = *preview_lang == *code;
                let dot_color = draft.colors.get(code.as_str()).copied().map(argb_to_cpui);
                let bg = if selected {
                    t.accent.alpha(0.14)
                } else {
                    t.surface
                };
                let border_color = if selected { t.accent } else { t.border };
                let hover_bg = if selected { bg } else { t.muted };

                let row = ui
                    .row()
                    .px(10)
                    .py(4)
                    .gap(6)
                    .bg(bg)
                    .border(1, border_color)
                    .rounded_full()
                    .hover(|s| s.bg(hover_bg));
                let (_, resp) = row.children_with_response(|ui| {
                    ui.canvas(10, 10).paint(|p| {
                        if let Some(c) = dot_color {
                            p.rounded(Rect::new(0.0, 0.0, 10.0, 10.0), 5.0, c);
                        } else {
                            p.circle((5.0, 5.0), 4.0, 1.5, p.theme().border_strong);
                        }
                    });
                    let label = ui.text(code).text_sm();
                    if selected {
                        label.font_semibold().text_color(t.accent);
                    }
                });
                if let Some(name) = preset_lang_name(strings, code) {
                    ui.tooltip(&resp, name);
                }
                if resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if resp.clicked() {
                    *preview_lang = code.clone();
                }
            });
        }
    });
}

fn paint_stage(
    p: &mut Painter<'_>,
    caret: &crate::config::CaretConfig,
    mouse: &crate::config::MouseConfig,
    active_color: Option<Color>,
    strings: &GuiStrings,
) {
    let (w, h) = p.size();
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    let t = *p.theme();
    let half = w * 0.5;
    let stage_bg = t.muted.mix(t.surface, 0.45);
    p.rect(Rect::new(0.0, 0.0, w, h), stage_bg);
    p.opaque();
    p.line((half, 10.0), (half, h - 10.0), 1.0, t.border);

    paint_caret_half(p, half, h, caret, active_color, strings);
    paint_mouse_half(p, half, w, h, mouse, active_color, strings);
}

fn paint_caret_half(
    p: &mut Painter<'_>,
    half: f32,
    h: f32,
    caret: &crate::config::CaretConfig,
    active_color: Option<Color>,
    strings: &GuiStrings,
) {
    let t = *p.theme();
    let fade = if caret.enable { 1.0 } else { DISABLED_ALPHA };
    let label_color = t.muted_foreground.alpha(t.muted_foreground.a * fade);

    p.text(Font::ui(11.0), (12.0, 10.0), strings.card_caret, label_color);

    // 模拟编辑器输入框：先绘外框圆角矩形再内缩绘底色，呈现清晰 1px 描边
    let bar_w = (half - 44.0).clamp(112.0, 224.0);
    let bar_h = 44.0;
    let bar_x = (half - bar_w) * 0.5;
    let bar_y = (h - bar_h) * 0.5 - 2.0;
    let editor_bg = if t.is_dark() {
        Color::hex(0x141417)
    } else {
        Color::hex(0xfafafa)
    };
    p.rounded(
        Rect::new(bar_x, bar_y, bar_w, bar_h),
        7.0,
        t.border.alpha(t.border.a * fade),
    );
    p.rounded(
        Rect::new(bar_x + 1.0, bar_y + 1.0, bar_w - 2.0, bar_h - 2.0),
        6.0,
        editor_bg.alpha(fade),
    );

    // 模拟文字骨架条与 2x 放大插入符（24px 高 = 12px * 2）
    let skeleton = t.muted_foreground.alpha(0.18 * fade);
    let caret_x = (bar_x + bar_w * 0.52).round();
    let caret_top = bar_y + 10.0;
    let caret_bot = caret_top + 24.0;
    let left_len = (caret_x - (bar_x + 14.0) - 8.0).max(18.0);
    p.rounded(Rect::new(bar_x + 14.0, bar_y + 18.0, left_len, 8.0), 4.0, skeleton);
    let right_x = caret_x + 8.0;
    let right_len = (bar_x + bar_w - 14.0 - right_x).max(16.0);
    p.rounded(Rect::new(right_x, bar_y + 18.0, right_len, 8.0), 4.0, skeleton);

    let caret_col = t.accent.alpha(fade);
    p.line((caret_x, caret_top), (caret_x, caret_bot), 2.0, caret_col);

    // 与 overlay.rs 对齐：锚点在插入符底端，圆点直径 = size * 2.0 -> 半径 = size
    let cx = caret_x + caret.offset_x as f32 * PREVIEW_SCALE;
    let cy = caret_bot + caret.offset_y as f32 * PREVIEW_SCALE;
    paint_indicator_dot(p, (cx, cy), caret.size, active_color, fade);

    paint_offset_badge(
        p,
        (caret.offset_x, caret.offset_y),
        half - 12.0,
        h - 22.0,
        label_color,
    );
}

fn paint_mouse_half(
    p: &mut Painter<'_>,
    half: f32,
    w: f32,
    h: f32,
    mouse: &crate::config::MouseConfig,
    active_color: Option<Color>,
    strings: &GuiStrings,
) {
    let t = *p.theme();
    let fade = if mouse.enable { 1.0 } else { DISABLED_ALPHA };
    let label_color = t.muted_foreground.alpha(t.muted_foreground.a * fade);

    p.text(
        Font::ui(11.0),
        (half + 12.0, 10.0),
        strings.card_mouse,
        label_color,
    );

    // 矢量 I-Beam 指针：热点位于中点 (mx, my)
    let mx = (half + (w - half) * 0.5).round();
    let my = (h * 0.5 - 2.0).round();
    let beam_col = t.foreground.alpha(t.foreground.a * fade);
    p.line((mx - 5.0, my - 15.0), (mx + 5.0, my - 15.0), 2.0, beam_col);
    p.line((mx, my - 15.0), (mx, my + 15.0), 2.0, beam_col);
    p.line((mx - 5.0, my + 15.0), (mx + 5.0, my + 15.0), 2.0, beam_col);

    let cx = mx + mouse.offset_x as f32 * PREVIEW_SCALE;
    let cy = my + mouse.offset_y as f32 * PREVIEW_SCALE;
    paint_indicator_dot(p, (cx, cy), mouse.size, active_color, fade);

    paint_offset_badge(
        p,
        (mouse.offset_x, mouse.offset_y),
        w - 12.0,
        h - 22.0,
        label_color,
    );
}

fn paint_indicator_dot(
    p: &mut Painter<'_>,
    center: (f32, f32),
    size: i32,
    active_color: Option<Color>,
    fade: f32,
) {
    let radius = size.max(1) as f32;
    if let Some(c) = active_color {
        let col = c.alpha(c.a * fade);
        p.rounded(
            Rect::new(center.0 - radius, center.1 - radius, radius * 2.0, radius * 2.0),
            radius,
            col,
        );
    } else {
        let ring = p.theme().muted_foreground.alpha(0.5 * fade);
        p.circle(center, radius.max(3.0), 1.5, ring);
    }
}

fn paint_offset_badge(
    p: &mut Painter<'_>,
    offset: (i32, i32),
    right_edge: f32,
    top_y: f32,
    color: Color,
) {
    let text = format!("({}, {})", offset.0, offset.1);
    let font = Font::mono(11.0);
    let tw = p.measure(font, &text);
    p.text(font, (right_edge - tw, top_y), &text, color);
}

fn handle_stage_drag(
    ui: &mut Ui<'_>,
    resp: &cpui::Response,
    draft: &mut Config,
) -> StageDrag {
    let pointer = ui.pointer();
    let rect = resp.rect();
    let half_x = rect.x + rect.w * 0.5;
    let caret_enabled = draft.caret.enable;
    let mouse_enabled = draft.mouse.enable;

    let (dragging_side, step) = ui.local_mut("stage_drag", DragState::default, |state| {
        if !resp.pressed() {
            *state = DragState::default();
            return (None, (0, 0));
        }
        let Some(ptr) = pointer else {
            return (state.side, (0, 0));
        };
        if state.side.is_none() {
            let side = if ptr.0 < half_x {
                caret_enabled.then_some(DragSide::Caret)
            } else {
                mouse_enabled.then_some(DragSide::Mouse)
            };
            state.side = side;
            state.last_pos = ptr;
            state.acc_x = 0.0;
            state.acc_y = 0.0;
            return (side, (0, 0));
        }

        let dx = ptr.0 - state.last_pos.0;
        let dy = ptr.1 - state.last_pos.1;
        state.last_pos = ptr;
        state.acc_x += dx / PREVIEW_SCALE;
        state.acc_y += dy / PREVIEW_SCALE;

        let sx = state.acc_x.trunc() as i32;
        let sy = state.acc_y.trunc() as i32;
        state.acc_x -= sx as f32;
        state.acc_y -= sy as f32;
        (state.side, (sx, sy))
    });

    let mut out = StageDrag::default();
    if let Some(side) = dragging_side {
        ui.set_cursor(CursorIcon::Grabbing);
        if step != (0, 0) {
            match side {
                DragSide::Caret => {
                    draft.caret.offset_x = (draft.caret.offset_x + step.0).clamp(OFFSET_MIN, OFFSET_MAX);
                    draft.caret.offset_y = (draft.caret.offset_y + step.1).clamp(OFFSET_MIN, OFFSET_MAX);
                    out.caret = true;
                }
                DragSide::Mouse => {
                    draft.mouse.offset_x = (draft.mouse.offset_x + step.0).clamp(OFFSET_MIN, OFFSET_MAX);
                    draft.mouse.offset_y = (draft.mouse.offset_y + step.1).clamp(OFFSET_MIN, OFFSET_MAX);
                    out.mouse = true;
                }
            }
        }
    } else if resp.hovered()
        && let Some((px, _)) = pointer
    {
        let over_enabled = if px < half_x {
            caret_enabled
        } else {
            mouse_enabled
        };
        if over_enabled {
            ui.set_cursor(CursorIcon::Grab);
        }
    }
    out
}
