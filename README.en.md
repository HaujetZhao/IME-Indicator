# IME Indicator

[简体中文](./README.md) | English | [日本語](./README.ja.md) | [한국어](./README.ko.md)

A lightweight, real-time Windows input method and Caps Lock indicator. It displays a small colored dot next to your text caret and mouse pointer to indicate the current input language (English, Chinese, Japanese, Korean, or any system language) and Caps Lock state—minimalist, unobtrusive, and effective.

![GUI settings window](./assets/GUI.png)

![demo](./assets/demo.gif)

## Features

- **Multi-language & Caps Lock Indicator**: Customize indicator colors per language using ISO 639-1 codes (`en`, `zh`, `ja`, `ko`, `fr`, `de`, etc.), plus a high-priority `caps` color that overrides language colors when Caps Lock is active. Unconfigured or `"off"` states are hidden automatically.
- **Caret Following**: Displays a colored dot near the text caret across Notepad, VS Code, Chrome, Windows Terminal, Zed, WeChat, and more.
- **Mouse Following**: Shows the indicator beside the mouse cursor for target cursor shapes (such as I-Beam) and custom app cursors.
- **Auto Switch**: Automatically switches to your native IME language (zh/ja/ko, or `"en"` if configured) when entering an input field, and switches back to English when leaving—ideal for shortcut-heavy apps like Photoshop or After Effects. Configure wildcard `match` and `exclude` rules per executable.
- **Graphical Settings**: Open from the tray menu to preview and tune the indicator in real time. Drag the crosshair onto a window to pick its program name; changes apply immediately.
- **Config File**: `config.toml` is still directly editable, with automatic completion of missing keys and fallback for invalid values.

## Project Structure

This repository contains two implementations:

- **[rust_indicator/](./rust_indicator/) (Recommended)**:
  - Built with Rust + Win32 API, with the UI powered by [cpui](https://github.com/DEEIX-AI/cpui).
  - **Single-file executable**: Compiles to a standalone `.exe` with an embedded icon and no runtime dependencies.
  - **System tray & graphical settings**: Runs quietly in the background; the settings window opens on demand.

- **[python_indicator/](./python_indicator/) (Reference)**:
  - Original Python + ctypes prototype.
  - Useful as a reference for Win32 API calls.
  - Requires a Python environment.

## Quick Start

Download the pre-built [IME-Indicator.exe](https://github.com/HaujetZhao/IME-Indicator/releases/latest/download/IME-Indicator.exe) from the Releases page and run it directly.

## Build from Source (Rust)

1. Install [Rust](https://www.rust-lang.org/).
2. Enter the `rust_indicator` directory.
3. Run in debug mode: `cargo run`.
4. Build release binary: `cargo build --release`.

---
Authors: Antigravity & Haujet  
GitHub: [https://github.com/HaujetZhao/IME-Indicator](https://github.com/HaujetZhao/IME-Indicator)  
License: [MIT License](./LICENSE)
