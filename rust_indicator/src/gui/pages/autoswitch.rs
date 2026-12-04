//! 「自动切换」设置页：总开关、切入目标语言、匹配与排除进程规则

use cpui::Ui;

use crate::config::Config;

use super::super::components::{render_process_filter, FilterInputs};
use super::super::locale::GuiStrings;
use super::PageChange;

/// 渲染「自动切换」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    inputs: &mut FilterInputs,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.card().children(|ui| {
        ui.row().w_fill().items_center().gap(12).children(|ui| {
            if ui
                .switch(&mut draft.autoswitch.enable, strings.nav_autoswitch)
                .changed()
            {
                change.discrete = true;
            }
            ui.spacer();
            ui.row()
                .items_center()
                .gap(8)
                .disabled(!draft.autoswitch.enable)
                .children(|ui| {
                    ui.text(strings.field_enter_target).text_sm().muted();
                    let mut selected = Some(draft.autoswitch.enter_native());
                    if ui
                        .toggle_group(&mut selected)
                        .outline()
                        .small()
                        .children(|g| {
                            g.item(true, strings.enter_native);
                            g.item(false, strings.enter_en);
                        })
                        && let Some(enter_native) = selected
                    {
                        draft.autoswitch.enter = if enter_native {
                            "native".to_string()
                        } else {
                            "en".to_string()
                        };
                        change.discrete = true;
                    }
                });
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
