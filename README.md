# 输入指示器 (IME Indicator)

简体中文 | [English](./README.en.md) | [日本語](./README.ja.md) | [한국어](./README.ko.md)

一个轻量级的 Windows 输入法与大小写状态实时提示工具。在光标和鼠标旁用彩色小点指示当前输入语言（中、英、日、韩及任意系统语言）与 CapsLock 状态，极尽简洁克制但有效。


![GUI 设置界面](./assets/GUI.png)

![demo](./assets/demo.gif)



## 核心特性

- **多语言与大写锁定指示**：按语言（ISO 639-1 语言码，如 `zh`/`en`/`ja`/`ko`/`fr`/`de` 等）自定义指示颜色；支持 `caps` 高优警示色，开启 CapsLock 时优先覆盖语言颜色。未配置或设为 `"off"` 的状态自动隐藏。
- **光标跟随**：在文本光标下方显示彩色指示球（支持记事本、VS Code、Chrome、Windows Terminal、Zed、微信等主流软件）。
- **鼠标跟随**：在鼠标指针旁显示指示球，支持特定形状（如 I-Beam）与程序自绘光标。
- **自动切换**：进入输入框时自动切为输入法原生语言（中/日/韩，或配置为切英文），离开输入框时自动切为英文，便于操作 PS/AE 等快捷键。可按程序名配置匹配与排除规则。
- **图形设置界面**：托盘菜单打开，实时预览并调整指示球，拖动靶心可拾取程序名，改动即时生效。
- **配置文件**：也可直接编辑 `config.toml`，缺项自动补全，无效值回退默认。

## 项目结构

本仓库包含两个版本的实现：

- **[rust_indicator/](./rust_indicator/) (推荐)**: 
  - 使用 Rust + Win32 API 开发，界面基于 [cpui](https://github.com/DEEIX-AI/cpui)。
  - **单文件运行**：编译后为单个独立 `.exe` 文件，内嵌图标，无需运行时。
  - **系统托盘与图形设置界面**：后台常驻，设置窗口按需打开。

- **[python_indicator/](./python_indicator/) (参考)**: 
  - 原始的 Python + ctypes 实现。
  - 适合作为学习 Win32 API 调用的参考。
  - 需要 Python 环境运行。


## 直接运行

到 releases 界面下载 [已编译好的 exe](https://github.com/HaujetZhao/IME-Indicator/releases/latest/download/IME-Indicator.exe) 文件，双击运行即可。

## 自行编译 (Rust 版)

1. 安装 [Rust](https://www.rust-lang.org/)。
2. 进入 `rust_indicator` 目录。
3. 运行调试：`cargo run`。
4. 编译发布版：`cargo build --release`。

---
作者：Antigravity & Haujet  
GitHub: [https://github.com/HaujetZhao/IME-Indicator](https://github.com/HaujetZhao/IME-Indicator)  
许可证：[MIT License](./LICENSE)

