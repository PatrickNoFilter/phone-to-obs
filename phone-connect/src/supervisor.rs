//! Supervisor: keeps the phone connected to the OBS v4l2 pipelines.
//!
//! The supervisor waits for an authorized adb device (so it reconnects after a
//! cable pull, a phone reboot or a lost authorization), re-creates the adb
//! forward used by the camera feed, and restarts any stream process that dies.
//!
//!   screen:  scrcpy           -> /dev/video10 (+ phone mic into PulseAudio)
//!   camera:  ffmpeg (RTSP/TCP) -> /dev/video11

use std::env;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

pub const VIDEO_SCREEN: &str = "/dev/video10";
pub const VIDEO_CAMERA: &str = "/dev/video11";
const RTSP_PORT: &str = "8554";
const LOCAL_PORT: &str = "8555";

#[derive(Clone, Copy)]
pub struct Options {
    pub screen: bool,
    pub camera: bool,
    /// Stop background services and kill processes holding the video devices.
    pub takeover: bool,
}

pub enum Event {
    Status(String),
    Log(String),
}

type Tx = Sender<Event>;

fn log(tx: &Tx, message: impl Into<String>) {
    let _ = tx.send(Event::Log(message.into()));
}

fn status(tx: &Tx, message: impl Into<String>) {
    let _ = tx.send(Event::Status(message.into()));
}

/// Sleep that returns `true` when the supervisor was asked to stop.
fn sleep_or_stop(stop: &AtomicBool, duration: Duration) -> bool {
    let step = Duration::from_millis(100);
    let mut slept = Duration::ZERO;
    while slept < duration {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        sleep(step.min(duration - slept));
        slept += step;
    }
    stop.load(Ordering::SeqCst)
}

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

    fn spawn(&mut self, tx: &Tx) {
        log(tx, format!("[{}] starting {}", self.name, self.program));
        match Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(mut child) => {
                // Forward the child's output to the UI log instead of losing it
                // in a GUI launch where there is no terminal.
                for stream in [
                    child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                    child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                ]
                .into_iter()
                .flatten()
                {
                    let name = self.name;
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        for line in BufReader::new(stream).lines().map_while(Result::ok) {
                            log(&tx, format!("[{name}] {line}"));
                        }
                    });
                }
                self.child = Some(child);
            }
            Err(err) => log(
                tx,
                format!("[{}] failed to start {}: {err}", self.name, self.program),
            ),
        }
    }

    fn poll(&mut self, tx: &Tx) {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(code)) => {
                    log(tx, format!("[{}] exited ({code})", self.name));
                    self.child = None;
                }
                Ok(None) => {}
                Err(err) => {
                    log(tx, format!("[{}] could not check process: {err}", self.name));
                    self.child = None;
                }
            }
        }
    }

    fn running(&self) -> bool {
        self.child.is_some()
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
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

fn wait_for_device(tx: &Tx, stop: &AtomicBool) -> bool {
    status(tx, "Waiting for phone...");
    log(tx, "waiting for the phone (USB debugging)...");
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let _ = Command::new("adb").arg("start-server").output();
        let mut unauthorized = false;
        for (serial, state) in adb_devices() {
            match state.as_str() {
                "device" => {
                    status(tx, "Phone connected");
                    log(tx, format!("phone connected: {serial}"));
                    return true;
                }
                "unauthorized" => unauthorized = true,
                other => log(tx, format!("phone {serial}: {other}")),
            }
        }
        if unauthorized {
            log(tx, "phone is not authorized - accept the USB debugging prompt on it");
        }
        if sleep_or_stop(stop, Duration::from_secs(2)) {
            return false;
        }
    }
}

fn ensure_forward(tx: &Tx) {
    let local = format!("tcp:{LOCAL_PORT}");
    let remote = format!("tcp:{RTSP_PORT}");
    match Command::new("adb").args(["forward", &local, &remote]).output() {
        Ok(out) if out.status.success() => {
            log(tx, format!("adb forward {local} -> {remote} ready"));
        }
        Ok(out) => log(
            tx,
            format!(
                "adb forward failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ),
        Err(err) => log(tx, format!("could not run adb: {err}")),
    }
}

fn build_jobs(options: Options) -> Vec<Job> {
    let mut jobs = Vec::new();
    if options.screen {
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
    if options.camera {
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
    jobs
}

fn background_services_active() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "phone-stream", "phone-camera"])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|line| line.trim() == "active")
        })
        .unwrap_or(false)
}

