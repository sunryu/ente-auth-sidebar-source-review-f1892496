use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{
        OnceLock,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tauri::AppHandle;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::ICoreWebView2, NavigationCompletedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_FAIL, FILETIME, HWND, RECT},
        System::{
            ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
            },
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible},
    },
    core::{BOOL, Error, Result, w},
};

use crate::auth_view;

const MEASURE_FOR: Duration = Duration::from_secs(12);
const WARMUP: Duration = Duration::from_secs(2);
const REPEATS: usize = 20;
static STARTED: OnceLock<Instant> = OnceLock::new();
static PAGE_READY: OnceLock<Instant> = OnceLock::new();

type HarnessResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Reveal {
    started: Instant,
    first_frame: Option<Duration>,
    reply: SyncSender<RevealTime>,
}

struct RevealTime {
    started: Instant,
    first_frame: Duration,
    expanded: Duration,
}

thread_local! {
    static REVEAL: RefCell<Option<Reveal>> = const { RefCell::new(None) };
}

pub fn mark_start() {
    let _ = STARTED.set(Instant::now());
}

pub fn start(app: AppHandle) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let fixture = std::env::temp_dir().join(format!(
        "ente-sidebar-benchmark-{}-{nonce}",
        std::process::id()
    ));
    auth_view::open_benchmark(app.clone(), &fixture)?;
    let elapsed = STARTED.get().expect("startup clock set").elapsed();
    thread::spawn(move || {
        println!("Cold start to native trigger: {:.2} ms", millis(elapsed));
        let code = match measure(&app) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Sidebar benchmark failed: {error}");
                1
            }
        };
        app.exit(code);
    });
    Ok(())
}

pub fn load_page(view: &ICoreWebView2) -> Result<()> {
    let mut token = 0;
    // SAFETY: Load only an in-memory fixture on the benchmark's independent WebView2.
    unsafe {
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    if success.as_bool() {
                        let _ = PAGE_READY.set(Instant::now());
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.NavigateToString(w!(r#"<!doctype html><meta charset=utf-8>
          <title>Synthetic sidebar</title><main><h1>Authenticator fixture</h1>
          <input aria-label=Filter placeholder=Filter><ul id=list></ul></main>
          <script>
            for (let i = 1; i <= 100; i += 1) {
              const row = document.createElement('li');
              row.textContent = 'Synthetic item ' + i;
              document.getElementById('list').append(row);
            }
            const clock = document.createElement('footer');
            document.body.append(clock);
            setInterval(() => clock.textContent = new Date().toLocaleTimeString(), 1000);
          </script>"#))
    }
}

pub fn observe_frame(window: HWND, moving: bool) {
    REVEAL.with_borrow_mut(|pending| {
        let Some(reveal) = pending.as_mut() else {
            return;
        };
        let mut rect = RECT::default();
        // SAFETY: This samples only the HWND whose fixture we just triggered on the same STA.
        if !unsafe { IsWindowVisible(window).as_bool() && GetWindowRect(window, &mut rect).is_ok() }
            || rect.right - rect.left < 2
        {
            return;
        }
        let elapsed = reveal.started.elapsed();
        reveal.first_frame.get_or_insert(elapsed);
        if !moving {
            let reveal = pending.take().expect("pending reveal");
            let _ = reveal.reply.try_send(RevealTime {
                started: reveal.started,
                first_frame: reveal.first_frame.unwrap_or(elapsed),
                expanded: elapsed,
            });
        }
    });
}

fn ui<T: Send + 'static>(
    app: &AppHandle,
    run: impl FnOnce() -> T + Send + 'static,
) -> HarnessResult<T> {
    let (send, receive) = mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = send.try_send(run());
    })?;
    Ok(receive.recv_timeout(Duration::from_secs(5))?)
}

fn reveal(app: &AppHandle) -> HarnessResult<RevealTime> {
    let (reply, receive) = mpsc::sync_channel(1);
    ui(app, move || {
        REVEAL.set(Some(Reveal {
            started: Instant::now(),
            first_frame: None,
            reply,
        }));
        auth_view::benchmark_click()
            .ok_or_else(|| Error::new(E_FAIL, "The benchmark trigger is unavailable."))
    })??;
    Ok(receive.recv_timeout(Duration::from_secs(3))?)
}

