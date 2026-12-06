//! 「探测规则」设置页：按进程定制光标探测流水线 + IME 注入通道名单

use std::time::Duration;

use cpui::{Color, CursorIcon, Rect, Response, Ui};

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

const DRAG_HYSTERESIS: f32 = 2.0;

#[derive(Default)]
struct DragReorderState {
    dragging: Option<DetectionSource>,
    dirty: bool,
    rects: Vec<(DetectionSource, Rect)>,
    last_swap_at: Option<Duration>,
}

/// 「探测规则」页状态
pub struct State {
    pub selected_exe: String,
    pub new_exe_input: String,
    pub ime_comp_inputs: FilterInputs,
    drag: DragReorderState,
}

impl Default for State {
    fn default() -> Self {
        Self {
            selected_exe: DEFAULT_PROFILE.to_string(),
            new_exe_input: String::new(),
            ime_comp_inputs: FilterInputs::default(),
            drag: DragReorderState::default(),
        }
    }
}

impl State {
    pub fn clear_inputs(&mut self) {
        self.new_exe_input.clear();
        self.ime_comp_inputs = FilterInputs::default();
        self.drag = DragReorderState::default();
    }
}

enum MethodAction {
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
        state.drag = DragReorderState::default();
    }

    // 上卡片：光标探测（左栏进程列表 + 右栏探测流水线）
    ui.card().children(|ui| {
        ui.heading(strings.card_caret_methods);
        let t = ui.theme();

        ui.row().w_fill().gap(12).items_stretch().children(|ui| {
            let prev_exe = state.selected_exe.clone();
            change.merge(render_profile_list(ui, draft, state, strings));
            if state.selected_exe != prev_exe {
                state.drag = DragReorderState::default();
            }

            ui.column().w(1).h_fill().bg(t.border);

            let is_default = state.selected_exe == DEFAULT_PROFILE;
            if let Some(methods) = draft.caret_methods.get_mut(state.selected_exe.as_str()) {
                change.merge(render_method_pipeline(
                    ui,
                    methods,
                    &mut state.drag,
                    is_default,
                    strings,
                ));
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
        if remove_button(ui, strings, removable) {
            removed = true;
        }
    });

    removed
}

fn render_method_pipeline(
    ui: &mut Ui<'_>,
    methods: &mut Vec<DetectionSource>,
    drag: &mut DragReorderState,
    is_default: bool,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.column().w_fill().gap(6).children(|ui| {
        let len = methods.len();
        let can_reorder = len > 1;
        let mut action: Option<MethodAction> = None;
        let mut rects = Vec::with_capacity(len);
        let mut dragged_still_pressed = false;

        // 两处 key 必须带前缀区分：id 由 key 作用域链派生、不含位置，若裸用 method 名，
        // 同帧「移出即入未启列表」会让两个 switch 同 id，cpui 按上下文点击态判定会被各消费一次，
        // 关闭瞬间即被未启行的点击回开（表现为开关关不掉、方法还挪到列表末尾）
        for (idx, &method) in methods.iter().enumerate() {
            ui.key(("active", method.as_str()), |ui| {
                let row = render_active_method_row(
                    ui,
                    method,
                    idx,
                    len,
                    is_default,
                    drag.dragging,
                    strings,
                );
                rects.push((method, row.drag_rect));
                if let Some(act) = row.action {
                    action = Some(act);
                }

                if drag.dragging.is_none() && can_reorder && row.drag_pressed {
                    drag.dragging = Some(method);
                    drag.dirty = false;
                    drag.last_swap_at = None;
                }
                if drag.dragging == Some(method) {
                    dragged_still_pressed = row.drag_pressed;
                }
            });
        }

        drag.rects = rects;
        change.merge(update_drag_reorder(
            ui,
            methods,
            drag,
            dragged_still_pressed,
        ));

        if let Some(MethodAction::Disable(idx)) = action {
            let removed = methods.remove(idx);
            if drag.dragging == Some(removed) {
                *drag = DragReorderState::default();
            }
            change.discrete = true;
        }

        if render_inactive_methods(ui, methods, strings) {
            change.discrete = true;
        }
    });

    change
}

fn update_drag_reorder(
    ui: &mut Ui<'_>,
    methods: &mut [DetectionSource],
    drag: &mut DragReorderState,
    dragged_still_pressed: bool,
) -> PageChange {
    let mut change = PageChange::default();
    let Some(dragged) = drag.dragging else {
        return change;
    };
    if !dragged_still_pressed {
        drag.dragging = None;
        drag.last_swap_at = None;
        if std::mem::take(&mut drag.dirty) {
            change.discrete = true;
        }
    } else {
        ui.set_cursor(CursorIcon::Grabbing);
        if try_swap_while_dragging(ui, methods, drag, dragged) {
            change.continuous = true;
        }
    }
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
            if let Some(MethodAction::Enable) = render_inactive_method_row(ui, method, strings) {
                methods.push(method);
                changed = true;
            }
        });
    }
    changed
}