/// Processes that have `device` open, as (pid, name).
fn device_holders(device: &str) -> Vec<(u32, String)> {
    let Ok(target) = std::fs::canonicalize(device) else {
        return Vec::new();
    };
    let mut holders = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue; // not our process or kernel thread
        };
        let holds = fds.flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .map(|link| link == target)
                .unwrap_or(false)
        });
        if holds {
            let name = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .unwrap_or_default()
                .trim()
                .to_string();
            holders.push((pid, name));
        }
    }
    holders.sort();
    holders.dedup();
    holders
}

/// Stop the systemd pipelines and kill anything holding the video devices.
/// OBS counts as a holder: as a reader it blocks the loopback writer.
fn release_devices(tx: &Tx, options: Options) {
    if background_services_active() {
        log(tx, "stopping background services phone-stream/phone-camera");
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "phone-stream", "phone-camera"])
            .output();
        sleep(Duration::from_secs(1));
    }

    let own_pid = std::process::id();
    let mut victims = Vec::new();
    for device in [
        options.screen.then_some(VIDEO_SCREEN),
        options.camera.then_some(VIDEO_CAMERA),
    ]
    .into_iter()
    .flatten()
    {
        for (pid, name) in device_holders(device) {
            if pid != own_pid {
                log(tx, format!("stopping {name} (pid {pid}) holding {device}"));
                let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
                victims.push(pid);
            }
        }
    }
    if !victims.is_empty() {
        sleep(Duration::from_millis(800));
        for pid in victims {
            if Path::new(&format!("/proc/{pid}")).exists() {
                log(tx, format!("force killing pid {pid}"));
                let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
        }
        sleep(Duration::from_millis(300));
    }
}

/// Index of the phone_obs null sink, creating it if needed.
fn ensure_phone_sink(tx: &Tx) -> Option<u32> {
    let find = || -> Option<u32> {
        let out = Command::new("pactl").args(["list", "short", "sinks"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let mut fields = line.split('\t');
            if let (Some(index), Some(name)) = (fields.next(), fields.next()) {
                if name == "phone_obs" {
                    return index.parse().ok();
                }
            }
        }
        None
    };
    if let Some(index) = find() {
        return Some(index);
    }
    log(tx, "creating phone_obs audio sink");
    let _ = Command::new("pactl")
        .args([
            "load-module",
            "module-null-sink",
            "sink_name=phone_obs",
            "sink_properties=device.description=PhoneMic",
        ])
        .output();
    sleep(Duration::from_millis(300));
    find()
}

/// Parse `pactl list sink-inputs` into (sink-input index, sink index, application name).
fn parse_sink_inputs(text: &str) -> Vec<(u32, u32, String)> {
    let mut inputs = Vec::new();
    let mut current: Option<u32> = None;
    let mut sink: Option<u32> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Sink Input #") {
            current = rest.parse().ok();
            sink = None;
        } else if let Some(rest) = line.strip_prefix("Sink: ") {
            sink = rest.parse().ok();
        } else if let Some(rest) = line.strip_prefix("application.name = ") {
            if let (Some(index), Some(sink)) = (current, sink) {
                inputs.push((index, sink, rest.trim_matches('"').to_string()));
            }
        }
    }
    inputs
}

/// Move scrcpy's audio stream into the phone_obs sink so OBS can capture it.
fn route_phone_mic(tx: &Tx, target_sink: u32) {
    for _ in 0..25 {
        let Ok(out) = Command::new("pactl").args(["list", "sink-inputs"]).output() else {
            return;
        };
        let inputs = parse_sink_inputs(&String::from_utf8_lossy(&out.stdout));
        if let Some((index, sink, _)) = inputs.iter().find(|(_, _, name)| name == "scrcpy") {
            if *sink != target_sink {
                log(tx, format!("routing scrcpy audio (sink-input {index}) to phone_obs"));
                let _ = Command::new("pactl")
                    .args([
                        "move-sink-input",
                        &index.to_string(),
                        &target_sink.to_string(),
                    ])
                    .status();
            }
            return;
        }
        sleep(Duration::from_millis(200));
    }
    log(tx, "could not find the scrcpy audio stream to route into phone_obs");
}

