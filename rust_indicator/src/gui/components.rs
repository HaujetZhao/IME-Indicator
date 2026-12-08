//! 设置窗口可复用 UI 组件

use cpui::{Button, CursorIcon, Element, IconName, Response, Ui};

use crate::config::{pattern_leaf, ProcessFilter};

use super::locale::GuiStrings;

/// 双栏进程过滤器的输入缓冲状态
#[derive(Default)]
pub struct FilterInputs {
    pub match_input: String,
    pub exclude_input: String,
}

/// 弹窗添加表单的静态描述
pub struct AddPopover<'a> {
    pub key: &'a str,
    pub width: f32,
    pub placeholder: &'a str,
}

/// 规范化规则或进程名输入：去空白/引号、完整路径收成文件名、转小写；空串返回 `None`
pub fn normalize_rule(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if s.is_empty() {
        return None;
    }
    let leaf = pattern_leaf(s)
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    (!leaf.is_empty()).then(|| leaf.to_lowercase())
}

/// 悬停时切换为手型指针（`cpui::Button` 默认不改光标）
pub fn pointer_on_hover(ui: &mut Ui<'_>, resp: &Response) {
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
}

/// 放置按钮并在悬停时显示手型指针，返回本帧是否被点击
pub fn clickable_button<'a>(
    ui: &mut Ui<'a>,
    build: impl for<'u> FnOnce(&'u mut Ui<'a>) -> Element<'u, 'a, Button>,
) -> bool {
    let resp = build(ui).response();
    pointer_on_hover(ui, &resp);
    resp.clicked()
}

/// 统一的 `×` 移除图标按钮；禁用态仅作占位对齐（cpui 禁用时 `hovered`/`clicked` 恒为 `false`）
pub fn remove_button(ui: &mut Ui<'_>, strings: &GuiStrings, enabled: bool) -> bool {
    clickable_button(ui, |ui| {
        ui.button(strings.action_remove)
            .icon(IconName::Close)
            .ghost()
            .small()
            .icon_only()
            .tooltip(strings.action_remove)
            .disabled(!enabled)
    })
}

/// 「输入框 + `+` 按钮」添加条的结果
pub enum AddBar {
    /// 输入合法，提交出的条目（输入已被清空）
    Added(String),
    /// 输入为空且 `+` 处于按住态时每帧返回：由调用方赋予替代含义（如启动拖动拾取），须可重入
    EmptyPressed,
}

/// 紧凑单行「输入框 + `+` 按钮」添加条；非空且不合法时红框提示，提交成功返回规范化条目并清空输入。
/// 输入为空时 `+` 用于拖动拾取，tooltip 显示 `pick_hint`
pub fn render_add_bar(
    ui: &mut Ui<'_>,
    input: &mut String,
    placeholder: &str,
    strings: &GuiStrings,
    validate: impl Fn(&str) -> Option<String>,
    pick_hint: &str,
) -> Option<AddBar> {
    let mut outcome = None;
    ui.row().w_fill().gap(6).items_center().children(|ui| {
        let candidate = validate(input);
        let picking = input.trim().is_empty();
        let invalid = !picking && candidate.is_none();
        let submitted = render_validated_input(ui, input, placeholder, false, invalid);
        let resp = ui
            .button(strings.action_add)
            .icon(IconName::Plus)
            .outline()
            .small()
            .icon_only()
            .tooltip(if picking { pick_hint } else { strings.action_add })
            .disabled(!picking && candidate.is_none())
            .response();
        pointer_on_hover(ui, &resp);
        if picking {
            if resp.pressed() {
                outcome = Some(AddBar::EmptyPressed);
            }
        } else if (submitted || resp.clicked())
            && let Some(item) = candidate
        {
            input.clear();
            outcome = Some(AddBar::Added(item));
        }
    });
    outcome
}

/// 带触发 `+` 按钮的弹出式添加框；非空且不合法时红框提示，提交成功自动关闭弹窗并清空输入
pub fn render_add_popover<T>(
    ui: &mut Ui<'_>,
    spec: AddPopover<'_>,
    strings: &GuiStrings,
    parse: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let add_btn = ui
        .button(strings.action_add)
        .icon(IconName::Plus)
        .outline()
        .small()
        .icon_only()
        .tooltip(strings.action_add)
        .response();
    pointer_on_hover(ui, &add_btn);

    ui.popover(&add_btn)
        .w(spec.width)
        .children(|ui| {
            let mut input = ui.local(spec.key, String::new);
            let parsed = parse(&input);
            let invalid = !input.trim().is_empty() && parsed.is_none();
            let submitted =
                render_validated_input(ui, &mut input, spec.placeholder, true, invalid);
            let clicked = clickable_button(ui, |ui| {
                ui.button(strings.action_add)
                    .primary()
                    .small()
                    .w_fill()
                    .disabled(parsed.is_none())
            });

            let accepted = if submitted || clicked {
                parsed.inspect(|_| {
                    input.clear();
                    ui.close_popover();
                })
            } else {
                None
            };
            ui.local_mut(spec.key, String::new, |slot| *slot = input);
            accepted
        })
        .flatten()
}

