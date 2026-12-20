//! ArcRadar：截屏、识别、标记叠加层。
//!
//! 默认：运行应用。`--analyze <image>` 对一张静态图跑一遍引擎，`--bench-lock <image>`
//! 给锁定计时，`--calibrate` 写出一张校准截屏，`--export-diagnostics` 写出一个诊断目录，
//! `--selftest` 检查叠加层的交互保证，`--bench` 给各截取路径计时。
//!
//! 这里没有任何代码打开、查询或枚举游戏进程及其窗口，也没有任何代码向它合成输入。
//! `--selftest` 里的输入模拟发往的是本进程自己创建的窗口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod badge;
mod bundle;
mod calibrate;
mod capture;
mod diag;
#[cfg(any(debug_assertions, feature = "fixture"))]
mod fixture;
mod icons;
mod legend_event;
mod log;
mod net;
mod overlay;
mod render;
mod selftest;
mod shell;
mod timing;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use capture::{DesktopDup, GdiCapture, OutputInfo};
use overlay::Overlay;
use opencv::core::Mat;
use opencv::prelude::*;
use timing::{print_table, Series};
#[cfg(not(debug_assertions))]
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

const USAGE: &str = "\
ArcRadar

  arcradar-app [options]                 run the app
  arcradar-app --analyze <image>         run the engine over one still
  arcradar-app --bench-lock <image>      time the lock on one still
  arcradar-app --calibrate               write a calibration screenshot to captures/
  arcradar-app --export-diagnostics      write a diagnostics folder
  arcradar-app --ocr-row <image>         read the legend's event row of one still (Windows OCR)
  arcradar-app --selftest                check the overlay's interaction guarantees
  arcradar-app --bench                   time the capture paths

Options
  --monitor <n>      target monitor, 1 = primary (default: the configured monitor)
  --seconds <n>      stop after n seconds
  --data <dir>       data pack directory (default: data next to the executable)
  --captures <dir>   where calibration screenshots go (default: captures next to the data pack)
  --force-gdi        capture with GDI instead of desktop duplication
  --no-first-run     do not show the first-run notice
  --pure-data        start in pure-data mode: no capture, no overlay, no first-run notice
  --hide-overlay     start with the overlay hidden (hotkey toggles it)
  --stats            print per-frame timings when the run ends
  --log-level <l>    error | warn | info | debug, for this run
  --dump <path>      --analyze: also write the projected markers to this JPEG
";

/// 夹具屏幕的选项。只在带它的构建里列出：调试构建，或带 `fixture` 特性的发布构建。
#[cfg(any(debug_assertions, feature = "fixture"))]
const FIXTURE_USAGE: &str = "\
Debug builds, and release builds with the `fixture` feature
  --fixture <image>              show a screenshot full-screen and move it like the game's map
  --fixture-other <image>        alternate with this picture (the map closing and opening)
  --fixture-pan <dx,dy>          pan per frame in output pixels (default 0,0)
  --fixture-zoom <f>             zoom factor per frame (default 1)
  --fixture-scale <f>            starting zoom (default 1)
  --fixture-fps <n>              frames per second (default 60)
  --fixture-period <s>           seconds each picture is shown when there are two
  --fixture-seconds <n>          how long to run (default 30)
";

