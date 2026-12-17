//! 应用本体：截屏 → 引擎 → 点位 → 叠加层，外加外壳（托盘、热键）。
//!
//! 所有需要步调一致的工作都由一个线程完成：它泵送外壳的消息，在地图打开时抓取一帧
//! （地图关闭时以 5 Hz 抓一小块裁剪），把帧交给引擎，投影点位并绘制结果。网络工作跑在
//! 自己的线程上，通过共享槽位发布结果，所以慢速下载绝不会拖慢一帧。
//!
//! 点位数据 © MetaForge — <https://metaforge.app/arc-raiders>

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arcradar_core::config::{Config, SessionKinds};
use arcradar_core::data::{MAPS, PACK_VERSION, Pack};
use arcradar_core::engine::{CONFIRM_FEATURES, CONFIRM_SIZE, Engine, Frame, SelfCapture};
use arcradar_core::events::{self, Schedule, Source};
use arcradar_core::gate;
use arcradar_core::kinds::KindTable;
use arcradar_core::layout::{Layout, Rect, ref_px};
use arcradar_core::lock;
use arcradar_core::markers::MarkerSet;
use arcradar_core::panels;
use opencv::core::{Mat, VectorToVec};
use opencv::prelude::*;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
    GetAwarenessFromDpiAwarenessContext, GetDpiAwarenessContextForProcess,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SW_SHOWNORMAL};
use windows::core::PCWSTR;

use crate::capture::{DesktopDup, GdiCapture, OutputInfo, bgr_from_bgra};
use crate::overlay::{Overlay, Scene};
use crate::render::{self, SceneInput, ToolbarAction};
use crate::shell::{Command, FirstRunChoice, HotkeyAction, HotkeySpec, Shell, ShellEvent, Tint};
use crate::timing::Series;
use crate::{debug, diag, info, log, net, warn};

/// 空闲：每 200 ms 探测一次门控。FR-1 要求地图打开后 0.2 s 内被检测到，
/// 所以这个频率已经是最坏情况。
pub const IDLE_PERIOD: Duration = Duration::from_millis(200);
/// 空闲，且桌面复制从未交付过帧：自会话创建以来桌面没有变化，所以第一次变化
/// （地图打开）会作为桌面复制帧到达，此后恢复正常频率。GDI 轮询只覆盖会话启动时
/// 地图就已经打开的情况，每秒运行一次。
pub const IDLE_NO_FRAME_PERIOD: Duration = Duration::from_secs(1);
/// 地图打开且在移动：每个 60 Hz 刷新周期一帧。
pub const OPEN_PERIOD: Duration = Duration::from_millis(16);
/// 地图打开且静止：按 30 Hz 每帧轮询一次桌面（NFR-1 的静止地图一行）。
pub const OPEN_STILL_PERIOD: Duration = Duration::from_millis(33);
/// 地图打开且静止：无论是否变化，都按这个频率用上一次结果重建场景，
/// 用于事件倒计时、悬停提示和后台到达的点位数据。
pub const OPEN_REFRESH: Duration = Duration::from_millis(250);
/// 一帧耗时超过这个值，下一次截屏就降到 30 Hz。
pub const SLOW_FRAME: Duration = Duration::from_millis(14);
/// 应用运行期间 OpenCV 的线程池。OpenCV 默认每个逻辑核心一个线程（本机 20 个），
/// 每个并行区域都会唤醒全部线程：拖动地图时实测负载 5.3 个核，大部分是处理小图时的
/// 线程唤醒。逐帧工作期间线程池保持这个大小；锁定期间会为它自己的时长临时放开
/// （见 `arcradar_core::engine::LOCK_THREADS`）。2026-12-11 在 3440x1440 夹具上实测，
/// 拖动地图：这个大小下每帧 9.4 ms、占一个核的 34%，而用满所有核时是 13.0 ms、72%。
pub const OPENCV_THREADS: i32 = 6;
/// GDI 兜底路径读帧不可能快于这个间隔。
pub const GDI_PERIOD: Duration = Duration::from_millis(33);
/// 点位数据比这个更旧时，在地图打开时于后台刷新（FR-11）。
pub const MARKER_TTL_S: f64 = 7.0 * 24.0 * 3600.0;
/// 点位数据在这么近的时间内刷新过的地图不再刷新。
pub const REFRESH_RETRY_S: f64 = 10.0 * 60.0;
/// 事件排期刷新周期。
pub const SCHEDULE_PERIOD: Duration = Duration::from_secs(60);
/// 桌面复制连续重建多少次仍未交付帧，截屏就退回 GDI。
pub const MAX_CAPTURE_REBUILDS: u32 = 2;
/// 之后截屏在 GDI 上停留多久，单位秒。
pub const GDI_RETRY_S: u64 = 30;
/// 目标输出按这个频率检查分辨率或显示器变化。
pub const OUTPUT_CHECK: Duration = Duration::from_secs(1);
/// 配置文件按这个频率检查是否变化（`app-shell` 的 `config-file`）。
pub const CONFIG_POLL: Duration = Duration::from_secs(2);
/// 目标输出的 HDR 状态按这个频率读取。它只在用户于显示设置里开关 HDR 时才变化，
/// 所以轮询不必比这更快。
pub const HDR_CHECK: Duration = Duration::from_secs(10);
/// 空闲 CPU 占比在这么多启动工作（加载点位、预载上一次的参考图）完成之后才开始测量：
/// NFR-2 说的是运行中的应用，而不是它最初几秒。
pub const WARM_UP: Duration = Duration::from_secs(5);

const CN_SCHEDULE_URL: &str = "https://arc-api.qq.com/arc-web-mp-server/mp/api/wiki/getMapEventList";
const CN_REFERER: &str = "https://arc.qq.com/act/a20261201tools/index.html";
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MARKERS_URL: &str = "https://metaforge.app/api/game-map-data?tableID=arc_map_data&mapID=";
const MARKERS_UA: &str = "arc-radar/0.1 (screen-only overlay; +https://metaforge.app/arc-raiders)";
const ATTRIBUTION: &str = "Map data © MetaForge — https://metaforge.app/arc-raiders";

/// 数据线程发布的内容。
#[derive(Default)]
pub struct Data {
    /// 最近一次的排期结果，含手动事件。
    pub schedule: Option<Arc<Schedule>>,
    /// 按地图 id 组织的点位集合。
    pub markers: BTreeMap<String, Arc<MarkerSet>>,
    /// 给人看的问题列表（缺参考图、下载失败）。
    pub problems: Vec<String>,
    /// 地图 → 上一次下载尝试的 Unix 秒数，这样下载失败的地图不会在每次打开地图时重试。
    pub refresh_tried: BTreeMap<String, f64>,
    /// 排期请求进行中时置位。
    pub schedule_busy: Arc<AtomicBool>,
    /// 以上任何一项变化时自增。
    pub revision: u64,
}

/// 应用的启动方式。
pub struct Options {
    /// `--monitor`：本次运行的目标显示器。`None` 取配置里的那个。
    pub monitor: Option<usize>,
    pub data_dir: PathBuf,
    /// 校准截屏和诊断文件夹的存放位置。
    pub captures_dir: PathBuf,
    pub seconds: Option<u64>,
    pub no_first_run: bool,
    /// `--pure-data`：以纯数据模式启动，不询问。
    pub pure_data: bool,
    pub force_gdi: bool,
    pub hide_overlay: bool,
    pub stats: bool,
    /// 本次运行覆盖配置里的日志级别。
    pub log_level: Option<String>,
}

impl Stats {
    fn new() -> Self {
        Self {
            idle: Series::new("idle probe (5 Hz)", 4096),
            open_still: Series::new("map open, still", 8192),
            open_moving: Series::new("map open, moving (engine)", 8192),
            total_moving: Series::new("map open, moving (frame + scene)", 8192),
            total_still: Series::new("map open, still (frame + scene)", 8192),
            read: Series::new("map open, frame readback", 8192),
            stages: [
                Series::new("  engine: gate", 8192),
                Series::new("  engine: panels", 8192),
                Series::new("  engine: lock / track", 8192),
            ],
            track_stages: [
                Series::new("    track: warp", 8192),
                Series::new("    track: pyramids", 8192),
                Series::new("    track: flow forward", 8192),
                Series::new("    track: flow backward", 8192),
                Series::new("    track: fit", 8192),
                Series::new("    track: corner filter", 8192),
                Series::new("    track: step, other", 8192),
            ],
            track_prep: [
                Series::new("    track: working image", 8192),
                Series::new("    track: overlay fill", 8192),
                Series::new("    track: still check", 8192),
            ],
            lock: Series::new("map open → locked", 256),
            // 花在寻找参考图上的帧：探测落空和锁定本身。
            // 它们不是稳态帧，不该算进静止或移动那几行。
            searching: Series::new("map open, searching (frame + scene)", 512),
            cpu_warm: None,
        }
    }

    fn rows(&self) -> Vec<(&'static str, crate::timing::Stats)> {
        let mut rows = vec![
            (self.idle.name, self.idle.stats()),
            (self.open_still.name, self.open_still.stats()),
            (self.open_moving.name, self.open_moving.stats()),
            (self.read.name, self.read.stats()),
            (self.total_still.name, self.total_still.stats()),
            (self.total_moving.name, self.total_moving.stats()),
            (self.lock.name, self.lock.stats()),
            (self.searching.name, self.searching.stats()),
        ];
        for s in &self.stages {
            rows.push((s.name, s.stats()));
        }
        for s in &self.track_stages {
            rows.push((s.name, s.stats()));
        }
        for s in &self.track_prep {
            rows.push((s.name, s.stats()));
        }
        rows
    }
}

/// 桌面复制，后面跟着 GDI 兜底。
pub struct Capture {
    pub dup: Option<DesktopDup>,
    pub gdi: GdiCapture,
    device: ID3D11Device,
    output: OutputInfo,
    /// 桌面复制是否已经交付过帧。在交付之前，它的暂存纹理是黑的，所以所有读取都走 GDI。
    has_frame: bool,
}

impl Capture {
    pub fn create(output: &OutputInfo, force_gdi: bool) -> Result<Self, String> {
        let gdi = GdiCapture::create(output).map_err(|e| format!("GDI 抓屏不可用: {e}"))?;
        let mut dup = None;
        if force_gdi {
            info!("抓屏：按 --force-gdi 使用 GDI");
        } else {
            match DesktopDup::create(output) {
                Ok(d) => {
                    info!("抓屏：桌面复制 {}", d.path.label());
                    dup = Some(d);
                }
                Err(e) => {
                    let why = if crate::capture::is_access_denied(&e) {
                        "输出已被其它桌面复制会话占用"
                    } else {
                        "不可用"
                    };
                    warn!("桌面复制{why}（{e}），改用 GDI");
                }
            }
        }
        let device = match &dup {
            Some(d) => d.device().clone(),
            None => crate::capture::create_device().map_err(|e| format!("D3D11 设备创建失败: {e}"))?.0,
        };
        Ok(Self {
            dup,
            gdi,
            device,
            output: output.clone(),
            has_frame: false,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// 桌面复制是否已经交付过带图像的帧。在交付之前，所有读取都走 GDI，
    /// 并且可以确定自会话创建以来桌面没有变化过。
    pub fn has_frame(&self) -> bool {
        self.dup.is_none() || self.has_frame
    }

    /// 桌面复制自身的 `(帧数, 超时数)` 计数，存在桌面复制时才有。
    pub fn dup_counters(&self) -> Option<(u64, u64)> {
        self.dup.as_ref().map(|d| d.counters())
    }

    pub fn label(&self) -> &'static str {
        if self.dup.is_some() { "desktop duplication" } else { "gdi" }
    }

    /// 自上次调用以来桌面是否变化过，并取走这一帧。GDI 没有这种判断，总是直接读取。
    ///
    /// 会等待桌面复制的第一帧：桌面复制只在桌面变化时才交付帧，在那之前没有东西可读。
    pub fn acquire(&mut self) -> Result<bool, String> {
        self.acquire_with(&[])
    }

    /// 同上，但只从帧里拷出 `rects`（桌面像素）而不是整个输出：空闲探测在
    /// 3440x1440 桌面上只读两条横带。GDI 路径会忽略 `rects`，它没有可供裁剪的帧。
    pub fn acquire_with(&mut self, rects: &[RECT]) -> Result<bool, String> {
        let Some(d) = &mut self.dup else {
            return Ok(true);
        };
        let wait = if self.has_frame { 0 } else { 250 };
        let got = if rects.is_empty() {
            d.acquire(wait)
        } else {
            d.acquire_regions(wait, rects)
        }
        .map_err(|e| format!("acquire: {e}"))?;
        self.has_frame |= got;
        Ok(got || !self.has_frame)
    }

    /// 整个输出转成 BGR，不论走哪条截屏路径：调用方要一帧，所以先取一帧。
    pub fn snapshot_bgr(&mut self, dst: &mut Mat) -> Result<(), String> {
        self.acquire()?;
        self.full_bgr(dst)
    }

    /// 同 [`full_bgr`](Self::full_bgr)，另外返回映射与转换耗时，单位毫秒。
    pub fn full_bgr_timed(&mut self, dst: &mut Mat) -> Result<(f64, f64), String> {
        match &mut self.dup {
            Some(d) if self.has_frame && d.full_current() => d.read_full_bgr_timed(dst),
            _ => self.gdi_bgr(dst).map(|()| (0.0, 0.0)),
        }
    }

    /// 上一次 `acquire` 取到的帧，按截屏交付的原样（BGRA），在 `read` 运行期间有效。
    /// 引擎只测量其中若干矩形并只转换这些部分。
    pub fn with_frame<R>(&mut self, read: impl FnOnce(&Mat) -> Result<R, String>) -> Result<R, String> {
        match &mut self.dup {
            Some(d) if self.has_frame && d.full_current() => d.with_full_frame(read),
            _ => {
                let px = self.gdi.grab(self.output.rect).map_err(|e| format!("gdi: {e}"))?;
                let (w, h) = (self.output.width() as i32, self.output.height() as i32);
                // SAFETY：`px` 在整个调用期间持有 `w * h * 4` 字节，且图像只读取它们。
                let image = unsafe {
                    Mat::new_rows_cols_with_data_unsafe(h, w, opencv::core::CV_8UC4, px.as_ptr() as *mut c_void, (w as usize) * 4)
                }
                .map_err(|e| format!("frame header: {e}"))?;
                read(&image)
            }
        }
    }

    /// 整个输出转成 BGR，取自上一次 `acquire` 拿到的帧。
    ///
    /// 只为局部区域取的帧（空闲探测的两条横带）从未被完整拷贝过，所以地图打开后的
    /// 第一帧走 GDI 读取。每次打开地图只发生一次，耗时约 25 ms，总好过读一张空的或
    /// 过期的纹理。
    pub fn full_bgr(&mut self, dst: &mut Mat) -> Result<(), String> {
        match &mut self.dup {
            Some(d) if self.has_frame && d.full_current() => d.read_full_bgr(dst),
            _ => self.gdi_bgr(dst),
        }
    }

    /// 整个输出经 GDI 转成 BGR，不管另一条路径手里有什么。
    pub fn gdi_bgr(&mut self, dst: &mut Mat) -> Result<(), String> {
        let px = self.gdi.grab(self.output.rect).map_err(|e| format!("gdi: {e}"))?;
        bgr_from_bgra(px, self.output.width() as i32, self.output.height() as i32, dst)
    }

    /// 上一次 `acquire_with` 调用的第 `i` 个矩形，BGRA 格式；GDI 路径读取的矩形
    /// 直接从屏幕取。
    pub fn region_bgra(&mut self, i: usize, r: RECT) -> Result<&[u8], String> {
        match &mut self.dup {
            Some(d) if self.has_frame => d.read_region(i).map_err(|e| format!("readback: {e}")),
            _ => self.gdi.grab(r).map_err(|e| format!("gdi: {e}")),
        }
    }

    /// 失败后重建桌面复制；创建不出来时继续留在 GDI 上。
    ///
    /// 新会话还没有交付过任何东西：它的暂存纹理是黑的，所以在第一帧到达之前读取都走 GDI。
    pub fn recover(&mut self) -> bool {
        match DesktopDup::create(&self.output) {
            Ok(d) => {
                info!("桌面复制已重建");
                self.dup = Some(d);
                self.has_frame = false;
                true
            }
            Err(e) => {
                warn!("桌面复制无法重建（{e}），改用 GDI");
                self.dup = None;
                false
            }
        }
    }
}

pub fn to_desktop(output: &OutputInfo, r: Rect) -> RECT {
    RECT {
        left: output.rect.left + r.x0,
        top: output.rect.top + r.y0,
        right: output.rect.left + r.x1,
        bottom: output.rect.top + r.y1,
    }
}

/// 系统时钟上的秒数。
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `%APPDATA%\ArcRadar\config.json`
pub fn config_path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    Path::new(&base).join("ArcRadar").join("config.json")
}

/// `%LOCALAPPDATA%\ArcRadar`
pub fn local_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    Path::new(&base).join("ArcRadar")
}

