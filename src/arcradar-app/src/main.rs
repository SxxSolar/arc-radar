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
mod event_hud;
mod capture;
mod diag;
#[cfg(any(debug_assertions, feature = "fixture"))]
mod fixture;
mod guidance;
mod icon_bitmap;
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
use opencv::core::{Mat, Scalar, Vector};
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
  arcradar-app --ui-preview-shot <dir>   render offline UI preview screenshots onto clean map stills

Options
  --monitor <n>      target monitor, 1 = primary (default: the configured monitor)
  --seconds <n>      stop after n seconds
  --data <dir>       data pack directory (default: data next to the executable)
  --captures <dir>   where calibration screenshots go (default: captures next to the data pack)
  --force-gdi        capture with GDI instead of desktop duplication
  --no-first-run     do not show the first-run notice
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
    hide_overlay: bool,
    stats: bool,
    analyze: Option<String>,
    bench_lock: Option<String>,
    calibrate: bool,
    export: bool,
    ocr_row: Option<String>,
    selftest: bool,
    bench: bool,
    ui_preview_shot: Option<String>,
    #[cfg(debug_assertions)]
    assets_shot: Option<String>,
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
            "--hide-overlay" => a.hide_overlay = true,
            "--stats" => a.stats = true,
            "--calibrate" => a.calibrate = true,
            "--export-diagnostics" => a.export = true,
            "--ocr-row" => a.ocr_row = Some(value("--ocr-row", &mut i)?),
            "--selftest" => a.selftest = true,
            "--bench" => a.bench = true,
            "--ui-preview-shot" => a.ui_preview_shot = Some(value("--ui-preview-shot", &mut i)?),
            #[cfg(debug_assertions)]
            "--assets-shot" => a.assets_shot = Some(value("--assets-shot", &mut i)?),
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

/// 通用的 D2D 离屏渲染辅助：在隐藏窗口（DirectComposition 表面）上用真实 `Overlay` 的 D2D 管线把 `Scene`
/// 画进离屏纹理并读回预乘 BGRA 像素，绝不弹出可见游戏窗、不读取桌面其它窗口像素。
fn render_scene_bgra(device: &windows::Win32::Graphics::Direct3D11::ID3D11Device, scene: &overlay::Scene, w: i32, h: i32) -> Result<Vec<u8>, String> {
    let rect = windows::Win32::Foundation::RECT { left: 0, top: 0, right: w.max(1), bottom: h.max(1) };
    let mut ov = Overlay::create(device, rect).map_err(|e| format!("create offscreen overlay: {e}"))?;
    ov.hide();
    ov.align_offscreen_origin(w, h);
    ov.render_to_pixels(scene, w, h)
}

/// 把预乘 BGRA 缓冲按 `(x, y)` alpha 合成到 OpenCV BGR 画布上（裁剪在画布内）。
fn composite_bgra(dst: &mut Mat, bgra: &[u8], w: i32, h: i32, x: i32, y: i32) {
    for row in 0..h {
        let dy = y + row;
        if dy < 0 || dy >= dst.rows() {
            continue;
        }
        let ptr = dst.ptr_mut(dy).unwrap();
        let dst_w = dst.cols();
        let row_slice = unsafe { std::slice::from_raw_parts_mut(ptr, (dst_w * 3) as usize) };
        let src_row = &bgra[(row * w * 4) as usize..((row + 1) * w * 4) as usize];
        for col in 0..w {
            let dx = x + col;
            if dx < 0 || dx >= dst_w {
                continue;
            }
            let px = &src_row[(col * 4) as usize..(col * 4 + 4) as usize];
            let a = px[3] as f64 / 255.0;
            if a <= 0.001 {
                continue;
            }
            let inv = 1.0 - a;
            let o = (dx * 3) as usize;
            for c in 0..3 {
                row_slice[o + c] = (px[c] as f64 + row_slice[o + c] as f64 * inv).clamp(0.0, 255.0).round() as u8;
            }
        }
    }
}

fn save_png(path: &Path, mat: &Mat) -> Result<(), String> {
    let mut buf = Vector::<u8>::new();
    opencv::imgcodecs::imencode(".png", mat, &mut buf, &Vector::<i32>::new()).map_err(|e| format!("imencode: {e}"))?;
    std::fs::write(path, buf.to_vec()).map_err(|e| format!("write {}: {e}", path.display()))
}

fn decode_image(path: &Path) -> Result<Mat, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let m = opencv::imgcodecs::imdecode(&Vector::<u8>::from_slice(&bytes), opencv::imgcodecs::IMREAD_COLOR)
        .map_err(|e| format!("decode {}: {e}", path.display()))?;
    if m.empty() {
        return Err(format!("empty image {}", path.display()));
    }
    Ok(m)
}

/// 把底图里的个人隐私标识（右下角 `openid[...]` 那一行，实测 y 为底边上方 66..28px）整行涂黑，
/// 不碰同一底边更高的图标列与左侧 ESC 操作栏，确保输出图绝不含 openid。
fn redact_openid(mat: &mut Mat) {
    let (w, h) = (mat.cols(), mat.rows());
    let scale = (h as f64 / 1080.0).max(1.0);
    let y0 = (h as f64 - 68.0 * scale).round().max(0.0) as i32;
    let x0 = (w as f64 * 0.66).round() as i32;
    let rect = opencv::core::Rect::new(x0, y0, w - x0, (h - y0).max(1));
    let _ = opencv::imgproc::rectangle(mat, rect, Scalar::new(14.0, 14.0, 18.0, 0.0), -1, opencv::imgproc::LINE_8, 0);
}

