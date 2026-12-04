//! 「指示器」设置页：双路交互舞台、文本光标/鼠标指针参数卡、触发光标与状态颜色卡

use std::collections::HashMap;

use cpui::{IconName, Ui};

use crate::config::Config;

use super::super::locale::{preset_lang_name, GuiStrings};
use super::super::preview_stage::{self, collect_lang_keys, CORE_LANGS};
use super::super::theme::{argb_to_cpui, cpui_to_argb};
use super::PageChange;

const SIZE_SLIDER_RANGE: std::ops::RangeInclusive<f32> = 1.0..=48.0;
const SIZE_INPUT_RANGE: std::ops::RangeInclusive<f32> = 1.0..=512.0;
const OFFSET_SLIDER_RANGE: std::ops::RangeInclusive<f32> = -100.0..=100.0;
const OFFSET_INPUT_RANGE: std::ops::RangeInclusive<f32> = -4096.0..=4096.0;
const DEFAULT_CUSTOM_COLOR: u32 = 0xDD8B_5CF6;

const PRESET_CURSORS: &[(u32, fn(&GuiStrings) -> &'static str)] = &[
    (32513, |s| s.cursor_ibeam),
    (32512, |s| s.cursor_arrow),
    (32649, |s| s.cursor_hand),
    (32515, |s| s.cursor_cross),
];

struct IndicatorMetrics<'a> {
    title: &'a str,
    enable: &'a mut bool,
    size: &'a mut f32,
    offset_x: &'a mut f32,
    offset_y: &'a mut f32,
}

/// 渲染「指示器」页面
pub fn render(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    color_cache: &mut HashMap<String, u32>,
    preview_lang: &mut String,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    let drag = preview_stage::render(ui, draft, color_cache, preview_lang, strings);
    if drag.caret || drag.mouse {
        change.continuous = true;
    }

    // 中部并排双卡：文本光标与鼠标指针
    ui.row().w_fill().gap(12).items_stretch().children(|ui| {
        ui.card().w_fill().children(|ui| {
            let metrics = IndicatorMetrics {
                title: strings.card_caret,
                enable: &mut draft.caret.enable,
                size: &mut draft.caret.size,
                offset_x: &mut draft.caret.offset_x,
                offset_y: &mut draft.caret.offset_y,
            };
            change.merge(render_indicator_metrics(ui, metrics, strings));
        });

        ui.card().w_fill().children(|ui| {
            let metrics = IndicatorMetrics {
                title: strings.card_mouse,
                enable: &mut draft.mouse.enable,
                size: &mut draft.mouse.size,
                offset_x: &mut draft.mouse.offset_x,
                offset_y: &mut draft.mouse.offset_y,
            };
            change.merge(render_indicator_metrics(ui, metrics, strings));
            ui.separator();
            if render_target_cursors(ui, &mut draft.mouse.target_cursors, draft.mouse.enable, strings) {
                change.discrete = true;
            }
        });
    });

    // 底部状态颜色卡片
    change.merge(render_colors_card(ui, draft, color_cache, preview_lang, strings));
    change
}

/// 共用参数区块：头部启用开关 + 大小 / X / Y 三行 Slider 与 NumberInput
fn render_indicator_metrics(
    ui: &mut Ui<'_>,
    metrics: IndicatorMetrics<'_>,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.row().w_fill().children(|ui| {
        ui.heading(metrics.title);
        ui.spacer();
        if ui.switch(metrics.enable, "").aria_label(metrics.title).changed() {
            change.discrete = true;
        }
    });

    ui.column()
        .w_fill()
        .gap(8)
        .disabled(!*metrics.enable)
        .children(|ui| {
            if render_metric_row(
                ui,
                strings.field_size,
                metrics.size,
                SIZE_SLIDER_RANGE,
                SIZE_INPUT_RANGE,
            ) {
                change.continuous = true;
            }
            if render_metric_row(
                ui,
                strings.field_offset_x,
                metrics.offset_x,
                OFFSET_SLIDER_RANGE,
                OFFSET_INPUT_RANGE,
            ) {
                change.continuous = true;
            }
            if render_metric_row(
                ui,
                strings.field_offset_y,
                metrics.offset_y,
                OFFSET_SLIDER_RANGE,
                OFFSET_INPUT_RANGE,
            ) {
                change.continuous = true;
            }
        });

    change
}