/// 可执行文件所在的目录。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

/// 把文件交给外壳的默认应用打开。
fn open_path(path: &Path) {
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb = wide("open");
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// `"<map>_<layer>_<spec>"` → 地图与图层。地图 id 含 `-`，绝不含 `_`。
fn key_parts(key: &str) -> Option<(&str, u32)> {
    let (head, _) = key.rsplit_once('_')?;
    let (map, layer) = head.rsplit_once('_')?;
    Some((map, layer.parse().ok()?))
}

/// 文件的修改时间与长度：靠这一对来发现磁盘上的变化。
fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 配置里的名字对应的日志级别。
fn level_of(name: &str) -> log::Level {
    match name {
        "error" => log::Level::Error,
        "warn" => log::Level::Warn,
        "debug" => log::Level::Debug,
        _ => log::Level::Info,
    }
}

/// 四个热键，顺序与窗口过程所知的顺序一致。
fn hotkey_specs(config: &Config) -> Vec<HotkeySpec> {
    vec![
        HotkeySpec::new(HotkeyAction::ToggleOverlay, &config.hotkeys.toggle_overlay),
        HotkeySpec::new(HotkeyAction::TogglePanel, &config.hotkeys.toggle_panel),
        HotkeySpec::new(HotkeyAction::CyclePreset, &config.hotkeys.cycle_preset),
        HotkeySpec::new(HotkeyAction::TogglePureData, &config.hotkeys.toggle_pure_data),
    ]
}

/// 配置里没有任何地图的事件表认识的事件名：`with_manual` 会丢弃它们，所以它们
/// 永远不会显示任何东西，并且要把是哪些告诉用户。
fn manual_names_no_map_knows(events: &[String]) -> Vec<String> {
    events
        .iter()
        .map(|name| name.trim())
        .filter(|name| !MAPS.iter().any(|m| events::event_bits(m).iter().any(|(n, _)| n == name)))
        .map(str::to_string)
        .collect()
}

/// 矩形表示为 `[x0, y0, x1, y1]`，所有报告都用的形式。
fn rect_json(r: Rect) -> serde_json::Value {
    serde_json::json!([r.x0, r.y0, r.x1, r.y1])
}

/// 本进程的 DPI 感知级别，取系统报告的值。
fn dpi_awareness() -> &'static str {
    // SAFETY：两次调用都只读取本进程自己的状态，不取得任何所有权。
    let awareness =
        unsafe { GetAwarenessFromDpiAwarenessContext(GetDpiAwarenessContextForProcess(GetCurrentProcess())) };
    if awareness == DPI_AWARENESS_UNAWARE {
        "unaware"
    } else if awareness == DPI_AWARENESS_SYSTEM_AWARE {
        "system"
    } else if awareness == DPI_AWARENESS_PER_MONITOR_AWARE {
        "per-monitor"
    } else {
        "unknown"
    }
}

/// JSON 文档开头附近的数值字段（`"fetched": 123.0`），不解析整个文件就读出来。
fn header_number(text: &str, key: &str) -> Option<f64> {
    let head = &text[..text.len().min(512)];
    let at = head.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = head[at..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e' || c == 'E' || c == '+'))?;
    rest[..end].parse().ok()
}

fn markers_path(local: &Path, map: &str) -> PathBuf {
    local.join("markers").join(format!("{map}.json"))
}

/// 一张地图的点位：运行时缓存比数据包里的那份更新、且是为当前数据包布局写入时用缓存，
/// 否则用数据包。
fn load_markers(pack: &Pack, local: &Path, map: &str) -> Result<MarkerSet, String> {
    let mut text = pack.read_markers(map)?;
    let packed_at = header_number(&text, "fetched").unwrap_or(0.0);
    if let Ok(cached) = std::fs::read_to_string(markers_path(local, map)) {
        let fresh = header_number(&cached, "fetched").unwrap_or(0.0) > packed_at
            && header_number(&cached, "pack_version").map(|v| v as u32) == Some(PACK_VERSION);
        if fresh {
            text = cached;
        }
    }
    MarkerSet::from_json(&text, &pack.kinds)
}

/// 下载一张地图的点位，按数据包的文件格式返回。
fn download_markers(map: &str) -> Result<String, String> {
    let url = format!("{MARKERS_URL}{map}");
    let r = net::get(&url, &[("user-agent", MARKERS_UA)], 60_000)?;
    if r.status != 200 {
        return Err(format!("HTTP {}", r.status));
    }
    let body = String::from_utf8(r.body).map_err(|_| "响应不是 UTF-8".to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("响应无法解析: {e}"))?;
    let rows = v.get("allData").and_then(|r| r.as_array()).ok_or("响应缺少 allData")?;
    Ok(serde_json::json!({
        "map": map,
        "fetched": now(),
        "pack_version": PACK_VERSION,
        "rows": rows,
    })
    .to_string())
}

fn publish(data: &Arc<Mutex<Data>>, map: &str, set: MarkerSet) {
    if let Ok(mut d) = data.lock() {
        d.markers.insert(map.to_string(), Arc::new(set));
        d.revision += 1;
    }
}

fn add_problem(data: &Arc<Mutex<Data>>, text: String) {
    warn!("{text}");
    if let Ok(mut d) = data.lock() {
        if !d.problems.contains(&text) {
            d.problems.push(text);
            d.revision += 1;
        }
    }
}

/// 加载一张地图的点位，比 TTL 更旧时刷新。
fn load_map(data: &Arc<Mutex<Data>>, pack: &Arc<Pack>, local: &Path, map: &str) {
    match load_markers(pack, local, map) {
        Ok(set) => {
            let age = now() - set.fetched;
            info!("点位 {map}：{} 条，{:.1} 天前", set.rows.len(), age / 86_400.0);
            publish(data, map, set);
            if age > MARKER_TTL_S {
                refresh_map(data, pack, local, map);
            }
        }
        Err(e) => add_problem(data, format!("点位 {map} 无法加载：{e}")),
    }
}

/// 在后台下载一张地图的点位；新数据落地之前继续使用旧集合。
fn refresh_map(data: &Arc<Mutex<Data>>, pack: &Arc<Pack>, local: &Path, map: &str) {
    let at = now();
    if let Ok(mut d) = data.lock() {
        if d.refresh_tried.get(map).is_some_and(|t| at - *t < REFRESH_RETRY_S) {
            return;
        }
        d.refresh_tried.insert(map.to_string(), at);
    }
    let (data, pack, local, map) = (data.clone(), pack.clone(), local.to_path_buf(), map.to_string());
    std::thread::spawn(move || match download_markers(&map) {
        Ok(text) => {
            let set = match MarkerSet::from_json(&text, &pack.kinds) {
                Ok(s) => s,
                Err(e) => {
                    add_problem(&data, format!("点位 {map} 下载结果无法解析：{e}"));
                    return;
                }
            };
            // 写在缓存旁边再改名覆盖：写到一半时崩溃或磁盘写满，上一份缓存仍然完整。
            // 写了一半的缓存会被解析成行数更少的文件，并在下次刷新之前一直被使用。
            let path = markers_path(&local, &map);
            let tmp = path.with_extension("json.tmp");
            let written = path
                .parent()
                .map(|p| std::fs::create_dir_all(p).is_ok())
                .unwrap_or(false)
                && std::fs::write(&tmp, &text).is_ok()
                && std::fs::rename(&tmp, &path).is_ok();
            if !written {
                let _ = std::fs::remove_file(&tmp);
                warn!("点位 {map} 缓存写入失败：{}", path.display());
            }
            info!("点位 {map} 已更新：{} 条", set.rows.len());
            publish(&data, &map, set);
        }
        Err(e) => add_problem(&data, format!("点位 {map} 更新失败，继续使用旧数据：{e}")),
    });
}

/// 在后台线程上加载每张地图的点位，上次打开的那张地图排在最前。
fn spawn_marker_loader(data: &Arc<Mutex<Data>>, pack: &Arc<Pack>, local: &Path, first: Option<String>) {
    let (data, pack, local) = (data.clone(), pack.clone(), local.to_path_buf());
    std::thread::spawn(move || {
        let mut order: Vec<String> = pack.map_ids();
        if let Some(first) = first {
            order.sort_by_key(|m| if *m == first { 0 } else { 1 });
        }
        for map in order {
            load_map(&data, &pack, &local, &map);
        }
    });
}

/// 在后台线程上拉取国服事件排期。失败时发布不可用状态，该状态只显示常驻点位并
/// 明确说明。
fn refresh_schedule(data: &Arc<Mutex<Data>>, manual: Vec<String>, use_cn: bool) {
    let busy = match data.lock() {
        Ok(d) => d.schedule_busy.clone(),
        Err(_) => return,
    };
    if busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let data = data.clone();
    std::thread::spawn(move || {
        let fetched = now();
        let parsed = if use_cn {
            let headers = [("referer", CN_REFERER), ("user-agent", BROWSER_UA)];
            match net::get(CN_SCHEDULE_URL, &headers, 10_000) {
                Ok(r) if r.status == 200 => String::from_utf8(r.body)
                    .ok()
                    .and_then(|b| Schedule::parse(&b, fetched).ok()),
                Ok(r) => {
                    warn!("事件排期接口返回 HTTP {}", r.status);
                    None
                }
                Err(e) => {
                    warn!("事件排期接口不可达：{e}");
                    None
                }
            }
        } else {
            None
        };
        let schedule = parsed
            .unwrap_or_else(|| Schedule::unavailable(fetched))
            .with_manual(&manual);
        info!(
            "事件排期：{}（进行中 {}，即将开始 {}）",
            schedule.message(),
            schedule.ongoing.len(),
            schedule.upcoming.len()
        );
        if let Ok(mut d) = data.lock() {
            d.schedule = Some(Arc::new(schedule));
            d.revision += 1;
        }
        busy.store(false, Ordering::SeqCst);
    });
}

/// 上一次运行留下的内容。
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    #[serde(default)]
    last_key: Option<String>,
}

