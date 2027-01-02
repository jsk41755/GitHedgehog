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

Windows에서는 Direct3D 11, Linux에서는 Vulkan, macOS에서는 Metal로 화면을 그립니다. 실제 메모리 사용량은 열린 저장소 수와 변경 내역 크기에 따라 달라집니다.

### 주요 특징

- **네이티브 GPU 성능 & 초경량 메모리**: 가상화 커밋 그래프(`uniform_list`), 디바운스 파일 감시자, 바운드 버퍼(50단계 Undo/Redo, 2,000줄 PTY 링 버퍼)
- **직관적인 데스크톱 Git 레이아웃**: 상단 빅아이콘 툴바, 구조화된 좌측 사이드바(`WORKSPACE`, `BRANCHES`, `TAGS`, `REMOTES`, `STASHES`, `WORKTREES`, `SUBMODULES`, `LFS & HOOKS`), 실시간 분할 Diff 미리보기
- **원클릭 라이트/다크 테마 & 한/영 언어 전환**: 클래식 라이트/다크 테마 즉시 전환 및 설정 화면에서 **English / 한국어** 실시간 언어 변경(최초 실행 시 OS 언어 자동 감지 + 설정 자동 저장)
- **네이티브 드래그 앤 드롭**: 로컬 프로젝트 폴더를 앱 창에 끌어다 놓으면 Git 저장소는 즉시 열리고, 일반 폴더는 원클릭 `git init`을 지원합니다.
- **100% 로컬 전용 & 텔레메트리 없음**: 중앙 서버나 클라우드 백엔드, 추적 기능이 전혀 없으며 모든 저장소·**멀티 저장소 워크스페이스**·**저장된 패치**는 사용자 기기에만 보관됩니다. 비공개 원격 저장소는 SSH 키 또는 시스템 Git 자격 증명 관리자로 바로 인증할 수 있습니다.

---

## 스크린샷

### 다크 테마 & 멀티 레인 커밋 그래프
<img src="assets/screenshots/history-dark.png" alt="GitHedgehog 다크 테마 커밋 그래프" width="100%" />

### 파일 상태 및 Hunk / Line 단위 스테이징
<img src="assets/screenshots/file-status.png" alt="GitHedgehog 파일 상태 및 Diff 스테이징" width="100%" />

### 드래그 앤 드롭 시작 화면
<img src="assets/screenshots/welcome-dropzone.png" alt="GitHedgehog 시작 화면 및 드래그 앤 드롭" width="100%" />

### 설정 및 언어 전환 (English / 한국어)
<img src="assets/screenshots/settings.png" alt="GitHedgehog 설정 및 언어 전환" width="100%" />

---

## 저장소 작업과 복구

- **설정**에서 현재 저장소의 커밋 작성자 이름과 이메일을 지정할 수 있습니다. 다른 저장소의 설정과 기존 커밋은 그대로 유지됩니다.
- **REMOTES**에서 원격 저장소를 추가하거나 연결을 삭제합니다. 연결을 삭제하면 로컬의 원격 추적 브랜치와 관련 설정이 사라집니다. Push 창에서는 대상 저장소와 브랜치를 선택할 수 있습니다.
- **히스토리 검색**에 메시지 일부, 7자 이상의 커밋 ID 또는 `author:홍길동`을 입력합니다. 검색은 마지막 입력에서 300ms 후 시작합니다.
- **미리보기와 편집**은 입력 하나당 16MiB 또는 25만 줄을 넘으면 중단합니다. Blame은 Git이 출력한 메타데이터도 이 한도에 포함합니다. Diff와 Blame 화면에서 긴 줄은 UTF-8 기준 8KiB까지 표시하며, 줄 단위 스테이징에는 원문 전체를 사용합니다. 한도를 넘는 변경은 터미널에서 확인하세요.
- **추적하지 않는 파일을 버린 경우** 탭을 닫기 전에 실행 취소로 복원하세요. 복원 경로에 같은 이름의 파일이 있으면 먼저 다른 위치에 보관하세요. 탭을 닫았거나 파일 시스템에서 하드 링크를 지원하지 않으면 저장소에서 `git rev-parse --absolute-git-dir`을 실행하고, 출력된 디렉터리 아래 `hedgehog-trash/<작업 ID>/<원래 경로>`에서 직접 복사할 수 있습니다. 이 파일은 자동으로 만료되지 않습니다. 하드 리셋과 추적 중인 파일의 변경 폐기에는 이 보관 방식이 적용되지 않습니다.