#[derive(Default)]
struct Args {
    /// `--monitor`：`None` 表示使用配置好的显示器。
    monitor: Option<usize>,
    seconds: Option<u64>,
    data: Option<String>,
    captures: Option<String>,
    force_gdi: bool,
    no_first_run: bool,
    pure_data: bool,
    hide_overlay: bool,
    stats: bool,
    analyze: Option<String>,
    bench_lock: Option<String>,
    calibrate: bool,
    export: bool,
    ocr_row: Option<String>,
    selftest: bool,
    bench: bool,
    dump: Option<String>,
    log_level: Option<String>,
    help: bool,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture: Option<String>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_other: Option<String>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_pan: Option<String>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_zoom: Option<f64>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_scale: Option<f64>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_fps: Option<f64>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_period: Option<f64>,
    #[cfg(any(debug_assertions, feature = "fixture"))]
    fixture_seconds: Option<f64>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args::default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let value = |name: &str, i: &mut usize| -> Result<String, String> {
            *i += 1;
            argv.get(*i).cloned().ok_or_else(|| format!("{name} needs a value"))
        };
        #[cfg(any(debug_assertions, feature = "fixture"))]
        let number = |name: &str, i: &mut usize| -> Result<f64, String> {
            value(name, i)?
                .parse()
                .map_err(|_| format!("{name} needs a number"))
        };
        match argv[i].as_str() {
            "--monitor" => a.monitor = Some(value("--monitor", &mut i)?.parse().map_err(|_| "--monitor needs a number".to_string())?),
            "--seconds" => a.seconds = Some(value("--seconds", &mut i)?.parse().map_err(|_| "--seconds needs a number".to_string())?),
            "--data" => a.data = Some(value("--data", &mut i)?),
            "--captures" => a.captures = Some(value("--captures", &mut i)?),
            "--dump" => a.dump = Some(value("--dump", &mut i)?),
            "--log-level" => a.log_level = Some(value("--log-level", &mut i)?),
            "--analyze" => a.analyze = Some(value("--analyze", &mut i)?),
            "--bench-lock" => a.bench_lock = Some(value("--bench-lock", &mut i)?),
            "--force-gdi" => a.force_gdi = true,
            "--no-first-run" => a.no_first_run = true,
            "--pure-data" => a.pure_data = true,
            "--hide-overlay" => a.hide_overlay = true,
            "--stats" => a.stats = true,
            "--calibrate" => a.calibrate = true,
            "--export-diagnostics" => a.export = true,
            "--ocr-row" => a.ocr_row = Some(value("--ocr-row", &mut i)?),
            "--selftest" => a.selftest = true,
            "--bench" => a.bench = true,
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture" => a.fixture = Some(value("--fixture", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-other" => a.fixture_other = Some(value("--fixture-other", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-pan" => a.fixture_pan = Some(value("--fixture-pan", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-zoom" => a.fixture_zoom = Some(number("--fixture-zoom", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-scale" => a.fixture_scale = Some(number("--fixture-scale", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-fps" => a.fixture_fps = Some(number("--fixture-fps", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-period" => a.fixture_period = Some(number("--fixture-period", &mut i)?),
            #[cfg(any(debug_assertions, feature = "fixture"))]
            "--fixture-seconds" => a.fixture_seconds = Some(number("--fixture-seconds", &mut i)?),
            #[cfg(not(any(debug_assertions, feature = "fixture")))]
            "--fixture" | "--fixture-other" | "--fixture-pan" | "--fixture-zoom" | "--fixture-scale"
            | "--fixture-fps" | "--fixture-period" | "--fixture-seconds" => {
                return Err("this build has no fixture screen; use a debug build or --features fixture".to_string());
            }
            "--help" | "-h" => a.help = true,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok(a)
}

/// 数据包：可执行文件旁边有就用它，否则用附加在可执行文件后面的包（单文件构建，参见
/// `bundle`），再否则用工作目录里的。
fn data_dir(arg: Option<&str>) -> PathBuf {
    if let Some(d) = arg {
        return PathBuf::from(d);
    }
    let beside = app::exe_dir().join("data");
    if beside.join("manifest.json").is_file() {
        return beside;
    }
    if let Some(bundled) = bundle::data_dir() {
        return bundled;
    }
    PathBuf::from("data")
}

fn captures_dir(args: &Args) -> PathBuf {
    match &args.captures {
        Some(d) => PathBuf::from(d),
        None => data_dir(args.data.as_deref())
            .parent()
            .map(|p| p.join("captures"))
            .unwrap_or_else(|| PathBuf::from("captures")),
    }
}

fn options(args: &Args) -> app::Options {
    app::Options {
        monitor: args.monitor,
        captures_dir: captures_dir(args),
        data_dir: data_dir(args.data.as_deref()),
        seconds: args.seconds,
        no_first_run: args.no_first_run,
        pure_data: args.pure_data,
        force_gdi: args.force_gdi,
        hide_overlay: args.hide_overlay,
        stats: args.stats,
        log_level: args.log_level.clone(),
    }
}

/// 子命令作用的显示器：`--monitor`，否则用配置好的那个，再否则用主显示器。
fn target_monitor(args: &Args) -> usize {
    if let Some(m) = args.monitor {
        return m;
    }
    arcradar_core::config::Config::load(&app::config_path())
        .map(|c| c.monitor)
        .unwrap_or(1)
}

fn target_output(args: &Args) -> Result<OutputInfo, String> {
    let monitor = target_monitor(args);
    let outputs = capture::list_outputs().map_err(|e| format!("无法枚举显示器: {e}"))?;
    if outputs.is_empty() {
        return Err("没有找到显示器".to_string());
    }
    capture::pick_output(&outputs, monitor).ok_or_else(|| format!("找不到显示器 {monitor}（共 {} 个）", outputs.len()))
}

pub fn working_set_mb() -> f64 {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb).is_ok() {
            c.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

/// 进程 CPU 时间，单位秒。
///
/// `GetProcessTimes` 的分辨率是 15.6 ms，分辨不了 0.5% 的读数：同一个空闲循环在几次运行里
/// 测出 0.000%、0.599% 和 1.243%。所以时间改由 `QueryProcessCycleTime` 推出，它的周期计数
/// 是精确的，用的是 `QueryProcessCycleTime / QueryPerformanceCounter` 这个比值：两个计数器
/// 的标称速率相同，所以用周期数除以（每秒 QPC 滴答数）乘以（每个 QPC 滴答的周期数）就得到
/// 秒，不必假设 TSC 频率。调用失败时返回 `None` —— 失败的调用绝不能报告成 0% CPU。
pub fn process_cpu_seconds() -> Option<f64> {
    unsafe {
        let mut cycles = 0u64;
        if QueryProcessCycleTime(GetCurrentProcess(), &mut cycles).is_err() {
            return None;
        }
        let mut freq = 0i64;
        if QueryPerformanceFrequency(&mut freq).is_err() || freq <= 0 {
            return None;
        }
        let cycles_per_qpc = cycles_per_qpc_tick()?;
        Some(cycles as f64 / (freq as f64 * cycles_per_qpc))
    }
}

/// 每个 QPC 滴答对应的周期数，只测一次。
///
/// 这个比值由一小段忙等确定：两个计数器在同一个时间间隔内采样，所以它们的比值就是换算
/// 系数。它必须缓存 —— 每次调用都测一遍要空转 50 ms，实测显示它占了一个核的 34%，而那
/// 正是测量本身烧掉的。
fn cycles_per_qpc_tick() -> Option<f64> {
    static CACHED: LazyLock<Option<f64>> = LazyLock::new(measure_cycles_per_qpc_tick);
    *CACHED
}

fn measure_cycles_per_qpc_tick() -> Option<f64> {
    let c0 = query_cycles()?;
    let q0 = query_qpc()?;
    let mut spin = 0u64;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(50) {
        spin = spin.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    }
    std::hint::black_box(spin);
    let c1 = query_cycles()?;
    let q1 = query_qpc()?;
    let dq = (q1 - q0) as f64;
    let dc = (c1 - c0) as f64;
    if dq <= 0.0 || dc <= 0.0 {
        return None;
    }
    Some(dc / dq)
}

fn query_cycles() -> Option<u64> {
    unsafe {
        let mut c = 0u64;
        if QueryProcessCycleTime(GetCurrentProcess(), &mut c).is_ok() {
            Some(c)
        } else {
            None
        }
    }
}

fn query_qpc() -> Option<i64> {
    unsafe {
        let mut q = 0i64;
        if QueryPerformanceCounter(&mut q).is_ok() {
            Some(q)
        } else {
            None
        }
    }
}

/// Per-Monitor V2，这样叠加层几何与屏幕像素在任何 DPI 下都对得上。
fn set_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn run_selftest(args: &Args) -> Result<(), String> {
    let output = target_output(args)?;
    let mut dup = if args.force_gdi {
        None
    } else {
        match DesktopDup::create(&output) {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("note: desktop duplication unavailable ({e}); the self-test uses GDI");
                None
            }
        }
    };
    let mut gdi = GdiCapture::create(&output).map_err(|e| format!("GDI 抓屏不可用: {e}"))?;
    let device = match &dup {
        Some(d) => d.device().clone(),
        None => capture::create_device().map_err(|e| format!("D3D11 设备创建失败: {e}"))?.0,
    };
    let mut ov = Overlay::create(&device, output.rect).map_err(|e| format!("叠加层创建失败: {e}"))?;
    selftest::run(&device, &mut ov, &mut gdi, dup.as_mut(), &output, args.dump.as_deref())
}

/// 调试构建：全屏显示一张截屏并像游戏地图那样移动它，用来在没有游戏的情况下运行应用。
#[cfg(any(debug_assertions, feature = "fixture"))]
fn run_fixture(args: &Args) -> Result<(), String> {
    let output = target_output(args)?;
    let pan = match args.fixture_pan.as_deref() {
        None => (0.0, 0.0),
        Some(s) => {
            let mut it = s.split(',').map(|v| v.trim().parse::<f64>());
            match (it.next(), it.next()) {
                (Some(Ok(x)), Some(Ok(y))) => (x, y),
                _ => return Err("--fixture-pan needs two numbers, e.g. 3,0".to_string()),
            }
        }
    };
    let motion = fixture::Motion {
        seconds: args.fixture_seconds.unwrap_or(30.0),
        pan,
        zoom: args.fixture_zoom.unwrap_or(1.0),
        scale: args.fixture_scale.unwrap_or(1.0),
        fps: args.fixture_fps.unwrap_or(60.0),
        period: args.fixture_period.unwrap_or(0.0),
    };
    let image = args.fixture.as_deref().ok_or("--fixture needs an image")?;
    fixture::run(&output, Path::new(image), args.fixture_other.as_deref().map(Path::new), &motion)
}

fn run_calibrate(args: &Args) -> Result<(), String> {
    let output = target_output(args)?;
    let mut cap = app::Capture::create(&output, args.force_gdi)?;
    let mut frame = Mat::default();
    cap.snapshot_bgr(&mut frame)?;
    let dir = captures_dir(args);
    // 刚截取到、还没画任何东西的那一帧：以后拿标注后的截屏做测量时，可以拿它来核对。
    println!("原图：{}", calibrate::original(&dir, &frame)?.display());
    for lay in arcradar_core::engine::layouts(frame.cols(), frame.rows()) {
        let ev = arcradar_core::gate::evidence(&frame, (0, 0), &lay).map_err(|e| format!("门控: {e}"))?;
        let path = calibrate::capture(&dir, &frame, &lay)?;
        println!(
            "布局 {:?}（scale {:.4}）：标题亮面积 {:.1}、暗占比 {:.3}、图标行 {} → {}；{}",
            lay.mode,
            lay.scale,
            ev.title_area,
            ev.title_dark,
            ev.rows,
            if ev.open() { "打开" } else { "关闭" },
            path.display()
        );
    }
    Ok(())
}

/// `--export-diagnostics` 在写报告之前让主循环跑多久：够从冷启动看到一张打开的地图并锁定
/// （参考图已记住时实测约 0.8 s，地图未知时约 3–4 s），再长就不值得为一份报告等了。
const EXPORT_SECONDS: u64 = 5;

fn run_export(args: &Args) -> Result<(), String> {
    // 报告讲的是引擎从屏幕上得出了什么。`App::start` 只是把各个部件搭起来；立刻导出写出的
    // 是一份空报告（`locked: false`、没有匹配、没有矩形、没有标记 —— 2026-12-15 实测）。
    // 所以让主循环先跑一会儿，够看到一张打开的地图并锁定，然后导出那个状态。
    let mut o = options(args);
    if o.seconds.is_none() {
        o.seconds = Some(EXPORT_SECONDS);
    }
    let mut a = app::App::start(&o)?;
    // 用主循环而不是 `run`：`run` 结束时会关闭，而 `shutdown` 清掉的正是报告要讲的状态
    // （工具栏布局、叠加层自己的矩形）。
    a.run_loop(&o)?;
    let dir = a.export_diagnostics()?;
    println!("诊断已导出到 {}", dir.display());
    Ok(())
}

/// 像锁定那样读一张静态图里图例的第一行：门控 → 面板 → 裁剪 → OCR → 它匹配到的事件名。
/// 这是 `legend_event` 的验证入口。
fn run_ocr_row(args: &Args) -> Result<(), String> {
    let path = args.ocr_row.as_deref().ok_or("--ocr-row needs an image")?;
    let bytes = std::fs::read(path).map_err(|e| format!("无法读取 {path}: {e}"))?;
    let buf = opencv::core::Vector::<u8>::from_slice(&bytes);
    let frame = opencv::imgcodecs::imdecode(&buf, opencv::imgcodecs::IMREAD_COLOR)
        .map_err(|e| format!("无法解码 {path}: {e}"))?;
    let layouts = arcradar_core::engine::layouts(frame.cols(), frame.rows());
    let Some(lay) = layouts.iter().find(|lay| {
        arcradar_core::gate::evidence(&frame, (0, 0), lay).map(|e| e.open()).unwrap_or(false)
    }) else {
        println!("{path}: 地图门控不成立（不是打开的地图）");
        return Ok(());
    };
    let panels = arcradar_core::panels::detect(&frame, (0, 0), lay).map_err(|e| format!("panels: {e}"))?;
    println!(
        "{path}: 布局 {:?}，图例 {:?}，任务面板 {:?}",
        lay.mode, panels.legend, panels.task
    );
    let Some(crop) = legend_event::row_crop(&frame, lay, &panels) else {
        println!("  图例第一行裁不出来（没有图例，或行高不对）");
        return Ok(());
    };
    match legend_event::read_lines(&crop) {
        Some(lines) => {
            println!("  OCR：{lines:?}");
            match legend_event::event_from_text(&lines, None, "") {
                Some((cn, name, _)) => println!("  → 图例事件：{cn}（{name}）"),
                None => println!("  → 第一行不是事件行（按排期兜底）"),
            }
        }
        None => println!("  OCR 不可用（没有中文 OCR 语言包，或 PowerShell 失败）"),
    }
    Ok(())
}

/// 在真实桌面上给截取路径计时：一次获取、桌面复制回读加颜色转换，以及同一帧走 GDI。
///
/// 真实运行的空闲 CPU 占比和每帧开销由 `--stats` 给出。
fn run_bench(args: &Args) -> Result<(), String> {
    let output = target_output(args)?;
    let mut cap = app::Capture::create(&output, args.force_gdi)?;
    let (w, h) = (output.width() as i32, output.height() as i32);
    println!("target: monitor {} {}x{}; capture: {}", target_monitor(args), w, h, cap.label());

    let n = args.seconds.unwrap_or(10) as usize;
    let mut s_probe = Series::new("acquire (changed?)", n * 60);
    let mut s_dup = Series::new("duplication full frame → BGR", n * 60);
    let mut s_map = Series::new("  of which: GPU → CPU map", n * 60);
    let mut s_cvt = Series::new("  of which: BGRA → BGR", n * 60);
    let mut s_gdi = Series::new("gdi full frame → BGR", n * 60);
    let mut frame = Mat::default();
    let mut gdi = Mat::default();
    let deadline = Instant::now() + Duration::from_secs(n as u64);
    let mut changed = 0u64;
    // 每次读取都把两条路径比一遍：桌面静止时差值是两条路径自身的误差，屏幕在动时差值里
    // 还包含两次读取之间画面发生的运动。
    let (mut diffs, mut worst) = (0u64, 0.0f64);
    while Instant::now() < deadline {
        s_probe.start();
        let got = cap.acquire()?;
        s_probe.stop();
        changed += got as u64;
        if cap.has_frame() {
            s_dup.start();
            let (map_ms, convert_ms) = cap.full_bgr_timed(&mut frame)?;
            s_dup.stop();
            s_map.samples_ms.push(map_ms);
            s_cvt.samples_ms.push(convert_ms);
        }
        s_gdi.start();
        cap.gdi_bgr(&mut gdi)?;
        s_gdi.stop();
        if cap.has_frame() && frame.size().ok() == gdi.size().ok() {
            let mut d = Mat::default();
            opencv::core::absdiff(&frame, &gdi, &mut d).map_err(|e| format!("absdiff: {e}"))?;
            let m = opencv::core::mean(&d, &opencv::core::no_array()).map_err(|e| format!("mean: {e}"))?;
            let diff = (m[0] + m[1] + m[2]) / 3.0;
            diffs += 1;
            worst = worst.max(diff);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let mut rows = vec![(s_probe.name, s_probe.stats()), (s_gdi.name, s_gdi.stats())];
    if cap.dup.is_some() {
        rows.insert(1, (s_dup.name, s_dup.stats()));
        rows.insert(2, (s_map.name, s_map.stats()));
        rows.insert(3, (s_cvt.name, s_cvt.stats()));
    }
    println!();
    print_table(&rows);
    println!();
    let counters = cap
        .dup_counters()
        .map(|(frames, timeouts)| format!("; duplication delivered {frames} frame(s), {timeouts} timeout(s)"))
        .unwrap_or_default();
    println!(
        "desktop changed on {changed} acquires{counters}; duplication vs gdi compared {diffs} times, worst mean abs diff {worst:.3} / 255; working set: {:.1} MB",
        working_set_mb()
    );
    // NFR-1，就这条路径能测到的范围：每一行对照它所属那帧的预算。没有样本的行在这次运行里
    // 没被走到，不算通过。
    println!("conclusion (NFR-1, this path only):");
    for (name, stats, budget_ms, what) in [
        (s_probe.name, s_probe.stats(), 1.0, "空闲探针"),
        (s_dup.name, s_dup.stats(), 12.0, "拖动单帧"),
        (s_gdi.name, s_gdi.stats(), 12.0, "拖动单帧"),
    ] {
        if stats.count == 0 {
            println!("  {name}: not measured in this run");
        } else {
            println!(
                "  {name}: median {:.3} ms vs {what} budget {budget_ms:.0} ms → {}",
                stats.median_ms,
                if stats.median_ms <= budget_ms { "PASS" } else { "FAIL" }
            );
        }
    }
    Ok(())
}

/// 当前进程是否以管理员令牌运行。
fn is_elevated() -> bool {
    // SAFETY: 没有参数；该 API 只读取当前进程的令牌。
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 把一个参数写成 `ShellExecuteW` 再看到时保持不变的命令行记号。
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        if c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// 当前进程不是管理员时，以管理员身份重新启动交互式应用。
///
/// 只有当前台窗口的完整性级别不高于非管理员进程自身时，热键才会送达该进程（UIPI）。游戏
/// 在 WeGame 下以管理员身份运行，所以普通启动时只要游戏在前台就永远收不到 F9/F10/F11：
/// 2026-12-15 实测 —— 热键注册成功了（另一个针对它们的 `RegisterHotKey` 以错误 1409 失败），
/// 按 F9 却没有产生 `WM_HOTKEY`；同样的探测从管理员进程发出则立刻收到。所以交互式运行通过
/// `runas` 动词把控制权交给自己的一个管理员副本。
///
/// 命令行工具不需要热键，保持原样。`ARCRADAR_NO_ELEVATE=1` 跳过这次交接，并且万一提权后
/// 又回到非管理员进程，也会让循环停下来。本进程启动了管理员副本、应当退出时返回 true。
fn elevate_interactive() -> bool {
    if is_elevated() || std::env::var_os("ARCRADAR_NO_ELEVATE").is_some() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut params = String::new();
    for arg in std::env::args().skip(1) {
        if !params.is_empty() {
            params.push(' ');
        }
        params.push_str(&quote_arg(&arg));
    }
    let verb: Vec<u16> = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let parameters = wide(&params);
    // SAFETY: 三个字符串都以 NUL 结尾且比这次调用活得久；不需要窗口。
    let ret = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR(verb.as_ptr()),
            windows::core::PCWSTR(file.as_ptr()),
            windows::core::PCWSTR(parameters.as_ptr()),
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if ret.0 as usize > 32 {
        true
    } else {
        eprintln!("提示：未能以管理员身份重新启动（UIPI：游戏以管理员运行时，非管理员进程收不到热键）。继续以当前身份运行。");
        false
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    if args.help {
        print!("{USAGE}");
        #[cfg(any(debug_assertions, feature = "fixture"))]
        print!("{FIXTURE_USAGE}");
        return Ok(());
    }
    set_dpi_awareness();
    let data = data_dir(args.data.as_deref());
    // 交互式应用会把自己以管理员身份重启（为了热键，参见 `elevate_interactive`）；命令行
    // 工具不用热键，按启动时的身份运行。
    #[allow(unused_mut)]
    let mut interactive = args.analyze.is_none()
        && args.bench_lock.is_none()
        && !args.calibrate
        && !args.export
        && args.ocr_row.is_none()
        && !args.selftest
        && !args.bench;
    #[cfg(any(debug_assertions, feature = "fixture"))]
    {
        interactive = interactive && args.fixture.is_none();
    }
    if interactive && elevate_interactive() {
        return Ok(());
    }
    match (&args.analyze, &args.bench_lock) {
        (Some(image), _) => app::analyze(Path::new(image), Some(&data), args.dump.as_deref().map(Path::new)),
        (None, Some(image)) => app::bench_lock(Path::new(image), &data),
        (None, None) if args.calibrate => run_calibrate(&args),
        (None, None) if args.export => run_export(&args),
        (None, None) if args.ocr_row.is_some() => run_ocr_row(&args),
        (None, None) if args.selftest => run_selftest(&args),
        (None, None) if args.bench => run_bench(&args),
        #[cfg(any(debug_assertions, feature = "fixture"))]
        (None, None) if args.fixture.is_some() => run_fixture(&args),
        (None, None) => {
            if !data.join("manifest.json").is_file() {
                return Err(format!("找不到数据包 {}（用 --data 指定目录）", data.display()));
            }
            let mut a = app::App::start(&options(&args))?;
            a.run(&options(&args))
        }
    }
}

fn main() {
    // 发布构建没有自己的控制台；它是从某个控制台启动时，就打印到那个控制台里。
    #[cfg(not(debug_assertions))]
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    // 外壳 API 需要模块句柄存在；先碰它一下，能把加载器缺失变成一条消息，而不是悄悄退出。
    if let Err(e) = unsafe { GetModuleHandleW(None) } {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
