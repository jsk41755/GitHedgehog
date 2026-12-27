<div align="center">
  <img src="assets/icons/app-icon.png" width="112" height="112" alt="GitHedgehog 로고" />
  <h1>GitHedgehog</h1>
  <p>
    <strong>Rust와 GPUI로 제작된 초경량 크로스 플랫폼 네이티브 Git GUI 데스크톱 클라이언트</strong>
  </p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-2684FF.svg" alt="License: Apache 2.0" /></a>
    <img src="https://img.shields.io/badge/Rust-Edition_2024-orange.svg" alt="Rust Edition 2024" />
    <img src="https://img.shields.io/badge/UI-GPUI_GPU_Native-38BDF8.svg" alt="GPUI Native" />
    <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Ubuntu%20%7C%20macOS-172B4D.svg" alt="Platforms" />
  </p>
  <p>
    <a href="README.md">English</a> · <strong>한국어</strong>
  </p>
</div>

<br />

<div align="center">
  <img src="assets/screenshots/history-light.png" alt="GitHedgehog 커밋 그래프 및 실시간 Diff 미리보기" width="100%" />
</div>

---

## 소개

**GitHedgehog**는 직관적인 클래식 데스크톱 Git UI 레이아웃에 고급 Git 워크플로우(GPU 커밋 그래프, Hunk/Line 스테이징, 3-Way 병합 충돌 해결기, 시각적 인터랙티브 리베이스, Git Flow, Worktree, 내장 터미널)를 결합한 **순수 Rust + GPUI 기반 네이티브 데스크톱 Git 클라이언트**입니다.

Chromium/Electron을 번들하지 않고 Direct3D 11(Windows), Vulkan(Linux), Metal(macOS)로 직접 렌더링하며 네이티브 `git` 엔진을 사용해, 메모리 사용량을 **약 85~100 MB** 수준으로 유지합니다.

### 주요 특징

- **네이티브 GPU 성능 & 초경량 메모리**: 가상화 커밋 그래프(`uniform_list`), 디바운스 파일 감시자, 바운드 버퍼(50단계 Undo/Redo, 2,000줄 PTY 링 버퍼)
- **직관적인 데스크톱 Git 레이아웃**: 상단 빅아이콘 툴바, 구조화된 좌측 사이드바(`WORKSPACE`, `BRANCHES`, `TAGS`, `REMOTES`, `STASHES`, `WORKTREES`, `SUBMODULES`, `PULL REQUESTS`, `LFS & HOOKS`), 실시간 분할 Diff 미리보기
- **원클릭 라이트/다크 테마 & 한/영 언어 전환**: 클래식 라이트/다크 테마 즉시 전환 및 설정 화면에서 **English / 한국어** 실시간 언어 변경(최초 실행 시 OS 언어 자동 감지 + 설정 자동 저장)
- **네이티브 드래그 앤 드롭**: 로컬 프로젝트 폴더를 앱 창에 끌어다 놓으면 Git 저장소는 즉시 열리고, 일반 폴더는 원클릭 `git init`을 지원합니다.
- **통합 GitHub OAuth 로그인(Private 레포 지원)**: GitHub OAuth 2.0(PKCE) 단일 로그인으로 Private 레포지토리 Clone/Fetch/Pull/Push, PR/이슈 관리, Multi-Repo Workspaces, Cloud Patches 동기화를 한 번에 활성화합니다. 모든 토큰은 OS 키체인에 암호화 저장되며, 로그인 없이 **로컬 / 오프라인 모드**도 완벽히 지원합니다.

---

## 스크린샷

### 다크 테마 & 멀티 레인 커밋 그래프
<img src="assets/screenshots/history-dark.png" alt="GitHedgehog 다크 테마 커밋 그래프" width="100%" />

### 파일 상태 및 Hunk / Line 단위 스테이징
<img src="assets/screenshots/file-status.png" alt="GitHedgehog 파일 상태 및 Diff 스테이징" width="100%" />

### 드래그 앤 드롭 시작 화면
<img src="assets/screenshots/welcome-dropzone.png" alt="GitHedgehog 시작 화면 및 드래그 앤 드롭" width="100%" />

### 설정, GitHub 계정 및 언어 전환 (English / 한국어)
<img src="assets/screenshots/settings.png" alt="GitHedgehog 설정 및 언어 전환" width="100%" />

---

## 설치 및 무결성 검증

태그(`v*`)가 푸시될 때마다 **GitHub Releases**에 OS별 실행 파일이 자동 배포됩니다.

