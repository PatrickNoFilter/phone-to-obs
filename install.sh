#!/usr/bin/env bash
# Install phone-to-obs on this machine. Asks for sudo for system-level files.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

echo "== packages"
sudo apt install -y adb v4l2loopback-dkms v4l2loopback-utils obs-studio

echo "== v4l2loopback configuration + udev rule"
sudo cp "$here/modprobe/v4l2loopback.conf" /etc/modprobe.d/
sudo cp "$here/udev/99-v4l2loopback.rules" /etc/udev/rules.d/
sudo udevadm control --reload-rules 2>/dev/null || true
sudo modprobe -r v4l2loopback 2>/dev/null || true
sudo modprobe v4l2loopback
sudo chmod 666 /dev/video10 /dev/video11 2>/dev/null || true

echo "== phone-to-obs helper"
mkdir -p "$HOME/.local/bin"
install -m 755 "$here/bin/phone-to-obs" "$HOME/.local/bin/"

echo "== systemd user units"
mkdir -p "$HOME/.config/systemd/user"
install -m 644 "$here/systemd/"*.service "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable phone-stream phone-camera

echo "== OBS scene collection"
scenes="$HOME/.config/obs-studio/basic/scenes"
mkdir -p "$scenes"
if [ -e "$scenes/Phone.json" ]; then
  echo "   Phone.json already exists, not overwriting (import it manually if needed)"
else
  install -m 644 "$here/obs/Phone.json" "$scenes/"
fi

check_scrcpy() {
  command -v scrcpy >/dev/null && return
  echo "!! scrcpy not found. Install it from https://github.com/Genymobile/scrcpy/releases"
}
check_scrcpy

echo
echo "Done. Connect the phone (USB debugging on) and run:"
echo "  systemctl --user start phone-stream phone-camera"
