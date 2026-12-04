//! 「探测规则」设置页：按进程定制光标探测流水线 + IME 注入通道名单

use cpui::{IconName, Ui};

use crate::caret_detector::DetectionSource;
use crate::config::Config;

use super::super::components::{
    clickable_button, normalize_rule, remove_button, render_add_bar, render_process_filter,
    FilterInputs,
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

/// 「探测规则」页状态
pub struct State {
    pub selected_exe: String,
    pub new_exe_input: String,
    pub ime_comp_inputs: FilterInputs,
}

impl Default for State {
    fn default() -> Self {
        Self {
            selected_exe: DEFAULT_PROFILE.to_string(),
            new_exe_input: String::new(),
            ime_comp_inputs: FilterInputs::default(),
        }
    }
}

impl State {
    pub fn clear_inputs(&mut self) {
        self.new_exe_input.clear();
        self.ime_comp_inputs = FilterInputs::default();
    }
}

enum MethodAction {
    Swap(usize, usize),
    Disable(usize),
    Enable,
}

/// 渲染「探测规则」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    state: &mut State,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    if !draft.caret_methods.contains_key(state.selected_exe.as_str()) {
        state.selected_exe = DEFAULT_PROFILE.to_string();
    }

    // 上卡片：光标探测（左栏进程列表 + 右栏探测流水线）
    ui.card().children(|ui| {
        ui.heading(strings.card_caret_methods);
        let t = ui.theme();

        ui.row().w_fill().gap(12).items_stretch().children(|ui| {
            change.merge(render_profile_list(ui, draft, state, strings));

            ui.column().w(1).h_fill().bg(t.border);

            let is_default = state.selected_exe == DEFAULT_PROFILE;
            if let Some(methods) = draft.caret_methods.get_mut(state.selected_exe.as_str())
                && render_method_pipeline(ui, methods, is_default, strings)
            {
                change.discrete = true;
            }
        });
    });

    // 下卡片：IME 注入名单
    ui.card().children(|ui| {
        ui.heading(strings.card_ime_comp);
        if render_process_filter(ui, &mut draft.ime_comp, &mut state.ime_comp_inputs, strings) {
            change.discrete = true;
        }
    });

    change
}

fn render_profile_list(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    state: &mut State,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.column().w(164).gap(6).children(|ui| {
        render_profile_item(ui, DEFAULT_PROFILE, &mut state.selected_exe, false, strings);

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
                if render_profile_item(ui, exe, &mut state.selected_exe, true, strings) {
                    remove_exe = Some(exe.clone());
                }
            });
        }
        if let Some(exe) = remove_exe {
            draft.caret_methods.remove(&exe);
            if state.selected_exe == exe {
                state.selected_exe = DEFAULT_PROFILE.to_string();
            }
            change.discrete = true;
        }

        ui.spacer();

        if let Some(exe) = render_add_bar(
            ui,
            &mut state.new_exe_input,
            strings.exe_placeholder,
            strings,
            |raw| {
                normalize_exe_name(raw).filter(|k| !draft.caret_methods.contains_key(k))
            },
        ) {
            let default_seq = draft
                .caret_methods
                .get(DEFAULT_PROFILE)
                .cloned()
                .unwrap_or_default();
            draft.caret_methods.insert(exe.clone(), default_seq);
            state.selected_exe = exe;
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

    ui.row().w_fill().gap(4).items_center().overflow_hidden().children(|ui| {
        ui.row().w_fill().overflow_hidden().children(|ui| {
            if clickable_button(ui, |ui| {
                let btn = if selected {
                    ui.button(name).primary()
                } else {
                    ui.button(name).ghost()
                };
                btn.small().w_fill().tooltip(name)
            }) {
                *selected_exe = name.to_string();
            }
        });
        if removable && remove_button(ui, strings) {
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

    ui.column().w_fill().gap(6).children(|ui| {
        let len = methods.len();
        let mut action: Option<MethodAction> = None;

        for (idx, &method) in methods.iter().enumerate() {
            ui.key(method.as_str(), |ui| {
                if let Some(act) =
                    render_method_row(ui, method, Some((idx, len)), is_default, strings)
                {
                    action = Some(act);
                }
            });
        }

        match action {
            Some(MethodAction::Swap(a, b)) => {
                methods.swap(a, b);
                changed = true;
            }
            Some(MethodAction::Disable(idx)) => {
                methods.remove(idx);
                changed = true;
            }
            Some(MethodAction::Enable) | None => {}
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
                    if let Some(MethodAction::Enable) =
                        render_method_row(ui, method, None, is_default, strings)
                    {
                        methods.push(method);
                        changed = true;
                    }
                });
            }
        }
    });

    changed
}

