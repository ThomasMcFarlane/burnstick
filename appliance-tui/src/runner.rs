use crate::config::{
    is_valid_machine_hash, is_valid_run_id, ActiveRunPlan, RunPhase, TestTool, ToolConfig,
};
use crate::hardware::{
    capture_hardware_txt, compute_target_ram_mb, read_edac_counters, write_machine_json,
    ComponentInventory, HardwareInfo, SystemTelemetry, TelemetrySampler,
};
use crate::time_util::{utc_iso8601_now, utc_run_id_now};
use crate::uefi::{clear_bootnext, execute_power_action, MemtestResult, PowerAction};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Longest time that a crash can remove from a stage log.
const LOG_SYNC_INTERVAL: Duration = Duration::from_secs(1);
/// Time that a stopped tool gets to exit before SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// Time that the final report stays on screen before `POWEROFF_ON_COMPLETE` acts.
pub const REPORT_HOLD: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageResult {
    pub name: String,
    pub status: String,
    pub exit_code: i32,
    pub duration_secs: u64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub machine_hash: String,
    pub status: String,
    pub profile: String,
    pub after_memtest: bool,
    pub stages: Vec<StageResult>,
    pub failed_cores: Vec<u32>,
    pub edac_ce_count: u64,
    pub edac_ue_count: u64,
    pub mce_errors: u64,
    pub kernel_hw_errors: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memtest86plus: Option<MemtestResult>,
    #[serde(default)]
    pub components: ComponentInventory,
}

#[derive(Debug, Clone)]
pub enum RunnerEvent {
    StageStarted {
        tool: TestTool,
        target_secs: u64,
    },
    LogLine {
        tool: TestTool,
        line: String,
    },
    StageFinished {
        tool: TestTool,
        status: String,
        duration_secs: u64,
        detail: String,
    },
    Telemetry(Box<SystemTelemetry>),
    RunFinished {
        summary: Box<RunSummary>,
        fault_domain: String,
        run_dir_rel: String,
    },
}

pub struct RunRequest {
    pub burnlog_dir: PathBuf,
    pub efivars_dir: PathBuf,
    pub hw: HardwareInfo,
    pub run_id: String,
    pub profile: String,
    pub tools: Vec<ToolConfig>,
    pub memtest_result: Option<MemtestResult>,
    pub headless_log: bool,
    /// Set by the UI to stop the current tool and skip the remaining stages.
    pub abort: Arc<AtomicBool>,
    pub poweroff_on_complete: bool,
    /// RAM-backed directory for tools that must not run from the USB stick.
    pub scratch_dir: PathBuf,
}

pub fn classify_fault_domain(
    overall_status: &str,
    ram_failed: bool,
    yc_failed: bool,
    cpu_failed: bool,
    per_core_failed: bool,
    edac_ue: u64,
    mce_errors: u64,
) -> &'static str {
    if overall_status == "PASS" {
        return "NONE (Hardware Healthy)";
    }
    if (ram_failed || edac_ue > 0) && !cpu_failed && !per_core_failed && !yc_failed {
        "RAM DIMM / Memory Stick"
    } else if per_core_failed && !ram_failed && edac_ue == 0 {
        "Single CPU Core"
    } else if yc_failed
        || (ram_failed && (cpu_failed || mce_errors > 0))
        || (cpu_failed && mce_errors > 0)
    {
        "CPU IMC / Motherboard / Power"
    } else if cpu_failed {
        "Single CPU Core"
    } else {
        "Unclassified Hardware Failure"
    }
}

pub fn count_dmesg_patterns(dmesg_text: &str) -> (u64, u64) {
    let mut mce = 0u64;
    let mut hw = 0u64;
    for line in dmesg_text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("machine check events logged") || lower.contains("mce: [hardware error]")
        {
            mce += 1;
        }
        if lower.contains("bad page state")
            || lower.contains("hardware error")
            || lower.contains("kernel panic")
            || (lower.contains("edac") && lower.contains(" ue"))
        {
            hw += 1;
        }
    }
    (mce, hw)
}

/// Fault text for the verdicts that `classify_fault_domain` cannot blame on hardware.
fn describe_fault(status: &str, fails: &StageFailures, edac_ue: u64, mce: u64, hw: u64) -> String {
    let hardware_evidence =
        fails.ram || fails.yc || fails.cpu || fails.per_core || edac_ue > 0 || mce > 0 || hw > 0;
    match status {
        "INCONCLUSIVE" => "NONE DETECTED (MemTest86+ result missing)".to_string(),
        "ABORTED" => "NONE DETECTED (run aborted)".to_string(),
        "FAIL" if fails.setup && !hardware_evidence => {
            "NOT CLASSIFIED (a test tool is missing or did not run)".to_string()
        }
        _ => classify_fault_domain(
            status,
            fails.ram,
            fails.yc,
            fails.cpu,
            fails.per_core,
            edac_ue,
            mce,
        )
        .to_string(),
    }
}

/// Return the kernel log lines in `after` that were not in `before`. The ring buffer can drop
/// old lines between the two reads.
pub fn new_dmesg_lines<'a>(before: &str, after: &'a str) -> &'a str {
    if let Some(rest) = after.strip_prefix(before) {
        return rest;
    }
    let Some(marker) = before.lines().rev().find(|l| !l.trim().is_empty()) else {
        return after;
    };
    let mut end = 0;
    let mut start = 0;
    for line in after.split_inclusive('\n') {
        end += line.len();
        if line.trim_end_matches('\n') == marker {
            start = end;
        }
    }
    &after[start..]
}

/// Kernel errors since the start of the run. Call `update` after every stage, so that a full
/// ring buffer loses as little as possible.
struct KernelErrors {
    seen: String,
    mce: u64,
    hw: u64,
}

impl KernelErrors {
    fn since(baseline: String) -> Self {
        Self {
            seen: baseline,
            mce: 0,
            hw: 0,
        }
    }

    fn update(&mut self, dmesg: String) {
        let (mce, hw) = count_dmesg_patterns(new_dmesg_lines(&self.seen, &dmesg));
        self.mce += mce;
        self.hw += hw;
        self.seen = dmesg;
    }
}

fn read_dmesg() -> String {
    Command::new("dmesg")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn command_exists(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(bin).is_file()))
}

fn emit(tx: Option<&Sender<RunnerEvent>>, event: RunnerEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(event);
    }
}

fn log_headless(enabled: bool, msg: &str) {
    if enabled {
        println!("[burnstick {}] {msg}", utc_iso8601_now());
    }
}

/// Flush the filesystem that holds `dir`, without waiting for the other disks.
fn sync_filesystem(dir: &Path) {
    if let Ok(file) = File::open(dir) {
        // SAFETY: `file` keeps the descriptor open for the whole call.
        unsafe { libc::syncfs(file.as_raw_fd()) };
    }
}

/// Remove terminal colour codes and keep the text after the last carriage return.
fn clean_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.trim_end_matches('\r').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' if chars.peek() == Some(&'[') => {
                chars.next();
                // A CSI sequence ends at the first byte in `@`..`~`.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            '\r' => out.clear(),
            _ => out.push(c),
        }
    }
    out
}

