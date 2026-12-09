# Quick Start

English · [한국어](INSTALL.ko.md)

## Debian or Ubuntu

Use the `.deb` for your architecture. Replace the example filename with your
package's filename, then run:

```sh
sudo apt install ./vimdir_VERSION_ARCH.deb
```

Add `source /usr/share/vimdir/vimdir.sh` to `~/.bashrc` or `~/.zshrc`. Open a
new shell and run `vimdir`. Browse to a directory and press **q** to return to it.

## Linux tarball

Install a Vimdir release archive into `~/.local` on Linux.

### 1. Extract

Replace `/path/to/vimdir-RELEASE.tar.gz` with the path to the release archive for your system.

```sh
mkdir -p "$HOME/.local"
tar -xzf /path/to/vimdir-RELEASE.tar.gz --strip-components=1 -C "$HOME/.local"
```

This installs:

- `~/.local/bin/vimdir`
- `~/.local/share/vimdir/{vimdir.sh,README.md,README.ko.md,INSTALL.md,INSTALL.ko.md,config.example.yaml,LICENSE,imgs/vimdir.png}`

### 2. Enable the shell integration

Add these lines to `~/.bashrc` or `~/.zshrc`:

```sh
export PATH="$HOME/.local/bin:$PATH"
source "$HOME/.local/share/vimdir/vimdir.sh"
```

Open a new shell, then check the install:

```sh
vimdir --help
```

### 3. Run

```sh
vimdir
```

Browse to a directory and press **q** to quit. Your shell changes to that directory.
Press **F1** for help and **F12** for the command menu.

### Optional

- Viewer config: copy `~/.local/share/vimdir/config.example.yaml` to
  `${XDG_CONFIG_HOME:-$HOME/.config}/vimdir/config.yaml` and edit it.
- Runtime tools: `less` (view/help), `gio` (trash), `tar`/`zstd`/`zip`/`unzip`/`7z`/`gzip` (archives),
  `ssh`/`scp`/`rsync`/`gzip` (SFTP features), and `file` (F9 info). See
  [External programs](README.md#external-programs).

### Other prefixes

To install under another prefix, such as `~/opt/vimdir`, replace `$HOME/.local`
with that prefix in steps 1 and 2.

## Build a release yourself

```sh
./scripts/release.sh   # writes target/dist/vimdir-<version>-<rust-target>.tar.gz
./scripts/release-deb.sh   # writes target/dist/vimdir_<version>_<architecture>.deb
```

See the [README](README.md#install-a-release) for full details.
