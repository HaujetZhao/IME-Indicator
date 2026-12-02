# IME インジケーター (IME Indicator)

[简体中文](./README.md) | [English](./README.en.md) | 日本語 | [한국어](./README.ko.md)

Windows 向けの軽量な入力言語・CapsLock 状態リアルタイム表示ツールです。テキストキャレットとマウスカーソルのそばに小さなカラー点を表示し、現在の入力言語（日本語・英語・中国語・韓国語など任意のシステム言語）や CapsLock 状態をシンプルかつ邪魔にならずに知らせます。

![demo](./assets/demo.png)

![demo](./assets/demo.gif)

## 主な機能

- **多言語・CapsLock インジケーター**：ISO 639-1 言語コード（`ja`/`en`/`zh`/`ko`/`fr`/`de` など）ごとに色をカスタマイズ可能。`caps` を設定すると CapsLock オン時に言語色より優先して表示されます。未設定または `"off"` の状態は自動的に非表示になります。
- **キャレット追従**：メモ帳、VS Code、Chrome、Windows Terminal、Zed、WeChat などの入力位置にカラー点を追従表示します。
- **マウス追従**：I-Beam などの対象カーソル形状や独自カーソル上でマウス横にインジケーターを表示します。
- **自動切替**：入力欄に入ると IME のネイティブ言語（日/中/韓、設定で `"en"` も可）に自動切替し、離れると英語に戻します。Photoshop や After Effects のようなショートカット多用アプリに便利です。exe 名ごとのワイルドカード `match` / `exclude` に対応。
- **トレイメニュー＆多言語 UI**：自動切替、スタートアップ登録、設定編集、再起動をトレイから操作可能。トレイメニュー・ダイアログ・初期設定テンプレートは日本語・英語・中国語・韓国語に対応（システム言語の自動判定または `[tray] language` で指定）。
- **簡単設定**：`config.toml` で設定でき、不足キーの自動補完や不正値の自動リセットにも対応しています。

## プロジェクト構成

リポジトリには 2 つの実装が含まれています：

- **[rust_indicator/](./rust_indicator/)（推奨）**：
  - Rust + Win32 API 製。
  - **単一実行ファイル**：アイコン内蔵のスタンドアロン `.exe`（約 300KB）にコンパイルされます。
  - **システムトレイ**：常駐動作と右クリックメニューに対応。

- **[python_indicator/](./python_indicator/)（参考）**：
  - 初期の Python + ctypes 実装。
  - Win32 API 呼び出しの学習参考用です。
  - 実行には Python 環境が必要です。

## すぐ使う

Releases ページからビルド済みの [IME-Indicator.exe](https://github.com/HaujetZhao/IME-Indicator/releases/latest/download/IME-Indicator.exe) をダウンロードし、そのまま実行してください。

## ソースからビルド (Rust 版)

1. [Rust](https://www.rust-lang.org/) をインストールします。
2. `rust_indicator` ディレクトリへ移動します。
3. デバッグ実行：`cargo run`
4. リリースビルド：`cargo build --release`

---
作成者: Antigravity & Haujet  
GitHub: [https://github.com/HaujetZhao/IME-Indicator](https://github.com/HaujetZhao/IME-Indicator)  
ライセンス: [MIT License](./LICENSE)
