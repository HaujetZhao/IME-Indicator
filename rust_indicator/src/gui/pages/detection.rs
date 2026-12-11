//! 「探测规则」设置页：按进程定制光标探测流水线 + IME 注入通道名单

use cpui::{IconName, Scrollbar, Ui};

use crate::caret_detector::DetectionSource;
use crate::config::Config;

use super::super::components::{
    AddBar, clickable_button, normalize_rule, remove_button, render_add_bar, render_process_filter,
    FilterColumn, FilterInputs,
};
use super::super::locale::GuiStrings;
use super::super::picker::Picker;
use super::super::Destination;
use super::PageChange;

const DEFAULT_PROFILE: &str = "default";

/// 左栏进程列表的最大可视高度：进程再多也只在栏内滚动，不撑高整张卡片
const PROFILE_LIST_MAX_H: f32 = 150.0;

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

/// 渲染「探测规则」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    state: &mut State,
    picker: &mut Picker,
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
            change.merge(render_profile_list(ui, draft, state, picker, strings));

            ui.column().w(1).h_fill().bg(t.border);

            let is_default = state.selected_exe == DEFAULT_PROFILE;
            if let Some(methods) = draft.caret_methods.get_mut(state.selected_exe.as_str()) {
                change.merge(render_method_pipeline(
                    ui,
                    &state.selected_exe,
                    methods,
                    is_default,
                    strings,
                ));
            }
        });
    });

    // 下卡片：IME 注入名单
    ui.card().children(|ui| {
        ui.heading(strings.card_ime_comp);
        let edit =
            render_process_filter(ui, &mut draft.ime_comp, &mut state.ime_comp_inputs, strings);
        if edit.changed {
            change.discrete = true;
        }
        if let Some(column) = edit.pick {
            picker.start(
                ui,
                match column {
                    FilterColumn::Match => Destination::ImeCompMatch,
                    FilterColumn::Exclude => Destination::ImeCompExclude,
                },
            );
        }
    });

    change
}

fn render_profile_list(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    state: &mut State,
    picker: &mut Picker,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.column().w(164).gap(6).children(|ui| {
        let mut exes: Vec<String> = draft
            .caret_methods
            .keys()
            .filter(|k| k.as_str() != DEFAULT_PROFILE)
            .cloned()
            .collect();
        exes.sort();

        let mut remove_exe: Option<String> = None;
        ui.scroll()
            .w_fill()
            .max_h(PROFILE_LIST_MAX_H)
            .scrollbar(Scrollbar::Never)
            .gap(6)
            .children(|ui| {
                render_profile_item(ui, DEFAULT_PROFILE, &mut state.selected_exe, false, strings);
                for exe in &exes {
                    ui.key(exe.as_str(), |ui| {
                        if render_profile_item(ui, exe, &mut state.selected_exe, true, strings) {
                            remove_exe = Some(exe.clone());
                        }
                    });
                }
            });

        if let Some(exe) = remove_exe {
            draft.caret_methods.remove(&exe);
            if state.selected_exe == exe {
                state.selected_exe = DEFAULT_PROFILE.to_string();
            }
            change.discrete = true;
        }

        ui.spacer();

        if let Some(outcome) = render_add_bar(
            ui,
            &mut state.new_exe_input,
            strings.exe_placeholder,
            strings,
            |raw| normalize_exe_name(raw).filter(|k| !draft.caret_methods.contains_key(k)),
            strings.picker_hint,
        ) {
            match outcome {
                AddBar::Added(exe) => {
                    let default_seq = draft
                        .caret_methods
                        .get(DEFAULT_PROFILE)
                        .cloned()
                        .unwrap_or_default();
                    draft.caret_methods.insert(exe.clone(), default_seq);
                    state.selected_exe = exe;
                    change.discrete = true;
                }
                // 输入为空时 `+` 是「拖动取程序名」入口
                AddBar::EmptyPressed => picker.start(ui, Destination::NewExe),
            }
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
                btn.small().w_fill()
            }) {
                *selected_exe = name.to_string();
            }
        });
        if remove_button(ui, strings, removable) {
            removed = true;
        }
    });

    removed
}

