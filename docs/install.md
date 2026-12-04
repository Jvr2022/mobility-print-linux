<h1 align="center">Install Mobility Print</h1>

<p align="center">Use an installer for your distro or build one from a source checkout.</p>

<p align="center">
  <a href="README.md">Docs home</a>
  ·
  <a href="#arch-linux">Arch Linux</a>
  ·
  <a href="#debian-12-and-13">Debian</a>
  ·
  <a href="#first-launch">First launch</a>
</p>

[Download the installer](https://github.com/Jvr2022/mobility-print-linux/releases/latest) for your distro. The installers are for x86-64. Run the matching install command from the directory containing the downloaded file.

## Arch Linux

### Install from the AUR

> [!NOTE]
> AUR installation is currently unavailable for Mobility Print. We’ll submit the package once AUR account registration reopens. In the meantime, [install the Arch package file](#install-an-arch-package-file).

```sh
yay -S mobility-print-linux
```

If you use `paru`, run `paru -S mobility-print-linux`.

### Install an Arch package file

Replace `package.pkg.tar.zst` with the name of the file you downloaded.

```sh
sudo pacman -U ./package.pkg.tar.zst
```

### Build and install from a checkout

Install the Arch build tools first. Check out the release version you want and run these commands from the project root as your regular user.

```sh
sudo pacman -S --needed base-devel git gzip
archive=$(packaging/source-archive.sh dist)
build_dir=$(mktemp -d)
cp packaging/arch/PKGBUILD "$archive" "$build_dir/"
(cd "$build_dir" && makepkg -si)
```

## Debian 12 and 13

### Install a Debian package file

Replace `package.deb` with the name of the file you downloaded.

```sh
sudo apt update
sudo apt install ./package.deb
```

If you need to create the installer locally, follow the [Debian package build](releases.md#build-the-installers). It uses Debian 12 so the package also works on Debian 13.

## First launch

Start CUPS if the service is stopped.

```sh
sudo systemctl enable --now cups.service
```

Open **Mobility Print** from your app menu, or run `mobility-print gui`. Then follow [Print your first page](../README.md#print-your-first-page).

The sign-in watcher starts at login on desktops that support XDG Autostart. To start it in your current session, run the following command as your desktop user. If your window manager manages its own startup, add the command there.

```sh
systemctl --user start mobility-print-auth.service
```

You can also open a prompt with **Sign in** next to a held job in the app.
