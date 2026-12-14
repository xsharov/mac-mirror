use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::{Value, json};

pub(crate) mod wifi;

macro_rules! metrics {
    ($name:ident, $($(#[$attribute:meta])* $variant:ident => $label:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        #[repr(usize)]
        pub enum $name { $($(#[$attribute])* $variant),+ }
        impl $name { const NAMES: &[&str] = &[$($label),+]; }
    };
}

metrics!(Counter,
    Captured => "captured", CaptureBackendDrops => "captureBackendDrops", UdpQueued => "udpQueued", UdpSent => "udpSent",
    UdpReceived => "udpReceived", UdpInvalid => "udpInvalid", UdpRejected => "udpRejected",
    UdpOutOfOrder => "udpOutOfOrder", UdpSequenceJumps => "udpSequenceJumps",
    MotionIntervals => "motionIntervals",
    MotionDelayed8ms => "motionDelayed8ms", MotionDelayed16ms => "motionDelayed16ms",
    ReliableReceived => "reliableReceived", EmulationQueued => "emulationQueued",
    EmulationApplied => "emulationApplied", EmulationErrors => "emulationErrors",
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    MotionCoalesced => "motionCoalesced",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MotionPosts => "motionPosts",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MotionPredicted => "motionPredicted",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MotionCorrected => "motionCorrected",
    #[cfg_attr(not(windows), allow(dead_code))]
    BluetoothSent => "bluetoothSent",
    #[cfg_attr(not(windows), allow(dead_code))]
    BluetoothKeysSent => "bluetoothKeysSent",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BluetoothKeysFirst => "bluetoothKeysFirst",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BluetoothReceived => "bluetoothReceived",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BluetoothApplied => "bluetoothApplied",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BluetoothCovered => "bluetoothCovered",
    UdpSendErrors => "udpSendErrors", EventsDropped => "diagnosticEventsDropped",
);
metrics!(Timing,
    CaptureQueue => "captureQueue", UdpSendQueue => "udpSendQueue",
    UdpSendCall => "udpSendCall",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    UdpKernelWait => "udpKernelWait",
    NetworkQueue => "networkQueue", EmulationQueue => "emulationQueue",
    MotionSourceGap => "motionSourceGap", MotionArrivalGap => "motionArrivalGap",
    MotionExcessDelay => "motionExcessDelay",
    KeyDeliveryExcess => "keyDeliveryExcess",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MotionPostGap => "motionPostGap",
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    MotionPlayout => "motionPlayout",
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    MotionDeadlineLate => "motionDeadlineLate",
    RuntimeLate => "runtimeLate", EngineNetwork => "engineNetwork",
    EngineCapture => "engineCapture", Commands => "commands",
    Clipboard => "clipboard", FileBridge => "fileBridge",
    Platform => "platform", Heartbeat => "heartbeat", EmulationCall => "emulationCall",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    PointerSample => "pointerSample",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    PointerPost => "pointerPost",
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    DisplayRefresh => "displayRefresh", ControlWrite => "controlWrite",
);
metrics!(Gauge,
    Capture => "capturePending", UdpSend => "udpSendPending",
    Network => "networkPending", Emulation => "emulationPending",
);

struct Metrics {
    origin: Instant,
    counters: Vec<AtomicU64>,
    maxima: Vec<AtomicU64>,
    gauges: Vec<AtomicU64>,
    active: Vec<AtomicU64>,
    active_counts: Vec<AtomicU64>,
    observers: Mutex<Vec<QueueObserver>>,
}

type QueueObserver = (usize, Box<dyn Fn() -> usize + Send + Sync>);

static METRICS: OnceLock<Metrics> = OnceLock::new();
static EVENTS: OnceLock<SyncSender<Value>> = OnceLock::new();
static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
const HISTORY_LIMIT: usize = 1200;
const LOG_LIMIT: u64 = 8 * 1024 * 1024;

fn metrics() -> &'static Metrics {
    METRICS.get_or_init(|| {
        let zeros = |n| (0..n).map(|_| AtomicU64::new(0)).collect();
        Metrics {
            origin: Instant::now(),
            counters: zeros(Counter::NAMES.len()),
            maxima: zeros(Timing::NAMES.len()),
            gauges: zeros(Gauge::NAMES.len()),
            active: zeros(Timing::NAMES.len()),
            active_counts: zeros(Timing::NAMES.len()),
            observers: Mutex::default(),
        }
    })
}

#[derive(Default)]
struct History {
    records: VecDeque<Value>,
    latest: Value,
    wifi_check: Option<wifi::Check>,
    directory: Option<PathBuf>,
    file_error: Option<String>,
}

impl History {
    fn push(&mut self, value: Value) {
        if self.records.len() == HISTORY_LIMIT {
            self.records.pop_front();
        }
        self.records.push_back(value);
    }
}

fn history() -> &'static Mutex<History> {
    HISTORY.get_or_init(Mutex::default)
}

pub fn count(counter: Counter) {
    metrics().counters[counter as usize].fetch_add(1, Ordering::Relaxed);
}

pub fn gauge(gauge: Gauge, value: usize) {
    metrics().gauges[gauge as usize].store(value as u64, Ordering::Relaxed);
}

pub fn observe_queue(gauge: Gauge, observer: impl Fn() -> usize + Send + Sync + 'static) {
    let mut observers = metrics()
        .observers
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    observers.retain(|(index, _)| *index != gauge as usize);
    observers.push((gauge as usize, Box::new(observer)));
}

pub fn pending(gauge: Gauge, change: i64) {
    let _ = metrics().gauges[gauge as usize].fetch_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |value| {
            Some(if change >= 0 {
                value.saturating_add(change as u64)
            } else {
                value.saturating_sub(change.unsigned_abs())
            })
        },
    );
}

#[derive(Debug)]
pub struct Queued<T> {
    pub value: T,
    pub at: Instant,
}

impl<T> Queued<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            at: Instant::now(),
        }
    }
}