fn render_metric_row(
    ui: &mut Ui<'_>,
    label: &str,
    value: &mut f32,
    slider_range: std::ops::RangeInclusive<f32>,
    input_range: std::ops::RangeInclusive<f32>,
) -> bool {
    ui.row().w_fill().gap(8).children(|ui| {
        ui.text(label).text_sm().muted().w(56);
        let slider_changed = ui.slider(value, slider_range).w_fill().changed();
        let input_changed = ui.number_input(value, input_range).small().w(44).changed();
        slider_changed || input_changed
    })
}

fn render_target_cursors(
    ui: &mut Ui<'_>,
    target_cursors: &mut Vec<u32>,
    mouse_enabled: bool,
    strings: &GuiStrings,
) -> bool {
    let mut changed = false;

    ui.column().w_fill().gap(6).disabled(!mouse_enabled).children(|ui| {
        ui.text(strings.field_target_cursors).text_sm().muted();
        ui.flow().w_fill().gap(6).children(|ui| {
            for &(id, name_fn) in PRESET_CURSORS {
                let active = target_cursors.contains(&id);
                let btn = if active {
                    ui.button(name_fn(strings)).primary().small()
                } else {
                    ui.button(name_fn(strings)).outline().small()
                };
                if btn.tooltip(id).clicked() {
                    if active {
                        target_cursors.retain(|&c| c != id);
                    } else {
                        target_cursors.push(id);
                    }
                    changed = true;
                }
            }

            let custom_ids: Vec<u32> = target_cursors
                .iter()
                .copied()
                .filter(|id| !PRESET_CURSORS.iter().any(|&(p, _)| p == *id))
                .collect();
            for id in custom_ids {
                ui.key(id, |ui| {
                    if ui
                        .button(format_args!("{id} ×"))
                        .primary()
                        .small()
                        .tooltip(strings.action_remove)
                        .clicked()
                    {
                        target_cursors.retain(|&c| c != id);
                        changed = true;
                    }
                });
            }

            if let Some(id) = render_add_popover(
                ui,
                "add_cursor_input",
                180.0,
                strings.action_add,
                strings.add_cursor_placeholder,
                |raw| {
                    raw.trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|id| (1..=0xFFFF).contains(id) && !target_cursors.contains(id))
                },
            ) {
                target_cursors.push(id);
                changed = true;
            }
        });
    });

    changed
}

