# 빠른 설치

[English](INSTALL.md) · 한국어

## Debian 또는 Ubuntu

시스템 아키텍처에 맞는 `.deb`를 사용합니다. 예제의 파일명을 설치할 패키지의
파일명으로 바꾼 다음 실행합니다.

```sh
sudo apt install ./vimdir_VERSION_ARCH.deb
```

`~/.bashrc` 또는 `~/.zshrc`에 `source /usr/share/vimdir/vimdir.sh`를 추가합니다.
새 셸에서 `vimdir`를 실행하고 폴더를 찾아 **q**를 누르면 셸에서 그 폴더로 이동합니다.

## Linux 릴리스 압축 파일

Linux용 Vimdir 릴리스 압축 파일을 `~/.local`에 설치합니다.

### 1. 압축 풀기

시스템에 맞는 릴리스 파일을 준비하고, 아래 명령의 파일명을 실제 파일명으로 바꿉니다.

```sh
mkdir -p "$HOME/.local"
tar -xzf /path/to/vimdir-RELEASE.tar.gz --strip-components=1 -C "$HOME/.local"
```

실행 파일은 `~/.local/bin/vimdir`에 설치됩니다. 셸 스크립트, 영문·한글 README와
설치 안내서, 스크린샷, 예제 설정 및 라이선스는 `~/.local/share/vimdir/`에 설치됩니다.

### 2. 셸 연동 설정하기

`~/.bashrc` 또는 `~/.zshrc`에 다음 두 줄을 추가합니다.

```sh
export PATH="$HOME/.local/bin:$PATH"
source "$HOME/.local/share/vimdir/vimdir.sh"
```

새 셸을 열고 설치를 확인합니다.

```sh
vimdir --help
```

### 3. 실행하기

```sh
vimdir
```

원하는 디렉터리로 이동한 뒤 **q**를 누르면 Vimdir가 종료되고 셸의 현재
디렉터리가 그 위치로 바뀝니다. **F1**은 도움말, **F12**는 명령 메뉴입니다.

### 선택 설정

- 확장자별 뷰어를 설정하려면 `~/.local/share/vimdir/config.example.yaml`을
  `${XDG_CONFIG_HOME:-$HOME/.config}/vimdir/config.yaml`로 복사해 편집합니다.
- 기능에 따라 `less`(파일 보기와 도움말), `gio`(휴지통), `tar`/`zstd`/`zip`/`unzip`/`7z`/`gzip`(압축과 압축 풀기),
  `ssh`/`scp`/`rsync`/`gzip`(SFTP 관련 기능), `file`(F9 파일 정보)이 필요합니다.
  자세한 내용은 [외부 프로그램](README.ko.md#외부-프로그램)을 참고하세요.

### 다른 경로에 설치하기

`~/opt/vimdir`처럼 다른 위치에 설치하려면 1단계와 2단계의 `$HOME/.local`을
원하는 설치 경로로 바꿉니다.

## 릴리스 직접 빌드하기

```sh
./scripts/release.sh   # target/dist/vimdir-<version>-<rust-target>.tar.gz 생성
./scripts/release-deb.sh   # target/dist/vimdir_<버전>_<아키텍처>.deb 생성
```

[릴리스 설치](README.ko.md#릴리스-설치)에서 설치 경로와 빌드 옵션을 더 확인할 수 있습니다.