fn render_method_pipeline(
    ui: &mut Ui<'_>,
    profile: &str,
    methods: &mut Vec<DetectionSource>,
    is_default: bool,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.column().w_fill().gap(6).children(|ui| {
        // 每套进程配置各自持有重排状态，切配置时不会互相借用拖动/落位动画
        ui.key(profile, |ui| {
            // 拖动期间列表顺序只在落点确定后才写回，序号按当前配置顺序取，落手后刷新
            let order: Vec<DetectionSource> = methods.clone();
            let len = methods.len();
            let mut disable: Option<DetectionSource> = None;

            let moved = ui
                .reorderable(methods.as_mut_slice(), |method| method.as_str())
                .w_fill()
                .gap(6)
                .show(|ui, method, _| {
                    let idx = order.iter().position(|m| m == method).unwrap_or(0);
                    if render_active_method_row(ui, *method, idx, len, is_default, strings) {
                        disable = Some(*method);
                    }
                });

            if moved.is_some() {
                change.discrete = true;
            }
            if let Some(method) = disable {
                methods.retain(|m| *m != method);
                change.discrete = true;
            }

            if render_inactive_methods(ui, methods, strings) {
                change.discrete = true;
            }
        });
    });

    change
}

fn render_inactive_methods(
    ui: &mut Ui<'_>,
    methods: &mut Vec<DetectionSource>,
    strings: &GuiStrings,
) -> bool {
    let mut changed = false;
    let inactive: Vec<DetectionSource> = ALL_METHODS
        .iter()
        .copied()
        .filter(|m| !methods.contains(m))
        .collect();
    if inactive.is_empty() {
        return false;
    }
    if !methods.is_empty() {
        ui.separator();
    }
    for method in inactive {
        ui.key(("inactive", method.as_str()), |ui| {
            if render_inactive_method_row(ui, method, strings) {
                methods.push(method);
                changed = true;
            }
        });
    }
    changed
}

fn render_active_method_row(
    ui: &mut Ui<'_>,
    method: DetectionSource,
    idx: usize,
    len: usize,
    is_default: bool,
    strings: &GuiStrings,
) -> bool {
    let t = ui.theme();
    let mut disabled = false;

    ui.row()
        .w_fill()
        .pr(10)
        .rounded(t.radius)
        .bg(t.muted)
        .items_center()
        .children(|ui| {
            ui.row()
                .w_fill()
                .pl(10)
                .pr(8)
                .py(6)
                .gap(8)
                .items_center()
                .children(|ui| {
                    // 必须是 decoration（icon 会穿透按压给整行），canvas 会自己吃掉 active，
                    // 让拖拽在握把上失效
                    ui.icon(IconName::GripVertical)
                        .size(10)
                        .text_color(t.muted_foreground);
                    ui.text(format_args!("{}.", idx + 1))
                        .text_sm()
                        .muted()
                        .w(18);
                    ui.text(method.as_str()).text_sm().mono();
                    ui.badge(method_badge(method, strings));
                    ui.spacer();
                });

            let mut enabled = true;
            let lock_last = is_default && len <= 1;
            if ui
                .switch(&mut enabled, "")
                .aria_label(method.as_str())
                .disabled(lock_last)
                .changed()
                && !enabled
            {
                disabled = true;
            }
        });

    disabled
}

fn render_inactive_method_row(
    ui: &mut Ui<'_>,
    method: DetectionSource,
    strings: &GuiStrings,
) -> bool {
    let mut enabled_now = false;
    let radius = ui.theme().radius;

    ui.row()
        .w_fill()
        .px(10)
        .py(6)
        .gap(8)
        .rounded(radius)
        .items_center()
        .children(|ui| {
            ui.row()
                .gap(8)
                .items_center()
                .opacity(0.6)
                .children(|ui| {
                    ui.text("").w(10);
                    ui.text("").w(18);
                    ui.text(method.as_str()).text_sm().mono().muted();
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
                enabled_now = true;
            }
        });

    enabled_now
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
        // 完整路径收成 basename 后可添加
        assert_eq!(
            normalize_exe_name(r"C:\app\foo.exe"),
            Some("foo.exe".to_string())
        );
        assert_eq!(normalize_exe_name("a=b.exe"), None);
        assert_eq!(normalize_exe_name("my app.exe"), None);
        // 引号在 normalize_rule 里剥掉，得到合法 exe 名
        assert_eq!(
            normalize_exe_name("\"code.exe\""),
            Some("code.exe".to_string())
        );
    }
}