fn render_validated_input(
    ui: &mut Ui<'_>,
    input: &mut String,
    placeholder: &str,
    autofocus: bool,
    invalid: bool,
) -> bool {
    let t = ui.theme();
    ui.row()
        .w_fill()
        .rounded(t.radius)
        .when(invalid, |r| r.border(1, t.danger).ring(2, t.danger.alpha(0.25)))
        .children(|ui| {
            ui.text_input(input)
                .when(!autofocus, |i| i.small())
                .when(autofocus, |i| i.autofocus())
                .placeholder(placeholder)
                .w_fill()
                .submitted()
        })
}

/// 双栏规则编辑器的栏目
#[derive(Clone, Copy)]
pub enum FilterColumn {
    Match,
    Exclude,
}

/// 双栏规则编辑器本帧的事件
#[derive(Default)]
pub struct FilterEdit {
    pub changed: bool,
    /// 空输入下按了 `+` 的栏（发起拖动拾取）
    pub pick: Option<FilterColumn>,
}

/// 可复用的双栏 `ProcessFilter` 规则编辑器（左栏匹配、右栏排除）
pub fn render_process_filter(
    ui: &mut Ui<'_>,
    filter: &mut ProcessFilter,
    inputs: &mut FilterInputs,
    strings: &GuiStrings,
) -> FilterEdit {
    let mut edit = FilterEdit::default();
    ui.row().w_fill().gap(12).items_stretch().children(|ui| {
        let columns = [
            (
                strings.filter_match,
                &mut filter.r#match,
                &mut inputs.match_input,
                FilterColumn::Match,
            ),
            (
                strings.filter_exclude,
                &mut filter.exclude,
                &mut inputs.exclude_input,
                FilterColumn::Exclude,
            ),
        ];
        for (title, list, input, column) in columns {
            let column_edit = render_rule_column(ui, title, list, input, strings);
            edit.changed |= column_edit.changed;
            if column_edit.empty_pressed {
                edit.pick = Some(column);
            }
        }
    });
    edit
}

struct ColumnEdit {
    changed: bool,
    empty_pressed: bool,
}

fn render_rule_column(
    ui: &mut Ui<'_>,
    title: &str,
    list: &mut Vec<String>,
    input: &mut String,
    strings: &GuiStrings,
) -> ColumnEdit {
    let mut edit = ColumnEdit {
        changed: false,
        empty_pressed: false,
    };
    let t = ui.theme();

    ui.column()
        .w_fill()
        .gap(8)
        .p(12)
        .bg(t.muted)
        .rounded(t.radius)
        .children(|ui| {
            ui.text(title).text_sm().font_medium();

            if list.is_empty() {
                ui.row().w_fill().min_h(28).center().children(|ui| {
                    ui.text("—").text_sm().muted();
                });
            } else {
                let mut remove_idx = None;
                ui.flow().w_fill().gap(6).children(|ui| {
                    for (idx, rule) in list.iter().enumerate() {
                        ui.key(rule.as_str(), |ui| {
                            ui.row()
                                .pl(10)
                                .pr(4)
                                .py(2)
                                .gap(4)
                                .bg(t.background)
                                .border(1, t.border)
                                .rounded(9999)
                                .items_center()
                                .children(|ui| {
                                    ui.text(rule).text_sm();
                                    if remove_button(ui, strings, true) {
                                        remove_idx = Some(idx);
                                    }
                                });
                        });
                    }
                });
                if let Some(idx) = remove_idx {
                    list.remove(idx);
                    edit.changed = true;
                }
            }

            ui.spacer();

            let added = render_add_bar(
                ui,
                input,
                strings.rule_placeholder,
                strings,
                |raw| normalize_rule(raw).filter(|r| !list.contains(r)),
                strings.picker_hint,
            );
            match added {
                Some(AddBar::Added(rule)) => {
                    list.push(rule);
                    edit.changed = true;
                }
                Some(AddBar::EmptyPressed) => edit.empty_pressed = true,
                None => {}
            }
        });

    edit
}

#[cfg(test)]
mod tests {
    use super::normalize_rule;

    #[test]
    fn test_normalize_rule() {
        assert_eq!(normalize_rule("  Code.EXE "), Some("code.exe".to_string()));
        assert_eq!(normalize_rule("*.exe"), Some("*.exe".to_string()));
        assert_eq!(normalize_rule("   \t\n "), None);
        assert_eq!(normalize_rule(""), None);
        assert_eq!(
            normalize_rule(r"D:\Program Files\WezTerm\wezterm-gui.exe"),
            Some("wezterm-gui.exe".to_string())
        );
        assert_eq!(
            normalize_rule(r#""C:/Apps/zed.exe""#),
            Some("zed.exe".to_string())
        );
    }
}
