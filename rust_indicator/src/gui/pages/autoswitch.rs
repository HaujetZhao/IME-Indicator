//! 「自动切换」设置页：切入目标语言三段式选择、匹配与排除进程规则

use cpui::{Font, Key, Rect, Ui};

use crate::config::Config;

use super::super::components::{FilterInputs, render_process_filter};
use super::super::locale::GuiStrings;
use super::PageChange;

/// 三段式切入选择：关闭 / 原生语言 / 英文
#[derive(Clone, Copy, PartialEq)]
enum EnterMode {
    Off,
    Native,
    English,
}

/// 三段顺序的唯一来源：标签、选中定位、应用目标都由它派生
const MODES: [EnterMode; 3] = [EnterMode::Off, EnterMode::Native, EnterMode::English];

impl EnterMode {
    fn from_config(config: &Config) -> Self {
        if !config.autoswitch.enable {
            Self::Off
        } else if config.autoswitch.enter_native() {
            Self::Native
        } else {
            Self::English
        }
    }

    fn label(self, strings: &GuiStrings) -> &'static str {
        match self {
            Self::Off => strings.enter_off,
            Self::Native => strings.enter_native,
            Self::English => strings.enter_en,
        }
    }

    fn apply(self, config: &mut Config) {
        config.autoswitch.enable = self != Self::Off;
        if self == Self::Native {
            config.autoswitch.enter = "native".to_string();
        } else if self == Self::English {
            config.autoswitch.enter = "en".to_string();
        }
    }
}

/// 渲染「自动切换」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    inputs: &mut FilterInputs,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.card().children(|ui| {
        // 与系统页设置行同构：左 label 右控件，行高对齐最高控件
        // 默认控件高 32；三段选择固定 34，给 12px 中文字形留出上下呼吸空间
        let row_h = ui.theme().control_height.max(SEG_H);
        ui.row()
            .w_fill()
            .h(row_h)
            .items_center()
            .gap(8)
            .children(|ui| {
                ui.text(strings.nav_autoswitch);
                ui.spacer();
                let labels = MODES.map(|m| m.label(strings));
                let mode = EnterMode::from_config(draft);
                let selected = MODES
                    .iter()
                    .position(|m| *m == mode)
                    .expect("MODES 覆盖全部 EnterMode 变体");
                if let Some(i) = segmented(ui, selected, &labels) {
                    MODES[i].apply(draft);
                    change.discrete = true;
                }
            });
    });

    ui.card().disabled(!draft.autoswitch.enable).children(|ui| {
        ui.heading(strings.card_process_rules);
        if render_process_filter(ui, &mut draft.autoswitch.filter, inputs, strings) {
            change.discrete = true;
        }
    });

    change
}

/// 三段按钮每段的固定宽度：四语种最长文案「ネイティブ」约 60 逻辑像素，留足余量
// ponytail: 固定段宽，新增更长文案的语种时再改为按文本测量自适应
const SEG_W: f32 = 68.0;

/// 三段按钮高度：比默认控件高（32）多 2px，给 12px 中文字形的上下呼吸空间
const SEG_H: f32 = 34.0;

/// 指针落在三段按钮的哪一段（换算到画布局部坐标），不在按钮上为 `None`
fn segment_at(rect: Rect, n: usize, (x, y): (f32, f32)) -> Option<usize> {
    // 首帧尚未记录画布矩形（全零），尺寸非正即判定不在按钮上
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }
    let seg_w = rect.w / n as f32;
    let at = ((x - rect.x) / seg_w).floor() as isize;
    (at >= 0 && at < n as isize && y >= rect.y && y < rect.y + rect.h).then_some(at as usize)
}

