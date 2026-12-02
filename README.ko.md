# IME 표시기 (IME Indicator)

[简体中文](./README.md) | [English](./README.en.md) | [日本語](./README.ja.md) | 한국어

가벼운 Windows 입력 언어 및 Caps Lock 상태 실시간 표시 도구입니다. 텍스트 캐럿과 마우스 포인터 옆에 작은 색상 점을 표시해 현재 입력 언어(한국어, 영어, 중국어, 일본어 및 모든 시스템 언어)와 Caps Lock 상태를 깔끔하고 방해 없이 알려줍니다.

![demo](./assets/demo.png)

![demo](./assets/demo.gif)

## 주요 기능

- **다국어 및 Caps Lock 표시**：ISO 639-1 언어 코드(`ko`/`en`/`zh`/`ja`/`fr`/`de` 등)별로 색상을 지정할 수 있으며, `caps` 색상은 Caps Lock 활성화 시 언어 색상을 덮어씁니다. 미설정 또는 `"off"` 상태는 자동으로 숨겨집니다.
- **캐럿 추적**：메모장, VS Code, Chrome, Windows Terminal, Zed, WeChat 등 다양한 앱의 입력 커서 위치에 색상 점을 표시합니다.
- **마우스 추적**：I-Beam 등 지정된 커서 모양이나 앱 자체 커서 위에서 마우스 옆에 표시기를 띄웁니다.
- **자동 전환**：입력창에 들어가면 기본 입력 언어(한/중/일, 또는 설정에 따라 `"en"`)로 자동 전환하고, 벗어나면 영어로 전환해 Photoshop·After Effects 같은 단축키 중심 작업이 편해집니다. 실행 파일명 와일드카드 `match` / `exclude` 규칙을 지원합니다.
- **트레이 메뉴 및 다국어 UI**：자동 전환, 시작 프로그램 등록, 설정 편집, 다시 시작을 트레이에서 바로 조작할 수 있습니다. 트레이 메뉴·안내 창·기본 설정 템플릿은 한국어·영어·중국어·일본어를 지원합니다(시스템 UI 언어 자동 감지 또는 `[tray] language`로 지정).
- **간편한 설정**：`config.toml`로 손쉽게 설정하며 누락된 항목 자동 보완과 잘못된 값 기본값 복원을 지원합니다.

## 프로젝트 구조

이 저장소에는 두 가지 구현이 포함되어 있습니다：

- **[rust_indicator/](./rust_indicator/) (권장)**：
  - Rust + Win32 API 로 개발되었습니다.
  - **단일 실행 파일**：아이콘이 내장된 단독 `.exe`(약 300KB)로 빌드됩니다.
  - **시스템 트레이**：백그라운드 실행 및 우클릭 메뉴를 지원합니다.

- **[python_indicator/](./python_indicator/) (참고용)**：
  - 초기 Python + ctypes 프로토타입입니다.
  - Win32 API 호출 참고용으로 적합합니다.
  - 실행하려면 Python 환경이 필요합니다.

## 바로 실행하기

Releases 페이지에서 빌드된 [IME-Indicator.exe](https://github.com/HaujetZhao/IME-Indicator/releases/latest/download/IME-Indicator.exe) 파일을 내려받아 실행하면 됩니다.

## 직접 빌드하기 (Rust 버전)

1. [Rust](https://www.rust-lang.org/) 를 설치합니다.
2. `rust_indicator` 디렉터리로 이동합니다.
3. 디버그 실행：`cargo run`
4. 릴리스 빌드：`cargo build --release`

---
제작자: Antigravity & Haujet  
GitHub: [https://github.com/HaujetZhao/IME-Indicator](https://github.com/HaujetZhao/IME-Indicator)  
라이선스: [MIT License](./LICENSE)