/// One buffered writer for a stage log, shared by the stdout and stderr readers.
struct StageLog {
    writer: Mutex<Option<BufWriter<File>>>,
    disk: Option<File>,
    dirty: AtomicBool,
    urgent: AtomicBool,
}

impl StageLog {
    fn open(path: &Path, append: bool) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(path)
            .ok();
        Self {
            disk: file.as_ref().and_then(|f| f.try_clone().ok()),
            writer: Mutex::new(file.map(BufWriter::new)),
            dirty: AtomicBool::new(false),
            urgent: AtomicBool::new(false),
        }
    }

    fn write_line(&self, line: &str) {
        if let Ok(mut guard) = self.writer.lock() {
            if let Some(writer) = guard.as_mut() {
                let _ = writeln!(writer, "{line}");
            }
        }
        self.dirty.store(true, Ordering::Release);
        let lower = line.to_ascii_lowercase();
        if ["error", "fail", "miscompare"]
            .iter()
            .any(|word| lower.contains(word))
        {
            self.urgent.store(true, Ordering::Release);
        }
    }

    /// Write buffered lines to the disk. The slow part runs without the lock, so the readers
    /// keep draining the tool's pipes.
    fn sync(&self) {
        self.urgent.store(false, Ordering::Release);
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut guard) = self.writer.lock() {
            if let Some(writer) = guard.as_mut() {
                let _ = writer.flush();
            }
        }
        if let Some(disk) = &self.disk {
            let _ = disk.sync_data();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunEnd {
    Exited(i32),
    TimedOut,
    Aborted,
}

#[derive(Debug, Clone, Copy)]
struct ToolRun {
    end: RunEnd,
    secs: u64,
}

impl ToolRun {
    fn passed(&self) -> bool {
        self.end == RunEnd::Exited(0)
    }

    fn exit_code(&self) -> i32 {
        match self.end {
            RunEnd::Exited(code) => code,
            RunEnd::TimedOut => 124,
            RunEnd::Aborted => 130,
        }
    }

    fn failure_detail(&self, log_name: &str) -> String {
        match self.end {
            RunEnd::TimedOut => {
                format!("hung and was stopped after {}s, see {log_name}", self.secs)
            }
            _ => format!("see {log_name}"),
        }
    }
}

fn exit_code_of(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

fn signal_group(pid: u32, signal: i32) {
    // SAFETY: `kill` has no memory effects. The group was made for this child only.
    unsafe { libc::kill(-(pid as i32), signal) };
}

fn wait_up_to(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Err(_) => return None,
            Ok(None) if start.elapsed() >= limit => return None,
            Ok(None) => thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Stop the whole process group. A process stuck in the kernel cannot block the suite.
fn stop_group(child: &mut Child) {
    signal_group(child.id(), libc::SIGTERM);
    if wait_up_to(child, STOP_GRACE).is_none() {
        signal_group(child.id(), libc::SIGKILL);
        let _ = wait_up_to(child, STOP_GRACE);
    }
}

fn spawn_line_reader(
    pipe: impl Read + Send + 'static,
    tool: TestTool,
    log: Arc<StageLog>,
    tx: Option<Sender<RunnerEvent>>,
    headless_log: bool,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut raw = Vec::new();
        while matches!(reader.read_until(b'\n', &mut raw), Ok(n) if n > 0) {
            if raw.last() == Some(&b'\n') {
                raw.pop();
            }
            let line = clean_line(&String::from_utf8_lossy(&raw));
            raw.clear();
            log.write_line(&line);
            if headless_log && line.contains("FAIL") {
                log_headless(true, &line);
            }
            emit(tx.as_ref(), RunnerEvent::LogLine { tool, line });
        }
    })
}

/// Settings that every tool in a run shares.
struct ToolContext<'a> {
    tx: Option<&'a Sender<RunnerEvent>>,
    headless_log: bool,
    abort: &'a AtomicBool,
}

/// Run one tool in its own process group and stream its output to `log_path` and the UI.
/// The group is stopped at `deadline` or when the user aborts.
fn run_tool(
    ctx: &ToolContext,
    tool: TestTool,
    mut cmd: Command,
    log_path: &Path,
    append: bool,
    deadline: Duration,
) -> ToolRun {
    let start = Instant::now();
    let log = Arc::new(StageLog::open(log_path, append));
    let note = |line: String| {
        log.write_line(&line);
        emit(ctx.tx, RunnerEvent::LogLine { tool, line });
    };

    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            note(format!("Failed to launch command: {e}"));
            log.sync();
            return ToolRun {
                end: RunEnd::Exited(127),
                secs: start.elapsed().as_secs(),
            };
        }
    };

    let mut readers = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        let tx = ctx.tx.cloned();
        readers.push(spawn_line_reader(
            pipe,
            tool,
            Arc::clone(&log),
            tx,
            ctx.headless_log,
        ));
    }
    if let Some(pipe) = child.stderr.take() {
        let tx = ctx.tx.cloned();
        readers.push(spawn_line_reader(pipe, tool, Arc::clone(&log), tx, false));
    }

    let mut last_sync = Instant::now();
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break RunEnd::Exited(exit_code_of(status)),
            Ok(None) => {}
            Err(_) => break RunEnd::Exited(1),
        }
        if ctx.abort.load(Ordering::Relaxed) {
            note("Aborted by the user. Stopping the test tool.".to_string());
            stop_group(&mut child);
            break RunEnd::Aborted;
        }
        if start.elapsed() >= deadline {
            note(format!(
                "ERROR: no exit after {}s. Stopping the test tool.",
                deadline.as_secs()
            ));
            stop_group(&mut child);
            break RunEnd::TimedOut;
        }
        if last_sync.elapsed() >= LOG_SYNC_INTERVAL || log.urgent.load(Ordering::Acquire) {
            log.sync();
            last_sync = Instant::now();
        }
        thread::sleep(POLL_INTERVAL);
    };
    let secs = start.elapsed().as_secs();

    // Workers that outlive the main process would hold the pipes open.
    signal_group(child.id(), libc::SIGKILL);
    let drain_start = Instant::now();
    while readers.iter().any(|r| !r.is_finished()) && drain_start.elapsed() < STOP_GRACE {
        thread::sleep(Duration::from_millis(10));
    }
    log.sync();
    ToolRun { end, secs }
}

/// Follows the kernel log into a file. Drop kills and reaps the process, so BURNLOG can unmount.
struct DmesgWatcher {
    child: Child,
}

impl DmesgWatcher {
    fn start(program: &str, log_path: &Path) -> Option<Self> {
        // `-T` is not available in every dmesg build.
        [&["-w", "-T"][..], &["-w"][..]]
            .into_iter()
            .find_map(|args| {
                let log = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log_path)
                    .ok()?;
                let mut child = Command::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(log)
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()?;
                match wait_up_to(&mut child, Duration::from_millis(200)) {
                    Some(_) => None,
                    None => Some(Self { child }),
                }
            })
    }
}

