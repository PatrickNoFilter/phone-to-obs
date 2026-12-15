//! phone-connect: keep an Android phone connected to the OBS v4l2 pipelines.
//!
//! The supervisor waits for an authorized adb device (so it reconnects after a
//! cable pull, a phone reboot or a lost authorization), re-creates the adb
//! forward used by the camera feed, and restarts any stream process that dies.
//!
//!   screen:  scrcpy           -> /dev/video10 (+ phone mic into PulseAudio)
//!   camera:  ffmpeg (RTSP/TCP) -> /dev/video11

use std::env;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const VIDEO_SCREEN: &str = "/dev/video10";
const VIDEO_CAMERA: &str = "/dev/video11";
const RTSP_PORT: &str = "8554";
const LOCAL_PORT: &str = "8555";

struct Job {
    name: &'static str,
    program: String,
    args: Vec<String>,
    child: Option<Child>,
}

impl Job {
    fn new(name: &'static str, program: &str, args: Vec<String>) -> Self {
        Self { name, program: resolve_program(program), args, child: None }
    }

    fn spawn(&mut self) {
        println!("[{}] starting {}", self.name, self.program);
        match Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => self.child = Some(child),
            Err(err) => eprintln!("[{}] failed to start {}: {err}", self.name, self.program),
        }
    }

    fn poll(&mut self) {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    println!("[{}] exited ({status})", self.name);
                    self.child = None;
                }
                Ok(None) => {}
                Err(err) => {
                    eprintln!("[{}] could not check process: {err}", self.name);
                    self.child = None;
                }
            }
        }
    }

    fn running(&self) -> bool {
        self.child.is_some()
    }
}

fn resolve_program(program: &str) -> String {
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    // Systemd user units do not always have ~/.local/bin on PATH.
    if let Some(home) = env::var_os("HOME") {
        let candidate = Path::new(&home).join(".local/bin").join(program);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    program.to_string()
}

/// Parse `adb devices` output into (serial, state) pairs.
fn parse_devices(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(serial), Some(state)) => Some((serial.to_string(), state.to_string())),
                _ => None,
            }
        })
        .collect()
}

fn adb_devices() -> Vec<(String, String)> {
    match Command::new("adb").arg("devices").output() {
        Ok(out) => parse_devices(&String::from_utf8_lossy(&out.stdout)),
        Err(err) => {
            eprintln!("could not run adb: {err}");
            Vec::new()
        }
    }
}

fn wait_for_device() -> String {
    println!("waiting for the phone (USB debugging)...");
    loop {
        let _ = Command::new("adb").arg("start-server").output();
        let mut saw_unauthorized = false;
        for (serial, state) in adb_devices() {
            match state.as_str() {
                "device" => {
                    println!("phone connected: {serial}");
                    return serial;
                }
                "unauthorized" => saw_unauthorized = true,
                other => println!("phone {serial}: {other}"),
            }
        }
        if saw_unauthorized {
            println!("phone is not authorized - accept the USB debugging prompt on it");
        }
        sleep(Duration::from_secs(2));
    }
}

fn ensure_forward() {
    let local = format!("tcp:{LOCAL_PORT}");
    let remote = format!("tcp:{RTSP_PORT}");
    match Command::new("adb").args(["forward", &local, &remote]).output() {
        Ok(out) if out.status.success() => {
            println!("adb forward {local} -> {remote} ready")
        }
        Ok(out) => eprintln!(
            "adb forward failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => eprintln!("could not run adb: {err}"),
    }
}

fn check_video_devices(screen: bool, camera: bool) {
    for (enabled, path) in [(screen, VIDEO_SCREEN), (camera, VIDEO_CAMERA)] {
        if enabled && !Path::new(path).exists() {
            eprintln!("warning: {path} is missing - load v4l2loopback first (see README)");
        }
    }
}

fn print_help() {
    println!(
        "phone-connect - keep the phone connected to the OBS pipelines\n\
         \n\
         Usage: phone-connect [options]\n\
         \n\
         Options:\n\
         \x20 --screen-only   only mirror the screen (scrcpy -> {VIDEO_SCREEN})\n\
         \x20 --camera-only   only stream the camera (ffmpeg -> {VIDEO_CAMERA})\n\
         \x20 -h, --help      show this help\n\
         \n\
         Waits for an authorized adb device, re-creates the adb forward for the\n\
         camera RTSP feed and restarts a stream whenever it exits."
    );
}

fn main() {
    let mut screen = true;
    let mut camera = true;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--screen-only" => camera = false,
            "--camera-only" => screen = false,
            "-h" | "--help" => {
                print_help();
                return;
            }
            other => {
                eprintln!("unknown argument: {other}\n");
                print_help();
                std::process::exit(2);
            }
        }
    }
    if !screen && !camera {
        print_help();
        return;
    }

    check_video_devices(screen, camera);

    let mut jobs = Vec::new();
    if screen {
        jobs.push(Job::new(
            "screen",
            "scrcpy",
            vec![
                format!("--v4l2-sink={VIDEO_SCREEN}"),
                "--stay-awake".into(),
                "--no-video-playback".into(),
                "--audio-source=mic".into(),
                "--max-size=1920".into(),
            ],
        ));
    }
    if camera {
        jobs.push(Job::new(
            "camera",
            "ffmpeg",
            vec![
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-fflags".into(),
                "nobuffer".into(),
                "-flags".into(),
                "low_delay".into(),
                "-rtsp_transport".into(),
                "tcp".into(),
                "-i".into(),
                format!("rtsp://127.0.0.1:{LOCAL_PORT}/camera"),
                "-f".into(),
                "v4l2".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                VIDEO_CAMERA.into(),
            ],
        ));
    }

    loop {
        if jobs.iter().any(|job| !job.running()) {
            wait_for_device();
            if camera {
                ensure_forward();
            }
            for job in jobs.iter_mut().filter(|job| !job.running()) {
                job.spawn();
            }
            sleep(Duration::from_secs(2));
        }
        sleep(Duration::from_secs(1));
        for job in jobs.iter_mut() {
            job.poll();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_devices;

    #[test]
    fn parses_adb_devices_output() {
        let output = "List of devices attached\n\
                      RR8R601HY6K\tdevice usb:1-4 product:a32xx\n\
                      EMULATOR01\tunauthorized\n\
                      \n";
        let devices = parse_devices(output);
        assert_eq!(
            devices,
            vec![
                ("RR8R601HY6K".to_string(), "device".to_string()),
                ("EMULATOR01".to_string(), "unauthorized".to_string()),
            ]
        );
    }

    #[test]
    fn ignores_empty_output() {
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }
}
