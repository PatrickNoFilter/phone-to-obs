# phone-to-obs

Use an Android phone as an OBS source on Linux: mirror its screen and/or stream its
camera into OBS Studio, with the phone microphone as a separate audio source.

Tested on Debian 13 (trixie) with a Samsung Galaxy A32 (Android 13), scrcpy 5.1,
v4l2loopback 0.15 and OBS Studio 30.2.

## Architecture

Two independent pipelines, exposed to OBS as two scenes:

```
Screen (USB):
  phone screen --scrcpy--> /dev/video10 (v4l2loopback) --v4l2--> OBS "Phone" scene
  phone mic    --scrcpy--> PulseAudio null sink "phone_obs" --> OBS "Phone Mic"

Camera (USB, clean feed without camera-app UI):
  RemCam app (RTSP server on phone) --adb forward--> ffmpeg --TCP--> /dev/video11
    --v4l2--> OBS "Camera" scene
```

The camera path uses [RemCam](https://github.com/akkako/RemCam) (open source, RTSP
camera server) because screen mirroring necessarily includes the camera app's
buttons and text overlays.

## Prerequisites

- Linux desktop with PulseAudio or PipeWire (PulseAudio tested).
- Android phone with USB debugging enabled and the computer authorized.
- Packages:

  ```bash
  sudo apt install adb v4l2loopback-dkms v4l2loopback-utils obs-studio
  ```

- scrcpy: not packaged in Debian 13. Download the official Linux release from
  <https://github.com/Genymobile/scrcpy/releases> and put `scrcpy` on your `PATH`
  (the script expects `~/.local/bin/scrcpy` or any `scrcpy` in `PATH`).
- Phone apps (camera only):
  - RemCam APK: <https://github.com/akkako/RemCam/releases>
  - Install with `adb install RemCam.apk`, grant camera permission, open it and
    press the big start button. It shows an RTSP URL such as
    `rtsp://192.168.1.6:8554/camera`.

## Install

```bash
git clone <this repo>
cd phone-to-obs
./install.sh
```

`install.sh` installs the v4l2loopback configuration, the udev rule, the user
systemd units and the `phone-to-obs` helper. It asks for sudo for the system-level
files only.

## OBS setup

1. Copy `obs/Phone.json` to `~/.config/obs-studio/basic/scenes/` (or import it in
   OBS via *Scene Collection -> Import*).
2. Select the `Phone` scene collection in OBS.
3. Scenes:
   - `Phone`: screen mirror + phone mic
   - `Camera`: camera feed + phone mic

## Usage

```bash
# start both user services
systemctl --user start phone-stream phone-camera

# or run the screen pipeline manually
phone-to-obs

# status / logs
systemctl --user status phone-stream phone-camera
journalctl --user -u phone-stream -u phone-camera -f
```

`phone-stream` runs scrcpy into `/dev/video10`. `phone-camera` keeps the
`adb forward` for the RTSP port alive and runs ffmpeg from
`rtsp://127.0.0.1:8555/camera` into `/dev/video11` over TCP.

The phone must be unlocked and USB debugging authorized. The scripts pass
`--stay-awake` so the device does not sleep while streaming.

## phone-connect (Rust supervisor with GTK UI)

`phone-connect/` is a small Rust supervisor with a GTK window:

```bash
cd phone-connect
cargo build --release
./target/release/phone-connect              # GTK window
./target/release/phone-connect --headless   # terminal mode
./target/release/phone-connect --headless --screen-only
./target/release/phone-connect --headless --camera-only
```

The window has screen/camera toggles, Start/Stop buttons and a log view.
On Start it can take over the video devices: stop `phone-stream`/`phone-camera`
and kill processes holding `/dev/video10`/`/dev/video11` (including OBS, which
blocks the loopback writer as a reader). Uncheck "Take over video devices" or
pass `--no-takeover` to keep the devices untouched.
The supervisor waits for an authorized adb device (so it reconnects after a
cable pull, phone reboot or an authorization prompt), re-creates
`adb forward tcp:8555 tcp:8554` and restarts scrcpy or ffmpeg whenever they
exit. Use it instead of the systemd units if you want automatic reconnects; it
expects `/dev/video10` and `/dev/video11` to exist already.

## Troubleshooting notes

- **Black or garbled preview after restarting the stream:** OBS negotiated the
  v4l2 format before the producer (re)started. Stop OBS, restart `phone-stream`,
  then start OBS again. The scene items use "scale to inner bounds" so resolution
  changes are re-fitted automatically.
- **`select timed out` spam in the OBS log:** Android only emits frames when the
  screen changes. `sustain_framerate=1` is set on the loopback device to keep OBS
  fed. Occasional messages are harmless.
- **Camera black although RTSP is reachable:** OBS media sources receive RTP over
  UDP by default, but `adb forward` only tunnels TCP. Either use the phone's LAN
  IP, or force TCP - which is what the ffmpeg/v4l2 pipeline in this repo does.
- **Only one reader:** `exclusive_caps=1` means only one consumer (OBS) may open
  the loopback device at a time. Never run two OBS instances.
- **Duplicated process:** starting a second OBS instance silently gives you two
  windows; one of them will show a black source.