impl Drop for DmesgWatcher {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Seconds that the UI should expect a stage to take.
fn stage_target_secs(tool: TestTool, value: u64, ncpus: u32) -> u64 {
    match tool {
        TestTool::PerCoreSweep => value.saturating_mul(u64::from(ncpus)),
        _ => value,
    }
}

/// Time after which a tool counts as hung. Large memories need extra time to fill and to verify.
fn tool_deadline(target_secs: u64, ram_mb: u64) -> Duration {
    let grace = 120 + target_secs / 10 + ram_mb / 1024;
    Duration::from_secs(target_secs.saturating_add(grace))
}

fn stress_ng(args: &[&str], secs: u64) -> Command {
    let mut cmd = Command::new("stress-ng");
    cmd.args(args)
        .args(["--verify", "--timeout", &format!("{secs}s")]);
    cmd
}

#[derive(Debug, PartialEq, Eq)]
enum YCruncherFiles {
    Absent,
    MissingBinaries,
    /// Directory that holds `y-cruncher` and `Binaries/`.
    Ready(PathBuf),
}

/// Find y-cruncher as `extras/y-cruncher` with `extras/Binaries/`, or unpacked in the
/// directory `extras/y-cruncher/`.
fn locate_ycruncher(extras: &Path) -> YCruncherFiles {
    let nested = extras.join("y-cruncher");
    let dir = if nested.is_dir() {
        nested
    } else {
        extras.to_path_buf()
    };
    if !dir.join("y-cruncher").is_file() {
        return YCruncherFiles::Absent;
    }
    let has_binaries =
        fs::read_dir(dir.join("Binaries")).is_ok_and(|mut entries| entries.next().is_some());
    if has_binaries {
        YCruncherFiles::Ready(dir)
    } else {
        YCruncherFiles::MissingBinaries
    }
}

/// Copy a file or directory and make every file executable. FAT stores no mode bits.
fn copy_executable_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_executable_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(from, to)?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o755))
}

/// Check that y-cruncher tested something: its launcher exits 0 even when it starts nothing.
/// Returns the reason when the output is no proof of a pass.
fn ycruncher_no_proof(output: &str, secs: u64, target_secs: u64) -> Option<String> {
    if !output.contains("VT3: Passed") {
        Some("y-cruncher reported no passed VT3 test".to_string())
    } else if secs.saturating_mul(10) < target_secs.saturating_mul(8) {
        Some(format!("y-cruncher ran for {secs}s of {target_secs}s only"))
    } else {
        None
    }
}

/// What the failed stages point at.
#[derive(Debug, Default)]
struct StageFailures {
    ram: bool,
    yc: bool,
    cpu: bool,
    per_core: bool,
    /// A tool is missing or did not test anything, so the hardware is not to blame.
    setup: bool,
}

impl StageFailures {
    fn any(&self) -> bool {
        self.ram || self.yc || self.cpu || self.per_core || self.setup
    }
}

struct StageOutcome {
    status: &'static str,
    exit_code: i32,
    secs: u64,
    detail: String,
}

impl StageOutcome {
    fn skipped(detail: &str) -> Self {
        Self {
            status: "SKIPPED",
            exit_code: 0,
            secs: 0,
            detail: detail.to_string(),
        }
    }

    fn not_run(exit_code: i32, secs: u64, detail: String) -> Self {
        Self {
            status: "FAIL",
            exit_code,
            secs,
            detail,
        }
    }

    fn from_run(run: &ToolRun, pass_detail: String, log_name: &str) -> Self {
        let (status, detail) = match run.end {
            RunEnd::Exited(0) => ("PASS", pass_detail),
            RunEnd::Aborted => ("ABORTED", "aborted by the user".to_string()),
            _ => ("FAIL", run.failure_detail(log_name)),
        };
        Self {
            status,
            exit_code: run.exit_code(),
            secs: run.secs,
            detail,
        }
    }

    fn failed(&self) -> bool {
        self.status == "FAIL"
    }
}

fn run_ycruncher(
    ctx: &ToolContext,
    req: &RunRequest,
    secs: u64,
    log_path: &Path,
    fails: &mut StageFailures,
) -> StageOutcome {
    let source = match locate_ycruncher(&req.burnlog_dir.join("extras")) {
        YCruncherFiles::Absent => return StageOutcome::skipped("optional binary absent"),
        YCruncherFiles::MissingBinaries => {
            fails.setup = true;
            return StageOutcome::not_run(
                127,
                0,
                "y-cruncher Binaries/ folder missing: install y-cruncher again".to_string(),
            );
        }
        YCruncherFiles::Ready(dir) => dir,
    };

    // Run from RAM: a slow or lost USB read must not look like a CPU fault.
    let work = req.scratch_dir.join("burnstick-y-cruncher");
    let _ = fs::remove_dir_all(&work);
    let copied = fs::create_dir_all(&work).and_then(|()| {
        ["y-cruncher", "Binaries"]
            .iter()
            .try_for_each(|name| copy_executable_tree(&source.join(name), &work.join(name)))
    });
    if let Err(e) = copied {
        let _ = fs::remove_dir_all(&work);
        fails.setup = true;
        return StageOutcome::not_run(127, 0, format!("could not copy y-cruncher: {e}"));
    }

    let mut cmd = Command::new(work.join("y-cruncher"));
    // y-cruncher checks `-TL` only between tests, and one test takes 120s by default.
    cmd.args(["skip-warnings", "stress"])
        .arg(format!("-D:{}", secs.min(120)))
        .arg(format!("-TL:{secs}"))
        .arg("VT3");
    let deadline = tool_deadline(secs, req.hw.ram_total_mb);
    let run = run_tool(ctx, TestTool::YCruncherVt3, cmd, log_path, false, deadline);
    let _ = fs::remove_dir_all(&work);

    if run.passed() {
        let output = fs::read(log_path).unwrap_or_default();
        if let Some(reason) = ycruncher_no_proof(&String::from_utf8_lossy(&output), run.secs, secs)
        {
            fails.setup = true;
            return StageOutcome::not_run(run.exit_code(), run.secs, reason);
        }
    }
    let outcome = StageOutcome::from_run(&run, "VT3 completed".to_string(), "stage2-ycruncher.log");
    fails.yc |= outcome.failed();
    outcome
}

