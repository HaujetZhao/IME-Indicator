//! 设置窗口可复用 UI 组件

use cpui::{IconName, Ui};

use crate::config::ProcessFilter;

use super::locale::GuiStrings;

/// 双栏进程过滤器的输入缓冲状态
#[derive(Default)]
pub struct FilterInputs {
    pub match_input: String,
    pub exclude_input: String,
}

/// 规范化规则或进程名输入：去除首尾空白并转小写，空串返回 `None`
pub fn normalize_rule(raw: &str) -> Option<String> {
    let s = raw.trim().to_lowercase();
    (!s.is_empty()).then_some(s)
}

/// 紧凑单行「输入框 + `+` 按钮」添加条；回车或点击按钮通过校验时返回规范化后的条目并清空输入
pub fn render_add_bar(
    ui: &mut Ui<'_>,
    input: &mut String,
    placeholder: &str,
    strings: &GuiStrings,
    validate: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut added = None;
    ui.row().w_fill().gap(6).items_center().children(|ui| {
        let submitted = ui
            .text_input(input)
            .small()
            .placeholder(placeholder)
            .w_fill()
            .submitted();
        let candidate = validate(input);
        let clicked = ui
            .button(strings.action_add)
            .icon(IconName::Plus)
            .outline()
            .small()
            .icon_only()
            .tooltip(strings.action_add)
            .disabled(candidate.is_none())
            .clicked();
        if (submitted || clicked)
            && let Some(item) = candidate
        {
            input.clear();
            added = Some(item);
        }
    });
    added
}

/// 可复用的双栏 `ProcessFilter` 规则编辑器（左栏匹配、右栏排除）
pub fn render_process_filter(
    ui: &mut Ui<'_>,
    filter: &mut ProcessFilter,
    inputs: &mut FilterInputs,
    strings: &GuiStrings,
) -> bool {
    let mut changed = false;
    ui.row().w_fill().gap(12).items_stretch().children(|ui| {
        changed |= render_rule_column(
            ui,
            strings.filter_match,
            &mut filter.r#match,
            &mut inputs.match_input,
            strings,
        );
        changed |= render_rule_column(
            ui,
            strings.filter_exclude,
            &mut filter.exclude,
            &mut inputs.exclude_input,
            strings,
        );
    });
    changed
}

fn render_rule_column(
    ui: &mut Ui<'_>,
    title: &str,
    list: &mut Vec<String>,
    input: &mut String,
    strings: &GuiStrings,
) -> bool {
    let mut changed = false;
    let t = ui.theme();

    ui.column()
        .w_fill()
        .gap(8)
        .p(12)
        .bg(t.muted)
        .rounded(t.radius)
        .children(|ui| {
            ui.text(title).text_sm().font_medium();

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
                                if ui
                                    .button(strings.action_remove)
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(strings.action_remove)
                                    .clicked()
                                {
                                    remove_idx = Some(idx);
                                }
                            });
                    });
                }
            });
            if let Some(idx) = remove_idx {
                list.remove(idx);
                changed = true;
            }

            ui.spacer();

            if let Some(rule) =
                render_add_bar(ui, input, strings.rule_placeholder, strings, |raw| {
                    normalize_rule(raw).filter(|r| !list.contains(r))
                })
            {
                list.push(rule);
                changed = true;
            }
        });

    changed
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
    }
}