/// 在 3440 底图上无缝去除烘焙在顶部的旧工具栏：实测旧工具条文字行位于 y 80..140（顶部边框细线 y≈79、底边细线 y≈140，
/// 横跨 x 735..2635），用其上方 y 52..64 与下方 y 148..160 的干净底图逐列纵向线性插值还原底色与地图顶边框。
fn clean_baked_overlays(mat: &mut Mat) {
    let (w, h) = (mat.cols(), mat.rows());
    if w != 3440 || h != 1440 {
        return;
    }
    let src = mat.clone();
    unsafe {
        // 旧工具栏自身边框实测位于 y=80..81 与 y=138..139，文字 y=84..134；y=140..148 是原生地图顶框线，必须保留。
        for y in 77..140 {
            let t = (y as f32 - 76.0) / (141.0 - 76.0);
            let dp = mat.ptr_mut(y).unwrap() as *mut u8;
            for x in 776..2666 {
                let p_top = src.ptr(76).unwrap() as *const u8;
                let p_bot = src.ptr(141).unwrap() as *const u8;
                let o = (x * 3) as usize;
                for c in 0..3 {
                    let v = *p_top.add(o + c) as f32 * (1.0 - t) + *p_bot.add(o + c) as f32 * t;
                    *dp.add(o + c) = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        // 右下角截图时旧独立活动悬浮窗残留（实测文字 x 2440..2790, y 1100..1289）：
        // 用上方 y=1094 与下方 y=1290 的同列干净深蓝面板底色纵向插值抹除，避免新旧两张排期卡同框。
        for y in 1098..1290 {
            let t = (y as f32 - 1094.0) / (1290.0 - 1094.0);
            let dp = mat.ptr_mut(y).unwrap() as *mut u8;
            for x in 2428..2805 {
                let p_top = src.ptr(1094).unwrap() as *const u8;
                let p_bot = src.ptr(1290).unwrap() as *const u8;
                let o = (x * 3) as usize;
                for c in 0..3 {
                    let v = *p_top.add(o + c) as f32 * (1.0 - t) + *p_bot.add(o + c) as f32 * t;
                    *dp.add(o + c) = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

struct PreviewScene {
    lay: arcradar_core::layout::Layout,
    transform: arcradar_core::lock::Similarity,
    geo: arcradar_core::geo::Geo,
    panels: arcradar_core::panels::Panels,
    layer: u32,
    map_zh: String,
    set: std::sync::Arc<arcradar_core::markers::MarkerSet>,
    clean: Mat,
}

/// 对底图跑真实引擎锁定几何（与 `--analyze` 同一套 `Engine` 逻辑），保证点位来自真实投影而不是编造坐标。
fn build_preview_scene(
    pack: &std::sync::Arc<arcradar_core::data::Pack>,
    clean_frame: &Mat,
    original_for_gate: &Mat,
    map_id: &str,
    preferred_layer: u32,
) -> Result<PreviewScene, String> {
    use arcradar_core::engine::{Engine, Frame, SelfCapture};
    use arcradar_core::layout::{Layout, Mode};

    // 注意：对 3440 的 `clean_frame` 做旧工具栏遮盖会略微改变顶部边距梯度，因此引擎锁定一律用未涂盖的 `original_for_gate`
    //（除了 openid 涂黑不影响门控/图例，原图可被引擎正常锁定），拿到真实 transform/geo/panels/lay 后再叠加到干净底图上。
    let mut engine = Engine::new(pack.clone());
    let _ = engine.prewarm(&pack.ref_keys());
    let mut out = Frame::default();
    let mut locked_streak = 0usize;
    for i in 0..(pack.ref_keys().len() * 4 + 80) {
        out = engine.step(original_for_gate, i as f64 * 0.25, &SelfCapture::default()).map_err(|e| format!("engine: {e}"))?;
        if engine.is_locked() && engine.key().is_some_and(|k| k.starts_with(&format!("{map_id}_{preferred_layer}_"))) {
            locked_streak += 1;
            if locked_streak >= 6 {
                break;
            }
        } else {
            locked_streak = 0;
        }
    }
    let key = engine.key().map(str::to_string).or_else(|| out.key.clone()).ok_or_else(|| format!("engine failed to lock {map_id} screenshot: {:?}", out.note))?;
    println!("preview scene locked: {key} (inliers {})", out.match_.map(|m| m.inliers).unwrap_or(0));
    let (m_map, layer) = key_parts_of(&key).unwrap_or((map_id.to_string(), preferred_layer));
    let lay = engine.layout().unwrap_or_else(|| Layout::new(Mode::Center, clean_frame.cols(), clean_frame.rows()));
    let transform = engine.transform().ok_or("locked transform missing")?;
    let geo = engine.geo().ok_or("locked geo missing")?;
    let panels = out.panels.clone().unwrap_or(arcradar_core::panels::Panels { legend: None, task: None, window: lay.map_view() });
    let set = app::load_cn_markers(pack, &m_map)?;
    let map_zh = pack.manifest.maps.get(&m_map).map(|d| d.zh.clone()).unwrap_or_else(|| m_map.clone());
    Ok(PreviewScene {
        lay,
        transform,
        geo,
        panels,
        layer,
        map_zh,
        set: std::sync::Arc::new(set),
        clean: clean_frame.clone(),
    })
}

fn key_parts_of(key: &str) -> Option<(String, u32)> {
    let (head, _) = key.rsplit_once('_')?;
    let (map, layer) = head.rsplit_once('_')?;
    Some((map.to_string(), layer.parse().ok()?))
}

/// `--ui-preview-shot <out_dir>`：离线实渲第二轮 UI「地图底图（涂黑 openid、3440 去旧顶栏）+ 真实点位叠加
///（撤离/暗门默认关闭 + 活动专属细琥珀环星角标）+ 顶部窄薄一行工具条 + 类型悬停小下拉 + 右下角常驻活动排期卡片」。
/// 把窗口坐标（相对目标输出左上角 `rect.x0/y0`）的 `Scene` 平移为窗口局部 `(0..w, 0..h)` 坐标，
/// 供离屏 D2D 目标（`(0,0)` 为原点）渲染该独立窗口的内容——与真实多窗口叠加的 z 序与遮挡完全一致。
fn shift_scene_to_local(scene: &overlay::Scene, dx: f32, dy: f32) -> overlay::Scene {
    let mut out = scene.clone();
    for p in out.panels.iter_mut().chain(out.over_panels.iter_mut()) {
        p.x0 += dx; p.x1 += dx; p.y0 += dy; p.y1 += dy;
    }
    for s in out.strokes.iter_mut() {
        s.x0 += dx; s.x1 += dx; s.y0 += dy; s.y1 += dy;
    }
    for t in out.texts.iter_mut().chain(out.over_texts.iter_mut()) {
        t.x += dx; t.y += dy;
    }
    for sp in out.sprites.iter_mut() {
        sp.x += dx; sp.y += dy;
    }
    out
}

fn run_ui_preview_shot(args: &Args) -> Result<(), String> {
    use arcradar_core::config::Config;
    use arcradar_core::events::Schedule;

    let out_dir = PathBuf::from(args.ui_preview_shot.as_deref().unwrap_or(".scratch/ui-round2-shots"));
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("create {}: {e}", out_dir.display()))?;

    let data_path = args
        .data
        .clone()
        .or_else(|| std::env::var("ARCRADAR_DATA_DIR").ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir(args.data.as_deref()));
    let (pack, _) = arcradar_core::data::Pack::open(&data_path).map_err(|e| format!("Pack::open {}: {e}", data_path.display()))?;
    let pack = std::sync::Arc::new(pack);

    let shots_dir = std::env::var("ARCRADAR_SCREENSHOTS_DIR").unwrap_or_else(|_| "screenshots".into());
    let bg_1920_path = Path::new(&shots_dir).join("raid_blue-gate_L1_plain_01.png");
    let bg_3440_path = Path::new(&shots_dir).join("异常截图2.png");

    let raw_1920 = decode_image(&bg_1920_path)?;
    let mut gate_1920 = raw_1920.clone();
    redact_openid(&mut gate_1920);
    let mut clean_1920 = raw_1920.clone();
    redact_openid(&mut clean_1920);
    let scene_1920 = build_preview_scene(&pack, &clean_1920, &gate_1920, "blue-gate", 1)?;

    let raw_3440 = decode_image(&bg_3440_path)?;
    let mut gate_3440 = raw_3440.clone();
    redact_openid(&mut gate_3440);
    let mut clean_3440 = raw_3440.clone();
    redact_openid(&mut clean_3440);
    clean_baked_overlays(&mut clean_3440);
    let scene_3440 = build_preview_scene(&pack, &clean_3440, &gate_3440, "blue-gate", 1)?;

    // 模拟当前蓝门正进行「寒潮」（地图专属活动）+「收割者」：寒潮带非 manual 真实时间窗，驱动专属点自动叠加与琥珀外环星标。
    let now_ms: i64 = 1_800_000_000_000;
    let sched_body = serde_json::json!({
        "code": 0, "data": {
            "serverTime": now_ms, "voteCounting": false,
            "ongoing": [
                {"mapId":"TheBlueGate","eventName":"寒潮","eventNameEn":"Cold Snap","startTime": now_ms - 600_000, "endTime": now_ms + 1_620_000},
                {"mapId":"TheBlueGate","eventName":"收割者","eventNameEn":"Harvester","startTime": now_ms - 120_000, "endTime": now_ms + 4_620_000}
            ],
            "upcoming": [
                {"mapId":"TheBlueGate","eventName":"深度探测","eventNameEn":"Landing ProbesFinalFight","startTime": now_ms + 2_913_000, "endTime": now_ms + 4_713_000},
                {"mapId":"TheBlueGate","eventName":"“族母”","eventNameEn":"Matriarch","startTime": now_ms + 5_850_000, "endTime": now_ms + 7_650_000},
                {"mapId":"TheBlueGate","eventName":"安保协议","eventNameEn":"Secured Grounds","startTime": now_ms + 6_900_000, "endTime": now_ms + 8_700_000}
            ]
        }
    }).to_string();
    let schedule = Schedule::parse(&sched_body, app::now()).map_err(|e| format!("schedule parse: {e}"))?;

    let device = capture::create_device().map_err(|e| format!("D3D11 device: {e}"))?.0;

    struct Comp {
        map_out: render::SceneOutput,
        bar: render::Toolbar,
        list: Option<render::Dropdown>,
        card: render::Dropdown,
        enabled_ui: Vec<bool>,
        explicit_ui: Vec<bool>,
        special_row_count: usize,
        auto_kind_count: usize,
    }

    let make_comp = |ps: &PreviewScene, category_open: Option<render::Category>| -> Comp {
        let cfg = Config::default();
        let ke = arcradar_core::markers::kind_events(&ps.set, &pack.kinds, ps.layer);
        let active_bits = schedule.active_bits("blue-gate", now_ms);
        let manual_off = std::collections::HashSet::new();
        // 与 `app.rs` 相同：配置默认种类 ∪ 会话活动专属自动叠加种类。
        let (mut enabled_ui, explicit_ui) = cfg.kinds_with(&pack.kinds, &std::collections::BTreeMap::new());
        let auto = arcradar_core::markers::auto_event_kinds("blue-gate", &pack.kinds, &ke, Some(&schedule), now_ms, &active_bits, true, &manual_off);
        for (i, a) in auto.iter().enumerate() {
            if *a {
                enabled_ui[i] = true;
            }
        }
        let auto_kind_count = auto.iter().filter(|&&v| v).count();
        let special_row_count = ps.set.rows.iter().filter(|r| {
            let k = pack.kinds.get(r.kind).unwrap();
            render::is_event_special_row("blue-gate", &active_bits, r, k)
        }).count();
        let map_out = render::build_with_options(
            &render::SceneInput {
                lay: &ps.lay,
                panels: &ps.panels,
                transform: &ps.transform,
                geo: &ps.geo,
                map: "blue-gate",
                layer: ps.layer,
                set: Some(&ps.set),
                kinds: &pack.kinds,
                enabled: &enabled_ui,
                explicit: &explicit_ui,
                active_bits: &active_bits,
                config: &cfg,
                show_markers: true,
                mouse: None,
            },
            Some(&ke),
            Some(&schedule),
            now_ms,
            true,
            &manual_off,
        );
        let bar = render::toolbar(&render::ToolbarInput {
            lay: &ps.lay,
            map_zh: &ps.map_zh,
            recognition: None,
            kinds: &pack.kinds,
            enabled: &enabled_ui,
            categories: render::category_counts(&pack.kinds, &enabled_ui),
            preset: "默认",
            category_open,
            right_limit: render::safe_right_limit(&ps.lay, ps.panels.legend.map(|l| l.left)),
        });
        let list = category_open.map(|c| {
            // 悬停入口胶囊的下边缘略向上对齐其中心 x（子列表挂在对应入口下方）。
            let left_x = bar.entry_rect(c).map(|r| r.x0).unwrap_or(bar.bar_rect.x0);
            let row_counts = render::kind_row_counts(&ps.set, &pack.kinds, ps.layer, &active_bits);
            render::kind_list(&render::KindListInput {
                lay: &ps.lay,
                category: c,
                kinds: &pack.kinds,
                enabled: &enabled_ui,
                counts: Some(&row_counts),
                events: Some(&ke),
                left_x,
                anchor_y1: bar.bar_rect.y1,
                right_limit: render::safe_right_limit(&ps.lay, ps.panels.legend.map(|l| l.left)),
                bottom_limit: render::bottom_limit(&ps.lay),
            })
        });
        let data = event_hud::activity_card_data(Some("blue-gate"), None, Some(&schedule), now_ms, &["Cold Snap".to_string(), "Matriarch".to_string()]);
        let card = render::activity_card(&render::ActivityCardInput {
            lay: &ps.lay,
            map_zh: &ps.map_zh,
            data: &data,
            legend: ps.panels.legend,
            window: ps.panels.window,
        });
        Comp { map_out, bar, list, card, enabled_ui, explicit_ui, special_row_count, auto_kind_count }
    };

    let paint_comp = |base: &Mat, comp: &Comp, annotate_card: bool| -> Result<Mat, String> {
        let (w, h) = (base.cols(), base.rows());
        let mut img = base.clone();
        // 第 1 层：点位全屏叠加层（原点 (0,0)）。
        let m_px = render_scene_bgra(&device, &comp.map_out.scene, w, h)?;
        composite_bgra(&mut img, &m_px, w, h, 0, 0);
        // 第 2 层：顶部窄薄工具条窗口（原点为 bar.rect 左上角）。
        let br = comp.bar.rect;
        let b_local = shift_scene_to_local(&comp.bar.scene, -(br.x0 as f32), -(br.y0 as f32));
        let b_px = render_scene_bgra(&device, &b_local, br.width().max(1), br.height().max(1))?;
        composite_bgra(&mut img, &b_px, br.width().max(1), br.height().max(1), br.x0, br.y0);
        // 第 3 层：类型悬停小下拉窗口（压在点位与工具条之上，与真实 `kind_list` Overlay 窗口一致）。
        if let Some(l) = comp.list.as_ref() {
            let lr = l.rect;
            let l_local = shift_scene_to_local(&l.scene, -(lr.x0 as f32), -(lr.y0 as f32));
            let l_px = render_scene_bgra(&device, &l_local, lr.width().max(1), lr.height().max(1))?;
            composite_bgra(&mut img, &l_px, lr.width().max(1), lr.height().max(1), lr.x0, lr.y0);
        }
        // 第 4 层：右下角活动排期卡片窗口。
        let cr = comp.card.rect;
        let c_local = shift_scene_to_local(&comp.card.scene, -(cr.x0 as f32), -(cr.y0 as f32));
        let c_px = render_scene_bgra(&device, &c_local, cr.width().max(1), cr.height().max(1))?;
        composite_bgra(&mut img, &c_px, cr.width().max(1), cr.height().max(1), cr.x0, cr.y0);
        redact_openid(&mut img);
        if annotate_card {
            // 细琥珀外框标出右下角活动排期卡片边界（外扩 4px，不遮卡片内部），方便核对它与原生图例、底部 ESC 栏的间距。
            let r = comp.card.rect;
            let _ = opencv::imgproc::rectangle(&mut img, opencv::core::Rect::new(r.x0 - 4, r.y0 - 4, r.width() + 8, r.height() + 8), Scalar::new(23.0, 196.0, 249.0, 0.0), 1, opencv::imgproc::LINE_8, 0);
        }
        Ok(img)
    };

    // 01：默认窄薄一行工具条 + 右下活动卡片 + 点位（extraction/hatch 关闭且 Tile sprite 数为 0）
    let comp_default = make_comp(&scene_1920, None);
    let tile_count = comp_default.map_out.scene.sprites.iter().filter(|s| s.shape == badge::Shape::Tile).count();
    let star_count = comp_default.map_out.scene.sprites.iter().filter(|s| s.shape == badge::Shape::Star).count();
    let ext_on = comp_default.enabled_ui[pack.kinds.id_of("locations", "extraction").unwrap() as usize];
    let hatch_on = comp_default.enabled_ui[pack.kinds.id_of("locations", "hatch").unwrap() as usize];
    let ext_explicit = comp_default.explicit_ui[pack.kinds.id_of("locations", "extraction").unwrap() as usize];
    let hatch_explicit = comp_default.explicit_ui[pack.kinds.id_of("locations", "hatch").unwrap() as usize];
    println!(
        "EVIDENCE 1920 default: extraction explicit={ext_explicit} ui={ext_on}, hatch explicit={hatch_explicit} ui={hatch_on}, Tile sprites={tile_count} (all sprites={}, Star corner badges={star_count}, special_rows_on_map={}, auto_kinds_on={})",
        comp_default.map_out.scene.sprites.len(), comp_default.special_row_count, comp_default.auto_kind_count,
    );
    let legend_mask_1920 = scene_1920.panels.legend.map(|l| l.mask(&scene_1920.panels.window, arcradar_core::layout::ref_px(arcradar_core::panels::LEGEND_PAD_Y, scene_1920.lay.scale)));
    let legend_bottom_1920 = scene_1920.panels.legend.map(|l| l.bottom);
    println!(
        "RECT 1920 bar={:?} (w={}, h={}, legend_left={:?}, legend_bottom={:?}, legend_mask={:?}); card={:?} (w={}, h={}, bottom_limit={}, keepout={:?}); gate TITLE={:?}, ICON={:?}",
        comp_default.bar.bar_rect, comp_default.bar.bar_rect.width(), comp_default.bar.bar_rect.height(),
        scene_1920.panels.legend.map(|l| l.left), legend_bottom_1920, legend_mask_1920,
        comp_default.card.rect, comp_default.card.rect.width(), comp_default.card.rect.height(),
        render::bottom_limit(&scene_1920.lay), arcradar_core::panels::keepout(&scene_1920.lay),
        scene_1920.lay.rect(arcradar_core::gate::TITLE_RECT),
        scene_1920.lay.rect([arcradar_core::gate::ICON_X0, arcradar_core::gate::ICON_Y0, arcradar_core::gate::ICON_X1, arcradar_core::gate::ICON_Y1]),
    );
    let shot1 = paint_comp(&scene_1920.clean, &comp_default, false)?;
    save_png(&out_dir.join("01-toolbar-and-bottomright-schedule.png"), &shot1)?;
    // 附赠一张纯点位特写放大图（单独文件，不贴进 01 全屏图），证明撤离/暗门白色方块为 0、活动专属细环+星角标清晰。
    let map_w = scene_1920.lay.map_view().width();
    let inset_w = (map_w as f64 * 0.42) as i32;
    let inset_h = (inset_w as f64 * 0.68) as i32;
    let sx0 = scene_1920.lay.map_view().x0 + map_w / 2 - inset_w / 3;
    let sy0 = scene_1920.lay.map_view().y0 + 150;
    if let Ok(sub) = shot1.roi(opencv::core::Rect::new(sx0, sy0, inset_w, inset_h)) {
        let mut z = Mat::default();
        if opencv::imgproc::resize(&sub, &mut z, opencv::core::Size::new(inset_w * 2, inset_h * 2), 0.0, 0.0, opencv::imgproc::INTER_NEAREST).is_ok() {
            save_png(&out_dir.join("01b-marker-slim-ring-star-zoom.png"), &z)?;
        }
    }

    // 02：鼠标悬停「容器▾」弹出类型小下拉 + 右下角卡片仍在（纯全屏合成，无贴图遮挡）
    let comp_drop = make_comp(&scene_1920, Some(render::Category::Containers));
    if let Some(l) = comp_drop.list.as_ref() {
        println!("RECT 1920 dropdown: {:?} (w={}, h={}, right_limit={})", l.rect, l.rect.width(), l.rect.height(), render::safe_right_limit(&scene_1920.lay, scene_1920.panels.legend.map(|l| l.left)));
    }
    let shot2 = paint_comp(&scene_1920.clean, &comp_drop, false)?;
    save_png(&out_dir.join("02-type-hover-dropdown.png"), &shot2)?;

    // 03：3440×1440 全屏合成（窄工具条 + 红框区活动卡片）
    let comp_3440 = make_comp(&scene_3440, None);
    let legend_bottom_3440 = scene_3440.panels.legend.map(|l| l.bottom);
    let legend_mask_3440 = scene_3440.panels.legend.map(|l| l.mask(&scene_3440.panels.window, arcradar_core::layout::ref_px(arcradar_core::panels::LEGEND_PAD_Y, scene_3440.lay.scale)));
    println!(
        "RECT 3440 bar={:?} (w={}, h={}, legend_left={:?}, legend_bottom={:?}, legend_mask={:?}); card={:?} (w={}, h={}, bottom_limit={}, keepout={:?}); gate TITLE={:?}, ICON={:?}",
        comp_3440.bar.bar_rect, comp_3440.bar.bar_rect.width(), comp_3440.bar.bar_rect.height(),
        scene_3440.panels.legend.map(|l| l.left), legend_bottom_3440, legend_mask_3440,
        comp_3440.card.rect, comp_3440.card.rect.width(), comp_3440.card.rect.height(),
        render::bottom_limit(&scene_3440.lay), arcradar_core::panels::keepout(&scene_3440.lay),
        scene_3440.lay.rect(arcradar_core::gate::TITLE_RECT),
        scene_3440.lay.rect([arcradar_core::gate::ICON_X0, arcradar_core::gate::ICON_Y0, arcradar_core::gate::ICON_X1, arcradar_core::gate::ICON_Y1]),
    );
    let shot3 = paint_comp(&scene_3440.clean, &comp_3440, false)?;
    save_png(&out_dir.join("03-3440-overview.png"), &shot3)?;
    // 附赠一张 3440 右侧图例 + 活动卡片局部原像素裁切，核对卡片落在原生图例下方与 ESC 栏上方的精确间距。
    let r3 = comp_3440.card.rect;
    let lx = (r3.x0 - 100).max(0);
    let rx = (r3.x1 + 120).min(3440);
    if let Ok(sub) = shot3.roi(opencv::core::Rect::new(lx, 80, rx - lx, 1350)) {
        if let Ok(m) = sub.try_clone() {
            save_png(&out_dir.join("03b-3440-right-column-detail.png"), &m)?;
        }
    }

    println!("ui round-2 preview screenshots written to {}", out_dir.display());
    Ok(())
}

/// `--assets-shot <out_dir>`（仅调试构建）：把离线图层点位、工具栏与事件面板合成到干净的
/// 参考底图上，用真实 `Overlay` Direct2D 窗口渲染后抓屏保存 PNG，用于仓库说明图。
#[cfg(debug_assertions)]
fn run_assets_shot(args: &Args) -> Result<(), String> {
    use arcradar_core::config::Config;
    use arcradar_core::events::Schedule;
    use arcradar_core::layout::{Layout, Mode, Rect};
    use arcradar_core::lock::Similarity;
    use arcradar_core::markers::MarkerSet;
    use arcradar_core::panels::Panels;
    use opencv::core::{Mat, Scalar, Size, Vector};
    use opencv::imgproc::{INTER_LINEAR, warp_affine};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos, HWND_TOPMOST};

    let out_dir = PathBuf::from(args.assets_shot.as_deref().unwrap_or(".scratch/assets-new"));
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    let pack_dir = args
        .data
        .clone()
        .or_else(|| std::env::var("ARCRADAR_DATA_DIR").ok())
        .unwrap_or_else(|| "data".to_string());
    let pack = arcradar_core::data::Pack::open(Path::new(&pack_dir))
        .map_err(|e| format!("Pack::open failed: {e}"))?
        .0;

    let map_id = "blue-gate";
    let layer: u32 = 1; // 地表
    let loaded = pack.load_ref(&format!("{map_id}_{layer}_detail")).map_err(|e| format!("load_ref: {e}"))?;
    let set = app::load_cn_markers(&pack, map_id)?;
    if set.rows.is_empty() {
        return Err(format!("{map_id} has no markers in {}", pack_dir));
    }

    let now_ms = (app::now() * 1000.0) as i64;
    let body = serde_json::json!({
        "code": 0,
        "data": {
            "serverTime": now_ms,
            "voteCounting": false,
            "ongoing": [
                {"mapId":"TheBlueGate","eventName":"收获季节","eventNameEn":"Harvest Season","startTime": now_ms - 600_000, "endTime": now_ms + 1_480_000},
                {"mapId":"TheBlueGate","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime": now_ms - 300_000, "endTime": now_ms + 900_000}
            ],
            "upcoming": [
                {"mapId":"TheBlueGate","eventName":"上锁的大门","eventNameEn":"Locked Gate","startTime": now_ms + 1_860_000, "endTime": now_ms + 3_660_000},
                {"mapId":"TheBlueGate","eventName":"寒潮","eventNameEn":"Cold Snap","startTime": now_ms + 3_960_000, "endTime": now_ms + 5_760_000}
            ]
        }
    })
    .to_string();
    let _schedule = Schedule::parse(&body, app::now()).map_err(|e| format!("schedule: {e}"))?;

    let config = Config::default();
    let mut enabled = config.enabled_kinds(&pack.kinds);
    for i in 0..pack.kinds.len() {
        if let Some(k) = pack.kinds.get(i as u16)
            && (k.category == "events" || k.category == "nature")
        {
            enabled[i] = true;
        }
    }
    let explicit = vec![false; pack.kinds.len()];
    let active_bits = vec![3u8, 6u8, 7u8, 9u8];

    const W: i32 = 1920;
    const H: i32 = 1080;
    let lay = Layout::new(Mode::Center, W, H);

    // 底图：把参考图灰度图按 `Similarity` 映射到 W×H 画布。
    let render_frame = |frame_set: &MarkerSet, transform: &Similarity, _show_panel: bool, icon_scale: f64, out_name: &str| -> Result<(), String> {
        let mut src_bgr = Mat::default();
        opencv::imgproc::cvt_color(&loaded.gray, &mut src_bgr, opencv::imgproc::COLOR_GRAY2BGR, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT)
            .map_err(|e| e.to_string())?;
        // 稍微压暗底图，让彩色徽标更突出。
        let mut dark_bg = Mat::default();
        opencv::core::multiply(&src_bgr, &opencv::core::Scalar::all(0.82), &mut dark_bg, 1.0, -1).map_err(|e| e.to_string())?;
        src_bgr = dark_bg;
        let mut m = unsafe { opencv::core::Mat::new_rows_cols(2, 3, opencv::core::CV_64F) }.map_err(|e| e.to_string())?;
        unsafe {
            let p = m.data_mut() as *mut f64;
            *p.add(0) = transform.scale;
            *p.add(1) = 0.0;
            *p.add(2) = transform.tx;
            *p.add(3) = 0.0;
            *p.add(4) = transform.scale;
            *p.add(5) = transform.ty;
        }
        let mut bg = Mat::default();
        warp_affine(&src_bgr, &mut bg, &m, Size::new(W, H), INTER_LINEAR, opencv::core::BORDER_CONSTANT, Scalar::default()).map_err(|e| e.to_string())?;

        let panels = Panels { legend: None, task: None, window: Rect::new(20, 125, W - 20, H - 10) };
        let mut cfg = config.clone();
        cfg.icon_scale = icon_scale;
        let out = render::build(&render::SceneInput {
            lay: &lay,
            panels: &panels,
            transform,
            geo: &loaded.geo,
            map: map_id,
            layer,
            set: Some(frame_set),
            kinds: &pack.kinds,
            enabled: &enabled,
            explicit: &explicit,
            active_bits: &active_bits,
            config: &cfg,
            show_markers: true,
            mouse: None,
        });
        let bar = render::toolbar(&render::ToolbarInput {
            lay: &lay,
            map_zh: pack.manifest.maps.get(map_id).map(|m| m.zh.as_str()).unwrap_or(map_id),
            recognition: None,
            kinds: &pack.kinds,
            enabled: &enabled,
            categories: render::category_counts(&pack.kinds, &enabled),
            preset: "默认",
            category_open: None,
            right_limit: render::safe_right_limit(&lay, None),
        });
        let mut scene = out.scene;
        for p in bar.scene.panels.into_iter() { scene.panels.push(p); }
        for s in bar.scene.strokes.into_iter() { scene.strokes.push(s); }
        for t in bar.scene.texts.into_iter() { scene.texts.push(t); }
        scene.over_panels.extend(bar.scene.over_panels);
        scene.over_texts.extend(bar.scene.over_texts);

        let out_info = target_output(args)?;
        let base_x = out_info.rect.left + 40;
        let base_y = out_info.rect.top + 40;

        unsafe extern "system" fn bg_proc(hwnd: windows::Win32::Foundation::HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
            if msg == windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND {
                return windows::Win32::Foundation::LRESULT(1);
            }
            unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wp, lp) }
        }

        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, RegisterClassExW, ShowWindow, WNDCLASSEXW, SW_HIDE, SW_SHOW,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            };
            let module = GetModuleHandleW(None).map_err(|e| format!("module: {e}"))?;
            let class_w: Vec<u16> = "ArcRadarAssetsShotBg".encode_utf16().chain(Some(0)).collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(bg_proc),
                hInstance: module.into(),
                lpszClassName: windows::core::PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let hwnd_bg = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows::core::PCWSTR(class_w.as_ptr()),
                windows::core::w!("ArcRadar assets background"),
                WS_POPUP,
                base_x, base_y, W, H,
                None, None, Some(module.into()), None,
            ).map_err(|e| format!("bg window: {e}"))?;
            let _ = ShowWindow(hwnd_bg, SW_SHOW);
            let _ = SetWindowPos(hwnd_bg, Some(HWND_TOPMOST), base_x, base_y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);

            // 画底图到背景窗口 DC。
            let hdc = GetDC(Some(hwnd_bg));
            let tmp_dc = CreateCompatibleDC(Some(hdc));
            let tmp_bmp = CreateCompatibleBitmap(hdc, W, H);
            let old_tmp = SelectObject(tmp_dc, tmp_bmp.into());
            let mut bgr24 = vec![0u8; (W * H * 3) as usize];
            std::ptr::copy_nonoverlapping(bg.data(), bgr24.as_mut_ptr(), bgr24.len());
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 24, biCompression: BI_RGB.0 as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            windows::Win32::Graphics::Gdi::SetDIBitsToDevice(
                tmp_dc, 0, 0, W as u32, H as u32, 0, 0, 0, H as u32,
                bgr24.as_ptr() as *const core::ffi::c_void, &bmi, DIB_RGB_COLORS,
            );
            BitBlt(hdc, 0, 0, W, H, Some(tmp_dc), 0, 0, SRCCOPY).map_err(|e| format!("BitBlt: {e}"))?;
            SelectObject(tmp_dc, old_tmp);
            let _ = DeleteObject(tmp_bmp.into());
            let _ = DeleteDC(tmp_dc);
            ReleaseDC(Some(hwnd_bg), hdc);

            let device = capture::create_device().map_err(|e| format!("D3D11 device: {e}"))?.0;
            let output_rect = windows::Win32::Foundation::RECT {
                left: base_x, top: base_y, right: base_x + W, bottom: base_y + H,
            };
            let mut ov = Overlay::create(&device, output_rect).map_err(|e| format!("Overlay::create: {e}"))?;
            let _ = SetWindowPos(ov.hwnd, Some(HWND_TOPMOST), base_x, base_y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            pump_win(250);
            ov.render(&scene).map_err(|e| format!("overlay render: {e}"))?;
            ov.show();
            pump_win(450);

            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, W, H);
            let old = SelectObject(mem, bmp.into());
            BitBlt(mem, 0, 0, W, H, Some(screen), base_x, base_y, SRCCOPY).map_err(|e| format!("grab: {e}"))?;
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0 as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (W * H * 4) as usize];
            let got = GetDIBits(mem, bmp, 0, H as u32, Some(buf.as_mut_ptr() as *mut core::ffi::c_void), &mut info, DIB_RGB_COLORS);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            if got == 0 { return Err("GetDIBits returned 0".into()); }

            let mut bgra = Mat::new_rows_cols(H, W, opencv::core::CV_8UC4).map_err(|e| e.to_string())?;
            std::ptr::copy_nonoverlapping(buf.as_ptr(), bgra.data_mut(), buf.len());
            let mut bgr = Mat::default();
            opencv::imgproc::cvt_color(&bgra, &mut bgr, opencv::imgproc::COLOR_BGRA2BGR, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT).map_err(|e| e.to_string())?;
            let mut out_buf = Vector::<u8>::new();
            opencv::imgcodecs::imencode(".png", &bgr, &mut out_buf, &Vector::<i32>::new()).map_err(|e| e.to_string())?;
            std::fs::write(out_dir.join(out_name), out_buf.to_vec()).map_err(|e| format!("write png: {e}"))?;

            drop(ov);
            let _ = ShowWindow(hwnd_bg, SW_HIDE);
            let _ = DestroyWindow(hwnd_bg);
            pump_win(150);
            println!("saved {} (sprites={}, texts={})", out_dir.join(out_name).display(), scene.sprites.len(), scene.texts.len());
        }
        Ok(())
    };

    // 1) 全图视图：让参考图铺满整个画布（无黑边），并只画落在图内且在画面内的点位。
    let img_w = loaded.gray.cols() as f64;
    let img_h = loaded.gray.rows() as f64;
    let scale_full = (W as f64 / img_w).max(H as f64 / img_h);
    let tx_full = W as f64 * 0.5 - img_w * 0.5 * scale_full;
    let ty_full = H as f64 * 0.52 - img_h * 0.5 * scale_full;
    let transform_full = Similarity { scale: scale_full, tx: tx_full, ty: ty_full };
    let mut map_set = set.clone();
    map_set.rows.retain(|r| {
        let (ix, iy) = loaded.geo.world_to_image(r.lat, r.lng);
        let in_pic = ix >= loaded.pic.x0 as f64 + 30.0
            && ix <= loaded.pic.x1 as f64 - 30.0
            && iy >= loaded.pic.y0 as f64 + 30.0
            && iy <= loaded.pic.y1 as f64 - 30.0;
        let (sx, sy) = transform_full.to_screen(ix, iy);
        in_pic && sx >= 30.0 && sx <= W as f64 - 30.0 && sy >= 115.0 && sy <= H as f64 - 30.0
    });
    render_frame(&map_set, &transform_full, false, 1.0, "screenshot-map.png")?;

    // 2) 局部特写：取点位中位数附近的密集区域放大，并打开右侧事件面板。
    let mut xs: Vec<f64> = set.rows.iter().map(|r| r.lat).collect();
    let mut ys: Vec<f64> = set.rows.iter().map(|r| r.lng).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (mlat, mlng) = (xs[xs.len() / 2], ys[ys.len() / 2]);
    let (cx, cy) = loaded.geo.world_to_image(mlat, mlng);
    let scale_zoom = 0.118 * 2.4;
    let tx_zoom = W as f64 * 0.44 - cx * scale_zoom;
    let ty_zoom = H as f64 * 0.52 - cy * scale_zoom;
    render_frame(&set, &Similarity { scale: scale_zoom, tx: tx_zoom, ty: ty_zoom }, true, 1.15, "screenshot-layer.png")?;

    Ok(())
}

