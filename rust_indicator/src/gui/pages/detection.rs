//! 「探测规则」设置页：按进程定制光标探测流水线 + IME 注入通道名单

use cpui::{IconName, Ui};

use crate::caret_detector::DetectionSource;
use crate::config::Config;

use super::super::components::{
    normalize_rule, render_add_bar, render_process_filter, FilterInputs,
};
use super::super::locale::GuiStrings;
use super::PageChange;

const DEFAULT_PROFILE: &str = "default";

const ALL_METHODS: &[DetectionSource] = &[
    DetectionSource::GuiInfo,
    DetectionSource::MsaaCaret,
    DetectionSource::UiaSelection,
    DetectionSource::ImeComp,
    DetectionSource::UiaEmptyEdit,
];

/// 渲染「探测规则」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    selected_exe: &mut String,
    new_exe_input: &mut String,
    ime_comp_inputs: &mut FilterInputs,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    if !draft.caret_methods.contains_key(selected_exe.as_str()) {
        *selected_exe = DEFAULT_PROFILE.to_string();
    }

    // 上卡片：光标探测（左栏进程列表 + 右栏探测流水线）
    ui.card().children(|ui| {
        ui.heading(strings.card_caret_methods);
        let t = ui.theme();

        ui.row().w_fill().gap(12).items_stretch().children(|ui| {
            change.merge(render_profile_list(
                ui,
                draft,
                selected_exe,
                new_exe_input,
                strings,
            ));

            ui.column().w(1).h_fill().bg(t.border);

            let is_default = selected_exe == DEFAULT_PROFILE;
            if let Some(methods) = draft.caret_methods.get_mut(selected_exe.as_str()) {
                if render_method_pipeline(ui, methods, is_default, strings) {
                    change.discrete = true;
                }
            }
        });
    });

    // 下卡片：IME 注入通道 (ime_comp)
    ui.card().children(|ui| {
        ui.heading(strings.card_ime_comp);
        if render_process_filter(ui, &mut draft.ime_comp, ime_comp_inputs, strings) {
            change.discrete = true;
        }
    });

    change
}

fn render_profile_list(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    selected_exe: &mut String,
    new_exe_input: &mut String,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.column().w(180).gap(6).children(|ui| {
        render_profile_item(ui, DEFAULT_PROFILE, selected_exe, false, strings);

        let mut exes: Vec<String> = draft
            .caret_methods
            .keys()
            .filter(|k| k.as_str() != DEFAULT_PROFILE)
            .cloned()
            .collect();
        exes.sort();

        let mut remove_exe: Option<String> = None;
        for exe in &exes {
            ui.key(exe.as_str(), |ui| {
                if render_profile_item(ui, exe, selected_exe, true, strings) {
                    remove_exe = Some(exe.clone());
                }
            });
        }
        if let Some(exe) = remove_exe {
            draft.caret_methods.remove(&exe);
            if *selected_exe == exe {
                *selected_exe = DEFAULT_PROFILE.to_string();
            }
            change.discrete = true;
        }

        ui.spacer();

        if let Some(exe) =
            render_add_bar(ui, new_exe_input, strings.exe_placeholder, strings, |raw| {
                normalize_rule(raw)
                    .filter(|k| k != DEFAULT_PROFILE && !draft.caret_methods.contains_key(k))
            })
        {
            let default_seq = draft
                .caret_methods
                .get(DEFAULT_PROFILE)
                .cloned()
                .unwrap_or_default();
            draft.caret_methods.insert(exe.clone(), default_seq);
            *selected_exe = exe;
            change.discrete = true;
        }
    });

    change
}