fn run_stage(
    ctx: &ToolContext,
    req: &RunRequest,
    tool: TestTool,
    secs: u64,
    run_dir: &Path,
    fails: &mut StageFailures,
    failed_cores: &mut Vec<u32>,
) -> StageOutcome {
    let ncpus = req.hw.cpu_cores.max(1);
    let deadline = tool_deadline(secs, req.hw.ram_total_mb);
    let run = |cmd: Command, log_name: &str| {
        run_tool(ctx, tool, cmd, &run_dir.join(log_name), false, deadline)
    };

    if tool == TestTool::YCruncherVt3 {
        let log_path = run_dir.join("stage2-ycruncher.log");
        return run_ycruncher(ctx, req, secs, &log_path, fails);
    }
    if tool == TestTool::StressAppTest {
        if !command_exists("stressapptest") {
            return StageOutcome::skipped("stressapptest binary absent");
        }
    } else if !command_exists("stress-ng") {
        fails.setup = true;
        return StageOutcome::not_run(127, 0, "stress-ng binary missing".to_string());
    }

    match tool {
        TestTool::StressAppTest => {
            let target_mb = compute_target_ram_mb();
            let mut cmd = Command::new("stressapptest");
            cmd.args(["-W", "-s", &secs.to_string(), "-M", &target_mb.to_string()]);
            // SAFETY: `setrlimit` is async-signal-safe and only reads a local value.
            unsafe {
                cmd.pre_exec(|| {
                    let unlimited = libc::rlimit {
                        rlim_cur: libc::RLIM_INFINITY,
                        rlim_max: libc::RLIM_INFINITY,
                    };
                    // stressapptest still works without the higher limit.
                    libc::setrlimit(libc::RLIMIT_MEMLOCK, &unlimited);
                    Ok(())
                });
            }
            let log_name = "stage1-stressapptest.log";
            let result = run(cmd, log_name);
            let outcome =
                StageOutcome::from_run(&result, format!("{target_mb} MiB tested"), log_name);
            fails.ram |= outcome.failed();
            outcome
        }
        TestTool::StressNgRam => {
            let vm_mb = compute_target_ram_mb();
            let workers = ncpus.to_string();
            let bytes = format!("{vm_mb}M");
            let args = ["--vm", &workers, "--vm-bytes", &bytes, "--vm-method", "all"];
            let log_name = "stage3-stress-ng-mem.log";
            let result = run(stress_ng(&args, secs), log_name);
            let outcome =
                StageOutcome::from_run(&result, format!("{vm_mb} MiB verified"), log_name);
            fails.ram |= outcome.failed();
            outcome
        }
        TestTool::CpuAllCore => {
            let log_name = "stage4-cpu-stress.log";
            let args = ["--cpu", "0", "--cpu-method", "all"];
            let result = run(stress_ng(&args, secs), log_name);
            let pass_detail = format!("all {ncpus} logical cores verified");
            let outcome = StageOutcome::from_run(&result, pass_detail, log_name);
            fails.cpu |= outcome.failed();
            outcome
        }
        TestTool::PerCoreSweep => {
            let start = Instant::now();
            let log_path = run_dir.join("stage5-per-core.log");
            let _ = File::create(&log_path);
            let mut aborted = false;
            for core in 0..ncpus {
                let line = format!("Testing logical CPU core {core}/{ncpus} for {secs}s");
                emit(ctx.tx, RunnerEvent::LogLine { tool, line });
                let stress = stress_ng(&["--cpu", "1", "--cpu-method", "matrixprod"], secs);
                let mut cmd = Command::new("taskset");
                cmd.args(["-c", &core.to_string()])
                    .arg(stress.get_program())
                    .args(stress.get_args());
                let result = run_tool(ctx, tool, cmd, &log_path, true, deadline);
                if result.end == RunEnd::Aborted {
                    aborted = true;
                    break;
                }
                if !result.passed() {
                    failed_cores.push(core);
                }
            }
            let secs = start.elapsed().as_secs();
            fails.per_core |= !failed_cores.is_empty();
            if !failed_cores.is_empty() {
                let list = failed_cores
                    .iter()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                StageOutcome {
                    status: "FAIL",
                    exit_code: 1,
                    secs,
                    detail: format!("failed cores: {list}"),
                }
            } else if aborted {
                StageOutcome {
                    status: "ABORTED",
                    exit_code: 130,
                    secs,
                    detail: "aborted by the user".to_string(),
                }
            } else {
                StageOutcome {
                    status: "PASS",
                    exit_code: 0,
                    secs,
                    detail: format!("{ncpus} cores tested individually"),
                }
            }
        }
        TestTool::MemTest86Plus | TestTool::YCruncherVt3 => {
            StageOutcome::skipped("not a Linux stage")
        }
    }
}

/// An aborted run means that the user is at the machine, so leave it on.
pub fn should_power_off(poweroff_on_complete: bool, status: &str) -> bool {
    poweroff_on_complete && status != "ABORTED"
}

/// Run the Linux stages. With `poweroff_on_complete`, the machine then powers off, unless the
/// user starts a new run while the report is on screen.
pub fn run_linux_suite(req: RunRequest, tx: Option<Sender<RunnerEvent>>) -> RunSummary {
    let burnlog_dir = req.burnlog_dir.clone();
    let efivars_dir = req.efivars_dir.clone();
    let abort = Arc::clone(&req.abort);
    let poweroff = req.poweroff_on_complete;

    let summary = run_suite(req, tx.as_ref());

    if should_power_off(poweroff, &summary.status) {
        let shown_at = Instant::now();
        while shown_at.elapsed() < REPORT_HOLD {
            if abort.load(Ordering::Relaxed) {
                return summary;
            }
            thread::sleep(POLL_INTERVAL);
        }
        execute_power_action(PowerAction::ShutDown, &burnlog_dir, &efivars_dir);
    }
    summary
}