fn measure(app: &AppHandle) -> HarnessResult<()> {
    idle(app, "Cold hidden")?;
    let first = reveal(app)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let ready = loop {
        if let Some(ready) = PAGE_READY.get() {
            break *ready;
        }
        if Instant::now() >= deadline {
            return Err("Synthetic page did not complete navigation.".into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    println!(
        "First reveal: first frame {:.2} ms, expanded {:.2} ms, fixture navigation {:.2} ms",
        millis(first.first_frame),
        millis(first.expanded),
        millis(ready.saturating_duration_since(first.started))
    );
    idle(app, "Expanded (pinned)")?;
    ui(app, auth_view::benchmark_hide)?;
    idle(app, "Hidden (page retained)")?;

    let cycle_start = sample(app)?;
    let mut first_frame = Vec::with_capacity(REPEATS);
    let mut full = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let measurement = reveal(app)?;
        first_frame.push(millis(measurement.first_frame));
        full.push(millis(measurement.expanded));
        ui(app, auth_view::benchmark_hide)?;
        thread::sleep(Duration::from_millis(260));
    }
    let cycle_end = sample(app)?;
    report("Repeated reveal/hide cycles", &cycle_start, &cycle_end);
    first_frame.sort_by(f64::total_cmp);
    full.sort_by(f64::total_cmp);
    println!(
        "Warm reveal (n={REPEATS}): first frame p50 {:.2} ms, p95 {:.2} ms; expanded p50 {:.2} ms, p95 {:.2} ms",
        percentile(&first_frame, 0.50),
        percentile(&first_frame, 0.95),
        percentile(&full, 0.50),
        percentile(&full, 0.95)
    );
    report_settled(app, REPEATS)?;
    if std::env::args_os().any(|arg| arg == "--soak") {
        for cycles in [REPEATS * 2, REPEATS * 3] {
            for _ in 0..REPEATS {
                reveal(app)?;
                ui(app, auth_view::benchmark_hide)?;
                thread::sleep(Duration::from_millis(260));
            }
            report_settled(app, cycles)?;
        }
    }
    Ok(())
}

fn report_settled(app: &AppHandle, cycles: usize) -> HarnessResult<()> {
    thread::sleep(Duration::from_secs(3));
    let settled = sample(app)?;
    let host = &settled.processes[&std::process::id()];
    println!(
        "Hidden after {cycles} cycles: {} process(es), working set total {:.2} MiB, private commit host {:.2} / total {:.2} MiB",
        settled.processes.len(),
        settled
            .processes
            .values()
            .map(|usage| usage.working)
            .sum::<usize>() as f64
            / 1_048_576.0,
        host.private as f64 / 1_048_576.0,
        settled
            .processes
            .values()
            .map(|usage| usage.private)
            .sum::<usize>() as f64
            / 1_048_576.0,
    );
    Ok(())
}

fn percentile(samples: &[f64], fraction: f64) -> f64 {
    samples[((samples.len() as f64 * fraction).ceil() as usize).saturating_sub(1)]
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn idle(app: &AppHandle, label: &str) -> HarnessResult<()> {
    thread::sleep(WARMUP);
    let before = sample(app)?;
    thread::sleep(MEASURE_FOR);
    let after = sample(app)?;
    report(label, &before, &after);
    Ok(())
}

struct Usage {
    cpu_100ns: u64,
    working: usize,
    private: usize,
}

struct Sample {
    time: Instant,
    processes: BTreeMap<u32, Usage>,
}

fn sample(app: &AppHandle) -> HarnessResult<Sample> {
    let ids = ui(app, auth_view::benchmark_processes)??;
    let time = Instant::now();
    let processes = ids
        .into_iter()
        .map(|id| process_usage(id).map(|usage| (id, usage)))
        .collect::<Result<_>>()?;
    Ok(Sample { time, processes })
}

fn process_usage(pid: u32) -> Result<Usage> {
    // SAFETY: Query CPU and memory counters only, then release the owned process handle.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let counters = (|| {
            let (mut created, mut exited, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)?;
            let cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let mut memory = PROCESS_MEMORY_COUNTERS_EX {
                cb,
                ..Default::default()
            };
            GetProcessMemoryInfo(
                process,
                (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
                cb,
            )?;
            let ticks = |time: FILETIME| {
                (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
            };
            Ok(Usage {
                cpu_100ns: ticks(kernel) + ticks(user),
                working: memory.WorkingSetSize,
                private: memory.PrivateUsage,
            })
        })();
        let _ = CloseHandle(process);
        counters
    }
}

fn report(label: &str, before: &Sample, after: &Sample) {
    let pid = std::process::id();
    let total = (after.time - before.time).as_secs_f64() * 10_000_000.0;
    let cpu = |id, usage: &Usage| {
        before.processes.get(&id).map_or(0.0, |old| {
            usage.cpu_100ns.saturating_sub(old.cpu_100ns) as f64 * 100.0 / total
        })
    };
    let host = &after.processes[&pid];
    let system_cpu: f64 = after
        .processes
        .iter()
        .map(|(&id, usage)| cpu(id, usage))
        .sum();
    let working: usize = after.processes.values().map(|usage| usage.working).sum();
    let private: usize = after.processes.values().map(|usage| usage.private).sum();
    let mib = |bytes| bytes as f64 / 1_048_576.0;
    println!(
        "{label}: {:.2} s, {} process(es), CPU host {:.3}% / total {system_cpu:.3}%, working set host {:.2} / total {:.2} MiB, private commit host {:.2} / total {:.2} MiB",
        (after.time - before.time).as_secs_f64(),
        after.processes.len(),
        cpu(pid, host),
        mib(host.working),
        mib(working),
        mib(host.private),
        mib(private)
    );
}
