#!/usr/bin/env sh
# System packages LightBrowser needs to build on Linux.
# The webview itself comes from WebKitGTK, which is already present on most
# desktops; these are the development headers to link against it.
set -eu

if command -v apt-get > /dev/null; then
  sudo apt-get update
  sudo apt-get install -y \
    build-essential pkg-config \
    libwebkit2gtk-4.1-dev \
    libgtk-3-dev \
    libayatana-appindicator3-dev \
    librsvg2-dev \
    libssl-dev \
    libxdo-dev
elif command -v dnf > /dev/null; then
  sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config \
    webkit2gtk4.1-devel gtk3-devel libappindicator-gtk3-devel \
    librsvg2-devel openssl-devel libxdo-devel
elif command -v pacman > /dev/null; then
  sudo pacman -S --needed base-devel pkgconf webkit2gtk-4.1 gtk3 \
    libappindicator-gtk3 librsvg openssl xdotool
elif command -v zypper > /dev/null; then
  sudo zypper install -y gcc gcc-c++ make pkg-config \
    webkit2gtk3-soup2-devel gtk3-devel libappindicator3-devel \
    librsvg-devel libopenssl-devel xdotool-devel
else
  echo "Unknown package manager. Install the WebKitGTK 4.1 and GTK 3 development packages, then run: cargo build --release" >&2
  exit 1
fi

echo
echo "Done. Now run:  cargo build --release"