/// 自绘三段选择按钮：极淡底槽上浮一块凸块标出选中段（画法与观感参照 winc），
/// 悬停段铺浅色、按住加深，返回本次点按或方向键选中的段。
fn segmented(ui: &mut Ui<'_>, selected: usize, labels: &[&str]) -> Option<usize> {
    let t = ui.theme();
    let w = SEG_W * labels.len() as f32;
    let h = SEG_H;
    let font = Font::ui(t.font_size_sm);
    let bold = font.bold();
    // 悬停段按本帧指针换算，画布位置取上一帧布局（首帧为空，必无悬停）
    let pointer = ui.pointer();
    let hover = pointer.and_then(|p| segment_at(ui.local("rect", Rect::default), labels.len(), p));
    // cpui 纯移动鼠标只在 hot（这里是整块画布）变化时出一帧，指针在段间移动时不再有
    // 新帧，高亮就停在旧段上；悬停期间主动请求逐帧重绘，移出后不再请求，自然停帧
    if hover.is_some() {
        ui.request_repaint();
    }
    // 按住时指针所在段给出按下反馈
    let pressed = ui.input().down && hover.is_some();
    let response = ui
        .canvas(w, h)
        .keys(&[Key::Left, Key::Right])
        .paint(|p| {
            let (w, h) = p.size();
            // 底槽：ink 5% 直接叠在卡片色上，无描边（winc 同款，比描边轻）
            p.rounded(Rect::new(0.0, 0.0, w, h), 8.0, t.foreground.alpha(0.05));
            // 悬停的未选中段比底槽深一档，按住再深一档（winc 同款悬停铺浅色）
            if let Some(i) = hover.filter(|i| *i != selected) {
                p.rounded(
                    Rect::new(i as f32 * SEG_W + 2.0, 2.0, SEG_W - 4.0, h - 4.0),
                    6.0,
                    t.foreground.alpha(if pressed { 0.13 } else { 0.08 }),
                );
            }
            // 凸块位置直接落在选中段；双层描边（外圈边色、内里填充），亮暗主题各取一档
            let pill = Rect::new(selected as f32 * SEG_W + 2.0, 2.0, SEG_W - 4.0, h - 4.0);
            let (edge, fill) = match t.is_dark() {
                true => (t.border_strong, t.secondary),
                false => (t.border, t.background),
            };
            p.rounded(pill, 6.0, edge);
            p.rounded(pill.inset(1.0, 1.0), 5.0, fill);
            if pressed && hover == Some(selected) {
                // 按住选中段：滑块面压深一档，与未选中段的按下加深同档
                p.rounded(pill.inset(1.0, 1.0), 5.0, t.foreground.alpha(0.06));
            }
            // 选中段加粗深色；悬停的其余段文字加深一档（winc 同款），未悬停的常规灰
            let text_y = (h - t.font_size_sm * 4.0 / 3.0) / 2.0;
            for (i, label) in labels.iter().enumerate() {
                let (font, color) = if i == selected {
                    (bold, t.foreground)
                } else if Some(i) == hover {
                    (font, t.foreground)
                } else {
                    (font, t.muted_foreground)
                };
                let tw = p.measure(font, label);
                let x = i as f32 * SEG_W + (SEG_W - tw) / 2.0;
                p.text(font, (x, text_y), *label, color);
            }
        });
    let mut chosen = None;
    if response.hovered() {
        ui.set_cursor(cpui::CursorIcon::Pointer);
        // 点按落在哪段用本帧布局矩形换算
        if response.clicked() {
            chosen = pointer.and_then(|p| segment_at(response.rect(), labels.len(), p));
        }
    }
    // 记下画布位置，供下一帧换算悬停段
    ui.local_mut("rect", Rect::default, |r| *r = response.rect());
    // 方向键在段间移动选中
    if ui.key_pressed_on(&response, Key::Left) && selected > 0 {
        chosen = Some(selected - 1);
    }
    if ui.key_pressed_on(&response, Key::Right) && selected + 1 < labels.len() {
        chosen = Some(selected + 1);
    }
    // 点按已选中段视为无操作
    if chosen == Some(selected) {
        chosen = None;
    }
    chosen
}