## v0.1.0에서 업그레이드 안내 (자체 호스팅 백엔드 제거)

**v0.2.0**부터 GitHedgehog는 **100% 로컬 전용**으로 단순화되었으며, 선택적 자체 호스팅 동기화 백엔드와 GitHub OAuth 로그인이 제거되었습니다.

- **기존 기기 내 로컬 데이터 자동 유지**: 로컬 워크스페이스(`offline_db.json`), 저장된 패치(`offline_patches/`), UI 설정은 별도 작업 없이 그대로 이어서 사용할 수 있습니다. OS별 기본 데이터 경로:
  - **Windows**: `%LOCALAPPDATA%\githedgehog\GitHedgehog\data\`
  - **macOS**: `~/Library/Application Support/io.githedgehog.GitHedgehog/`
  - **Linux**: `~/.local/share/githedgehog/` (또는 `$XDG_DATA_HOME/githedgehog/`)
- **구형 `local_db.json` 백업 및 미전송 자료 복구**: 이전 버전의 `local_db.json`은 로컬 데이터(`local-hedgehog-user`)만 `offline_db.json`으로 자동 가져오고 원본 파일은 읽기 전용 백업으로 디스크에 그대로 남깁니다. 이전 계정 UUID로 저장되어 미전송 상태로 남은 워크스페이스나 패치가 있다면 `local_db.json`(및 `offline_patches/`)에서 직접 확인·복구할 수 있습니다.
- **기존 자체 호스팅 DB 사용자**: 업그레이드 전에 PostgreSQL 서버의 `workspaces` 및 `cloud_patches` 테이블을 직접 내보내 보관하거나, 외부 동기화가 꼭 필요한 경우 `v0.1.0` 버전을 유지하세요.
- **기존 OS 키링 항목 정리(선택)**: 이전 버전이 Windows 자격 증명 관리자·macOS 키체인·Linux Secret Service에 저장한 `io.githedgehog.desktop` 서비스 항목의 OAuth 토큰은 더 이상 읽지 않으므로 안전하게 삭제할 수 있습니다.
- **비공개 원격 저장소 인증**: 기존처럼 로컬 Git의 SSH 키 또는 시스템 Git 자격 증명 관리자(`credential.helper`)를 통해 그대로 동작합니다.

---

## 설치 및 무결성 검증

태그(`v*`)가 푸시될 때마다 **GitHub Releases**에 OS별 실행 파일이 자동 배포됩니다.

Git 2.34 이상을 권장합니다. Git을 설치하고 `git --version`으로 실행 경로(`PATH`)를 확인하세요. Ubuntu `.deb` 패키지를 설치하면 Git도 함께 설치됩니다.

- **Windows 10 / 11 (`x86_64`)**:
  - `GitHedgehog-vX.Y.Z-windows-x86_64-setup.exe` 실행 (`git-hedgehog.exe`, `LICENSE`, `NOTICE`, `PRIVACY.md`, `THIRD-PARTY-LICENSES.txt`, `README.md` 설치 및 Windows **설치된 앱** 목록·시작 메뉴 자동 등록, 정적 CRT 링크로 별도 Visual C++ 재배포 가능 패키지 설치 불필요)
  - 코드 서명 미적용 빌드에서 Windows Defender SmartScreen("Windows의 PC 보호") 경고가 표시되면 아래 SHA-256 체크섬 및 빌드 증명 검증 후 **추가 정보 → 실행**을 클릭하세요.
- **Ubuntu 22.04 LTS / 24.04 LTS (`x86_64`)**:
  ```bash
  sudo apt install ./git-hedgehog_X.Y.Z_ubuntu-24.04_amd64.deb
  # Ubuntu 22.04 LTS:
  # sudo apt install ./git-hedgehog_X.Y.Z_ubuntu-22.04_amd64.deb
  # 또는 포터블 압축 파일(.tar.gz) 사용 가능
  ```
- **macOS (Apple Silicon `arm64` / Intel `x86_64`)**:
  1. `GitHedgehog-vX.Y.Z-macos-*.zip` 압축 해제 후 `GitHedgehog.app`을 `/Applications`로 이동
  2. Apple 공증 미적용 자가 서명 빌드 실행 시 **시스템 설정 → 개인정보 보호 및 보안 → 그래도 열기**를 누르거나 터미널에서 아래 명령을 실행하세요:
     ```bash
     xattr -dr com.apple.quarantine /Applications/GitHedgehog.app
     ```

```bash
# Linux (SHA-256 체크섬 검증)
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS (SHA-256 체크섬 검증)
shasum -a 256 -c SHA256SUMS.txt --ignore-missing