pub fn elapsed(timing: Timing, duration: Duration) {
    metrics().maxima[timing as usize].fetch_max(
        duration.as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}

pub struct Span {
    timing: Timing,
    start: Instant,
}

impl Span {
    pub fn new(timing: Timing) -> Self {
        let stats = metrics();
        if stats.active_counts[timing as usize].fetch_add(1, Ordering::Relaxed) == 0 {
            stats.active[timing as usize].store(
                stats.origin.elapsed().as_micros() as u64 + 1,
                Ordering::Relaxed,
            );
        }
        Self {
            timing,
            start: Instant::now(),
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        elapsed(self.timing, self.start.elapsed());
        let stats = metrics();
        if stats.active_counts[self.timing as usize].fetch_sub(1, Ordering::Relaxed) == 1 {
            stats.active[self.timing as usize].store(0, Ordering::Relaxed);
        }
    }
}

pub fn event(stage: &'static str, fields: Value) {
    if let Some(tx) = EVENTS.get()
        && tx
            .try_send(json!({
                "kind":"event", "atMs":metrics().origin.elapsed().as_millis(),
                "unixMs":unix_ms(), "stage":stage, "fields":fields,
            }))
            .is_err()
    {
        count(Counter::EventsDropped);
    }
}

pub fn initialize(directory: PathBuf) {
    let (tx, rx) = mpsc::sync_channel(256);
    if EVENTS.set(tx).is_err() {
        return;
    }
    metrics();
    if log::set_logger(&CAPTURE_LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
    history()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .directory = Some(directory.clone());
    let worker = thread::Builder::new().name("input-diagnostics".into()).spawn(move || {
        let mut log = LogFile::new(directory);
        record(&mut log, json!({"kind":"session", "version":env!("CARGO_PKG_VERSION"),
            "platform":std::env::consts::OS, "pid":std::process::id(), "unixMs":unix_ms(),
            "sequenceNote":"UDP and reliable input share sequence numbers; UDP sequence jumps are not packet-loss counts."}));
        let mut previous = vec![0; Counter::NAMES.len()];
        let mut last = Instant::now();
        loop {
            if let Ok(value) = rx.recv_timeout(Duration::from_secs(1).saturating_sub(last.elapsed())) { record(&mut log, value); }
            if last.elapsed() >= Duration::from_secs(1) {
                let sample = sample(&mut previous, last.elapsed());
                history().lock().unwrap_or_else(|error| error.into_inner()).latest = sample.clone();
                record(&mut log, sample);
                last = Instant::now();
            }
        }
    });
    if let Err(error) = worker {
        history()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file_error = Some(format!("could not start diagnostics worker: {error}"));
    }
}

struct CaptureLogger;
static CAPTURE_LOGGER: CaptureLogger = CaptureLogger;

impl log::Log for CaptureLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn && metadata.target().starts_with("input_capture")
    }
    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = record.args().to_string();
        if capture_backpressure(&message) {
            count(Counter::CaptureBackendDrops);
        } else {
            event(
                "capture.backend_warning",
                json!({"target":record.target(), "level":record.level().as_str()}),
            );
        }
    }
    fn flush(&self) {}
}

fn capture_backpressure(message: &str) -> bool {
    message.contains("no available capacity")
        || (message.contains("channel") && message.contains("full"))
}

fn sample(previous: &mut [u64], interval: Duration) -> Value {
    let stats = metrics();
    for (index, observe) in stats
        .observers
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
    {
        stats.gauges[*index].store(observe() as u64, Ordering::Relaxed);
    }
    let mut totals = BTreeMap::new();
    let mut counters = BTreeMap::new();
    for (index, name) in Counter::NAMES.iter().enumerate() {
        let total = stats.counters[index].load(Ordering::Relaxed);
        counters.insert(*name, total.saturating_sub(previous[index]));
        totals.insert(*name, total);
        previous[index] = total;
    }
    let now = stats.origin.elapsed().as_micros() as u64;
    let mut max_us = BTreeMap::new();
    let mut active_us = BTreeMap::new();
    for (index, name) in Timing::NAMES.iter().enumerate() {
        max_us.insert(*name, stats.maxima[index].swap(0, Ordering::Relaxed));
        let start = stats.active[index].load(Ordering::Relaxed);
        if start != 0 {
            active_us.insert(*name, now.saturating_sub(start - 1));
        }
    }
    let gauges: BTreeMap<_, _> = Gauge::NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| (*name, stats.gauges[index].load(Ordering::Relaxed)))
        .collect();
    json!({"kind":"sample", "atMs":now / 1000, "unixMs":unix_ms(), "intervalMs":interval.as_millis(),
        "counters":counters, "totals":totals, "maxUs":max_us, "activeUs":active_us, "queues":gauges})
}

