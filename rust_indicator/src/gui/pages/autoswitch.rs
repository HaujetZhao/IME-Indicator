//! 「自动切换」设置页：切入目标语言三段式选择、匹配与排除进程规则

use cpui::Ui;

use crate::config::{Config, SwitchMethod};

use super::super::components::{FilterColumn, FilterInputs, render_process_filter};
use super::super::locale::GuiStrings;
use super::super::picker::Picker;
use super::super::Destination;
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

/// 切换方式二段顺序与标签的唯一来源
const METHODS: [SwitchMethod; 2] = [SwitchMethod::ImeMessage, SwitchMethod::SimulateShift];

fn method_label(method: SwitchMethod, strings: &GuiStrings) -> &'static str {
    match method {
        SwitchMethod::ImeMessage => strings.method_ime,
        SwitchMethod::SimulateShift => strings.method_shift,
    }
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
    picker: &mut Picker,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.card().children(|ui| {
        // 与系统页设置行同构：左 label 右控件，行高对齐默认控件
        let row_h = ui.theme().control_height;
        ui.row()
            .w_fill()
            .h(row_h)
            .items_center()
            .gap(8)
            .children(|ui| {
                ui.text(strings.nav_autoswitch);
                ui.spacer();
                let mut mode = EnterMode::from_config(draft);
                if ui.segmented(&mut mode).children(|group| {
                    for m in MODES {
                        group.item(m, m.label(strings));
                    }
                }) {
                    mode.apply(draft);
                    change.discrete = true;
                }
            });
    });

    ui.card().disabled(!draft.autoswitch.enable).children(|ui| {
        // 与顶部启用行同构：左 label 右控件，行高对齐默认控件
        let row_h = ui.theme().control_height;
        ui.row()
            .w_fill()
            .h(row_h)
            .items_center()
            .gap(8)
            .children(|ui| {
                ui.text(strings.switch_method);
                ui.spacer();
                let mut method = draft.autoswitch.method;
                if ui.segmented(&mut method).children(|group| {
                    for m in METHODS {
                        group.item(m, method_label(m, strings));
                    }
                }) {
                    draft.autoswitch.method = method;
                    change.discrete = true;
                }
            });
    });

    ui.card().disabled(!draft.autoswitch.enable).children(|ui| {
        ui.heading(strings.card_process_rules);
        let edit = render_process_filter(ui, &mut draft.autoswitch.filter, inputs, strings);
        if edit.changed {
            change.discrete = true;
        }
        if let Some(column) = edit.pick {
            picker.start(
                ui,
                match column {
                    FilterColumn::Match => Destination::AutoswitchMatch,
                    FilterColumn::Exclude => Destination::AutoswitchExclude,
                },
            );
        }
    });

    change
}