fn pump_win(ms: u64) {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
    let deadline = Instant::now() + Duration::from_millis(ms);
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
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
    if guidance::is_elevated() || std::env::var_os("ARCRADAR_NO_ELEVATE").is_some() {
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
        && !args.bench
        && args.ui_preview_shot.is_none();
    #[cfg(debug_assertions)]
    {
        interactive = interactive && args.assets_shot.is_none();
    }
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
        (None, None) if args.ui_preview_shot.is_some() => run_ui_preview_shot(&args),
        #[cfg(debug_assertions)]
        (None, None) if args.assets_shot.is_some() => run_assets_shot(&args),
        #[cfg(any(debug_assertions, feature = "fixture"))]
        (None, None) if args.fixture.is_some() => run_fixture(&args),
        (None, None) => {
            if !data.join("manifest.json").is_file() {
                return Err(format!("找不到数据包 {}（用 --data 指定目录）", data.display()));
            }
            let mut a = app::App::start(&options(&args))?;
            notify_unelevated(interactive, &mut a);
            a.run(&options(&args))
        }
    }
}

/// 进程以非提权方式运行（提权被拒绝、提权失败，或 `ARCRADAR_NO_ELEVATE=1`）时，给出一次
/// 气泡提示：游戏以管理员身份运行时热键送不到本程序，而用户从屏幕上看不出原因。
///
/// 只提示，不改变提权流程本身。判定是纯函数（[`guidance::ElevationNotice`]）；「只给一次」
/// 靠 `%LOCALAPPDATA%\ArcRadar` 下的记录文件，完整说明随时可以从托盘「为什么看不到叠加层」
/// 打开。
fn notify_unelevated(interactive: bool, app: &mut app::App) {
    let local = app::local_dir();
    let mut notice = guidance::ElevationNotice::new(guidance::elevation_notice_shown(&local));
    if !notice.decide(interactive, guidance::is_elevated()) {
        return;
    }
    warn!("未以管理员身份运行：游戏以管理员身份运行时热键可能不可用，给出一次提示");
    app.shell.notify(guidance::ELEVATION_SUMMARY);
    if !guidance::remember_elevation_notice(&local) {
        warn!("未提权提示的记录写入失败：{}", local.display());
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