fn run_suite(mut req: RunRequest, tx: Option<&Sender<RunnerEvent>>) -> RunSummary {
    // Both values become directory names on BURNLOG.
    if !is_valid_run_id(&req.run_id) {
        req.run_id = utc_run_id_now();
    }
    if !is_valid_machine_hash(&req.hw.machine_hash) {
        req.hw.machine_hash = "000000000000".to_string();
    }
    let run_dir_rel = format!("machines/{}/runs/{}", req.hw.machine_hash, req.run_id);
    let run_dir = req.burnlog_dir.join(&run_dir_rel);

    // Errors from before this run must not fail it.
    let mut kernel = KernelErrors::since(read_dmesg());
    let edac_before = read_edac_counters();

    let _ = fs::create_dir_all(&run_dir);
    let _ = write_machine_json(&req.burnlog_dir, &mut req.hw);
    let _ = capture_hardware_txt(&run_dir, &req.hw);

    log_headless(
        req.headless_log,
        &format!(
            "Burnstick run {} started for machine {} (profile={})",
            req.run_id, req.hw.machine_hash, req.profile
        ),
    );

    // If MemTest86+ already ran before this Linux phase, write memtest86plus.json now.
    if let Some(ref mt) = req.memtest_result {
        if let Ok(json) = serde_json::to_string_pretty(mt) {
            let _ = fs::write(run_dir.join("memtest86plus.json"), format!("{json}\n"));
        }
    }

    // The next boot reads this file to report a crash in the middle of a stage.
    let mut plan = ActiveRunPlan {
        machine_hash: req.hw.machine_hash.clone(),
        run_id: req.run_id.clone(),
        profile: req.profile.clone(),
        tools: req.tools.clone(),
        memtest_passes: 0,
        phase: RunPhase::RunningLinux,
        memtest_result: req.memtest_result.clone(),
        current_stage: None,
        stages: Vec::new(),
    };
    let save_plan = |plan: &ActiveRunPlan| {
        if let Err(e) = plan.save(&req.burnlog_dir) {
            eprintln!("[burnstick] could not save active-run.json: {e}");
        }
    };
    save_plan(&plan);

    let kernel_log_path = run_dir.join("kernel-mce-edac.log");
    let dmesg_watcher = DmesgWatcher::start("dmesg", &kernel_log_path);

    // Start 2-second live telemetry + 10-second heartbeat & telemetry.jsonl thread
    let stop_flag = Arc::new(AtomicBool::new(false));
    let current_stage = Arc::new(Mutex::new("init"));
    let hb_stop = Arc::clone(&stop_flag);
    let hb_stage = Arc::clone(&current_stage);
    let hb_log_path = run_dir.join("heartbeat.log");
    let telem_jsonl_path = run_dir.join("telemetry.jsonl");
    let hb_tx = tx.cloned();
    let hb_thread = thread::spawn(move || {
        let mut sampler = TelemetrySampler::new();
        let mut ticks = 0u32;
        loop {
            let mut snap = sampler.sample();
            let (ce, ue) = edac_delta(edac_before, (snap.edac_ce, snap.edac_ue));
            snap.edac_ce = ce;
            snap.edac_ue = ue;
            emit(
                hb_tx.as_ref(),
                RunnerEvent::Telemetry(Box::new(snap.clone())),
            );
            // Write heartbeat + full telemetry snapshot immediately on tick 0, then every 10 seconds.
            if ticks.is_multiple_of(5) {
                let st = hb_stage.lock().map(|g| *g).unwrap_or("unknown");
                let ts = utc_iso8601_now();
                let temp_str = snap
                    .cpu_temp_c
                    .map_or_else(|| "N/A".to_string(), |c| format!("{c}C"));
                let cpu_str = snap
                    .cpu_usage_pct
                    .map_or_else(|| "N/A".to_string(), |p| format!("{p}%"));
                let line = format!(
                    "{ts} stage={st} cpu={cpu_str} ram={}% max_temp={temp_str} edac_ce={} edac_ue={}\n",
                    snap.ram_usage_pct, snap.edac_ce, snap.edac_ue
                );
                if let Ok(mut f) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&hb_log_path)
                {
                    let _ = f.write_all(line.as_bytes());
                    let _ = f.sync_all();
                }
                if let Ok(json_line) = serde_json::to_string(&serde_json::json!({
                    "timestamp": ts,
                    "stage": st,
                    "telemetry": snap,
                })) {
                    if let Ok(mut f) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&telem_jsonl_path)
                    {
                        let _ = writeln!(f, "{json_line}");
                        let _ = f.sync_all();
                    }
                }
            }
            // The last kernel messages before a crash are the most useful ones.
            if let Ok(kernel_log) = File::open(&kernel_log_path) {
                let _ = kernel_log.sync_data();
            }
            let sampled_at = Instant::now();
            while sampled_at.elapsed() < Duration::from_secs(2) {
                if hb_stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(POLL_INTERVAL);
            }
            ticks = ticks.wrapping_add(1);
        }
    });

    let mut failed_cores = Vec::new();
    let mut fails = StageFailures {
        ram: req
            .memtest_result
            .as_ref()
            .is_some_and(|mt| !mt.passed() && !mt.inconclusive()),
        ..StageFailures::default()
    };
    let ncpus = req.hw.cpu_cores.max(1);
    let abort = Arc::clone(&req.abort);
    let ctx = ToolContext {
        tx,
        headless_log: req.headless_log,
        abort: &abort,
    };

    for tool_cfg in &req.tools {
        let tool = tool_cfg.tool;
        if tool == TestTool::MemTest86Plus {
            continue;
        }
        let outcome = if !tool_cfg.enabled || tool_cfg.value == 0 {
            StageOutcome::skipped("disabled or duration set to 0s")
        } else if abort.load(Ordering::Relaxed) {
            StageOutcome::skipped("run aborted")
        } else {
            if let Ok(mut g) = current_stage.lock() {
                *g = tool.stage_id();
            }
            plan.current_stage = Some(tool);
            save_plan(&plan);
            let target_secs = stage_target_secs(tool, tool_cfg.value, ncpus);
            emit(tx, RunnerEvent::StageStarted { tool, target_secs });
            log_headless(
                req.headless_log,
                &format!("Starting stage: {} ({target_secs}s)", tool.stage_id()),
            );
            let outcome = run_stage(
                &ctx,
                &req,
                tool,
                tool_cfg.value,
                &run_dir,
                &mut fails,
                &mut failed_cores,
            );
            kernel.update(read_dmesg());
            outcome
        };

        plan.stages.push(StageResult {
            name: tool.stage_id().to_string(),
            status: outcome.status.to_string(),
            exit_code: outcome.exit_code,
            duration_secs: outcome.secs,
            detail: outcome.detail.clone(),
        });
        emit(
            tx,
            RunnerEvent::StageFinished {
                tool,
                status: outcome.status.to_string(),
                duration_secs: outcome.secs,
                detail: outcome.detail,
            },
        );
    }
    // The last stage is over, so a crash from here on is not its fault.
    plan.current_stage = None;
    save_plan(&plan);

    // Stop watchers
    stop_flag.store(true, Ordering::Relaxed);
    drop(dmesg_watcher);
    let _ = hb_thread.join();

    // Kernel audit
    kernel.update(read_dmesg());
    let _ = fs::write(run_dir.join("dmesg-final.log"), &kernel.seen);
    let (edac_ce, edac_ue) = edac_delta(edac_before, read_edac_counters());
    let (mce_errors, kernel_hw_errors) = (kernel.mce, kernel.hw);

    let status = if fails.any() || edac_ue > 0 || mce_errors > 0 || kernel_hw_errors > 0 {
        "FAIL"
    } else if abort.load(Ordering::Relaxed) {
        "ABORTED"
    } else if req
        .memtest_result
        .as_ref()
        .is_some_and(MemtestResult::inconclusive)
    {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };
    let fault_domain = describe_fault(status, &fails, edac_ue, mce_errors, kernel_hw_errors);

    let summary = RunSummary {
        run_id: req.run_id.clone(),
        machine_hash: req.hw.machine_hash.clone(),
        status: status.to_string(),
        profile: req.profile.clone(),
        after_memtest: req.memtest_result.is_some(),
        stages: plan.stages,
        failed_cores,
        edac_ce_count: edac_ce,
        edac_ue_count: edac_ue,
        mce_errors,
        kernel_hw_errors,
        memtest86plus: req.memtest_result.clone(),
        components: req.hw.components.clone(),
    };

    let _ = write_summary_files(&run_dir, &summary, &fault_domain);

    // Clear active-run.json and BootNext on completion
    ActiveRunPlan::delete_for_machine(&req.burnlog_dir, &req.hw.machine_hash);
    clear_bootnext(&req.efivars_dir);
    sync_filesystem(&req.burnlog_dir);

    log_headless(
        req.headless_log,
        &format!(
            "Burnstick run {} finished: {} (fault: {})",
            summary.run_id, summary.status, fault_domain
        ),
    );

    emit(
        tx,
        RunnerEvent::RunFinished {
            summary: Box::new(summary.clone()),
            fault_domain,
            run_dir_rel,
        },
    );

    summary
}

fn edac_delta(before: (u64, u64), after: (u64, u64)) -> (u64, u64) {
    (
        after.0.saturating_sub(before.0),
        after.1.saturating_sub(before.1),
    )
}