fn run(options: Options, stop: &AtomicBool, tx: &Tx) {
    for (enabled, path) in [
        (options.screen, VIDEO_SCREEN),
        (options.camera, VIDEO_CAMERA),
    ] {
        if enabled && !Path::new(path).exists() {
            log(
                tx,
                format!("warning: {path} is missing - load v4l2loopback first (see README)"),
            );
        }
    }

    let mut jobs = build_jobs(options);
    if options.takeover {
        release_devices(tx, options);
    }
    let mut backoff = Duration::from_secs(1);
    let mut stable_since = None;
    let mut warned_services = false;
    while !stop.load(Ordering::SeqCst) {
        if jobs.iter().any(|job| !job.running()) {
            stable_since = None;
            if !options.takeover && !warned_services && background_services_active() {
                log(
                    tx,
                    "background services are active and hold the video devices - \
                     stop them: systemctl --user stop phone-stream phone-camera",
                );
                warned_services = true;
            }
            if !wait_for_device(tx, stop) {
                break;
            }
            if options.camera {
                ensure_forward(tx);
            }
            for job in jobs.iter_mut().filter(|job| !job.running()) {
                job.spawn(tx);
            }
            if options.screen {
                if let Some(sink) = ensure_phone_sink(tx) {
                    route_phone_mic(tx, sink);
                }
            }
            if sleep_or_stop(stop, backoff) {
                break;
            }
            backoff = (backoff * 2).min(Duration::from_secs(30));
        } else {
            let since = *stable_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() > Duration::from_secs(20) {
                backoff = Duration::from_secs(1);
            }
        }
        if sleep_or_stop(stop, Duration::from_secs(1)) {
            break;
        }
        for job in jobs.iter_mut() {
            job.poll(tx);
        }
    }
    for job in jobs.iter_mut() {
        job.kill();
    }
    status(tx, "Stopped");
    log(tx, "supervisor stopped");
}

/// Handle to a running supervisor thread.
pub struct Controller {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Controller {
    pub fn start(options: Options, tx: Tx) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_tx = tx.clone();
        let handle = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(options, &thread_stop, &thread_tx)
            }));
            if result.is_err() {
                log(&thread_tx, "supervisor crashed unexpectedly");
                status(&thread_tx, "Stopped");
            }
        });
        Self { stop, handle: Some(handle) }
    }

    /// Ask the supervisor to stop. The thread reports `Event::Status("Stopped")`
    /// when its children are gone.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn parse_options(args: &[String]) -> Options {
    let mut options = Options { screen: true, camera: true, takeover: true };
    for arg in args {
        match arg.as_str() {
            "--screen-only" => options.camera = false,
            "--camera-only" => options.screen = false,
            "--no-takeover" => options.takeover = false,
            _ => {}
        }
    }
    options
}

pub fn print_help() {
    println!(
        "phone-connect - keep the phone connected to the OBS pipelines\n\
         \n\
         Usage: phone-connect [options]\n\
         \n\
         Without options the GTK window opens.\n\
         \n\
         Options:\n\
         \x20 --headless      run the supervisor in the terminal (no window)\n\
         \x20 --screen-only   only mirror the screen (scrcpy -> {VIDEO_SCREEN})\n\
         \x20 --camera-only   only stream the camera (ffmpeg -> {VIDEO_CAMERA})\n\
         \x20 --no-takeover   do not stop services or kill processes holding the devices\n\
         \x20 -h, --help      show this help\n\
         \n\
         Waits for an authorized adb device, re-creates the adb forward for the\n\
         camera RTSP feed and restarts a stream whenever it exits."
    );
}

/// Terminal mode: run the supervisor and print its events until killed.
pub fn run_cli(args: &[String]) {
    let options = parse_options(args);
    let (tx, rx) = std::sync::mpsc::channel();
    let _controller = Controller::start(options, tx);
    for event in rx {
        match event {
            Event::Status(text) => println!("== {text}"),
            Event::Log(text) => println!("{text}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_devices, parse_sink_inputs};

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

    #[test]
    fn parses_sink_inputs() {
        let text = "Sink Input #89\n\
                    \tSink: 0\n\
                    \tMute: no\n\
                    \t\tapplication.name = \"scrcpy\"\n\
                    Sink Input #90\n\
                    \tSink: 1\n\
                    \t\tapplication.name = \"Celluloid\"\n";
        assert_eq!(
            parse_sink_inputs(text),
            vec![
                (89, 0, "scrcpy".to_string()),
                (90, 1, "Celluloid".to_string()),
            ]
        );
    }
}