fn record(log: &mut LogFile, value: Value) {
    history()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(value.clone());
    if let Err(error) = log.write(&value) {
        history()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file_error = Some(error.to_string());
    }
}

struct LogFile {
    directory: PathBuf,
    file: Option<std::fs::File>,
    bytes: u64,
}

impl LogFile {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            file: None,
            bytes: 0,
        }
    }
    fn write(&mut self, value: &Value) -> std::io::Result<()> {
        let path = self.directory.join("input-diagnostics.jsonl");
        if self.file.is_none() {
            fs::create_dir_all(&self.directory)?;
            self.bytes = fs::metadata(&path).map_or(0, |metadata| metadata.len());
            self.file = Some(OpenOptions::new().create(true).append(true).open(&path)?);
        }
        if self.bytes >= LOG_LIMIT {
            self.file.take();
            let previous = self.directory.join("input-diagnostics.previous.jsonl");
            if previous.exists() {
                fs::remove_file(&previous)?;
            }
            fs::rename(&path, previous)?;
            self.bytes = 0;
            self.file = Some(OpenOptions::new().create(true).append(true).open(&path)?);
        }
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        self.file.as_mut().unwrap().write_all(&bytes)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    version: &'static str,
    platform: &'static str,
    directory: String,
    latest: Value,
    file_error: Option<String>,
}

#[tauri::command]
pub fn get_input_diagnostics() -> Status {
    let history = history().lock().unwrap_or_else(|error| error.into_inner());
    Status {
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        directory: history
            .directory
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        latest: history.latest.clone(),
        file_error: history.file_error.clone(),
    }
}

#[tauri::command]
pub async fn save_input_diagnostics() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (directory, records, wifi_check) = {
            let history = history().lock().map_err(|_| "diagnostics lock is poisoned")?;
            (history.directory.clone().ok_or("diagnostics directory is unavailable")?, history.records.clone(), history.wifi_check.clone())
        };
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let path = directory.join(format!("input-report-{}-{}.json", unix_ms(), std::process::id()));
        let report = json!({"version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS,
            "savedUnixMs":unix_ms(), "uptimeMs":metrics().origin.elapsed().as_millis(),
            "sequenceNote":"Sequence jumps include reliable input; they do not directly measure UDP loss.","records":records,
            "wifiCheck":wifi_check});
        fs::write(&path, serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
        Ok(path.display().to_string())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn open_input_diagnostics_folder() -> Result<(), String> {
    let directory = history()
        .lock()
        .map_err(|_| "diagnostics lock is poisoned")?
        .directory
        .clone()
        .ok_or("diagnostics directory is unavailable")?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(directory)
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backend_capacity_warning_is_counted_without_saving_its_message() {
        assert!(capture_backpressure("e: no available capacity"));
        assert!(capture_backpressure("channel is full"));
        assert!(!capture_backpressure("channel closed"));
    }

    #[test]
    fn queue_observer_reports_backlog_while_consumer_is_idle() {
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let watched = tx.clone();
        observe_queue(Gauge::Network, move || {
            watched.max_capacity() - watched.capacity()
        });
        tx.try_send(1).unwrap();
        tx.try_send(2).unwrap();
        let sample = sample(&mut vec![0; Counter::NAMES.len()], Duration::from_secs(1));
        assert_eq!(sample["queues"]["networkPending"], 2);
    }
    #[test]
    fn history_remains_bounded() {
        let mut history = History::default();
        for n in 0..HISTORY_LIMIT + 50 {
            history.push(json!(n));
        }
        assert_eq!(history.records.len(), HISTORY_LIMIT);
        assert_eq!(history.records.front(), Some(&json!(50)));
    }
    #[test]
    fn log_rotation_preserves_one_previous_file() {
        let directory = tempfile::tempdir().unwrap();
        let mut log = LogFile::new(directory.path().to_path_buf());
        log.write(&json!({"first":true})).unwrap();
        log.bytes = LOG_LIMIT;
        log.write(&json!({"second":true})).unwrap();
        assert!(
            fs::read_to_string(directory.path().join("input-diagnostics.previous.jsonl"))
                .unwrap()
                .contains("first")
        );
        assert!(
            fs::read_to_string(directory.path().join("input-diagnostics.jsonl"))
                .unwrap()
                .contains("second")
        );
    }
}