/// Report a run that never finished because the machine crashed, hung or lost power.
/// Existing stage logs stay as they are. Returns `None` when the run did write its summary.
pub fn write_crash_report(
    burnlog_dir: &Path,
    hw: &HardwareInfo,
    plan: &ActiveRunPlan,
) -> Option<(RunSummary, String, String)> {
    let run_dir_rel = format!("machines/{}/runs/{}", plan.machine_hash, plan.run_id);
    let run_dir = burnlog_dir.join(&run_dir_rel);
    if fs::read(run_dir.join("summary.json"))
        .is_ok_and(|raw| serde_json::from_slice::<RunSummary>(&raw).is_ok())
    {
        return None;
    }

    let mut stages = plan.stages.clone();
    let place = plan.current_stage.map_or("between stages", |tool| {
        stages.push(StageResult {
            name: tool.stage_id().to_string(),
            status: "CRASHED".to_string(),
            exit_code: -1,
            duration_secs: 0,
            detail: "the machine crashed, hung or lost power during this stage".to_string(),
        });
        tool.stage_id()
    });
    let fault_domain = match plan.current_stage {
        Some(_) => format!("Crashed during stage {place}"),
        None => format!("Crashed {place}"),
    };
    let summary = RunSummary {
        run_id: plan.run_id.clone(),
        machine_hash: plan.machine_hash.clone(),
        status: "FAIL".to_string(),
        profile: plan.profile.clone(),
        after_memtest: plan.memtest_result.is_some(),
        stages,
        failed_cores: Vec::new(),
        edac_ce_count: 0,
        edac_ue_count: 0,
        mce_errors: 0,
        kernel_hw_errors: 0,
        memtest86plus: plan.memtest_result.clone(),
        components: hw.components.clone(),
    };
    let _ = fs::create_dir_all(&run_dir);
    let _ = write_summary_files(&run_dir, &summary, &fault_domain);
    Some((summary, fault_domain, run_dir_rel))
}

pub fn format_report_text(summary: &RunSummary, fault_domain: &str) -> String {
    let failed_cores_str = if summary.failed_cores.is_empty() {
        "none".to_string()
    } else {
        summary
            .failed_cores
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };

    let mut report = format!(
        "============================================================\n\
         BURNSTICK HARDWARE BURN-IN REPORT\n\
         ============================================================\n\
         Machine Hash:     {}\n\
         Run ID:           {}\n\
         Profile:          {}\n\
         After MemTest86+: {}\n\
         Overall Status:   {}\n\
         Fault Isolation:  {}\n\
         EDAC CE / UE:     {} / {}\n\
         Kernel MCE:       {}\n\
         Kernel HW Errs:   {}\n\
         Failed Cores:     {}\n\
         ============================================================\n",
        summary.machine_hash,
        summary.run_id,
        summary.profile,
        summary.after_memtest,
        summary.status,
        fault_domain,
        summary.edac_ce_count,
        summary.edac_ue_count,
        summary.mce_errors,
        summary.kernel_hw_errors,
        failed_cores_str,
    );

    if !summary.stages.is_empty() {
        report.push_str("\n=== STAGE RESULTS ===\n");
        for stage in &summary.stages {
            if stage.detail.is_empty() {
                report.push_str(&format!(
                    "{:<18} {:<12} {}s\n",
                    stage.name, stage.status, stage.duration_secs
                ));
            } else {
                report.push_str(&format!(
                    "{:<18} {:<12} {}s  ({})\n",
                    stage.name, stage.status, stage.duration_secs, stage.detail
                ));
            }
        }
    }

    report.push_str(&format_component_serials_section(&summary.components));

    if let Some(ref mt) = summary.memtest86plus {
        report.push_str(&format!(
            "\n=== MEMTEST86+ RESULT ===\n\
             MemTest86+ Status: {}\n\
             Passes Completed:  {}\n\
             Errors:            {}\n\
             Elapsed:           {}s\n\
             Source:            {}\n",
            mt.status, mt.passes_completed, mt.error_count, mt.elapsed_secs, mt.source
        ));
        if !mt.detail.is_empty() {
            report.push_str(&format!("Detail:            {}\n", mt.detail));
        }
    }

    report
}

pub fn write_summary_files(
    run_dir: &Path,
    summary: &RunSummary,
    fault_domain: &str,
) -> std::io::Result<()> {
    let summary_json = serde_json::to_string_pretty(summary)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut sf = File::create(run_dir.join("summary.json"))?;
    sf.write_all(summary_json.as_bytes())?;
    sf.write_all(b"\n")?;
    sf.sync_all()?;

    let report = format_report_text(summary, fault_domain);

    let mut rf = File::create(run_dir.join("REPORT.txt"))?;
    rf.write_all(report.as_bytes())?;
    rf.sync_all()?;
    Ok(())
}

fn or_na(val: &str) -> &str {
    if val.is_empty() {
        "n/a"
    } else {
        val
    }
}

