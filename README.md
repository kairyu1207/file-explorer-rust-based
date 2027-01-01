# 파일 탐색기 (Rust)

Rust와 [egui](https://github.com/emilk/egui)로 만든 윈도우용 파일 탐색기입니다. Microsoft와 관련이 없는 개인 프로젝트입니다.

*A file explorer for 64-bit Windows, written in Rust. The interface is in Korean.*

## 내려받기

1. [Releases](https://github.com/kairyu1207/file-explorer-rust-based/releases/latest)에서 `rust-file-explorer-…-x64.zip`을 받습니다.
2. 압축을 풀고 `파일 탐색기.exe`를 실행합니다. 설치할 것은 없습니다.

코드 서명이 없어서 처음 실행할 때 "Windows의 PC 보호" 창이 뜰 수 있습니다. 믿을 수 있다고 판단되면 **추가 정보 → 실행**을 누르고, 아니면 아래 방법으로 직접 빌드하세요.

64비트 윈도우용이며, Windows 11에서만 시험했습니다.

## 기능

- **탭**: `Ctrl+T` 열기, `Ctrl+W` 닫기, `Ctrl+Tab` 이동
- **보기 전환**: `Ctrl+휠` 또는 `Ctrl+Shift+1~8`. 사진과 동영상은 썸네일로 보입니다.
- **PC 전체 검색**: 모든 로컬 드라이브에서 파일 이름으로 찾기
- **미리보기와 편집**: 텍스트나 코드 파일(1MB 이하)을 고르면 옆에 열리고 `Ctrl+S`로 저장
- **끌어다 놓기**: 다른 프로그램, 폴더, 탭으로 파일 이동·복사
- **압축 풀기**: 반디집, 7-Zip처럼 설치된 압축 프로그램의 메뉴를 우클릭 메뉴에 표시

## 기본 탐색기로 쓰기

`set-default.cmd`를 실행하면 폴더·드라이브 더블클릭과 `Win+E`가 이 탐색기를 엽니다. 현재 사용자에게만 적용되고 관리자 권한은 필요 없습니다. `undo-default.cmd`로 되돌립니다.

다른 프로그램의 "폴더에서 보기"나 파일 열기·저장 창은 바뀌지 않습니다.

## 알려진 한계

- 휴지통과 제어판, 압축 파일 안은 볼 수 없습니다.
- 응답이 없는 네트워크 폴더를 열면 창이 잠시 멈춥니다.
- Windows 11의 새 우클릭 메뉴에만 등록하는 압축 프로그램은 압축 풀기 항목이 나오지 않습니다.

## 직접 빌드하기

[Rust](https://rustup.rs)와 Visual Studio C++ 빌드 도구가 필요합니다.

```powershell
cargo build --release
```

exe는 `target\release\explorer.exe`에 생깁니다. 배포용 zip은 `release.ps1`로 만듭니다.