fn render_colors_card(
    ui: &mut Ui<'_>,
    draft: &mut Config,
    color_cache: &mut HashMap<String, u32>,
    preview_lang: &mut String,
    strings: &GuiStrings,
) -> PageChange {
    let mut change = PageChange::default();

    ui.card().children(|ui| {
        ui.row().w_fill().children(|ui| {
            ui.heading(strings.card_colors);
            ui.spacer();

            if let Some(code) = render_add_popover(
                ui,
                "add_lang_input",
                196.0,
                strings.action_add,
                strings.add_lang_placeholder,
                |raw| normalize_custom_lang(raw, &draft.colors, color_cache),
            ) {
                draft.colors.insert(code.clone(), DEFAULT_CUSTOM_COLOR);
                *preview_lang = code;
                change.discrete = true;
            }
        });

        let keys = collect_lang_keys(&draft.colors, color_cache);
        ui.flow().w_fill().gap(8).children(|ui| {
            for code in keys {
                ui.key(code.as_str(), |ui| {
                    let is_core = CORE_LANGS.contains(&code.as_str());
                    let mut enabled = draft.colors.contains_key(code.as_str());

                    ui.row()
                        .px(10)
                        .py(6)
                        .gap(8)
                        .bg_muted()
                        .rounded_md()
                        .items_center()
                        .children(|ui| {
                            if ui.switch(&mut enabled, "").aria_label(&code).changed() {
                                if enabled {
                                    let restored = color_cache
                                        .remove(code.as_str())
                                        .unwrap_or_else(|| default_color_for(&code));
                                    draft.colors.insert(code.clone(), restored);
                                    *preview_lang = code.clone();
                                } else if let Some(prev) = draft.colors.remove(code.as_str()) {
                                    color_cache.insert(code.clone(), prev);
                                }
                                change.discrete = true;
                            }

                            {
                                let label = ui.text(&code).font_medium().w(38);
                                if let Some(name) = preset_lang_name(strings, &code) {
                                    label.tooltip(name);
                                }
                            }

                            let raw = draft
                                .colors
                                .get(code.as_str())
                                .or_else(|| color_cache.get(code.as_str()))
                                .copied()
                                .unwrap_or(DEFAULT_CUSTOM_COLOR);
                            let mut color = argb_to_cpui(raw);
                            if ui.color_picker(&mut color).alpha().disabled(!enabled).changed()
                                && enabled
                            {
                                // 保持 alpha >= 1，避免拖到 0 被 TOML 解析器视为未配置而丢弃
                                let argb = cpui_to_argb(color);
                                let clamped = (argb & 0x00FF_FFFF) | ((argb >> 24).max(1) << 24);
                                draft.colors.insert(code.clone(), clamped);
                                *preview_lang = code.clone();
                                change.continuous = true;
                            }

                            if !is_core
                                && ui
                                    .button(strings.action_remove)
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(strings.action_remove)
                                    .clicked()
                            {
                                draft.colors.remove(code.as_str());
                                color_cache.remove(code.as_str());
                                if *preview_lang == code {
                                    *preview_lang = "zh".to_string();
                                }
                                change.discrete = true;
                            }
                        });
                });
            }
        });
    });

    change
}

fn normalize_custom_lang(
    raw: &str,
    colors: &HashMap<String, u32>,
    color_cache: &HashMap<String, u32>,
) -> Option<String> {
    let code = raw.trim().to_ascii_lowercase();
    let valid = (2..=8).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase());
    let dup = CORE_LANGS.contains(&code.as_str())
        || colors.contains_key(&code)
        || color_cache.contains_key(&code);
    (valid && !dup).then_some(code)
}

fn render_add_popover<T>(
    ui: &mut Ui<'_>,
    local_key: &str,
    width: f32,
    add_label: &str,
    placeholder: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let add_btn = ui
        .button(add_label)
        .icon(IconName::Plus)
        .outline()
        .small()
        .icon_only()
        .tooltip(add_label)
        .response();
    ui.popover(&add_btn)
        .w(width)
        .children(|ui| {
            let mut input = ui.local(local_key, String::new);
            let submitted = ui
                .text_input(&mut input)
                .placeholder(placeholder)
                .autofocus()
                .w_fill()
                .submitted();
            let parsed = parse(&input);
            let clicked = ui
                .button(add_label)
                .primary()
                .small()
                .w_fill()
                .disabled(parsed.is_none())
                .clicked();

            let accepted = if submitted || clicked {
                parsed.inspect(|_| {
                    input.clear();
                    ui.close_popover();
                })
            } else {
                None
            };
            ui.local_mut(local_key, String::new, |slot| *slot = input);
            accepted
        })
        .flatten()
}

fn default_color_for(code: &str) -> u32 {
    Config::default()
        .colors
        .get(code)
        .copied()
        .unwrap_or(DEFAULT_CUSTOM_COLOR)
}
