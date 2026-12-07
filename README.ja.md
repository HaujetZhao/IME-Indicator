# IME インジケーター (IME Indicator)

[简体中文](./README.md) | [English](./README.en.md) | 日本語 | [한국어](./README.ko.md)

Windows 向けの軽量な入力言語・CapsLock 状態リアルタイム表示ツールです。テキストキャレットとマウスカーソルのそばに小さなカラー点を表示し、現在の入力言語（日本語・英語・中国語・韓国語など任意のシステム言語）や CapsLock 状態をシンプルかつ邪魔にならずに知らせます。

![GUI 設定画面](./assets/GUI.png)

![demo](./assets/demo.gif)

## 主な機能

- **多言語・CapsLock インジケーター**：ISO 639-1 言語コード（`ja`/`en`/`zh`/`ko`/`fr`/`de` など）ごとに色をカスタマイズ可能。`caps` を設定すると CapsLock オン時に言語色より優先して表示されます。未設定または `"off"` の状態は自動的に非表示になります。
- **キャレット追従**：メモ帳、VS Code、Chrome、Windows Terminal、Zed、WeChat などの入力位置にカラー点を追従表示します。
- **マウス追従**：I-Beam などの対象カーソル形状や独自カーソル上でマウス横にインジケーターを表示します。
- **自動切替**：入力欄に入ると IME のネイティブ言語（日/中/韓、設定で `"en"` も可）に自動切替し、離れると英語に戻します。Photoshop や After Effects のようなショートカット多用アプリに便利です。exe 名ごとのワイルドカード `match` / `exclude` ルールを設定できます。
- **グラフィカル設定画面**：トレイメニューから開き、インジケーターをリアルタイムにプレビュー・調整できます。照準をウィンドウへドラッグするとプログラム名を取得でき、変更は即時反映されます。
- **設定ファイル**：`config.toml` を直接編集することもでき、不足キーの自動補完や不正値のフォールバックに対応しています。

## プロジェクト構成

リポジトリには 2 つの実装が含まれています：

- **[rust_indicator/](./rust_indicator/)（推奨）**：
  - Rust + Win32 API 製。UI は [cpui](https://github.com/DEEIX-AI/cpui) を使用。
  - **単一実行ファイル**：アイコン内蔵のスタンドアロン `.exe` にコンパイルされ、ランタイム不要。
  - **システムトレイ＆グラフィカル設定**：バックグラウンドで常駐し、必要時に設定ウィンドウを開きます。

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