fn load_state(local: &Path) -> State {
    std::fs::read_to_string(local.join("state.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_state(local: &Path, state: &State) {
    let path = local.join("state.json");
    let text = match serde_json::to_string_pretty(state) {
        Ok(t) => t,
        Err(_) => return,
    };
    if std::fs::write(&path, text).is_err() {
        warn!("状态写入失败：{}", path.display());
    }
}

/// 在 `output` 上打开截屏和两个叠加层窗口。截屏创建不出来是错误；窗口创建不出来则
/// 报告并跳过。最后一个元素是出了什么错，供托盘使用。
fn open_capture(
    output: &OutputInfo,
    force_gdi: bool,
    shell: &mut Shell,
) -> Result<(Capture, Option<Overlay>, Option<Overlay>, Vec<String>), String> {
    let mut problems = Vec::new();
    let capture = Capture::create(output, force_gdi)?;
    if capture.dup.is_none() && !force_gdi {
        shell.notify("桌面复制不可用，改用 GDI 抓屏");
    }
    let overlay = match Overlay::create(capture.device(), output.rect) {
        Ok(o) => Some(o),
        Err(e) => {
            let p = format!("叠加层创建失败，只显示数据不显示点位：{e}");
            warn!("{p}");
            shell.notify(&p);
            problems.push(p);
            None
        }
    };
    // 工具栏的窗口只覆盖工具条的固定矩形，别无其他。两个布局候选把工具条放在同一位置，
    // 所以取第一个就能得到这个矩形。
    let bar_rect = arcradar_core::engine::layouts(output.width() as i32, output.height() as i32)
        .first()
        .map(render::toolbar_rect);
    let toolbar = match bar_rect.map(|r| Overlay::create_toolbar(capture.device(), output.rect, r)) {
        Some(Ok(t)) => Some(t),
        Some(Err(e)) => {
            let p = format!("工具栏创建失败，地图上方没有筛选栏：{e}");
            warn!("{p}");
            shell.notify(&p);
            problems.push(p);
            None
        }
        None => None,
    };
    Ok((capture, overlay, toolbar, problems))
}

/// 本次地图会话中图例第一行点名的那个事件：这一局实际有的事件，
/// 而排期只知道轮换。`bits` 是该地图对应的事件位，当地图的事件表里没有这个事件的位时
/// 为空（这时它只是点名了模式）。
#[derive(Clone, Debug)]
struct SeenEvent {
    map: String,
    cn_name: String,
    bits: Vec<u8>,
}

/// 运行循环拥有的全部状态。
pub struct App {
    pub output: OutputInfo,
    pub config: Config,
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub local_dir: PathBuf,
    pub monitor: usize,
    /// 本次运行的 `--monitor`；`None` 表示由配置决定。
    monitor_override: Option<usize>,
    /// 校准截屏和诊断文件夹的存放位置。
    captures_dir: PathBuf,
    /// 上一次读取时配置文件的修改时间与长度。
    config_stamp: Option<(SystemTime, u64)>,
    /// 本次运行的 `--log-level`：它被设置期间，文件里的级别不生效。
    log_override: Option<String>,
    /// 本次运行的 `--pure-data`：它被设置期间，文件里的模式不生效。
    pure_data_override: bool,
    /// 配置文件里存的纯数据模式，取上次读取或写入的值。以 `--pure-data` 启动的运行
    /// 保留它，所以其间发生的保存不会把这个标志存进去。
    file_pure_data: bool,
    /// 上一次写「点位数据不认识的事件名」那条日志时所针对的事件名。
    logged_unknown_names: Vec<String>,
    /// 上一次写「不可用的事件名」那条日志时所针对的配置事件名。
    logged_manual: Vec<String>,
    /// 目标输出是否处于 HDR，取上次读取的值。
    hdr: Option<bool>,
    /// 工具栏上次显示的地图模式：名称、状态、是否有自己的点位。
    last_mode: Option<(String, String, bool)>,
    /// 从本地图图例的事件行读出的事件，当它点名了事件表认识的事件时使用：
    /// 这一局自己的事件，取代排期里的轮换条目。
    seen_event: Option<SeenEvent>,
    pub force_gdi: bool,
    pub shell: Shell,
    pub data: Arc<Mutex<Data>>,
    pub pack: Arc<Pack>,
    pub engine: Engine,
    pub overlay: Option<Overlay>,
    /// 工具栏自己的窗口：地图上方的工具条，接管落在它上面的点击。
    pub toolbar: Option<Overlay>,
    /// 上次绘制的工具栏，用来判断点击落在哪个控件上。
    toolbar_layout: Option<render::Toolbar>,
    /// 工具栏下方的种类选择器：它自己接管点击的窗口，只在某个分类展开时存在。
    kind_list: Option<Overlay>,
    /// 上次绘制的选择器，用来判断点击落在哪个种类上。
    kind_list_layout: Option<render::KindList>,
    /// 选择器展开着的那个分类（`None`：选择器已收起）。
    kind_list_category: Option<render::Category>,
    /// 本地图打开期间从工具栏做出的种类开关；地图关闭时丢弃。
    session_kinds: SessionKinds,
    /// 当前生效的预设，即工具栏上显示的那个。
    preset: String,
    /// 截屏：桌面复制会话，带 GDI 兜底。纯数据模式下为 `None`，该模式绝不在屏幕上开会话。
    pub capture: Option<Capture>,
    pub pure_data: bool,
    pub show_overlay: bool,
    pub show_panel: bool,
    pub quitting: Arc<AtomicBool>,
    /// 启动以来处理过的帧数。
    pub frames: u64,
    frame: Mat,
    probe: Mat,
    /// 叠加层上次画的内容，作为它自己的截屏报给引擎。
    own: SelfCapture,
    map_open: bool,
    /// 上一次处理的帧是否静止。
    still: bool,
    /// 下一帧必须读取，即使屏幕上什么也没变。
    force_read: bool,
    /// 必须用上一次结果重建场景：热键、新的点位数据。
    dirty: bool,
    /// 引擎对交给它的上一帧得出的结果。
    last_out: Option<Frame>,
    opened_at: Option<Instant>,
    locked_key: Option<String>,
    /// 引擎跟丢了，正在重新寻找它的参考图。
    relocking: bool,
    clock: Instant,
    next_idle: Instant,
    next_frame: Instant,
    last_draw: Instant,
    last_mouse: Option<(i32, i32)>,
    last_status: String,
    logged_unknown: Vec<u8>,
    /// 上次记录时点位上限砍掉的格子数，这样同一个数字只记一次。
    logged_dropped: usize,
    capture_failures: u32,
    /// 自上次交付帧以来桌面复制的重建次数。
    capture_rebuilds: u32,
    /// 这个值存在期间不使用桌面复制：它在重建后仍然持续失败。时间过去后会再试一次。
    gdi_until: Option<Instant>,
    data_revision: u64,
    stats: Stats,
}

/// 分类统计的逐帧耗时，由 `--stats` 打印。
struct Stats {
    idle: Series,
    open_still: Series,
    open_moving: Series,
    /// 帧本身加场景构建：循环在两帧之间花掉的时间。
    total_moving: Series,
    total_still: Series,
    /// 为引擎步骤映射截取到的帧。
    read: Series,
    /// 引擎自己的各个阶段：门控、面板、锁定 / 跟踪。
    stages: [Series; 3],
    /// 实际执行了的跟踪步骤把时间花在哪里。
    track_stages: [Series; 7],
    /// 每个被跟踪的帧在步骤之前都要付出的开销：工作图、叠加层填充和静止检测。
    track_prep: [Series; 3],
    lock: Series,
    searching: Series,
    /// 预热结束时的进程 CPU 秒数，连同取值的时刻。
    cpu_warm: Option<(Duration, f64)>,
}

/// 信息窗口的事件行：按地图列出排期里进行中或即将开始的事件，带倒计时。
/// 「按排期」是标题的事——国服列表是轮换，不是这一局自己的事件
/// （工具栏在能读到图例事件时会显示图例上的那个）。
///
/// 轮换列出了一整天的场次（2026-12-14 有 86 条即将开始的条目），所以每张地图只点名
/// 下一个即将开始的事件；后面还有多少场写在旁边。
///
/// 写成自由函数，这样不构造 `App` 也能测试这段格式化。
fn event_lines(schedule: &Schedule, now_ms: i64, name: impl Fn(&str) -> String) -> Vec<String> {
    let mut out = Vec::new();
    for map in MAPS {
        let live = schedule.active(map, now_ms);
        let next = schedule.upcoming(map, now_ms);
        if live.is_empty() && next.is_empty() {
            continue;
        }
        out.push(format!("  {}", name(map)));
        for e in &live {
            out.push(if e.manual {
                format!("    进行中 · {} · 手动指定", e.cn_name)
            } else {
                format!("    进行中 · {} · 剩 {}", e.cn_name, render::hms(e.end_ms - now_ms))
            });
        }
        if let Some(e) = next.iter().min_by_key(|e| e.start_ms) {
            out.push(format!(
                "    即将开始 · {} · {} 后开始",
                e.cn_name,
                render::hms(e.start_ms - now_ms)
            ));
            if next.len() > 1 {
                out.push(format!("    （其后还有 {} 场）", next.len() - 1));
            }
        }
    }
    out
}

impl App {
    /// 把一切搭起来：配置、日志、托盘、数据包、截屏、叠加层、引擎。
    pub fn start(opts: &Options) -> Result<Self, String> {
        let local = local_dir();
        let config_path = config_path();
        let mut problems: Vec<String> = Vec::new();
        let mut config = match Config::load(&config_path) {
            Ok(c) => c,
            Err(e) => {
                problems.push(format!("配置无法读取，改用默认配置：{e}"));
                Config::default()
            }
        };
        // `--log-level` 只对本次运行生效。它不会写进配置：之后的一次保存会让这个
        // 一次性覆盖变成永久设置。
        let level = level_of(opts.log_level.as_deref().unwrap_or(&config.log_level));
        log::init(&local.join("logs"), level);
        if let Err(e) = opencv::core::set_num_threads(OPENCV_THREADS) {
            warn!("OpenCV 线程数无法设置：{e}");
        }
        info!(
            "ArcRadar 启动：配置 {}，数据 {}",
            config_path.display(),
            opts.data_dir.display()
        );
        for p in &problems {
            warn!("{p}");
        }

        let monitor = opts.monitor.unwrap_or(config.monitor);
        let outputs = crate::capture::list_outputs().map_err(|e| format!("无法枚举显示器: {e}"))?;
        let output = crate::capture::pick_output(&outputs, monitor)
            .ok_or_else(|| format!("找不到显示器 {monitor}（共 {} 个）", outputs.len()))?;

        let (pack, pack_problems) =
            Pack::open(&opts.data_dir).map_err(|e| format!("数据包无法打开（{}）：{e}", opts.data_dir.display()))?;
        for p in &pack_problems {
            warn!("数据包：{p}");
        }
        problems.extend(pack_problems);
        if !pack.version_ok() {
            let p = format!(
                "数据包版本 {} 与本程序预期的 {PACK_VERSION} 不一致，参考图可能无法使用",
                pack.manifest.version
            );
            warn!("{p}");
            problems.push(p);
        }
        let pack = Arc::new(pack);

        let hotkeys = hotkey_specs(&config);
        let mut shell = Shell::create("ArcRadar", &hotkeys, config.pure_data)?;
        let failed = shell.failed_hotkeys();
        if !failed.is_empty() {
            let p = format!("热键注册失败：{}", failed.join("、"));
            warn!("{p}");
            shell.notify(&p);
            problems.push(p);
        }

        // 文件里存着的模式，与本次运行启动时用的那个相对。
        let mut file_pure_data = config.pure_data;
        // 在任何东西读屏幕之前给出风险提示。`--pure-data` 是本次运行的明确选择：
        // 它不截屏、不询问，直接启动。
        if opts.pure_data {
            config.pure_data = true;
            info!("按 --pure-data 以纯资料模式启动");
        } else if !config.first_run_done && !opts.no_first_run {
            match shell.show_first_run() {
                Ok(FirstRunChoice::PureData) => {
                    config.pure_data = true;
                    config.first_run_done = true;
                }
                Ok(FirstRunChoice::Overlay) => {
                    config.pure_data = false;
                    config.first_run_done = true;
                }
                Err(e) => warn!("首次说明无法显示：{e}"),
            }
            if let Err(e) = config.save(&config_path) {
                warn!("配置保存失败：{e}");
            }
            file_pure_data = config.pure_data;
        }

        // 纯数据模式既不开截屏会话也不开叠加层窗口：它绝不触碰屏幕（app-shell 的 `pure-data`）。
        let (capture, overlay, toolbar) = if config.pure_data {
            (None, None, None)
        } else {
            let (capture, overlay, toolbar, more) = open_capture(&output, opts.force_gdi, &mut shell)?;
            problems.extend(more);
            (Some(capture), overlay, toolbar)
        };
        let preset = config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());

        let state = load_state(&local);
        let mut engine = Engine::new(pack.clone());
        engine.set_last_key(state.last_key.clone());
        // 上次打开的参考图现在就在后台加载，这样下次打开地图时不必为解码它付出代价
        // （NFR-1：记住的地图在 0.4 s 内锁定）。该地图的另一个图层也一并加载：
        // 锁定的图层比对会自己去拟合它，否则要多付一次图像解码和角点提取
        // （2026-12-15 实测约 210 ms；`on_lock` 在锁定后已经会预热同组图层）。
        if let Some(key) = &state.last_key {
            if pack.has_ref(key) {
                let mut warm = vec![key.clone()];
                if let Some(rival) = engine.rival_key(key) {
                    warm.push(rival);
                }
                let _ = engine.prewarm(&warm);
            }
        }
        let now_mono = Instant::now();

        let data = Arc::new(Mutex::new(Data {
            problems,
            ..Data::default()
        }));
        let first_map = state.last_key.as_deref().and_then(|k| key_parts(k).map(|(m, _)| m.to_string()));
        spawn_marker_loader(&data, &pack, &local, first_map);

        Ok(Self {
            output,
            config,
            config_path: config_path.clone(),
            data_dir: opts.data_dir.clone(),
            local_dir: local,
            monitor,
            monitor_override: opts.monitor,
            captures_dir: opts.captures_dir.clone(),
            config_stamp: file_stamp(&config_path),
            log_override: opts.log_level.clone(),
            pure_data_override: opts.pure_data,
            file_pure_data,
            logged_unknown_names: Vec::new(),
            logged_manual: Vec::new(),
            hdr: None,
            last_mode: None,
            seen_event: None,
            force_gdi: opts.force_gdi,
            shell,
            data,
            pack,
            engine,
            overlay,
            toolbar,
            toolbar_layout: None,
            kind_list: None,
            kind_list_layout: None,
            kind_list_category: None,
            session_kinds: SessionKinds::default(),
            preset,
            capture,
            pure_data: false,
            show_overlay: !opts.hide_overlay,
            show_panel: true,
            quitting: Arc::new(AtomicBool::new(false)),
            frames: 0,
            frame: Mat::default(),
            probe: Mat::default(),
            own: SelfCapture::default(),
            map_open: false,
            still: true,
            force_read: true,
            dirty: true,
            last_out: None,
            opened_at: None,
            locked_key: None,
            relocking: false,
            clock: now_mono,
            next_idle: now_mono,
            next_frame: now_mono,
            last_draw: now_mono,
            last_mouse: None,
            last_status: String::new(),
            logged_unknown: Vec::new(),
            logged_dropped: 0,
            capture_failures: 0,
            capture_rebuilds: 0,
            gdi_until: None,
            data_revision: 0,
            stats: Stats::new(),
        })
    }

    /// 运行循环。`seconds` 用完或外壳要求退出时返回。
    pub fn run(&mut self, opts: &Options) -> Result<(), String> {
        let started = self.run_loop(opts)?;
        self.shutdown();
        if opts.stats {
            self.print_stats(started.elapsed());
        }
        Ok(())
    }

    /// 主循环，从 CPU 预热到计时结束或托盘要求退出为止。返回它的起始时刻。它不做收尾：
    /// 那是 `run` 的事，而 `--export-diagnostics` 导出的是循环留下的状态
    /// （匹配结果、矩形、工具栏布局和叠加层自己的矩形都会被 `shutdown` 清掉）。
    pub fn run_loop(&mut self, opts: &Options) -> Result<Instant, String> {
        // 第一次 CPU 读数用一个 50 ms 的忙循环来校准周期计数器。放在这里做，
        // 是为了不让这个循环混进空闲测量。
        if opts.stats {
            let _ = crate::process_cpu_seconds();
        }
        let started = Instant::now();
        self.pure_data = self.config.pure_data;
        self.shell.set_pure_data(self.pure_data);
        self.refresh_schedule();
        let mut next_schedule = Instant::now() + SCHEDULE_PERIOD;
        let mut next_output_check = Instant::now() + OUTPUT_CHECK;
        let mut next_config = Instant::now() + CONFIG_POLL;
        let mut next_hdr = Instant::now();
        let mut next_status = Instant::now();
        let mut slow = false;

        while !self.quitting.load(Ordering::Relaxed) {
            if let Some(s) = opts.seconds {
                if started.elapsed().as_secs() >= s {
                    break;
                }
            }
            let now = Instant::now();
            if self.stats.cpu_warm.is_none() && started.elapsed() >= WARM_UP {
                self.stats.cpu_warm = crate::process_cpu_seconds().map(|c| (started.elapsed(), c));
            }
            if now >= next_schedule {
                next_schedule = now + SCHEDULE_PERIOD;
                self.refresh_schedule();
            }
            if now >= next_output_check {
                next_output_check = now + OUTPUT_CHECK;
                self.check_output();
            }
            if now >= next_config {
                next_config = now + CONFIG_POLL;
                self.reload_config();
            }
            if now >= next_hdr {
                next_hdr = now + HDR_CHECK;
                self.check_hdr();
            }
            if now >= next_status {
                next_status = now + Duration::from_secs(1);
                self.retry_capture();
                self.update_status();
                // 信息窗口显示倒计时；它开着的时候每秒刷新一次文本，
                // 这样它就不会停在打开那一刻的快照上。
                if self.shell.has_info_windows() {
                    let text = self.info_text();
                    self.shell.refresh_info(&text);
                }
                // 种类选择器在点位层之后置顶：它创建得更晚，否则叠加层重新置顶时
                // 徽标会盖住列表（用户反馈，2026-12-15）。
                for w in [self.overlay.as_ref(), self.toolbar.as_ref(), self.kind_list.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if !w.is_offscreen() {
                        w.retop();
                    }
                }
            }

            let wait = if self.pure_data {
                self.sync_data();
                200
            } else if self.map_open {
                let (wait, took) = self.step_open(slow);
                slow = took > SLOW_FRAME;
                wait
            } else {
                self.step_idle()
            };
            for ev in self.shell.pump(wait) {
                self.on_event(ev);
            }
            self.on_toolbar_clicks();
        }
        Ok(started)
    }

    /// 单调时钟上的秒数，引擎和排期都以它为准。
    fn mono(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    /// 一次空闲节拍：地图图例在不在？返回外壳可以休眠多久。
    fn step_idle(&mut self) -> u32 {
        let now = Instant::now();
        if now < self.next_idle {
            return (self.next_idle - now).as_millis().max(1) as u32;
        }
        self.next_idle = now
            + if self.capture.as_ref().is_some_and(Capture::has_frame) {
                IDLE_PERIOD
            } else {
                IDLE_NO_FRAME_PERIOD
            };
        let t0 = Instant::now();
        let hit = match self.idle_probe() {
            Ok(h) => {
                self.capture_failures = 0;
                self.capture_rebuilds = 0;
                h
            }
            Err(e) => {
                self.capture_failed(&e);
                false
            }
        };
        self.stats.idle.samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        if hit {
            info!("地图界面已打开");
            self.engine.gate_hit();
            self.map_open = true;
            self.opened_at = Some(now);
            self.force_read = true;
            self.next_frame = now;
        }
        1
    }

    /// 两段式空闲探测：先看图例标题带，只有标题成立时才看图标列。游戏运行时桌面每个
    /// 节拍都在变，所以常见情况只读一个 344x64 的矩形就结束。
    fn idle_probe(&mut self) -> Result<bool, String> {
        let (w, h) = (self.output.width() as i32, self.output.height() as i32);
        let layouts = arcradar_core::engine::layouts(w, h);
        let (Some(title), Some(icon)) = (gate::title_union(&layouts), gate::icon_union(&layouts)) else {
            return Ok(false);
        };
        let title_r = to_desktop(&self.output, title);
        let icon_r = to_desktop(&self.output, icon);
        let Some(capture) = self.capture.as_mut() else {
            return Ok(false);
        };
        // 桌面上什么都没变：图例带还是上次节拍时的内容。这就是静止屏幕上的全部空闲开销。
        // 这条带自己的脏矩形没法用来细化判断——本机的桌面复制不报告任何脏矩形。
        //
        // 只从帧里拷出两条横带，而且两条都在取帧之前就指定好：桌面复制的纹理
        // 只在帧释放之前有效。
        if !capture.acquire_with(&[title_r, icon_r])? {
            return Ok(false);
        }
        let px = capture.region_bgra(0, title_r)?;
        bgr_from_bgra(px, title.width(), title.height(), &mut self.probe)?;
        let mut hit = None;
        for lay in &layouts {
            if gate::title_holds(&self.probe, (title.x0, title.y0), lay).map_err(|e| format!("gate: {e}"))? {
                hit = Some(*lay);
                break;
            }
        }
        let Some(lay) = hit else {
            return Ok(false);
        };
        let px = capture.region_bgra(1, icon_r)?;
        bgr_from_bgra(px, icon.width(), icon.height(), &mut self.probe)?;
        let rows = gate::icon_rows(&self.probe, (icon.x0, icon.y0), &lay).map_err(|e| format!("gate: {e}"))?;
        Ok(rows >= gate::ROWS_MIN)
    }

    /// 一步地图打开状态的处理。返回外壳可以休眠多久以及这一帧花了多久。
    fn step_open(&mut self, slow: bool) -> (u32, Duration) {
        let now = Instant::now();
        if now < self.next_frame {
            return ((self.next_frame - now).as_millis().max(1) as u32, Duration::ZERO);
        }
        let changed = match self.capture.as_mut() {
            Some(capture) => capture.acquire(),
            None => return (1, Duration::ZERO),
        };
        let changed = match changed {
            Ok(c) => {
                self.capture_failures = 0;
                self.capture_rebuilds = 0;
                c
            }
            Err(e) => {
                self.capture_failed(&e);
                return (50, Duration::ZERO);
            }
        };
        let mouse = cursor();
        let moved = mouse.is_some() && mouse != self.last_mouse;
        self.last_mouse = mouse;

        // 桌面变化时读一帧，必须读的时候也读：引擎还在找它的参考图时（每帧探测一次），
        // 以及门控落空之后（第二次落空地图才算关闭，而地图关闭后屏幕是静止的）。
        // 不去问屏幕的哪一部分变了：本机的桌面复制不报告脏矩形，所以整帧读取。
        let force = self.force_read || self.last_out.is_none() || !self.engine.is_locked();
        let mut took = Duration::ZERO;
        // 已锁定，而桌面复制从未交付过帧：自会话创建以来桌面没有变化，所以变换不可能
        // 过期，在第一次变化作为桌面复制帧到达之前什么都不读。场景仍按下面自己的
        // 节奏重建。
        let static_desktop = self.engine.is_locked() && !self.capture.as_ref().is_some_and(Capture::has_frame);
        if !static_desktop && (force || changed) {
            self.force_read = false;
            // 这一帧在引擎步骤期间被映射，并按截屏交付的原样交给引擎：引擎只转换它读取
            // 的那些矩形，而不是整个输出。先全部转换实测每帧要多花 2 ms。
            let t0 = Instant::now();
            let mono = self.mono();
            let stepped = match self.capture.as_mut() {
                Some(capture) => capture.with_frame(|frame| {
                    let t1 = Instant::now();
                    let out = self.engine.step(frame, mono, &self.own);
                    let elapsed = t1.elapsed();
                    // 在采纳锁定的那一帧，把图例第一行留下来给下面的事件读取用：
                    // 这一帧只在本步骤期间借用。
                    let row = match &out {
                        Ok(o) if o.key.is_some() && o.key != self.locked_key => o
                            .panels
                            .as_ref()
                            .zip(self.engine.layout())
                            .and_then(|(panels, lay)| crate::legend_event::row_crop(frame, &lay, panels)),
                        _ => None,
                    };
                    Ok((out, elapsed, row))
                }),
                None => return (1, Duration::ZERO),
            };
            let (out, engine, legend_row) = match stepped {
                Ok((Ok(out), engine, row)) => (out, engine, row),
                Ok((Err(e), _, _)) => {
                    warn!("识别引擎：{e}");
                    return (50, Duration::ZERO);
                }
                Err(e) => {
                    self.capture_failed(&e);
                    return (50, Duration::ZERO);
                }
            };
            let read = t0.elapsed().saturating_sub(engine);
            self.stats.read.samples_ms.push(read.as_secs_f64() * 1000.0);
            took = read + engine;
            if !out.open {
                self.map_closed();
                return (1, took);
            }
            if let Some(row) = legend_row {
                self.read_seen_event(&row, &out);
            }
            self.force_read = !out.gate_hit;
            self.still = !changed || out.track.map(|t| t.still).unwrap_or(true);
            self.on_frame(&out, took, changed);
        } else if moved || self.dirty || now.duration_since(self.last_draw) >= OPEN_REFRESH {
            // 引擎要读的东西都没变：用上一次结果重建场景，用于事件倒计时、悬停提示
            // 以及其间到达的点位数据。
            if let Some(out) = self.last_out.clone() {
                self.draw(&out);
            }
        }
        self.dirty = false;

        // 引擎自己的静止检测决定轮询频率：不动的地图按 30 Hz 轮询，正在拖动的地图按
        // 60 Hz，超出预算的帧把频率减半，直到又有帧能放进预算为止。
        let gap = if self.capture.as_ref().is_none_or(|c| c.dup.is_none()) {
            GDI_PERIOD
        } else if self.still {
            OPEN_STILL_PERIOD
        } else {
            OPEN_PERIOD
        };
        self.next_frame = now + gap + if slow { OPEN_PERIOD } else { Duration::ZERO };
        let left = self.next_frame.saturating_duration_since(Instant::now());
        ((left.as_millis() as u32).max(1), took)
    }

    fn on_frame(&mut self, out: &Frame, took: Duration, changed: bool) {
        self.frames += 1;
        if let Some(note) = &out.note {
            // 跟丢是让点位消失一瞬间的原因；它应该进用户会读的日志，而不只是调试日志。
            if note.starts_with("tracking lost") {
                info!("跟踪丢失，重新锁定");
                debug!("engine: {note}");
                self.relocking = true;
            } else if note.starts_with("frame does not show") {
                info!("画面已不是当前锁定的图层，重新锁定");
                debug!("engine: {note}");
                self.relocking = true;
            } else {
                debug!("engine: {note}");
            }
        }
        if self.relocking && out.key.is_some() {
            self.relocking = false;
            if let Some(key) = &out.key {
                let inliers = out.match_.map(|m| m.inliers).unwrap_or(0);
                info!("重新锁定 {key}：{inliers} 内点");
            }
        }
        // 单独一次门控落空时引擎仍带着它的变换保持锁定：只有那一帧 `key` 是 `None`。
        // 只有新的 key 才算锁定，只有门控关闭才算丢失——两者都只报一次，
        // 而不是每次落空都报。
        if out.open && out.key.is_some() && out.key != self.locked_key {
            if let Some(key) = &out.key {
                let ms = self.opened_at.map(|t| t.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0);
                let inliers = out.match_.map(|m| m.inliers).unwrap_or(0);
                let stages = out
                    .lock_stages
                    .map(|s| {
                        let wait = if s[1] >= 1.0 { format!(" + 等参考图 {:.0}", s[1]) } else { String::new() };
                        format!("（探测 {:.0}{wait} + 确认 {:.0} + 采纳 {:.0} ms）", s[0], s[2], s[3])
                    })
                    .unwrap_or_default();
                info!("锁定 {key}：{inliers} 内点，自地图打开起 {ms:.0} ms{stages}");
                self.stats.lock.samples_ms.push(ms);
                self.on_lock(key);
            }
            self.locked_key = out.key.clone();
        }
        if let Some(t) = &out.track {
            // 实际执行了的步骤：步骤本身花了多少，以及它没有计入的部分。
            if !t.still {
                let accounted: f64 = t.stages.iter().sum();
                let values = t.stages[..6].iter().copied().chain([(t.millis - accounted).max(0.0)]);
                for (s, ms) in self.stats.track_stages.iter_mut().zip(values) {
                    s.samples_ms.push(ms);
                }
            }
            let prep = [out.track_prep[0], out.track_prep[1], t.stages[5]];
            for (s, ms) in self.stats.track_prep.iter_mut().zip(prep) {
                s.samples_ms.push(ms);
            }
            debug!(
                "track: {} inliers of {} points ({} tracked), residual {:.2} px, {} iterations, {:.1} ms, ratio {:.3}, shift {:.1} px, diff {:.2}, r {:.3}, mismatch {:.3}, correlation {:.3}, {:?}{}",
                t.inliers,
                t.points,
                t.pairs,
                t.residual,
                t.iterations,
                t.millis,
                t.transform.scale * t.work_scale,
                t.shift,
                t.change.diff,
                t.change.ratio(),
                t.appearance.mismatch,
                t.appearance.correlation,
                t.attempt,
                if t.still { ", still" } else { "" }
            );
        }
        // 引擎在找参考图的帧——探测落空和锁定——单独计数：它们每帧要 40 ms 到 300 ms，
        // 说明不了静止地图或拖动地图的任何情况。
        let searching = out.track.is_none();
        let still = !changed || out.track.map(|t| t.still).unwrap_or(true);
        let series = if searching {
            None
        } else if still {
            Some(&mut self.stats.open_still)
        } else {
            Some(&mut self.stats.open_moving)
        };
        if let Some(series) = series {
            series.samples_ms.push(took.as_secs_f64() * 1000.0);
        }
        for (s, ms) in self.stats.stages.iter_mut().zip(out.stages) {
            s.samples_ms.push(ms);
        }
        self.last_out = Some(out.clone());
        let t0 = Instant::now();
        self.draw(out);
        let total = (took + t0.elapsed()).as_secs_f64() * 1000.0;
        let series = if searching {
            Some(&mut self.stats.searching)
        } else if still {
            Some(&mut self.stats.total_still)
        } else {
            Some(&mut self.stats.total_moving)
        };
        if let Some(series) = series {
            series.samples_ms.push(total);
        }
    }

    /// 在采纳锁定的那一帧，从图例第一行读出这一局的事件（`legend_event`）。事件表认识的
    /// 名字会自己给出本地图的模式并选出事件位；没读到——目的地预览没有事件行、
    /// 没装中文 OCR 语言的机器什么都答不出来——就清掉覆盖，让排期回到它一贯的兜底角色。
    /// 每次锁定只读一次；读取耗时约半秒。
    fn read_seen_event(&mut self, row: &Mat, out: &Frame) {
        let Some(key) = out.key.as_deref() else { return };
        let Some((map, _)) = key_parts(key) else { return };
        let map = map.to_string();
        let schedule = match self.data.lock() {
            Ok(d) => d.schedule.clone(),
            Err(_) => None,
        };
        let Some(lines) = crate::legend_event::read_lines(row) else {
            debug!("图例事件行：OCR 不可用，沿用排期");
            self.seen_event = None;
            return;
        };
        match crate::legend_event::event_from_text(&lines, schedule.as_deref(), &map) {
            Some((cn_name, name, bits)) => {
                info!("图例事件行：{cn_name}（{name}，事件位 {bits:?}）");
                self.seen_event = Some(SeenEvent { map, cn_name, bits });
            }
            None => {
                debug!("图例第一行不是事件行：{lines:?}，沿用排期");
                self.seen_event = None;
            }
        }
    }

    /// 刚刚锁定了一张参考图：让接下来的锁定更便宜，并让数据保持最新。
    fn on_lock(&mut self, key: &str) {
        let Some((map, layer)) = key_parts(key) else { return };
        let siblings: Vec<String> = self
            .pack
            .ref_keys()
            .into_iter()
            .filter(|k| k != key && key_parts(k).map(|(m, _)| m) == Some(map))
            .collect();
        let _ = self.engine.prewarm(&siblings);

        let (loaded, age) = match self.data.lock() {
            Ok(d) => (
                d.markers.get(map).cloned(),
                d.markers.get(map).map(|s| now() - s.fetched),
            ),
            Err(_) => (None, None),
        };
        match (loaded, age) {
            (None, _) => {
                // 加载线程还没轮到这张地图。
                let (data, pack, local) = (self.data.clone(), self.pack.clone(), self.local_dir.clone());
                let map = map.to_string();
                std::thread::spawn(move || load_map(&data, &pack, &local, &map));
            }
            (Some(_), Some(age)) if age > MARKER_TTL_S => {
                refresh_map(&self.data, &self.pack, &self.local_dir, map);
            }
            _ => {}
        }
        let _ = layer;
    }

    /// 投影点位并绘制场景。
    fn draw(&mut self, out: &Frame) {
        self.last_draw = Instant::now();
        if !self.show_overlay {
            self.hide_overlays();
            return;
        }
        let (Some(lay), Some(panels), Some(transform), Some(geo)) = (
            self.engine.layout(),
            out.panels,
            self.engine.transform(),
            self.engine.geo(),
        ) else {
            // 什么都放不了。单独一次门控落空时引擎仍带着它的变换保持锁定，而那一帧屏幕
            // 没有变化，所以屏幕上的内容仍然是对的。没有变换——跟踪丢失，或者还没锁定
            // ——屏幕上的点位属于地图原先所在的位置：FR-3 要求在重新锁定之前把它们撤下，
            // 而不是留在地图已经移开的地方。
            if self.engine.transform().is_none() {
                self.clear_overlay();
            }
            return;
        };
        let key = self.engine.key().unwrap_or_default().to_string();
        let (map, layer) = key_parts(&key).map(|(m, l)| (m.to_string(), l)).unwrap_or_default();
        let (set, schedule) = match self.data.lock() {
            Ok(d) => (d.markers.get(&map).cloned(), d.schedule.clone()),
            Err(_) => (None, None),
        };
        let now_ms = match &schedule {
            Some(s) if s.reachable => s.server_time_ms + ((now() - s.fetched) * 1000.0) as i64,
            _ => (now() * 1000.0) as i64,
        };
        // 排期里有、但公开点位数据不认识的事件：它们只显示常驻点位，并且每次地图会话
        // 只说明一次，而不是靠猜（`data-layer` 的 `event-source`）。
        let unknown: Vec<String> = schedule.as_ref().map(|s| s.unknown_names(&map, now_ms)).unwrap_or_default();
        if unknown != self.logged_unknown_names {
            if !unknown.is_empty() {
                info!("{map}：事件 {} 在公开点位数据里没有对应，只显示常驻点位", unknown.join("、"));
            }
            self.logged_unknown_names = unknown;
        }
        // 图例的事件行，如果点名了本地图事件表认识的事件，就是这一局实际有的事件；
        // 排期里的轮换条目是兜底。
        let seen_cn: Option<String> = self.seen_event.as_ref().filter(|s| s.map == map).map(|s| s.cn_name.clone());
        let active_bits: Vec<u8> = match self.seen_event.as_ref().filter(|s| s.map == map) {
            Some(s) => s.bits.clone(),
            None => schedule.as_ref().map(|s| s.active_bits(&map, now_ms)).unwrap_or_default(),
        };
        let mouse = self.last_mouse.and_then(|(x, y)| {
            let (mx, my) = (x - self.output.rect.left, y - self.output.rect.top);
            (mx >= 0 && my >= 0 && mx < self.output.width() as i32 && my < self.output.height() as i32)
                .then_some((mx as f32, my as f32))
        });
        let (enabled, explicit) = self.config.kinds_with(&self.pack.kinds, self.session_kinds.switches());
        let input = SceneInput {
            lay: &lay,
            panels: &panels,
            transform: &transform,
            geo: &geo,
            map: &map,
            layer,
            set: set.as_deref(),
            kinds: &self.pack.kinds,
            enabled: &enabled,
            explicit: &explicit,
            active_bits: &active_bits,
            config: &self.config,
            schedule: schedule.as_deref(),
            now_ms,
            show_markers: true,
            show_panel: self.show_panel,
            mouse,
        };
        let result = render::build(&input);
        if result.unknown_bits != self.logged_unknown {
            if !result.unknown_bits.is_empty() {
                info!("{map}：点位事件条件里有事件表不认识的位 {:?}，相关点位照常显示", result.unknown_bits);
            }
            self.logged_unknown = result.unknown_bits;
        }
        if result.dropped > 0 && result.dropped != self.logged_dropped {
            info!(
                "{map}：点位超过上限 {}，按优先级从低到高丢弃了 {} 格",
                self.config.max_markers,
                result.dropped
            );
        }
        self.logged_dropped = result.dropped;
        debug!(
            "scene: {} selected ({} the current mode's own), {} drawn, {} sprites, {} texts; map window {:?}, toolbar {:?}",
            result.selected,
            result.mode_specific,
            result.drawn,
            result.scene.sprites.len(),
            result.scene.texts.len(),
            panels.window,
            self.toolbar_layout.as_ref().map(|t| t.rect)
        );
        // 工具栏显示为本地图模式的内容，留给诊断导出用。从图例事件行读到的名字
        // 优先于排期里的轮换条目。
        let tag = render::mode_tag_named(seen_cn.as_deref(), &map, schedule.as_deref(), now_ms, result.mode_total);
        self.last_mode = Some(tag.clone());
        self.own = SelfCapture::default();
        if let Some(o) = self.overlay.as_mut() {
            o.show();
            if let Err(e) = o.render(&result.scene) {
                warn!("叠加层绘制失败：{e}");
            }
            self.own = o.last_scene_rects();
        }
        self.draw_toolbar(&lay, &tag, &enabled);
        self.draw_kind_list(&lay, &enabled);
    }

    /// 把工具栏画进它自己的窗口，并把它的矩形作为叠加层自己画的内容报给引擎。
    ///
    /// 工具条显示地图模式有什么、种类怎么开关；这些都不取决于地图在哪里，
    /// 所以这个矩形只由输出尺寸决定。
    fn draw_toolbar(&mut self, lay: &Layout, tag: &(String, String, bool), enabled: &[bool]) {
        let Some(bar) = self.toolbar.as_mut() else { return };
        let (mode, status, own) = tag;
        let built = render::toolbar(&render::ToolbarInput {
            lay,
            mode,
            status,
            own: *own,
            categories: render::category_counts(&self.pack.kinds, enabled),
            preset: &self.preset,
        });
        bar.show();
        if let Err(e) = bar.render(&built.scene) {
            warn!("工具栏绘制失败：{e}");
        }
        self.own.filled.push(built.rect);
        if self.toolbar_layout.is_none() {
            debug!("工具栏控件：{:?}", built.controls());
        }
        self.toolbar_layout = Some(built);
    }

    /// 把两个叠加层窗口从屏幕上撤下：叠加层被关掉、应用处于纯数据模式，或者正在退出。
    fn hide_overlays(&mut self) {
        if let Some(o) = self.overlay.as_mut() {
            o.hide();
        }
        if let Some(t) = self.toolbar.as_mut() {
            t.hide();
        }
        if let Some(t) = self.kind_list.as_mut() {
            t.hide();
        }
        // 屏幕上已经没有叠加层的任何内容，所以也不再有任何东西被报为它自己画的。
        self.own = SelfCapture::default();
        self.toolbar_layout = None;
        self.kind_list_layout = None;
        self.kind_list_category = None;
    }

    /// 工具栏下方的种类选择器：为展开的分类构建，并显示在它自己接管点击的窗口里；
    /// 一旦没有分类展开，窗口就隐藏。
    fn draw_kind_list(&mut self, lay: &Layout, enabled: &[bool]) {
        let Some(category) = self.kind_list_category else {
            if let Some(w) = self.kind_list.as_mut() {
                w.hide();
            }
            self.kind_list_layout = None;
            return;
        };
        let list = render::kind_list(&render::KindListInput {
            lay,
            category,
            kinds: &self.pack.kinds,
            enabled,
        });
        // 这个窗口沿用了第一个展开的分类的尺寸。另一个分类可能需要更多行——为 自然物
        // （6 行）建的窗口在底部裁掉了 容器（15 行）（用户反馈，2026-12-15）——
        // 所以矩形变化时会重建窗口。
        if let Some(w) = self.kind_list.as_ref() {
            let r = w.rect;
            let (ox, oy) = (self.output.rect.left, self.output.rect.top);
            if (r.left - ox, r.top - oy, r.right - ox, r.bottom - oy)
                != (list.rect.x0, list.rect.y0, list.rect.x1, list.rect.y1)
            {
                self.kind_list = None;
            }
        }
        if self.kind_list.is_none() {
            let made = match self.capture.as_ref() {
                Some(c) => Overlay::create_toolbar(c.device(), self.output.rect, list.rect),
                None => return,
            };
            match made {
                Ok(w) => self.kind_list = Some(w),
                Err(e) => {
                    warn!("种类列表窗口创建失败：{e}");
                    self.kind_list_category = None;
                    return;
                }
            }
        }
        let Some(w) = self.kind_list.as_mut() else { return };
        w.show();
        if let Err(e) = w.render(&list.scene) {
            warn!("种类列表绘制失败：{e}");
        }
        self.own.filled.push(list.rect);
        self.kind_list_layout = Some(list);
    }

    /// 上一个节拍以来工具栏窗口接到的点击：切换它们落在的东西。
    fn on_toolbar_clicks(&mut self) {
        self.on_kind_list_clicks();
        let Some(bar) = self.toolbar.as_ref() else { return };
        // 总是取空：地图关闭前一刻接到的点击不能作用到下一张地图上。
        let clicks = bar.take_clicks();
        if clicks.is_empty() || !self.map_open || !self.show_overlay || self.pure_data {
            return;
        }
        // 窗口坐标 → 目标输出的像素，工具栏就是按它布局的。
        let (ox, oy) = (bar.rect.left - self.output.rect.left, bar.rect.top - self.output.rect.top);
        let actions: Vec<ToolbarAction> = self
            .toolbar_layout
            .as_ref()
            .map(|l| clicks.iter().filter_map(|(x, y)| l.hit(x + ox, y + oy)).collect())
            .unwrap_or_default();
        for action in actions {
            self.on_toolbar_action(action);
        }
    }

    /// 一个工具栏控件：只对本次地图会话生效的开关，绝不写进配置。
    fn on_toolbar_action(&mut self, action: ToolbarAction) {
        let kinds = &self.pack.kinds;
        match action {
            ToolbarAction::Category(c) => {
                // 分类在工具条下方展开它的种类选择器；再点同一个胶囊按钮就收起。
                self.kind_list_category = if self.kind_list_category == Some(c) { None } else { Some(c) };
                info!(
                    "工具栏：{} 种类列表{}",
                    c.zh(),
                    if self.kind_list_category.is_some() { "开" } else { "关" }
                );
            }
            ToolbarAction::All => {
                self.session_kinds.set_all(kinds);
                self.kind_list_category = None;
                info!("工具栏：全部种类开");
            }
            ToolbarAction::Default => {
                self.session_kinds.clear();
                self.kind_list_category = None;
                info!("工具栏：恢复预设");
            }
        }
        self.dirty = true;
    }

    /// 上一个节拍以来种类选择器窗口接到的点击：切换它们落在的种类。
    fn on_kind_list_clicks(&mut self) {
        let Some(list) = self.kind_list.as_ref() else { return };
        let clicks = list.take_clicks();
        if clicks.is_empty() || !self.map_open || !self.show_overlay || self.pure_data {
            return;
        }
        let (ox, oy) = (list.rect.left - self.output.rect.left, list.rect.top - self.output.rect.top);
        let hits: Vec<render::KindListHit> = self
            .kind_list_layout
            .as_ref()
            .map(|l| clicks.iter().filter_map(|(x, y)| l.hit(x + ox, y + oy)).collect())
            .unwrap_or_default();
        for hit in hits {
            match hit {
                render::KindListHit::Kind(id) => self.toggle_kind(id),
                render::KindListHit::AllOn | render::KindListHit::AllOff => self.switch_category(hit == render::KindListHit::AllOn),
            }
        }
    }

    /// 把展开的整个分类开或关，只对本次地图会话生效。
    fn switch_category(&mut self, on: bool) {
        let Some(category) = self.kind_list_category else { return };
        let kinds = &self.pack.kinds;
        self.session_kinds.set_category(kinds, category.key(), on);
        info!("工具栏：{} 全部{}", category.zh(), if on { "开" } else { "关" });
        self.dirty = true;
    }

    /// 把选择器里的一个种类开或关，只对本次地图会话生效。
    fn toggle_kind(&mut self, id: u16) {
        let kinds = &self.pack.kinds;
        let Some(kind) = kinds.get(id) else { return };
        let (enabled, _) = self.config.kinds_with(kinds, self.session_kinds.switches());
        let on = enabled.get(id as usize).copied().unwrap_or(false);
        self.session_kinds.set_kind(kinds, id, !on);
        info!("工具栏：{} {}", kind.zh, if on { "关" } else { "开" });
        self.dirty = true;
    }

    /// 把点位从屏幕上撤下：引擎没有可用来放置它们的变换。
    ///
    /// 空场景以清屏的方式呈现。窗口留在原处，所以下次锁定时绘制不必移动它。
    fn clear_overlay(&mut self) {
        // 工具栏带着它上次的内容留在原处，所以它的矩形仍留在叠加层画在屏幕上的
        // 内容列表里。
        let bar = self.toolbar_layout.as_ref().map(|t| t.rect);
        self.own = SelfCapture::default();
        self.own.filled.extend(bar);
        if let Some(l) = self.kind_list_layout.as_ref() {
            self.own.filled.push(l.rect);
        }
        if let Some(o) = self.overlay.as_mut() {
            if let Err(e) = o.render(&Scene::default()) {
                warn!("叠加层清屏失败：{e}");
            }
        }
    }

    fn map_closed(&mut self) {
        info!("地图界面已关闭");
        self.map_closed_quietly();
    }

    /// 地图不再打开：忘掉它的状态。`map_closed` 会把这件事写进日志。
    fn map_closed_quietly(&mut self) {
        self.map_open = false;
        self.opened_at = None;
        self.locked_key = None;
        self.relocking = false;
        self.own = SelfCapture::default();
        self.last_out = None;
        self.force_read = true;
        self.hide_overlays();
        // 工具栏上的开关只对本次地图会话生效。
        self.session_kinds.clear();
        self.toolbar_layout = None;
        // 关于这张地图记过的东西，下一张地图会重新记一遍。
        self.logged_unknown.clear();
        self.logged_unknown_names.clear();
        self.logged_dropped = 0;
        self.last_mode = None;
        self.seen_event = None;
        self.save_last_key();
    }

    /// 记住打开的是哪张参考图，这样下次运行时在后台加载它。
    fn save_last_key(&mut self) {
        let state = State {
            last_key: self.engine.key().map(str::to_string),
        };
        save_state(&self.local_dir, &state);
    }

    fn capture_failed(&mut self, e: &str) {
        self.capture_failures += 1;
        if self.capture_failures == 1 || self.capture_failures % 50 == 0 {
            warn!("抓屏失败（连续 {} 次）：{e}", self.capture_failures);
        }
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        if self.capture_failures < 3 || capture.dup.is_none() {
            return;
        }
        // 丢失的会话——`DXGI_ERROR_ACCESS_DENIED`——靠重建来恢复。重建出来的会话如果
        // 立刻又失败，再重建就成了死循环：2026-12-12 在本机观察到 110 s 内重建 623 次，
        // 每 175 ms 一次，当时游戏把输出保持在桌面复制无法服务的模式。GDI 仍然能读屏幕，
        // 所以先停用桌面复制一段时间，稍后再试。
        self.capture_failures = 0;
        self.capture_rebuilds += 1;
        if self.capture_rebuilds > MAX_CAPTURE_REBUILDS {
            warn!("桌面复制重建 {MAX_CAPTURE_REBUILDS} 次后仍取不到帧，改用 GDI，{GDI_RETRY_S} 秒后重试");
            self.shell.notify("桌面复制不可用，改用 GDI 抓屏");
            capture.dup = None;
            self.capture_rebuilds = 0;
            self.gdi_until = Some(Instant::now() + Duration::from_secs(GDI_RETRY_S));
            return;
        }
        capture.recover();
    }

    /// 桌面复制因反复失败被停用：冷却时间过去后再试一次。由运行循环每秒调用一次。
    fn retry_capture(&mut self) {
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        if self.force_gdi || capture.dup.is_some() {
            return;
        }
        let Some(until) = self.gdi_until else { return };
        if Instant::now() < until {
            return;
        }
        self.gdi_until = None;
        if capture.recover() {
            info!("桌面复制恢复使用");
        } else {
            self.gdi_until = Some(Instant::now() + Duration::from_secs(GDI_RETRY_S));
        }
    }

    /// 配置文件在磁盘上变了：重新读取并应用运行期间可以改变的部分
    /// （`app-shell` 的 `config-file`）。解析不了的文件保持当前运行中的配置不变，
    /// 并且只说明一次，而不是每次轮询都说。
    fn reload_config(&mut self) {
        let Some(stamp) = file_stamp(&self.config_path) else { return };
        if self.config_stamp == Some(stamp) {
            return;
        }
        self.config_stamp = Some(stamp);
        let loaded = match Config::load(&self.config_path) {
            Ok(c) => c,
            Err(e) => {
                let p = format!("配置文件无法解析，继续使用当前配置：{e}");
                warn!("{p}");
                self.shell.notify(&p);
                return;
            }
        };
        self.file_pure_data = loaded.pure_data;
        // 应用自己的保存会从这条路径回来，就是它刚才写下的那个文件。
        if loaded == self.config {
            return;
        }
        let old = std::mem::replace(&mut self.config, loaded);
        let mut changed = Vec::new();
        if old.hotkeys != self.config.hotkeys {
            let failed = self.shell.set_hotkeys(&hotkey_specs(&self.config));
            if failed.is_empty() {
                changed.push("热键");
            } else {
                let p = format!("热键注册失败：{}", failed.join("、"));
                warn!("{p}");
                self.shell.notify(&p);
                changed.push("热键（部分注册失败）");
            }
        }
        if old.log_level != self.config.log_level && self.log_override.is_none() {
            log::set_level(level_of(&self.config.log_level));
            changed.push("日志级别");
        }
        if old.monitor != self.config.monitor && self.monitor_override.is_none() {
            self.monitor = self.config.monitor;
            changed.push("显示器");
        }
        if old.events != self.config.events || old.use_cn_schedule != self.config.use_cn_schedule {
            changed.push("事件");
            self.refresh_schedule();
        }
        if old.pure_data != self.config.pure_data && !self.pure_data_override {
            changed.push("纯资料模式");
            self.set_pure_data(self.config.pure_data);
        }
        if old.kinds != self.config.kinds || old.presets != self.config.presets {
            changed.push("种类与预设");
            self.preset = self.config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
        }
        if old.cell != self.config.cell || old.max_markers != self.config.max_markers || old.show_datamined != self.config.show_datamined {
            changed.push("抽稀与上限");
        }
        if changed.is_empty() {
            return;
        }
        info!("配置已重新读取：{}", changed.join("、"));
        self.dirty = true;
        self.check_output();
        self.update_status();
    }

    /// 在叠加模式和纯数据模式之间切换。纯数据模式不在屏幕上保留任何会话：
    /// 叠加层窗口和截屏都是关闭，而不是隐藏。
    fn set_pure_data(&mut self, on: bool) {
        if self.pure_data == on {
            return;
        }
        self.pure_data = on;
        self.config.pure_data = on;
        // 明确的切换是用户的选择，所以保存时就存它——即使本次运行是以 `--pure-data` 启动的。
        self.file_pure_data = on;
        self.shell.set_pure_data(on);
        if on {
            self.overlay = None;
            self.toolbar = None;
            self.toolbar_layout = None;
            self.capture = None;
            self.map_closed_quietly();
            info!("纯资料模式：不抓屏、不叠加");
            self.shell.notify("纯资料模式：不截屏、不叠加");
        } else {
            self.reopen_capture();
            self.next_idle = Instant::now();
            info!("叠加模式");
            self.shell.notify("叠加模式");
        }
    }

    /// 目标输出是否处于 HDR。HDR 桌面在截屏时会被转成 8 位颜色，而参考图并不是这样做出来的，
    /// 所以应用会说明这一点并在降级状态下运行（NFR-4）。
    fn check_hdr(&mut self) {
        let hdr = crate::capture::output_hdr(self.output.rect).map(|o| o.hdr);
        if hdr == self.hdr {
            return;
        }
        self.hdr = hdr;
        let Some(hdr) = hdr else {
            debug!("目标显示器的 HDR 状态无法读取");
            return;
        };
        if hdr {
            let p = "目标显示器处于 HDR：抓屏得到的是转换后的 8 位颜色，识别可能不准；建议在游戏里关闭 HDR".to_string();
            warn!("{p}");
            self.shell.notify(&p);
            add_problem(&self.data, p);
        } else {
            info!("目标显示器不是 HDR");
        }
    }

    /// 目标输出改了尺寸或消失了：重建依赖它的东西。
    fn check_output(&mut self) {
        let Ok(outputs) = crate::capture::list_outputs() else { return };
        let Some(o) = crate::capture::pick_output(&outputs, self.monitor) else {
            warn!("显示器 {} 不在了，继续使用当前输出", self.monitor);
            return;
        };
        if o.rect == self.output.rect && o.device_name == self.output.device_name {
            return;
        }
        info!(
            "输出变化：{} {:?} → {} {:?}",
            self.output.device_name, self.output.rect, o.device_name, o.rect
        );
        self.output = o;
        self.own = SelfCapture::default();
        self.map_open = false;
        self.opened_at = None;
        self.locked_key = None;
        self.relocking = false;
        self.last_out = None;
        self.force_read = true;
        self.next_idle = Instant::now();
        if !self.pure_data {
            self.reopen_capture();
        }
    }

    /// 为当前输出重新打开截屏和两个叠加层窗口。只有在纯数据模式下截屏才是 `None`，
    /// 该模式绝不开截屏。
    fn reopen_capture(&mut self) {
        match open_capture(&self.output, self.force_gdi, &mut self.shell) {
            Ok((c, overlay, toolbar, problems)) => {
                self.overlay = overlay;
                self.toolbar = toolbar;
                self.toolbar_layout = None;
                self.capture = Some(c);
                if let Ok(mut d) = self.data.lock() {
                    for p in problems {
                        if !d.problems.contains(&p) {
                            warn!("{p}");
                            d.problems.push(p);
                        }
                    }
                    d.revision += 1;
                }
            }
            Err(e) => {
                let p = format!("抓屏无法创建，只显示数据不显示点位：{e}");
                warn!("{p}");
                self.shell.notify(&p);
            }
        }
    }

    fn refresh_schedule(&mut self) {
        let unusable = manual_names_no_map_knows(&self.config.events);
        if unusable != self.logged_manual {
            if !unusable.is_empty() {
                warn!("配置里的事件 {} 不在任何地图的事件表里，已忽略", unusable.join("、"));
            }
            self.logged_manual = unusable;
        }
        refresh_schedule(&self.data, self.config.events.clone(), self.config.use_cn_schedule);
    }

    /// 取用各线程发布的数据。
    fn sync_data(&mut self) {
        if let Ok(d) = self.data.lock() {
            if d.revision != self.data_revision {
                self.data_revision = d.revision;
                self.dirty = true;
            }
        }
    }

    fn update_status(&mut self) {
        self.sync_data();
        let (schedule_state, problems) = match self.data.lock() {
            Ok(d) => (d.schedule.as_ref().map(|s| s.state()), d.problems.len()),
            Err(_) => (None, 0),
        };
        let mut text = if self.pure_data {
            "ArcRadar · 纯资料模式".to_string()
        } else if let Some(key) = self.engine.key() {
            let name = key_parts(key)
                .and_then(|(map, layer)| {
                    let def = self.pack.manifest.maps.get(map)?;
                    let layer = def.layers.iter().find(|l| l.index == layer)?;
                    Some(format!("{} · {}", def.zh, layer.name))
                })
                .unwrap_or_else(|| key.to_string());
            format!("ArcRadar · {name}")
        } else if self.map_open {
            "ArcRadar · 正在识别地图".to_string()
        } else {
            "ArcRadar · 等待地图".to_string()
        };
        if let Some(s) = schedule_state {
            if s != Source::Schedule {
                text.push_str(" · ");
                text.push_str(match s {
                    Source::Voting => "排期投票中",
                    _ => "事件排期不可用",
                });
            }
        }
        if text != self.last_status {
            self.last_status = text.clone();
            self.shell.set_status(&text);
        }
        let tint = if self.pure_data {
            Tint::PureData
        } else if problems > 0 || schedule_state.is_some_and(|s| s == Source::Unavailable) {
            Tint::Degraded
        } else if self.engine.is_locked() {
            Tint::Locked
        } else {
            Tint::Idle
        };
        if self.shell.tint() != tint {
            self.shell.set_tint(tint);
        }
    }

    fn on_event(&mut self, ev: ShellEvent) {
        match ev {
            ShellEvent::Hotkey(HotkeyAction::ToggleOverlay) => {
                self.show_overlay = !self.show_overlay;
                info!("叠加层 {}", if self.show_overlay { "显示" } else { "隐藏" });
                self.dirty = true;
            }
            ShellEvent::Hotkey(HotkeyAction::TogglePanel) => {
                self.show_panel = !self.show_panel;
                self.dirty = true;
            }
            ShellEvent::Hotkey(HotkeyAction::CyclePreset) => {
                let name = self.config.cycle_preset();
                self.save_config();
                self.preset = self.config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
                // 新预设会取代工具栏为本次会话切换的内容，否则它会盖在用户刚选的预设之上。
                self.session_kinds.clear();
                info!("预设 {name}");
                self.shell.notify(&format!("预设：{name}"));
                self.dirty = true;
            }
            ShellEvent::Hotkey(HotkeyAction::TogglePureData) | ShellEvent::Command(Command::TogglePureData) => {
                let on = !self.pure_data;
                self.set_pure_data(on);
                self.save_config();
            }
            ShellEvent::Command(Command::ShowInfo) => {
                let text = self.info_text();
                self.shell.show_info("ArcRadar", &text);
            }
            ShellEvent::Command(Command::ExportDiagnostics) => match self.export_diagnostics() {
                Ok(dir) => self.shell.notify(&format!("诊断已导出到 {}", dir.display())),
                Err(e) => self.shell.notify(&format!("诊断导出失败：{e}")),
            },
            ShellEvent::Command(Command::OpenLog) => {
                if let Some(p) = log::current_path() {
                    open_path(&p);
                } else {
                    self.shell.notify("日志尚未创建");
                }
            }
            ShellEvent::Command(Command::UpdateAllMarkers) => {
                for map in MAPS {
                    refresh_map(&self.data, &self.pack, &self.local_dir, map);
                }
                self.shell.notify("正在后台更新全部点位");
            }
            ShellEvent::Command(Command::Quit) => {
                self.quitting.store(true, Ordering::Relaxed);
                self.shell.quit();
            }
        }
    }

    fn save_config(&mut self) {
        // `--pure-data` 只对本次运行有效：它生效期间做的保存，存的是文件里已有的模式，
        // 而不是本次运行启动时用的那个。
        let mut stored = self.config.clone();
        if self.pure_data_override {
            stored.pure_data = self.file_pure_data;
        }
        if let Err(e) = stored.save(&self.config_path) {
            warn!("配置保存失败：{e}");
            return;
        }
        // 应用刚写下的文件就是当前生效的配置：轮询不能把自己写的东西再当成一次变化读回来。
        self.config_stamp = file_stamp(&self.config_path);
    }

    /// 托盘「资料与事件」窗口的文本：当前生效的预设及其启用了多少个种类，
    /// 按地图列出排期里进行中或即将开始的事件及其倒计时——用排期自己的三态措辞，
    /// 并说明这是轮换——以及每张地图的点位条数和数据年龄。
    fn info_text(&self) -> String {
        let (enabled, _) = self.config.kinds_with(&self.pack.kinds, self.session_kinds.switches());
        let on = enabled.iter().filter(|b| **b).count();
        let preset = if self.session_kinds.is_empty() {
            self.preset.clone()
        } else {
            format!("{}（本局有改动）", self.preset)
        };
        let mut s = String::new();
        s.push_str(&format!(
            "ArcRadar · 资料与事件\n\n当前预设：{preset} · 启用 {on}/{} 个种类\n\n",
            self.pack.kinds.len()
        ));
        let data = self.data.lock().ok();
        let d: Option<&Data> = data.as_deref();
        let schedule = d.and_then(|d| d.schedule.as_deref());
        let now_ms = match schedule {
            Some(sc) if sc.reachable => sc.server_time_ms + ((now() - sc.fetched) * 1000.0) as i64,
            _ => (now() * 1000.0) as i64,
        };
        s.push_str("事件（按排期）\n");
        match schedule {
            Some(sc) => {
                s.push_str(&format!("  来源：{}\n", sc.message()));
                let lines = event_lines(sc, now_ms, |map| self.map_name(map));
                if lines.is_empty() {
                    s.push_str("  没有进行中或即将开始的事件\n");
                }
                for line in lines {
                    s.push_str(&line);
                    s.push('\n');
                }
            }
            None => s.push_str("  尚未获取\n"),
        }
        s.push_str("\n点位数据\n");
        for map in MAPS {
            let name = self.map_name(map);
            match d.and_then(|d| d.markers.get(map)) {
                Some(set) => s.push_str(&format!(
                    "  {name}  {} 条 · {:.1} 天前\n",
                    set.rows.len(),
                    (now() - set.fetched) / 86_400.0
                )),
                None => s.push_str(&format!("  {name}  尚未加载\n")),
            }
        }
        if let Some(d) = d {
            if !d.problems.is_empty() {
                s.push_str("\n问题\n");
                for p in &d.problems {
                    s.push_str(&format!("  {p}\n"));
                }
            }
        }
        s.push_str(&format!(
            "\n叠加层：{}    事件面板：{}\n",
            if self.show_overlay { "开" } else { "关" },
            if self.show_panel { "开" } else { "关" }
        ));
        s.push_str(&format!(
            "热键：显示/隐藏 {}，事件面板 {}，预设 {}，纯资料 {}\n",
            self.config.hotkeys.toggle_overlay,
            self.config.hotkeys.toggle_panel,
            self.config.hotkeys.cycle_preset,
            self.config.hotkeys.toggle_pure_data
        ));
        s.push_str(&format!("配置：{}\n", self.config_path.display()));
        s.push_str(&format!("数据：{}\n", self.data_dir.display()));
        s.push_str("游戏须以无边框或窗口化全屏运行。\n\n");
        s.push_str(ATTRIBUTION);
        s.push('\n');
        s
    }

    /// 信息窗口用的地图中文名，带上它的 id：`"蓝门（blue-gate）"`。
    fn map_name(&self, map: &str) -> String {
        match self.pack.manifest.maps.get(map) {
            Some(m) => format!("{}（{map}）", m.zh),
            None => map.to_string(),
        }
    }

    /// 屏幕地图的横向与纵向缩放、它们的剪切以及旋转角。
    /// 被 HUD 设置拉伸的地图会在这里体现出来（A19）。
    fn stretch(&self) -> Option<[f64; 4]> {
        let key = self.engine.key()?;
        let lay = self.engine.layout()?;
        let reference = self.pack.load_features(key).ok()?;
        let (work, scale) = arcradar_core::engine::working(&self.frame, &lay.map_view(), CONFIRM_SIZE).ok()?;
        let pairs = lock::correspondences(&work, scale, &reference, CONFIRM_FEATURES).ok()?;
        let m = lock::affine_fit(&pairs).ok()??;
        let (sx, sy) = (m[0].hypot(m[3]), m[1].hypot(m[4]));
        if sx <= 0.0 || sy <= 0.0 {
            return None;
        }
        Some([sx, sy, (m[0] * m[1] + m[3] * m[4]) / (sx * sy), m[3].atan2(m[0]).to_degrees()])
    }

    /// 当前状态的诊断导出：这一帧、引擎对它的结果、检测到的矩形、生效中的配置、
    /// 日志尾部和环境信息，放进一个带时间戳的文件夹。它让本次运行付出读取一帧的代价。
    pub fn export_diagnostics(&mut self) -> Result<PathBuf, String> {
        // 循环把帧直接交给引擎，自己一帧都不留，所以文件夹里的图是现在才取的：
        // 从更早一次导出留下来的图，不会是旁边那份引擎状态所测量的那一帧。
        // 纯数据模式没有截屏，一张也不取。
        if let Some(c) = self.capture.as_mut() {
            let _ = c.snapshot_bgr(&mut self.frame);
        }
        let (w, h) = (self.output.width() as i32, self.output.height() as i32);
        let gate_evidence: Vec<serde_json::Value> = arcradar_core::engine::layouts(w, h)
            .iter()
            .filter_map(|lay| {
                let ev = gate::evidence(&self.frame, (0, 0), lay).ok()?;
                Some(serde_json::json!({
                    "mode": format!("{:?}", lay.mode),
                    "scale": lay.scale,
                    "title_area": ev.title_area,
                    "title_dark": ev.title_dark,
                    "rows": ev.rows,
                    "open": ev.open(),
                }))
            })
            .collect();
        let stretch = self.stretch().map(|s| {
            serde_json::json!({
                "scale_x": s[0], "scale_y": s[1], "shear": s[2], "rotation_deg": s[3],
                "ratio": s[0] / s[1],
            })
        });
        // 引擎对上一帧得出的结果，以及上一次绘制放在屏幕上的内容。
        let last = self.last_out.as_ref();
        let track = last.and_then(|o| o.track);
        let found = last.and_then(|o| o.match_);
        let match_json = serde_json::json!({
            "reference": self.engine.key(),
            "transform": self.engine.transform().map(|t| serde_json::json!({"scale": t.scale, "tx": t.tx, "ty": t.ty})),
            "inliers": track.map(|t| t.inliers).or(found.map(|m| m.inliers)),
            "residual_px": track.map(|t| t.residual),
            "attempt": track.map(|t| format!("{:?}", t.attempt)),
        });
        let mode = self.last_mode.as_ref().map(|(name, status, own)| {
            serde_json::json!({"name": name, "status": status, "has_own_markers": own})
        });
        let rectangles = self
            .engine
            .layout()
            .filter(|_| !self.frame.empty())
            .and_then(|lay| panels::detect(&self.frame, (0, 0), &lay).ok().map(|p| (lay, p)))
            .map(|(lay, p)| {
                serde_json::json!({
                    "layout": format!("{:?}", lay.mode),
                    "scale": lay.scale,
                    "map_window": rect_json(p.window),
                    "legend_mask": p.legend.as_ref().map(|l| rect_json(l.mask(&p.window, ref_px(panels::LEGEND_PAD_Y, lay.scale)))),
                    "task_panel": p.task.map(rect_json),
                    "gate_crop": rect_json(gate::crop_rect(&lay)),
                    "toolbar": self.toolbar_layout.as_ref().map(|t| rect_json(t.rect)),
                })
            });
        let environment = serde_json::json!({
            "outputs": crate::capture::list_outputs().unwrap_or_default().iter().map(|o| serde_json::json!({
                "device": o.device_name,
                "rect": [o.rect.left, o.rect.top, o.rect.right, o.rect.bottom],
                "width": o.width(),
                "height": o.height(),
                "primary": o.is_primary,
                "rotation": o.rotation,
            })).collect::<Vec<_>>(),
            "dpi_awareness": dpi_awareness(),
            "capture": self.capture.as_ref().map(|c| c.dup.as_ref().map_or("gdi", |d| d.path.label())),
            "hdr": crate::capture::output_hdr(self.output.rect).map(|h| serde_json::json!({
                "hdr": h.hdr, "color_space": h.color_space, "max_luminance_nits": h.max_luminance,
            })),
        });
        let data = match self.data.lock() {
            Ok(d) => serde_json::json!({
                "schedule": d.schedule.as_ref().map(|s| serde_json::json!({
                    "state": format!("{:?}", s.state()),
                    "message": s.message(),
                    "fetched": s.fetched,
                    "ongoing": s.ongoing.len(),
                    "upcoming": s.upcoming.len(),
                })),
                "markers": d.markers.iter().map(|(m, s)| serde_json::json!({
                    "map": m, "rows": s.rows.len(), "fetched": s.fetched,
                })).collect::<Vec<_>>(),
                "problems": d.problems,
            }),
            Err(_) => serde_json::Value::Null,
        };
        let report = serde_json::json!({
            "generated_at": now(),
            "output": {
                "device": self.output.device_name,
                "rect": [self.output.rect.left, self.output.rect.top, self.output.rect.right, self.output.rect.bottom],
                "width": w, "height": h,
                "rotation": self.output.rotation,
                "monitor": self.monitor,
            },
            "capture": self.capture.as_ref().map_or("none (pure-data mode)", Capture::label),
            "engine": {
                "locked": self.engine.is_locked(),
                "key": self.engine.key(),
                "transform": self.engine.transform().map(|t| serde_json::json!({"scale": t.scale, "tx": t.tx, "ty": t.ty})),
            },
            "gate": gate_evidence,
            "stretch": stretch,
            "match": match_json,
            "map_mode": mode,
            "rectangles": rectangles,
            "environment": environment,
            "data": data,
            "paths": {
                "config": self.config_path,
                "data": self.data_dir,
                "local": self.local_dir,
            },
            "attribution": ATTRIBUTION,
        });
        let text = serde_json::to_string_pretty(&report).map_err(|e| format!("报告无法序列化: {e}"))?;
        // 生效中的配置，而不是文件里的：两者恰好在文件解析不了时不同，而那时运行中的那份才重要。
        let config = serde_json::to_string_pretty(&self.config).unwrap_or_default();
        let frame = (!self.frame.empty()).then_some(&self.frame);
        diag::export(&self.captures_dir, frame, &text, &config)
    }

    fn shutdown(&mut self) {
        info!("退出：处理 {} 帧", self.frames);
        self.save_last_key();
        self.hide_overlays();
    }

    fn print_stats(&self, ran: Duration) {
        let rows = self.stats.rows();
        println!();
        crate::timing::print_table(&rows);
        println!();
        // 桌面复制自己的计数器：一个悄悄停止交付帧的会话会退回 GDI，而 GDI 的耗时慢四倍，
        // 上面那张表到时测的就是错误的路径了。
        let delivered = match self.capture.as_ref().and_then(Capture::dup_counters) {
            Some((frames, timeouts)) => format!("; duplication delivered {frames} frame(s), {timeouts} timeout(s)"),
            None => String::new(),
        };
        let memory = crate::working_set_mb();
        println!(
            "frames: {}; ran {:.1} s; working set {:.1} MB (NFR-2 budget 400 MB → {}); capture: {}{delivered}",
            self.frames,
            ran.as_secs_f64(),
            memory,
            if memory <= 400.0 { "PASS" } else { "FAIL" },
            self.capture.as_ref().map_or("none (pure-data mode)", Capture::label)
        );
        // NFR-1，逐个场景对照它的预算。本次运行里没出现的场景会直接说明，
        // 而不是毫无证据地算通过。
        println!("budget (NFR-1):");
        for (name, series, budget_ms) in [
            ("idle probe (5 Hz)", &self.stats.idle, 1.0),
            ("map open, still", &self.stats.total_still, 5.0),
            ("map open, moving", &self.stats.total_moving, 12.0),
            ("map open → locked", &self.stats.lock, 130.0),
        ] {
            let s = series.stats();
            if s.count == 0 {
                println!("  {name}: not measured in this run");
            } else {
                println!(
                    "  {name}: median {:.3} ms vs budget {budget_ms:.0} ms → {}",
                    s.median_ms,
                    if s.median_ms <= budget_ms { "PASS" } else { "FAIL" }
                );
            }
        }
        for (name, window) in [("marker layer", self.overlay.as_ref()), ("toolbar", self.toolbar.as_ref())] {
            if let Some(w) = window {
                println!(
                    "  overlay {name}: frame latency guard {} ({presented} frames presented, {} checked, {} skipped while the compositor still showed the previous frame)",
                    if w.frame_latency_guarded() { "on" } else { "off" },
                    w.latency_waits,
                    w.latency_skips,
                    presented = w.presents
                );
            }
        }
        // 地图从未打开过时，预热之后的运行就是空闲路径：它的 CPU 占比就是 NFR-2 的数值。
        // 处理过帧的运行混进了地图打开时的工作，会如实说明；短于预热的运行没有稳态可报。
        let cpu1 = crate::process_cpu_seconds();
        if let (Some((at, c0)), Some(c1)) = (self.stats.cpu_warm, cpu1) {
            let wall = (ran - at).as_secs_f64();
            if self.frames == 0 && wall > 0.0 {
                let share = (c1 - c0) / wall * 100.0;
                println!(
                    "idle CPU: {:.3}% of one core over {wall:.1} s after the {WARM_UP:?} warm-up (NFR-2 budget 0.5% → {})",
                    share,
                    if share <= 0.5 { "PASS" } else { "FAIL" }
                );
            } else {
                println!("CPU: {:.3}% of one core over {wall:.1} s (the map was open for part of it)", (c1 - c0) / wall * 100.0);
            }
        } else if self.stats.cpu_warm.is_none() {
            println!("CPU: run shorter than the warm-up, no steady state measured");
        }
    }
}

/// `--analyze` 用的静帧：对一张图跑引擎，可选地把点位投影画在上面。
pub fn analyze(image: &Path, data: Option<&Path>, dump: Option<&Path>) -> Result<(), String> {
    let bytes = std::fs::read(image).map_err(|e| format!("无法读取 {}: {e}", image.display()))?;
    let buf = opencv::core::Vector::<u8>::from_slice(&bytes);
    let frame = opencv::imgcodecs::imdecode(&buf, opencv::imgcodecs::IMREAD_COLOR)
        .map_err(|e| format!("无法解码 {}: {e}", image.display()))?;
    if frame.empty() {
        return Err(format!("无法解码 {}", image.display()));
    }
    let dir = data.ok_or("--analyze 需要 --data <数据包目录>")?;
    let (pack, problems) = Pack::open(dir)?;
    for p in &problems {
        eprintln!("数据包：{p}");
    }
    let pack = Arc::new(pack);
    let mut engine = Engine::new(pack.clone());
    let _ = engine.prewarm(&pack.ref_keys());

    let (w, h) = (frame.cols(), frame.rows());
    println!("{}：{w}x{h}", image.display());
    for lay in arcradar_core::engine::layouts(w, h) {
        let ev = gate::evidence(&frame, (0, 0), &lay).map_err(|e| format!("门控: {e}"))?;
        println!(
            "  布局 {:?} scale {:.4}：标题亮面积 {:.1}、暗占比 {:.3}、图标行 {} → {}",
            lay.mode,
            lay.scale,
            ev.title_area,
            ev.title_dark,
            ev.rows,
            if ev.open() { "打开" } else { "关闭" }
        );
    }
    let now = Instant::now();
    let mut out = Frame::default();
    for i in 0..pack.ref_keys().len() + 1 {
        out = engine
            .step(&frame, i as f64, &SelfCapture::default())
            .map_err(|e| format!("engine: {e}"))?;
        // 每张参考图为什么被跳过：探测落空、命中未被确认、锁定被采纳门控拒绝。
        // 没有这些说明，一张锁不上的静帧只会说「什么都没匹配上」。
        if let Some(note) = out.note.as_deref() {
            println!("  第 {} 步：{note}", i + 1);
        }
        if out.key.is_some() || out.note.as_deref().is_some_and(|n| n.starts_with("no reference")) {
            break;
        }
    }
    println!("  引擎用时 {:.0} ms：{}", now.elapsed().as_secs_f64() * 1000.0, out.note.as_deref().unwrap_or("ok"));
    let Some(key) = out.key.clone() else {
        return Ok(());
    };
    let m = out.match_.ok_or("锁定没有变换")?;
    println!("  锁定 {key}：{} 内点，scale {:.6}，平移 ({:.3}, {:.3})", m.inliers, m.transform.scale, m.transform.tx, m.transform.ty);
    if let Some(p) = &out.panels {
        println!("  地图可见范围 {:?}，图例 {:?}，任务面板 {:?}", p.window, p.legend, p.task);
    }
    let (map, layer) = key_parts(&key).ok_or("参考图标识无法解析")?;
    let Some(geo) = engine.geo() else {
        return Ok(());
    };
    let set = MarkerSet::from_json(&pack.read_markers(map)?, &pack.kinds)?;
    let config = Config::default();
    let enabled = config.enabled_kinds(&pack.kinds);
    let explicit = config.explicit_kinds(&pack.kinds);
    let mut unknown = Vec::new();
    let rows = arcradar_core::markers::select(&set, &pack.kinds, layer, &enabled, &explicit, &[], true, &mut unknown).rows;
    let mut screen = Vec::new();
    arcradar_core::markers::project(&set, &geo, &m.transform, &rows, &mut screen);
    let window = out.panels.map(|p| p.window).unwrap_or(lay_bounds(w, h));
    let inside = screen
        .iter()
        .filter(|(x, y)| window.contains_point(*x as f64, *y as f64))
        .count();
    println!("  点位：选中 {}，落在地图可见范围内 {}", rows.len(), inside);
    if !unknown.is_empty() {
        println!("  事件表不认识的位：{unknown:?}");
    }
    if let Some(path) = dump {
        let mut canvas = frame.clone();
        let kinds: &KindTable = &pack.kinds;
        for (i, (x, y)) in rows.iter().zip(&screen) {
            let kind = set.rows[*i as usize].kind;
            let c = kinds.get(kind).map(|k| k.color).unwrap_or([255, 255, 255]);
            let color = opencv::core::Scalar::new(c[2] as f64, c[1] as f64, c[0] as f64, 0.0);
            let _ = opencv::imgproc::circle(
                &mut canvas,
                opencv::core::Point::new(*x as i32, *y as i32),
                ((3.0 * w as f64 / 1280.0).round() as i32).max(2),
                color,
                -1,
                opencv::imgproc::LINE_AA,
                0,
            );
        }
        let mut buf = opencv::core::Vector::<u8>::new();
        let params = opencv::core::Vector::<i32>::from_slice(&[opencv::imgcodecs::IMWRITE_JPEG_QUALITY, 90]);
        opencv::imgcodecs::imencode(".jpg", &canvas, &mut buf, &params).map_err(|e| format!("编码失败: {e}"))?;
        std::fs::write(path, buf.to_vec()).map_err(|e| format!("无法写入 {}: {e}", path.display()))?;
        println!("  已写出 {}", path.display());
    }
    Ok(())
}

fn lay_bounds(w: i32, h: i32) -> Rect {
    Rect::new(0, 0, w, h)
}

/// 单张静帧上的 NFR-1 锁定预算：从「地图打开」到「锁定参考图」的时间，
/// 分别在应用可能处于的三种状态下测量。
pub fn bench_lock(image: &Path, data: &Path) -> Result<(), String> {
    let bytes = std::fs::read(image).map_err(|e| format!("无法读取 {}: {e}", image.display()))?;
    let buf = opencv::core::Vector::<u8>::from_slice(&bytes);
    let frame = opencv::imgcodecs::imdecode(&buf, opencv::imgcodecs::IMREAD_COLOR)
        .map_err(|e| format!("无法解码 {}: {e}", image.display()))?;
    let (pack, _) = Pack::open(data)?;
    let pack = Arc::new(pack);
    let keys = pack.ref_keys();
    let gate_open = arcradar_core::engine::layouts(frame.cols(), frame.rows())
        .iter()
        .any(|lay| gate::evidence(&frame, (0, 0), lay).map(|e| e.open()).unwrap_or(false));
    if !gate_open {
        return Err(format!("{} 的地图门控不成立，无法测锁定", image.display()));
    }
    let threads = opencv::core::get_num_threads().unwrap_or(0);
    // `loaded`：引擎的池里已经持有这张参考图，运行中的应用对上次打开的地图就是这样
    // （应用在启动时和每次锁定后都会预载它）。
    let run = |last: Option<&str>, loaded: bool| -> Result<(f64, usize, String, Option<[f64; 4]>), String> {
        let mut engine = Engine::new(pack.clone());
        engine.set_last_key(last.map(str::to_string));
        if loaded {
            if let Some(key) = last {
                // 就像运行中的应用在启动时预载的那样：记住的参考图和该地图的另一个图层
                // （锁定的图层比对也会加载后者）。
                let mut warm = vec![key.to_string()];
                if let Some(rival) = engine.rival_key(key) {
                    warm.push(rival);
                }
                let _ = engine.prewarm(&warm).join();
            }
        }
        let t0 = Instant::now();
        let mut tried = 0usize;
        loop {
            tried += 1;
            let out = engine
                .step(&frame, tried as f64, &SelfCapture::default())
                .map_err(|e| format!("engine: {e}"))?;
            if let Some(key) = out.key {
                return Ok((t0.elapsed().as_secs_f64() * 1000.0, tried, key, out.lock_stages));
            }
            if tried > keys.len() {
                return Err("没有参考图匹配".to_string());
            }
        }
    };
    let warm = run(None, false)?;
    let loaded = run(Some(&warm.2), true)?;
    let cold = run(Some(&warm.2), false)?;

    // 一个由基准测试控制 key 列表的来源：在 `hide` 个节拍过去之前，目标被隐藏。
    struct Shaped {
        inner: Arc<Pack>,
        target: String,
        hide: usize,
        ticks: AtomicUsize,
    }
    impl arcradar_core::engine::RefSource for Shaped {
        fn keys(&self) -> Vec<String> {
            let mut keys = self.inner.keys();
            if self.ticks.load(Ordering::Relaxed) < self.hide {
                keys.retain(|k| k != &self.target);
            }
            self.ticks.fetch_add(1, Ordering::Relaxed);
            keys
        }
        fn info(&self, key: &str) -> Option<arcradar_core::engine::RefInfo> {
            self.inner.info(key)
        }
        fn load(&self, key: &str) -> Result<arcradar_core::engine::Candidate, String> {
            self.inner.load(key)
        }
        fn features(&self, key: &str) -> Result<arcradar_core::lock::Reference, String> {
            self.inner.features(key)
        }
    }
    let time = |mut engine: Engine| -> Result<(f64, usize), String> {
        let t0 = Instant::now();
        let mut tried = 0usize;
        loop {
            tried += 1;
            let out = engine.step(&frame, tried as f64, &SelfCapture::default()).map_err(|e| format!("engine: {e}"))?;
            if out.key.is_some() {
                return Ok((t0.elapsed().as_secs_f64() * 1000.0, tried));
            }
            if tried > keys.len() {
                return Err("没有参考图匹配".to_string());
            }
        }
    };
    let shaped = |target: &str, hide: usize| {
        Engine::new(Arc::new(Shaped {
            inner: pack.clone(),
            target: target.to_string(),
            hide,
            ticks: AtomicUsize::new(0),
        }))
    };
    // 对一张不是上次打开的那张地图来说，最坏情况是：那张参考图被记住且已加载，
    // 所以它的探测立刻落空，其它每张 `whole` 参考图都会被探测一遍，而正确的那张排在
    // 最后并且没有加载。
    let wholes = keys.iter().filter(|k| k.ends_with("_whole")).count();
    let wrong = keys
        .iter()
        .find(|k| k.ends_with("_whole") && **k != warm.2)
        .cloned()
        .ok_or_else(|| "only one whole reference in the pack".to_string())?;
    let worst = {
        let mut engine = shaped(&warm.2, wholes.saturating_sub(1));
        engine.set_last_key(Some(wrong.clone()));
        let _ = engine.prewarm(&[wrong.clone()]).join();
        time(engine)?
    };
    // 读一张参考图要花多少：探测用到的特征，以及预载在后台做的图像连同它的角点。
    let t = Instant::now();
    let feat = pack.load_features(&warm.2)?;
    let features_ms = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    let full = pack.load_ref(&warm.2)?;
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    // 确认阶段的时间花在哪里：先在 1280 px 的工作图上跑 SIFT，再与参考图的描述子做
    // 暴力匹配。
    let lay = arcradar_core::engine::layouts(frame.cols(), frame.rows())
        .into_iter()
        .find(|lay| gate::evidence(&frame, (0, 0), lay).map(|e| e.open()).unwrap_or(false))
        .ok_or_else(|| "no layout holds".to_string())?;
    let (work, _) = arcradar_core::engine::working(&frame, &lay.map_view(), arcradar_core::engine::CONFIRM_SIZE)
        .map_err(|e| format!("working: {e}"))?;
    let t = Instant::now();
    let (keypoints, descriptors) = arcradar_core::lock::detect(&work, arcradar_core::engine::CONFIRM_FEATURES)
        .map_err(|e| format!("detect: {e}"))?;
    let sift = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    let matcher = opencv::features2d::BFMatcher::create(opencv::core::NORM_L2, false).map_err(|e| format!("matcher: {e}"))?;
    let mut knn = opencv::core::Vector::<opencv::core::Vector<opencv::core::DMatch>>::new();
    matcher
        .knn_train_match_def(&descriptors, &feat.descriptors, &mut knn, 2)
        .map_err(|e| format!("match: {e}"))?;
    let matched = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "  confirm: SIFT {} keypoints on {}x{} in {:.0} ms, match against {} reference keypoints in {:.0} ms",
        keypoints.len(),
        work.cols(),
        work.rows(),
        sift,
        feat.keypoints.len(),
        matched
    );
    println!(
        "  one reference: features {} keypoints read in {:.0} ms, image {}x{} and features loaded in {:.0} ms",
        feat.keypoints.len(),
        features_ms,
        full.gray.cols(),
        full.gray.rows(),
        load_ms
    );
    println!("lock on {} ({}x{}), {threads} thread(s)", image.display(), frame.cols(), frame.rows());
    let stages = loaded
        .3
        .map(|s| format!(" (probe {:.0} + confirm {:.0} + adopt {:.0} ms)", s[0], s[2], s[3]))
        .unwrap_or_default();
    println!("  probe + confirm, reference loaded: {:.0} ms, {} step(s), {}{stages}", loaded.0, loaded.1, loaded.2);
    println!("  remembered, not loaded yet:        {:.0} ms, {} step(s), {}", cold.0, cold.1, cold.2);
    println!("  nothing remembered:                 {:.0} ms over {} probe(s), {}", warm.0, warm.1, warm.2);
    println!(
        "  worst case, {wrong} remembered and loaded, then the {}th of {wholes} whole references, not loaded: {:.0} ms over {} step(s)",
        worst.1, worst.0, worst.1
    );
    println!("  budget: remembered ≤ 400 ms, unknown map ≤ 800 ms (NFR-1)");
    Ok(())
}

#[cfg(test)]
mod info_tests {
    use super::*;

    #[test]
    fn the_info_window_lists_live_and_upcoming_events_with_a_countdown() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,
            "ongoing":[{"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":0,"endTime":3600000}],
            "upcoming":[{"mapId":"TheBlueGate","eventName":"收获季节","eventNameEn":"Harvest Season","startTime":3600000,"endTime":7200000}]}}"#;
        let schedule = Schedule::parse(body, 0.0).expect("schedule");
        let lines = event_lines(&schedule, 60_000, |m| m.to_string());
        assert_eq!(lines[0], "  dam");
        assert_eq!(lines[1], "    进行中 · 夜间奇袭 · 剩 0:59:00");
        assert_eq!(lines[2], "  blue-gate");
        assert_eq!(lines[3], "    即将开始 · 收获季节 · 0:59:00 后开始");
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn only_the_nearest_upcoming_event_is_named() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,"ongoing":[],
            "upcoming":[
              {"mapId":"TheDam","eventName":"夜间奇袭","eventNameEn":"Night Raid","startTime":3600000,"endTime":7200000},
              {"mapId":"TheDam","eventName":"全域戒备","eventNameEn":"ARCPatrol","startTime":7200000,"endTime":10800000},
              {"mapId":"TheDam","eventName":"收割者","eventNameEn":"Harvester","startTime":10800000,"endTime":14400000}]}}"#;
        let schedule = Schedule::parse(body, 0.0).expect("schedule");
        let lines = event_lines(&schedule, 0, |m| m.to_string());
        assert_eq!(
            lines,
            vec![
                "  dam".to_string(),
                "    即将开始 · 夜间奇袭 · 1:00:00 后开始".to_string(),
                "    （其后还有 2 场）".to_string(),
            ]
        );
    }

    #[test]
    fn a_manual_event_has_no_countdown_and_an_unavailable_schedule_lists_nothing() {
        let body = r#"{"code":0,"data":{"serverTime":1000,"voteCounting":false,"ongoing":[],"upcoming":[]}}"#;
        let schedule = Schedule::parse(body, 0.0).expect("schedule").with_manual(&["Night Raid".to_string()]);
        let lines = event_lines(&schedule, 60_000, |m| m.to_string());
        // 手动事件适用于每张地图，且没有时间窗。
        assert_eq!(lines.iter().filter(|l| l.contains("手动指定")).count(), MAPS.len());
        assert!(lines.iter().all(|l| !l.contains("剩 ")));
        let down = Schedule::unavailable(0.0);
        assert!(event_lines(&down, 60_000, |m| m.to_string()).is_empty());
    }
}
