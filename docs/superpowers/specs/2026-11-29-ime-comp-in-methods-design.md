# ime_comp 纳入 methods 可调序设计（2026-11-29）

## 背景与目标

注入通道（ime_comp）原为硬编码的「第五路兜底」：四路全败且前台命中 `[ime_comp] match` 才注入，优先级不可调。目标：把它变成 methods 管线的正式成员，与其它四路语义一致，可删减、可调序。

## 设计决策

1. **一员化，无特殊分支**：`ime_comp` 进 `[caret] methods` 列表，按序尝试；不列入 = 不启用（用户确认，符合「不留向后兼容」）。默认序 `["gui_info", "msaa_caret", "uia_selection", "ime_comp", "uia_empty_edit"]`——排在 uia_empty_edit 之前（用户指定），默认行为与原兜底语义等价（Zed 类前四路之外无路能中）。
2. **两层门控独立**：`methods` 顺序管「第几个试」，`[ime_comp] match/exclude` 名单管「允许往哪些进程注入」（安全边界）。名单不命中只跳过本路返回 None，不影响其余路——就算用户把 ime_comp 排到第一位，也不会见窗就注。
3. **不动注入决策逻辑**：`ime_comp::comp_pos` 内名单门控、注入失败 60s 重试缓存、pid 验活全部原样；GuiInfo 位置保持仍在 methods 全败后触发。

## 改动面

- `config.rs`：默认 methods 加 `ime_comp`（第四位）、模板与 `[ime_comp]` 注释同步、测试断言默认序。
- `caret_detector.rs`：`from_name` 增加 `ime_comp`；detect 循环 ImeComp 分支改为真调 `get_pos_via_ime_comp`；删除循环后的硬编码兜底块。
- `AGENTS.md`：检测管线章节由「四路/第五路」改为五路成员描述。

## 语义变化（无兼容层）

用户自定义 methods 不含 `ime_comp` → 注入通道彻底不启用（原行为是始终兜底）。默认模板含它，默认行为不变。

## 验收

- `cargo test`（模板含 ime_comp 且在 uia_empty_edit 前 + 合并逻辑）已过，`cargo check` 已过。
- UI/动态体验由用户验收：Zed 里光标球位置与原来一致；在 methods 中删掉 ime_comp 后 Zed 不再显示光标球（注入不发生）。