fn try_swap_while_dragging(
    ui: &Ui<'_>,
    methods: &mut [DetectionSource],
    drag: &mut DragReorderState,
    dragged: DetectionSource,
) -> bool {
    let now = ui.elapsed();
    // 单帧内 cpui 可能多 pass 布局，限制每帧至多交换一次避免震荡
    if drag.last_swap_at == Some(now) {
        return false;
    }
    let Some((_, ptr_y)) = ui.pointer() else {
        return false;
    };
    let Some(cur_idx) = methods.iter().position(|&m| m == dragged) else {
        return false;
    };

    if cur_idx > 0
        && let Some((_, prev_rect)) = drag.rects.get(cur_idx - 1)
        && prev_rect.h > 0.0
        && ptr_y < prev_rect.y + prev_rect.h * 0.5 - DRAG_HYSTERESIS
    {
        methods.swap(cur_idx, cur_idx - 1);
        drag.dirty = true;
        drag.last_swap_at = Some(now);
        return true;
    }

    if cur_idx + 1 < methods.len()
        && let Some((_, next_rect)) = drag.rects.get(cur_idx + 1)
        && next_rect.h > 0.0
        && ptr_y > next_rect.y + next_rect.h * 0.5 + DRAG_HYSTERESIS
    {
        methods.swap(cur_idx, cur_idx + 1);
        drag.dirty = true;
        drag.last_swap_at = Some(now);
        return true;
    }

    false
}

struct ActiveRowResult {
    drag_rect: Rect,
    drag_pressed: bool,
    action: Option<MethodAction>,
}

fn render_active_method_row(
    ui: &mut Ui<'_>,
    method: DetectionSource,
    idx: usize,
    len: usize,
    is_default: bool,
    dragging: Option<DetectionSource>,
    strings: &GuiStrings,
) -> ActiveRowResult {
    let t = ui.theme();
    let is_dragging = dragging == Some(method);
    let someone_dragging = dragging.is_some();
    let mut action = None;
    let mut drag_rect = Rect::default();
    let mut drag_pressed = false;

    ui.row()
        .w_fill()
        .pr(10)
        .rounded(t.radius)
        .items_center()
        .when(is_dragging, |r| {
            r.bg(t.surface).border(1.5, t.accent).shadow_md()
        })
        .when(!is_dragging, |r| {
            r.bg(if someone_dragging {
                t.muted.alpha(0.6)
            } else {
                t.muted
            })
        })
        .children(|ui| {
            // 左/上下内边距与至 Switch 前的间隙全部纳入 drag_resp，避免边缘与缝隙出现拖拽死区
            let ((grip_resp, badge_resp), drag_resp) = ui
                .row()
                .w_fill()
                .pl(10)
                .pr(8)
                .py(6)
                .gap(8)
                .items_center()
                .children_with_response(|ui| {
                    let grip_color = if is_dragging {
                        t.accent
                    } else {
                        t.muted_foreground
                    };
                    let grip_resp = render_grip_dots(ui, grip_color);
                    ui.text(format_args!("{}.", idx + 1))
                        .text_sm()
                        .muted()
                        .w(18);
                    ui.text(method.as_str()).text_sm().mono();
                    let badge_resp = ui.badge(method_badge(method, strings)).response();
                    ui.spacer();
                    (grip_resp, badge_resp)
                });

            if len > 1 {
                ui.grab(&drag_resp);
                ui.grab(&grip_resp);
                ui.grab(&badge_resp);
                if !someone_dragging && drag_resp.hovered() {
                    ui.set_cursor(CursorIcon::Grab);
                }
            }
            drag_rect = drag_resp.rect();
            drag_pressed = drag_resp.pressed();

            let mut enabled = true;
            let lock_last = is_default && len <= 1;
            if ui
                .switch(&mut enabled, "")
                .aria_label(method.as_str())
                .disabled(lock_last)
                .changed()
                && !enabled
            {
                action = Some(MethodAction::Disable(idx));
            }
        });

    ActiveRowResult {
        drag_rect,
        drag_pressed,
        action,
    }
}

fn render_inactive_method_row(
    ui: &mut Ui<'_>,
    method: DetectionSource,
    strings: &GuiStrings,
) -> Option<MethodAction> {
    let mut action = None;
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
                action = Some(MethodAction::Enable);
            }
        });

    action
}

fn render_grip_dots(ui: &mut Ui<'_>, color: Color) -> Response {
    ui.canvas(10, 14).paint(|p| {
        for &x in &[1.5, 6.0] {
            for &y in &[1.5, 6.0, 10.5] {
                p.rounded(Rect::new(x, y, 2.2, 2.2), 1.1, color);
            }
        }
    })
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
