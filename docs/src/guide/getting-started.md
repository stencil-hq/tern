# Getting Started

## Install

On macOS and Linux, run in a terminal:

```sh
curl -fsSL https://stencil.so/tern.sh | sh
```

On Windows, run in PowerShell:

```powershell
irm https://stencil.so/tern.ps1 | iex
```

The installer downloads the newest release for your machine, checks it
against the release's signed manifest and installs it where Tern keeps itself
up to date:

- **macOS:** `Tern.app` in `/Applications` (`~/Applications` when you can't
  write to `/Applications`).
- **Linux:** `~/.local/share/tern/build`, with the `tern` command linked in
  `~/.local/bin` and Tern added to your app menu.
- **Windows:** Tern's own installer, run for your account only: Tern in
  `%LOCALAPPDATA%\Programs\Tern`, a Start menu entry and the `tern` command
  on your `PATH`.

On Linux, browser blocks need a web engine, which Tern loads when it is
installed (optional): WPE WebKit 2.0 (Debian and Ubuntu `libwpewebkit-2.0-1
libwpebackend-fdo-1.0-1`, Fedora `wpewebkit wpebackend-fdo`, Arch
`wpewebkit`) or WebKitGTK 4.1 (`libwebkit2gtk-4.1-0`).

To install a given release, or to remove Tern (your settings and sessions
stay):

```sh
curl -fsSL https://stencil.so/tern.sh | sh -s -- --version 0.9.60
curl -fsSL https://stencil.so/tern.sh | sh -s -- --uninstall
```

```powershell
& ([scriptblock]::Create((irm https://stencil.so/tern.ps1))) -Version 0.9.60
& ([scriptblock]::Create((irm https://stencil.so/tern.ps1))) -Uninstall
```

Every build, its disk image, installer and archives, and the apps for
iPhone, iPad and Android are also on
[build.stencil.so/tern](https://build.stencil.so/tern):

- **macOS:** open the disk image and drag Tern to Applications. When your
  shell can't find the `tern` command, Tern links it into the first of
  `~/.local/bin`, `~/bin`, `/usr/local/bin` and `/opt/homebrew/bin` that
  your shell searches.
- **Windows:** run the installer. It, the portable ZIP's `tern.exe` and the
  `tern.com` console launcher are signed by **Stencil Labs, Inc.**, which
  **Properties › Digital Signatures** shows. The installer can add **Open in
  Tern** to folders and
  Tern to **Open with**; Settings › General › System › Explorer integration
  turns that on or off later.
- **Linux:** unpack the archive for your machine and run `tern/tern`. The
  build page lists each file's SHA-256 if you want to compare it with
  `sha256sum`.
  For Fedora, RHEL, Debian and Ubuntu there are also
  [packages](#linux-packages).
- **Phones and tablets:** see [Tern on iPhone, iPad and
  Android](../guides/mobile.md).

### Linux packages

Each [GitHub release](https://github.com/stencil-hq/tern/releases) has an
`.rpm` and a `.deb` for x86-64 (`x86_64`) and ARM64 (`arm64`), for
distributions with glibc 2.28 or newer: Fedora, RHEL 8 and its relatives,
Debian and Ubuntu. Download the one for your machine and install it with your
package manager, which adds what Tern needs, the `tern` command and Tern's app
menu entry:

```sh
sudo dnf install ./Tern-<version>-linux-x86_64.rpm   # Fedora, RHEL
sudo apt install ./Tern-<version>-linux-x86_64.deb   # Debian, Ubuntu
```

- **Upgrade:** a packaged Tern doesn't update itself, and there is no DNF or
  APT repository yet. Install the newer release's package the same way, then
  restart Tern.
- **Remove:** `sudo dnf remove tern` or `sudo apt remove tern`. Your settings
  and sessions stay.
- **Check the download:** `sha256sum --check --ignore-missing SHA256SUMS.txt`,
  with `SHA256SUMS.txt` from the same release. The packages carry no OpenPGP
  signature, so `rpm -i` refuses them on Fedora 45 and newer; use `dnf`.
- **Switching from the install script:** run it with `--uninstall` first, or
  its `tern` command and app menu entry stay in front of the package's.

## First launch

Tern opens a window with a shell block: a terminal running your login shell
in your start folder. Nothing needs configuring:

- The shell is your login shell. Settings › General › Shell › Shell picks
  another one.
- Tern's [shell integration](../guides/shell.md) loads by itself after your
  own startup files. It gives Tern prompts, commands and their exit status,
  the directory and the title.
- Your programs run in the session daemon, so they keep running when you
  close the window. See [Tabs, Panes and
  Sessions](tabs-panes-sessions.md#the-session-daemon).

On macOS, run **Set up macOS permissions** (also in Settings › General ›
System) once to let Tern and Tern Daemon reach your local network, read
every folder and start programs quickly. See
[Troubleshooting](troubleshooting.md#macos-permissions).

## Signing in

Tern works and updates itself without an account. **Sign in to Stencil**
adds Stencil Cloud; **Sign out of Stencil** signs out.

## Updates

Settings › General shows the version Tern runs. With **Update
automatically** on, Tern checks every hour, downloads new builds in the
background and installs them when you quit. **Check for updates** checks
now, and **Restart to update** installs a downloaded build at once. On
macOS and Linux your programs keep running across the update.

Tern keeps the version an update replaced. If the new one misbehaves,
**Go back to <version>** beside **Check for updates** (or **Go back to the
previous version** in the palette) reinstalls it and restarts Tern. Tern
then skips the version you left, even when you check for updates, and
installs the next newer one as usual.

A Tern from an [`.rpm` or `.deb`](#linux-packages) leaves all of this to your
package manager.

**What's new: release notes** shows what changed.