fn render_profile_item(
    ui: &mut Ui<'_>,
    name: &str,
    selected_exe: &mut String,
    removable: bool,
    strings: &GuiStrings,
) -> bool {
    let mut removed = false;
    let selected = selected_exe == name;

    ui.row().w_fill().gap(4).items_center().children(|ui| {
        let btn = if selected {
            ui.button(name).primary()
        } else {
            ui.button(name).ghost()
        };
        if btn.small().w_fill().clicked() {
            *selected_exe = name.to_string();
        }
        if removable
            && ui
                .button(strings.action_remove)
                .icon(IconName::Close)
                .ghost()
                .small()
                .icon_only()
                .tooltip(strings.action_remove)
                .clicked()
        {
            removed = true;
        }
    });

    removed
}

fn render_method_pipeline(
    ui: &mut Ui<'_>,
    methods: &mut Vec<DetectionSource>,
    is_default: bool,
    strings: &GuiStrings,
) -> bool {
    let mut changed = false;
    let t = ui.theme();

    ui.column().w_fill().gap(6).children(|ui| {
        let len = methods.len();
        let mut swap_at: Option<(usize, usize)> = None;
        let mut disable_at: Option<usize> = None;

        for (idx, &method) in methods.iter().enumerate() {
            ui.key(method.as_str(), |ui| {
                ui.row()
                    .w_fill()
                    .px(10)
                    .py(6)
                    .gap(8)
                    .bg(t.muted)
                    .rounded(t.radius)
                    .items_center()
                    .children(|ui| {
                        ui.text(format_args!("{}.", idx + 1)).text_sm().muted().w(18);
                        ui.text(method.as_str()).text_sm().mono();
                        ui.badge(method_badge(method, strings));
                        ui.spacer();

                        if ui
                            .button(strings.action_move_up)
                            .icon(IconName::ChevronUp)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip(strings.action_move_up)
                            .disabled(idx == 0)
                            .clicked()
                        {
                            swap_at = Some((idx, idx - 1));
                        }
                        if ui
                            .button(strings.action_move_down)
                            .icon(IconName::ChevronDown)
                            .ghost()
                            .small()
                            .icon_only()
                            .tooltip(strings.action_move_down)
                            .disabled(idx + 1 == len)
                            .clicked()
                        {
                            swap_at = Some((idx, idx + 1));
                        }

                        let mut enabled = true;
                        if ui
                            .switch(&mut enabled, "")
                            .aria_label(method.as_str())
                            .disabled(is_default && len <= 1)
                            .changed()
                            && !enabled
                        {
                            disable_at = Some(idx);
                        }
                    });
            });
        }

        if let Some((a, b)) = swap_at {
            methods.swap(a, b);
            changed = true;
        } else if let Some(idx) = disable_at {
            methods.remove(idx);
            changed = true;
        }

        let inactive: Vec<DetectionSource> = ALL_METHODS
            .iter()
            .copied()
            .filter(|m| !methods.contains(m))
            .collect();

        if !inactive.is_empty() {
            if !methods.is_empty() {
                ui.separator();
            }
            for method in inactive {
                ui.key(method.as_str(), |ui| {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(6)
                        .gap(8)
                        .rounded(t.radius)
                        .items_center()
                        .children(|ui| {
                            ui.row()
                                .gap(8)
                                .items_center()
                                .opacity(0.6)
                                .children(|ui| {
                                    ui.text("").w(18);
                                    ui.text(method.as_str()).text_sm().muted().mono();
                                    ui.badge(method_badge(method, strings));
                                });
                            ui.spacer();
                            let mut enabled = false;
                            if ui
                                .switch(&mut enabled, "")
                                .aria_label(method.as_str())
                                .changed()
                                && enabled
                            {
                                methods.push(method);
                                changed = true;
                            }
                        });
                });
            }
        }
    });

    changed
}

fn method_badge(method: DetectionSource, s: &GuiStrings) -> &'static str {
    match method {
        DetectionSource::GuiInfo => s.method_gui_info,
        DetectionSource::MsaaCaret => s.method_msaa_caret,
        DetectionSource::UiaSelection => s.method_uia_selection,
        DetectionSource::ImeComp => s.method_ime_comp,
        DetectionSource::UiaEmptyEdit => s.method_uia_empty_edit,
        DetectionSource::None => "",
    }
}