# Windows PowerShell (SHA-256 해시 확인 후 SHA256SUMS.txt와 대조)
Get-FileHash .\GitHedgehog-vX.Y.Z-windows-x86_64-setup.exe -Algorithm SHA256

# GitHub Actions 빌드 증명(Build Provenance) 검증 (공통)
gh attestation verify <다운로드한_파일> --repo jsk41755/GitHedgehog
```

변경 이력은 [CHANGELOG.md](CHANGELOG.md), 로컬 데이터 및 진단 로그(`git-hedgehog.log`) 경로는 [PRIVACY.md](PRIVACY.md)를 참고하세요.

---

## 소스에서 빌드하기

### 사전 요구 사항
- **Rust** (stable 툴체인, Edition 2024)
- **Git** CLI (2.34 이상 권장)

### Windows
```powershell
cargo build --locked --release --bin git-hedgehog
.\target\release\git-hedgehog.exe
```

### Linux (Ubuntu 22.04 LTS / 24.04 LTS)
```bash
sudo apt-get update && sudo apt-get install -y \
  build-essential pkg-config clang \
  libx11-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libfontconfig1-dev libfreetype6-dev libvulkan-dev

cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

### macOS
```bash
xcode-select --install
cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

### 테스트 실행
```bash
cargo test --locked --workspace
```

---

## 태그 기반 GitHub Actions 자동 배포 및 코드 서명

[`.github/workflows/release.yml`](.github/workflows/release.yml)에 멀티 OS 빌드, 빌드 증명(Attestation), 선택적 OS 코드 서명 및 릴리스 자동화 파이프라인이 구성되어 있습니다.

`Cargo.toml`의 워크스페이스 버전을 변경한 뒤 `cargo check --workspace`로 `Cargo.lock`을 갱신하고 두 파일을 커밋하세요. 릴리스 태그는 이 버전에 `v`를 붙인 값과 일치해야 합니다. 배포 전에 전체 워크스페이스 테스트, Windows 정적 CRT 검사 및 설치/제거 검증, 깨끗한 Ubuntu 컨테이너에서 `.deb` 설치·제거 검증, 그리고 Windows·Linux·macOS Intel·macOS Apple Silicon(`arm64`) 네이티브 `--version` 및 `--self-check` 실행을 모두 확인합니다.

```bash
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin v0.2.0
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
- **개인정보 처리방침**: 공식 배포판은 중앙 서버 전송 없이 로컬 전용으로 동작합니다. 자세한 내용은 [PRIVACY.md](PRIVACY.md)를 참고하세요.

---

## 라이선스 및 상표 고지

Copyright 2026 GitHedgehog Contributors.  
본 프로젝트는 **Apache License 2.0** 라이선스를 따릅니다. 자세한 내용과 제3자 오픈소스 고지는 [LICENSE](LICENSE) 및 [NOTICE](NOTICE)를 참고하세요.

*Git은 Software Freedom Conservancy의 상표이며, GitHub는 GitHub, Inc.의 상표입니다. GitHedgehog는 독립적인 오픈소스 프로젝트입니다.*