fn format_component_serials_section(components: &ComponentInventory) -> String {
    let mut out = String::from("\n=== COMPONENT SERIALS ===\n");
    let board_label = [
        components.board.vendor.as_str(),
        components.board.name.as_str(),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");
    out.push_str(&format!(
        "Motherboard:      {} (BIOS {})\n\
         Board Serial:     {}\n\
         Product UUID:     {}\n\
         CPU:              {} ({} threads, socket {})\n\
         CPU Serial:       {}\n\
         CPU Processor ID: {}\n",
        if board_label.is_empty() {
            "unknown"
        } else {
            &board_label
        },
        or_na(&components.board.bios_version),
        or_na(&components.board.serial),
        or_na(&components.board.product_uuid),
        or_na(&components.cpu.model),
        components.cpu.cores,
        or_na(&components.cpu.socket),
        or_na(&components.cpu.serial),
        or_na(&components.cpu.processor_id),
    ));

    if components.dimms.is_empty() {
        out.push_str("Memory DIMMs:     none detected\n");
    } else {
        out.push_str(&format!("Memory DIMMs ({}):\n", components.dimms.len()));
        for dimm in &components.dimms {
            let slot = if dimm.bank_locator.is_empty() {
                or_na(&dimm.locator).to_string()
            } else {
                format!("{} ({})", or_na(&dimm.locator), dimm.bank_locator)
            };
            let ident = [dimm.manufacturer.as_str(), dimm.part_number.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            out.push_str(&format!(
                "  - {}: {} | {} | {} | S/N: {}\n",
                slot,
                if ident.is_empty() { "unknown" } else { &ident },
                or_na(&dimm.size),
                or_na(&dimm.speed),
                or_na(&dimm.serial),
            ));
        }
    }

    if !components.gpus.is_empty() {
        out.push_str(&format!(
            "GPUs:             {}\n",
            components.gpus.join("; ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_domain_classification_matches_runner() {
        assert_eq!(
            classify_fault_domain("PASS", false, false, false, false, 0, 0),
            "NONE (Hardware Healthy)"
        );
        assert_eq!(
            classify_fault_domain("FAIL", true, false, false, false, 2, 0),
            "RAM DIMM / Memory Stick"
        );
        assert_eq!(
            classify_fault_domain("FAIL", false, false, false, true, 0, 0),
            "Single CPU Core"
        );
        assert_eq!(
            classify_fault_domain("FAIL", false, true, false, false, 0, 1),
            "CPU IMC / Motherboard / Power"
        );
    }

    #[test]
    fn dmesg_pattern_counter_detects_mce_and_hw_errors() {
        let sample = "kernel: mce: [Hardware Error]: CPU 0\nkernel: EDAC MC0: 1 UE memory read\n";
        let (mce, hw) = count_dmesg_patterns(sample);
        assert_eq!(mce, 1);
        assert_eq!(hw, 2);
    }

    #[test]
    fn write_summary_files_records_component_serials_in_json_and_report() {
        use crate::hardware::{BoardInfo, CpuInfo, DimmInfo};

        let dir =
            std::env::temp_dir().join(format!("burnstick-tui-summary-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let summary = RunSummary {
            run_id: "20261211T050000Z".to_string(),
            machine_hash: "deadbeef1234".to_string(),
            status: "PASS".to_string(),
            profile: "standard".to_string(),
            after_memtest: false,
            stages: vec![],
            failed_cores: vec![],
            edac_ce_count: 0,
            edac_ue_count: 0,
            mce_errors: 0,
            kernel_hw_errors: 0,
            memtest86plus: None,
            components: ComponentInventory {
                board: BoardInfo {
                    vendor: "ASUS".to_string(),
                    name: "ProArt X670E".to_string(),
                    serial: "MB-SN-777".to_string(),
                    bios_version: "1904".to_string(),
                    product_uuid: "1111-2222".to_string(),
                },
                cpu: CpuInfo {
                    model: "AMD Ryzen 9 9950X".to_string(),
                    socket: "AM5".to_string(),
                    serial: "CPU-SN-9950".to_string(),
                    processor_id: "40 0F B4 00".to_string(),
                    cores: 32,
                },
                dimms: vec![DimmInfo {
                    locator: "DIMM_A2".to_string(),
                    bank_locator: "P0 CHANNEL A".to_string(),
                    manufacturer: "Corsair".to_string(),
                    part_number: "CMK64GX5M2B6000Z30".to_string(),
                    serial: "DIMM-SN-001".to_string(),
                    size: "32 GB".to_string(),
                    speed: "6000 MT/s".to_string(),
                }],
                gpus: vec!["VGA compatible controller: NVIDIA RTX".to_string()],
            },
        };

        write_summary_files(&dir, &summary, "NONE (Hardware Healthy)").unwrap();

        let raw_json = fs::read_to_string(dir.join("summary.json")).unwrap();
        let parsed: RunSummary = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(parsed.components.board.serial, "MB-SN-777");
        assert_eq!(parsed.components.cpu.serial, "CPU-SN-9950");
        assert_eq!(parsed.components.dimms.len(), 1);
        assert_eq!(parsed.components.dimms[0].serial, "DIMM-SN-001");
        assert_eq!(parsed.components.dimms[0].locator, "DIMM_A2");

        let report_txt = fs::read_to_string(dir.join("REPORT.txt")).unwrap();
        assert!(report_txt.contains("=== COMPONENT SERIALS ==="));
        assert!(report_txt.contains("MB-SN-777"));
        assert!(report_txt.contains("CPU-SN-9950"));
        assert!(report_txt.contains("40 0F B4 00"));
        assert!(report_txt.contains("DIMM_A2"));
        assert!(report_txt.contains("CMK64GX5M2B6000Z30"));
        assert!(report_txt.contains("DIMM-SN-001"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("burnstick-runner-{prefix}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    fn run_sh(script: &str, log: &Path, append: bool, deadline: Duration) -> ToolRun {
        let ctx = ToolContext {
            tx: None,
            headless_log: false,
            abort: &AtomicBool::new(false),
        };
        run_tool(
            &ctx,
            TestTool::CpuAllCore,
            sh(script),
            log,
            append,
            deadline,
        )
    }

    fn write_script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn request(dir: &Path, tools: Vec<ToolConfig>, memtest: Option<MemtestResult>) -> RunRequest {
        RunRequest {
            burnlog_dir: dir.to_path_buf(),
            efivars_dir: dir.join("efivars"),
            hw: HardwareInfo {
                machine_hash: "deadbeef1234".to_string(),
                cpu_cores: 16,
                ..HardwareInfo::default()
            },
            run_id: "20261211T050000Z".to_string(),
            profile: "custom".to_string(),
            tools,
            memtest_result: memtest,
            headless_log: false,
            abort: Arc::default(),
            poweroff_on_complete: false,
            scratch_dir: dir.join("scratch"),
        }
    }

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn stage_log_keeps_every_stdout_and_stderr_line() {
        let dir = temp_dir("log");
        let log = dir.join("stage.log");
        fs::write(&log, "old run\n").unwrap();
        let script = "echo a; echo ERROR: miscompare >&2; sleep 0.3; echo b";
        assert!(run_sh(script, &log, false, LONG).passed());
        let text = fs::read_to_string(&log).unwrap();
        let mut lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.pop(), Some("b"));
        lines.sort_unstable();
        assert_eq!(lines, ["ERROR: miscompare", "a"]);

        // The per-core sweep appends each core to one log.
        run_sh("echo c", &log, true, LONG);
        assert_eq!(fs::read_to_string(&log).unwrap(), format!("{text}c\n"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_utf8_does_not_break_a_stage() {
        let dir = temp_dir("utf8");
        let log = dir.join("stage.log");
        let script = r"printf 'bad \377 byte\n'; i=0; while [ $i -lt 5000 ]; do echo line $i || exit 1; i=$((i+1)); done";
        let run = run_sh(script, &log, false, LONG);
        assert_eq!(run.end, RunEnd::Exited(0));
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.starts_with("bad \u{fffd} byte\n"));
        assert!(text.ends_with("line 4999\n"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hung_tool_and_its_children_are_stopped_at_the_deadline() {
        let dir = temp_dir("hang");
        let pid_file = dir.join("pid");
        let script = format!("sleep 9999 & echo $! > {}; wait", pid_file.display());
        let start = Instant::now();
        let run = run_sh(&script, &dir.join("l"), false, Duration::from_millis(400));
        assert_eq!(run.end, RunEnd::TimedOut);
        assert_eq!(run.exit_code(), 124);
        assert_eq!(
            StageOutcome::from_run(&run, String::new(), "l").status,
            "FAIL"
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_process_is_gone(&pid_file);
        let _ = fs::remove_dir_all(dir);
    }

    fn assert_process_is_gone(pid_file: &Path) {
        let pid = fs::read_to_string(pid_file).unwrap();
        let stat = PathBuf::from(format!("/proc/{}/stat", pid.trim()));
        let start = Instant::now();
        // An orphan can stay a zombie for a moment, until its new parent reaps it.
        while fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
            assert!(start.elapsed() < Duration::from_secs(3), "still running");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn abort_flag_stops_a_running_tool() {
        let dir = temp_dir("abort");
        let abort = Arc::new(AtomicBool::new(false));
        let setter = Arc::clone(&abort);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            setter.store(true, Ordering::Relaxed);
        });
        let ctx = ToolContext {
            tx: None,
            headless_log: false,
            abort: &abort,
        };
        let tool = TestTool::StressNgRam;
        let run = run_tool(&ctx, tool, sh("sleep 9999"), &dir.join("l"), false, LONG);
        handle.join().unwrap();
        assert_eq!(run.end, RunEnd::Aborted);
        assert_eq!(
            StageOutcome::from_run(&run, String::new(), "l").status,
            "ABORTED"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dmesg_watcher_leaves_no_process_behind() {
        let dir = temp_dir("dmesg");
        let pid_file = dir.join("pid");
        let fake = dir.join("dmesg");
        // Like an old dmesg: `-T` is refused, `-w` follows.
        write_script(
            &fake,
            &format!(
                "[ $# -eq 1 ] || exit 1\necho $$ > {}\necho kernel line\nexec sleep 9999",
                pid_file.display()
            ),
        );
        let log = dir.join("it's a log");
        let watcher = DmesgWatcher::start(fake.to_str().unwrap(), &log).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "kernel line\n");
        drop(watcher);
        let pid = fs::read_to_string(&pid_file).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_new_kernel_errors_count() {
        let before = "[1.0] boot\n[2.0] mce: [Hardware Error]: CPU 0\n[3.0] idle\n";
        let mut kernel = KernelErrors::since(before.to_string());
        kernel.update(before.to_string());
        assert_eq!((kernel.mce, kernel.hw), (0, 0));

        // The ring buffer dropped its oldest line, and one new error arrived.
        let after =
            "[2.0] mce: [Hardware Error]: CPU 0\n[3.0] idle\n[9.0] mce: [Hardware Error]: CPU 1\n";
        kernel.update(after.to_string());
        assert_eq!((kernel.mce, kernel.hw), (1, 1));
        kernel.update(after.to_string());
        assert_eq!((kernel.mce, kernel.hw), (1, 1));

        assert_eq!(new_dmesg_lines("", after), after);
        assert_eq!(edac_delta((5, 2), (7, 2)), (2, 0));
        assert_eq!(edac_delta((5, 2), (0, 0)), (0, 0));
    }

    #[test]
    fn ycruncher_must_prove_that_it_ran() {
        let passed = "Iteration: 0\nRunning VT3: Passed  Test Speed:  1.42 * 10^09  bits / sec\n";
        assert_eq!(ycruncher_no_proof(passed, 60, 60), None);
        assert!(ycruncher_no_proof(passed, 3, 60).is_some());
        assert!(ycruncher_no_proof("No such file or directory\n", 60, 60).is_some());
        // Real output: colours and carriage returns around the result.
        let raw = "\x1b[01;37m\rRunning VT3:      \x1b[39;49m\rRunning VT3: \x1b[01;32mPassed\x1b[01;37m  Test\r";
        assert_eq!(clean_line(raw), "Running VT3: Passed  Test");
    }

    #[test]
    fn ycruncher_stage_fails_without_binaries_or_result() {
        let dir = temp_dir("yc");
        let extras = dir.join("extras");
        fs::create_dir_all(&extras).unwrap();
        fs::create_dir_all(dir.join("scratch")).unwrap();
        let req = request(&dir, vec![], None);
        let ctx = ToolContext {
            tx: None,
            headless_log: false,
            abort: &req.abort,
        };
        let stage = |fails: &mut StageFailures| {
            run_ycruncher(&ctx, &req, 1, &dir.join("stage2-ycruncher.log"), fails)
        };

        let mut fails = StageFailures::default();
        assert_eq!(stage(&mut fails).status, "SKIPPED");

        // The launcher alone, as the audit found it: it exits 0 and tests nothing.
        let launcher = extras.join("y-cruncher");
        write_script(&launcher, "echo No such file or directory; exit 0");
        let outcome = stage(&mut fails);
        assert_eq!(outcome.status, "FAIL");
        assert!(outcome.detail.contains("Binaries/"));

        // `Binaries/` is present, but nothing was tested.
        fs::create_dir_all(extras.join("Binaries")).unwrap();
        fs::write(extras.join("Binaries/19-ZN2 ~ Kagari"), "elf").unwrap();
        let outcome = stage(&mut fails);
        assert_eq!(outcome.status, "FAIL");
        assert!(outcome.detail.contains("no passed VT3 test"));
        assert!(fails.setup && !fails.yc);
        assert_eq!(
            describe_fault("FAIL", &fails, 0, 0, 0),
            "NOT CLASSIFIED (a test tool is missing or did not run)"
        );

        // A real run finds its binaries next to the launcher.
        write_script(
            &launcher,
            r#"[ -x "$(dirname "$0")/Binaries/19-ZN2 ~ Kagari" ] || exit 3; sleep 1; echo 'Running VT3: Passed'"#,
        );
        assert_eq!(stage(&mut fails).status, "PASS");

        // The unpacked archive layout works too.
        fs::rename(&launcher, extras.join("launcher")).unwrap();
        fs::create_dir_all(&launcher).unwrap();
        fs::rename(extras.join("launcher"), launcher.join("y-cruncher")).unwrap();
        assert_eq!(locate_ycruncher(&extras), YCruncherFiles::MissingBinaries);
        fs::rename(extras.join("Binaries"), launcher.join("Binaries")).unwrap();
        assert_eq!(stage(&mut fails).status, "PASS");
        assert!(!dir.join("scratch/burnstick-y-cruncher").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn per_core_target_covers_every_core() {
        assert_eq!(stage_target_secs(TestTool::PerCoreSweep, 60, 16), 960);
        assert_eq!(stage_target_secs(TestTool::CpuAllCore, 60, 16), 60);
    }

    #[test]
    fn missing_memtest_result_does_not_blame_the_ram() {
        let dir = temp_dir("inconclusive");
        let tools = vec![ToolConfig {
            tool: TestTool::CpuAllCore,
            enabled: false,
            value: 0,
        }];
        let (tx, rx) = std::sync::mpsc::channel();
        let req = request(&dir, tools, Some(MemtestResult::missing_nvram()));
        let summary = run_linux_suite(req, Some(tx));
        assert_eq!(summary.status, "INCONCLUSIVE");
        let fault = rx.iter().find_map(|ev| match ev {
            RunnerEvent::RunFinished { fault_domain, .. } => Some(fault_domain),
            _ => None,
        });
        assert_eq!(
            fault.as_deref(),
            Some("NONE DETECTED (MemTest86+ result missing)")
        );
        // The finished run leaves no plan that a later boot could report as a crash.
        assert!(!ActiveRunPlan::file_path(&dir, "deadbeef1234").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unsafe_run_id_never_reaches_the_file_system() {
        let dir = temp_dir("run-id");
        let mut req = request(&dir, vec![], None);
        req.run_id = "../../../escaped".to_string();
        let summary = run_linux_suite(req, None);
        assert!(is_valid_run_id(&summary.run_id));
        assert!(!dir.join("escaped").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn power_off_follows_the_setting_but_not_an_abort() {
        assert!(should_power_off(true, "PASS"));
        assert!(should_power_off(true, "FAIL"));
        assert!(!should_power_off(true, "ABORTED"));
        assert!(!should_power_off(false, "PASS"));
    }
}