Git을 먼저 설치하고 `git --version`으로 실행 경로(`PATH`)를 확인하세요. Ubuntu `.deb` 패키지를 설치하면 Git도 함께 설치됩니다.

- **Windows 10 / 11 (`x86_64`)**: `GitHedgehog-vX.Y.Z-windows-x86_64.zip` 압축 해제 후 `git-hedgehog.exe` 실행
- **Ubuntu 22.04 LTS / 24.04 LTS (`x86_64`)**:
  ```bash
  sudo apt install ./git-hedgehog_X.Y.Z_ubuntu-24.04_amd64.deb
  ```
- **macOS (Apple Silicon `arm64` / Intel `x86_64`)**: `GitHedgehog-vX.Y.Z-macos-*.zip` 압축 해제 후 `GitHedgehog.app`을 `/Applications`로 이동

```bash
# SHA-256 체크섬 검증
sha256sum -c SHA256SUMS.txt --ignore-missing

# GitHub Actions 빌드 증명(Build Provenance) 검증
gh attestation verify <다운로드한_파일> --repo jsk41755/GitHedgehog
```

---

## 소스에서 빌드하기

### Windows
```powershell
cargo build --locked --release --bin git-hedgehog
.\target\release\git-hedgehog.exe
```

### Linux (Ubuntu 22.04 LTS / 24.04 LTS)
```bash
sudo apt-get update && sudo apt-get install -y \
  build-essential cmake pkg-config clang \
  libx11-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libfontconfig1-dev libfreetype6-dev libvulkan-dev libasound2-dev \
  libsecret-1-dev libdbus-1-dev

cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

### macOS
```bash
xcode-select --install
cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

---

## 태그 기반 GitHub Actions 자동 배포 및 코드 서명

[`.github/workflows/release.yml`](.github/workflows/release.yml)에 멀티 OS 빌드, 빌드 증명(Attestation), 선택적 OS 코드 서명 및 릴리스 자동화 파이프라인이 구성되어 있습니다.

`Cargo.toml`의 워크스페이스 버전을 변경한 뒤 `cargo check --workspace`로 `Cargo.lock`을 갱신하고 두 파일을 커밋하세요. 릴리스 태그는 이 버전에 `v`를 붙인 값과 일치해야 합니다. 배포 전에 전체 워크스페이스 테스트, 압축 파일 검사, 깨끗한 Ubuntu 컨테이너에서 `.deb` 설치, 호스트 아키텍처에서 `--version` 실행을 확인합니다.

```bash
git tag -a v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

- **기본 제공(무료)**: 모든 OS 아티팩트에 **GitHub Build Provenance Attestation** 및 `SHA256SUMS.txt` 자동 첨부
- **Windows 코드 서명(선택)**: `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD` Secret 등록 시 `signtool.exe`로 자동 Authenticode 서명
- **macOS 코드 서명 및 공증(선택)**: `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD` Secret 등록 시 Developer ID 서명 + Apple Notarization 자동 수행
- **Linux / 체크섬 GPG 서명(선택)**: `RELEASE_GPG_PRIVATE_KEY`(및 선택 `RELEASE_GPG_PASSPHRASE`) Secret 등록 시 `SHA256SUMS.txt.asc` 및 Linux `.deb`/`.tar.gz`의 `.asc` 서명 파일 자동 생성

---

## 커뮤니티 및 가이드

- **기여 가이드**: 개발 환경 설정, 아키텍처 규칙 및 PR 체크리스트는 [CONTRIBUTING.md](CONTRIBUTING.md)를 참고하세요.
- **행동 강령**: 본 프로젝트는 [Contributor Covenant 행동 강령](CODE_OF_CONDUCT.md)을 따릅니다.
- **접근성(Accessibility)**: 현재 충족된 WCAG 대비·다국어·비색상 지표 지원 현황과 향후 로드맵은 [ACCESSIBILITY.md](ACCESSIBILITY.md)에 투명하게 공개되어 있습니다.
- **보안 제보**: 보안 취약점은 [SECURITY.md](SECURITY.md) 안내에 따라 비공개로 제보해 주세요.

---

## 라이선스 및 상표 고지

Copyright 2026 GitHedgehog Contributors.  
본 프로젝트는 **Apache License 2.0** 라이선스를 따릅니다. 자세한 내용과 제3자 오픈소스 고지는 [LICENSE](LICENSE) 및 [NOTICE](NOTICE)를 참고하세요.

*Git은 Software Freedom Conservancy의 상표이며, GitHub는 GitHub, Inc.의 상표입니다. GitHedgehog는 독립적인 오픈소스 프로젝트입니다.*
