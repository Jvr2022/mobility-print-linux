#!/bin/sh
set -eu

repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
destination=${1:-"$repo/packaging/debian"}
mkdir -p -- "$destination"
destination=$(CDPATH= cd -- "$destination" && pwd)

cd "$repo"
target_dir=${CARGO_TARGET_DIR:-"$repo/target"}
cargo test --locked --release --target-dir "$target_dir"
cargo build --locked --release --target-dir "$target_dir"
binary="$target_dir/release/mobility-print"
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
architecture=$(dpkg --print-architecture)
name=mobility-print-linux
revision=1
maintainer='Joshua van Rijswijk <joshuavanrijswijk@outlook.com>'
package="${name}_${version}-${revision}_${architecture}.deb"

work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
stage="$work/debian/$name"

install -Dm755 "$binary" "$stage/usr/bin/mobility-print"
strip --strip-unneeded "$stage/usr/bin/mobility-print"
install -Dm700 "$stage/usr/bin/mobility-print" "$stage/usr/lib/cups/backend/mobility"
install -Dm755 "$target_dir/release/mobility-print-wizard" "$stage/usr/lib/mobility-print-linux/wizard"
strip --strip-unneeded "$stage/usr/lib/mobility-print-linux/wizard"
install -Dm644 packaging/org.mobility_print.Setup.desktop \
    "$stage/usr/share/applications/org.mobility_print.Setup.desktop"
install -Dm644 docs/images/logo.svg \
    "$stage/usr/share/icons/hicolor/scalable/apps/org.mobility_print.Setup.svg"
install -Dm644 packaging/mobility-print-auth.desktop \
    "$stage/etc/xdg/autostart/mobility-print-auth.desktop"
install -Dm644 packaging/mobility-print-auth.service \
    "$stage/usr/lib/systemd/user/mobility-print-auth.service"
install -Dm644 LICENSE "$stage/usr/share/doc/mobility-print-linux/copyright"
install -Dm644 ui/vendor/LICENSE-Slint.md "$stage/usr/share/doc/mobility-print-linux/Slint.md"
install -Dm644 ui/vendor/material-1.1.0/LICENSE.md "$stage/usr/share/doc/mobility-print-linux/Slint-Material.md"
install -Dm644 ui/icons/LICENSE "$stage/usr/share/doc/mobility-print-linux/Material-Icons.txt"

mkdir -p "$work/debian" "$stage/DEBIAN"
cat >"$work/debian/control" <<CONTROL
Source: mobility-print-linux
Section: utils
Priority: optional
Maintainer: $maintainer

Package: mobility-print-linux
Architecture: any
Description: Manage printers and set up school printing with Mobility Print
CONTROL
shlibs=$(cd "$work" && dpkg-shlibdeps -O \
    -e "debian/$name/usr/bin/mobility-print" \
    -e "debian/$name/usr/lib/mobility-print-linux/wizard")
installed_size=$(du -sk "$stage" | cut -f 1)
cat >"$stage/DEBIAN/control" <<CONTROL
Package: mobility-print-linux
Version: ${version}-${revision}
Architecture: $architecture
Maintainer: $maintainer
Section: utils
Priority: optional
Installed-Size: $installed_size
Depends: cups, cups-client, cups-ipp-utils, cups-filters, curl, ca-certificates, desktop-file-utils, pkexec, fontconfig, fonts-dejavu-core, hicolor-icon-theme, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, xdg-utils, ${shlibs#shlibs:Depends=}
Recommends: avahi-daemon, libnss-mdns
Description: Manage printers and set up school printing with Mobility Print
 Manage installed CUPS printers and print jobs. Add school printers from
 PaperCut Mobility Print setup links, Cloud Print invitations or the local network.
CONTROL

dpkg-deb --root-owner-group --build "$stage" "$destination/$package"
