//! 「自动切换」设置页：切入目标语言三段式选择、匹配与排除进程规则

use cpui::Ui;

use crate::config::Config;

use super::super::components::{render_process_filter, FilterInputs};
use super::super::locale::GuiStrings;
use super::PageChange;

/// 三段式切入选择：关闭 / 原生语言 / 英文
#[derive(Clone, Copy, PartialEq)]
enum EnterMode {
    Off,
    Native,
    English,
}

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
        let control_h = ui.theme().control_height;
        ui.row().w_fill().h(control_h).items_center().gap(8).children(|ui| {
            ui.text(strings.nav_autoswitch);
            ui.spacer();
            let mut selected = Some(EnterMode::from_config(draft));
            if ui
                .toggle_group(&mut selected)
                .outline()
                .small()
                .children(|g| {
                    g.item(EnterMode::Off, strings.enter_off);
                    g.item(EnterMode::Native, strings.enter_native);
                    g.item(EnterMode::English, strings.enter_en);
                })
                && let Some(mode) = selected
            {
                // 点按已选中的段会退成 `None`（toggle_group 的反选语义），此处忽略、保持原值
                mode.apply(draft);
                change.discrete = true;
            }
        });
    });

    ui.card()
        .disabled(!draft.autoswitch.enable)
        .children(|ui| {
            ui.heading(strings.card_process_rules);
            if render_process_filter(ui, &mut draft.autoswitch.filter, inputs, strings) {
                change.discrete = true;
            }
        });

    change
}