fn render_method_row(
    ui: &mut Ui<'_>,
    method: DetectionSource,
    active_pos: Option<(usize, usize)>,
    is_default: bool,
    strings: &GuiStrings,
) -> Option<MethodAction> {
    let t = ui.theme();
    let active = active_pos.is_some();
    let mut action = None;

    ui.row()
        .w_fill()
        .px(10)
        .py(6)
        .gap(8)
        .when(active, |r| r.bg(t.muted))
        .rounded(t.radius)
        .items_center()
        .children(|ui| {
            ui.row()
                .gap(8)
                .items_center()
                .when(!active, |r| r.opacity(0.6))
                .children(|ui| {
                    if let Some((idx, _)) = active_pos {
                        ui.text(format_args!("{}.", idx + 1)).text_sm().muted().w(18);
                    } else {
                        ui.text("").w(18);
                    }
                    ui.text(method.as_str())
                        .text_sm()
                        .mono()
                        .when(!active, |l| l.muted());
                    ui.badge(method_badge(method, strings));
                });
            ui.spacer();

            if let Some((idx, len)) = active_pos {
                if clickable_button(ui, |ui| {
                    ui.button(strings.action_move_up)
                        .icon(IconName::ChevronUp)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(strings.action_move_up)
                        .disabled(idx == 0)
                }) {
                    action = Some(MethodAction::Swap(idx, idx - 1));
                }
                if clickable_button(ui, |ui| {
                    ui.button(strings.action_move_down)
                        .icon(IconName::ChevronDown)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(strings.action_move_down)
                        .disabled(idx + 1 == len)
                }) {
                    action = Some(MethodAction::Swap(idx, idx + 1));
                }
            }

            let mut enabled = active;
            let lock_last = active_pos.is_some_and(|(_, len)| is_default && len <= 1);
            if ui
                .switch(&mut enabled, "")
                .aria_label(method.as_str())
                .disabled(lock_last)
                .changed()
            {
                action = match (active_pos, enabled) {
                    (Some((idx, _)), false) => Some(MethodAction::Disable(idx)),
                    (None, true) => Some(MethodAction::Enable),
                    _ => None,
                };
            }
        });

    action
}

fn normalize_exe_name(raw: &str) -> Option<String> {
    let exe = normalize_rule(raw)?;
    let valid_chars = exe.chars().all(|c| {
        !c.is_whitespace() && !matches!(c, '/' | '\\' | '"' | '\'' | '=' | '[' | ']' | ',')
    });
    (valid_chars && exe != DEFAULT_PROFILE).then_some(exe)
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

#[cfg(test)]
mod tests {
    use super::normalize_exe_name;

    #[test]
    fn test_normalize_exe_name() {
        assert_eq!(
            normalize_exe_name("  WinWord.EXE "),
            Some("winword.exe".to_string())
        );
        assert_eq!(normalize_exe_name("default"), None);
        assert_eq!(normalize_exe_name("C:\\app\\foo.exe"), None);
        assert_eq!(normalize_exe_name("a/b.exe"), None);
        assert_eq!(normalize_exe_name("a=b.exe"), None);
        assert_eq!(normalize_exe_name("my app.exe"), None);
        assert_eq!(normalize_exe_name("\"code.exe\""), None);
    }
}
