//! 应用本体：截屏 → 引擎 → 点位 → 叠加层，外加外壳（托盘、热键）。
//!
//! 所有需要步调一致的工作都由一个线程完成：它泵送外壳的消息，在地图打开时抓取一帧
//! （地图关闭时以 5 Hz 抓一小块裁剪），把帧交给引擎，投影点位并绘制结果。网络工作跑在
//! 自己的线程上，通过共享槽位发布结果，所以慢速下载绝不会拖慢一帧。
//!
//! 点位数据：随数据包分发的离线点位。

use std::collections::{BTreeMap, HashSet};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arcradar_core::config::{Config, SessionKinds, needs_reconfirm};
use arcradar_core::data::{MAPS, Manifest, PACK_VERSION, Pack};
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
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SW_SHOWNORMAL};
use windows::core::PCWSTR;

use crate::capture::{DesktopDup, GdiCapture, OutputInfo, bgr_from_bgra};
use crate::event_hud::{self, FOLLOW_CATALOG, ReminderTracker};
use crate::overlay::{Overlay, Scene};
use crate::render::{self, SceneInput, ToolbarAction};
use crate::guidance::{self, Facts, Probe};
use crate::shell::{Command, HotkeyAction, HotkeySpec, HudMenuState, Shell, ShellEvent, Tint};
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
/// 点位数据在这么近的时间内刷新过的地图不再刷新。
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

/// 热键，顺序与窗口过程所知的顺序一致。
fn hotkey_specs(config: &Config) -> Vec<HotkeySpec> {
    vec![
        HotkeySpec::new(HotkeyAction::ToggleOverlay, &config.hotkeys.toggle_overlay),
        HotkeySpec::new(HotkeyAction::TogglePanel, &config.hotkeys.toggle_panel),
        HotkeySpec::new(HotkeyAction::CyclePreset, &config.hotkeys.cycle_preset),
        HotkeySpec::new(HotkeyAction::ToggleEventHud, &config.hotkeys.toggle_event_hud),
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

/// 顶部窄工具条按钮对应的纯开关状态转换（不依赖窗口与全局状态，供单测直接验证持久化结果）：
/// - `PresetDefault`：清空 `session_kinds` 并应用内置「默认」预设，恢复 `default_on` 的 14 个种类；
/// - `SelectAll`：`session_kinds` 全部置 `true` 并写入 `config.session_kinds`（保证后续 `kinds_with` 全部解析为 `true`）；
/// - `SelectNone`：`session_kinds` 全部置 `false` 并写入 `config.session_kinds`（同时抑制活动专属自动叠加）；
/// - `QuickKind(cat, sub)`：只翻转该 `category/subcategory` 这一个 kind 的开关，其它种类保持不变；
/// - `Category(_)`：只改变类型小下拉展开态，绝不改变 `session_kinds` 或 `config`。
///
/// 返回是否改动了种类开关（`Category` 返回 `false`，调用方据此决定是否需要落盘）。
fn apply_kind_action(
    action: ToolbarAction,
    kinds: &KindTable,
    ke: Option<&arcradar_core::markers::KindEvents>,
    current_ui: &[bool],
    session: &mut SessionKinds,
    config: &mut Config,
    preset: &mut String,
    manual_event_off: &mut HashSet<u16>,
) -> bool {
    match action {
        ToolbarAction::PresetDefault => {
            session.clear();
            let _ = config.apply_preset("默认");
            preset.clear();
            preset.push_str(&config.current_preset().unwrap_or_else(|| "默认".to_string()));
            config.remember_session_kinds(session);
            // 活动专属手动覆盖也清回未干预状态（活动专属自动叠加按会话默认规则恢复）。
            manual_event_off.clear();
            true
        }
        ToolbarAction::SelectAll | ToolbarAction::SelectNone => {
            let on = action == ToolbarAction::SelectAll;
            session.set_all_state(kinds, on);
            config.remember_session_kinds(session);
            *preset = config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
            // 「全关」时显式压掉全部活动专属自动叠加；「全选」时放开玩家手动关闭记录（exclusive 种类的全选是玩家明确要全开）。
            if !on {
                for (i, k) in (0..kinds.len()).filter_map(|i| kinds.get(i as u16).map(|k| (i, k))) {
                    let exclusive = ke.map(|ke| ke[i].exclusive()).unwrap_or(k.category == "events");
                    if exclusive || k.category == "events" {
                        manual_event_off.insert(i as u16);
                    }
                }
            } else {
                manual_event_off.clear();
            }
            true
        }
        ToolbarAction::QuickKind(cat, sub) => {
            let Some(id) = kinds.id_of(cat, sub) else { return false };
            let cur_on = current_ui.get(usize::from(id)).copied().unwrap_or(false);
            let new_on = !cur_on;
            session.set_kind(kinds, id, new_on);
            config.remember_session_kinds(session);
            *preset = config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
            let exclusive = ke.map(|ke| ke[usize::from(id)].exclusive()).unwrap_or(cat == "events");
            if exclusive || cat == "events" {
                if new_on {
                    manual_event_off.remove(&id);
                } else {
                    manual_event_off.insert(id);
                }
            }
            true
        }
        ToolbarAction::Category(_) => false,
    }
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

/// 一张地图的点位：**只读离线数据**（`cn/<map>.cn`）。
///
/// 点位全部来自随数据包分发的离线点位文件，与数据包中的参考图几何一致。
/// 参考图几何由数据包提供，点位来自离线文件。
///
/// 每一条加载路径 —— 数据包、运行时缓存、下载刷新、`--analyze` —— 都走这里，否则某条路径上
/// 不会混入其他来源的点位或漏掉离线点位。
pub(crate) fn load_cn_markers(pack: &Pack, map: &str) -> Result<MarkerSet, String> {
    let path = pack.root.join("cn").join(format!("{map}.cn"));
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        // 这张图没有离线点位文件不是错误：地图仍然可以打开、参考图仍然可用，只是没有点位
        // 可画。彭多拉山口就是这样 —— 它的点位与参考图坐标对不上，没有打包。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            info!("离线点位 {map}：没有 {}，该图无点位", path.display());
            return Ok(MarkerSet::empty(map));
        }
        Err(e) => return Err(format!("离线点位文件无法读取 {}: {e}", path.display())),
    };
    let cn = MarkerSet::from_cn(&bytes, map, &pack.kinds)?;
    // `from_cn` 不建区域表：区域归属依赖全量行，由 `extend_cn` 重算。这里并进一个空集合，
    // 所以算出来的就是离线数据的区域 —— 文件里的体积把落在其半径内、种类相同的行收进
    // 一个区域，其余行按 `AREAS` 聚类。少了这一步，体积全部失效、候选位置不会折叠到区域
    // 中心，`Cell::zone` 恒为 `None`，提示框里的候选位置数也没了。
    let mut set = MarkerSet::empty(map);
    set.extend_cn(cn, &pack.kinds);
    info!("离线点位 {map}：{} 条，区域 {} 个", set.rows.len(), set.zones.areas.len());
    Ok(set)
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

/// 加载一张地图的离线点位。离线数据是随数据包分发的离线文件，不联网、不刷新 ——
/// 联网拉的是外部社区点位，那不是这个程序要显示的东西。
fn load_map(data: &Arc<Mutex<Data>>, pack: &Arc<Pack>, _local: &Path, map: &str) {
    match load_cn_markers(pack, map) {
        Ok(set) => publish(data, map, set),
        Err(e) => add_problem(data, format!("离线点位 {map} 无法加载：{e}")),
    }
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

/// 在后台线程上拉取离线事件排期。失败时发布不可用状态，该状态只显示常驻点位并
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
    /// 「为什么看不到叠加层」的引导是否已经给过：它每次安装只给一次。
    #[serde(default)]
    guidance_shown: bool,
    /// 已提醒过的关注事件场次键 `(map, name, start_ms)`，重启后同一未开场场次不重复弹。
    #[serde(default)]
    reminded_events: Vec<(String, String, i64)>,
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

/// 种类选择器的每种类点数，连同算出它的那份输入：图、图层、点位数据的份数、进行中的事件位
/// 与批量标记开关。任一项变了就重算。
struct KindCounts {
    map: String,
    layer: u32,
    bits: Vec<u8>,
    counts: Vec<u32>,
    /// 每个种类涉及哪些事件、各带多少点（[`arcradar_core::markers::kind_events`]）；
    /// 只随图、图层与点位数据变。
    events: arcradar_core::markers::KindEvents,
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
    /// 工具条正下方悬停展开的类型选择小下拉窗口（平时隐藏并完全穿透）。
    kind_list: Option<Overlay>,
    /// 右下角常驻活动排期卡片窗口（F8 控制显隐，悬停进入时才接收点击）。
    activity_win: Option<Overlay>,
    /// 上次绘制的右下角活动排期卡片，用来判断点击落在哪一行活动上。
    activity_layout: Option<render::Dropdown>,
    /// 类型入口悬停展开与窄工具条显隐的纯逻辑状态。
    menu: render::MenuState,
    hud_reminders: ReminderTracker,
    /// 上次绘制的类型选择小下拉，用来判断点击落在哪一行或「全开/全关」按钮上。
    dropdown_layout: Option<render::Dropdown>,
    /// 上次记录的类型小下拉与入口合并矩形（输出像素），供主循环判断光标是否移出。
    last_union_rect: Option<Rect>,
    /// 鼠标左键上一拍是否按下（检测按下边沿实现「点击下拉外部立即收起」且不吞游戏点击）。
    prev_lbutton_down: bool,
    prev_esc_down: bool,
    /// 手动关掉的专属种类 id：活动自动叠加不覆盖玩家显式关闭。
    manual_event_off: HashSet<u16>,
    /// 会话级「特殊活动」总开关：默认 true 自动叠加专属点，点击后切 false 抑制自动叠加。
    event_auto_master: bool,
    /// 会话活动自动叠加的种类缓存（地图、图层、active_bits、schedule 时间变化时重算）。
    auto_kinds: Vec<bool>,
    auto_kinds_stamp: Option<(Option<String>, u32, Vec<u8>, bool)>,
    /// 从工具栏、资源组与种类子列表做出的手动种类开关：叠在配置的开关之上并随配置保存。
    session_kinds: SessionKinds,
    /// 当前生效的预设名，或会话「活动优先」/「自定」标记。
    preset: String,
    /// 截屏：桌面复制会话，带 GDI 兜底。
    pub capture: Capture,
    /// `F9`：点位叠加层开关。
    pub show_overlay: bool,
    /// 是否显示顶部窄工具条（与 `menu.toolbar_visible` 同步，供外部查询）。
    pub show_toolbar: bool,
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
    last_panels: Option<panels::Panels>,
    opened_at: Option<Instant>,
    locked_key: Option<String>,
    /// 引擎跟丢了，正在重新寻找它的参考图。
    relocking: bool,
    /// 长时间检测不到地图界面时的引导判定。
    guidance: guidance::Watch,
    /// 上一次运行留下的内容，变化时写回磁盘。
    state: State,
    /// 上一次空闲探测的时刻，用来算这次探测距上次多久。
    idle_probe_at: Option<Instant>,
    /// 上一次空闲探测看到了什么。桌面没有变化时探测不重读那两条带，结果沿用上一次。
    idle_seen: Probe,
    /// 本次地图会话里，引擎是否已经把所有参考图都试过一遍而无一匹配。地图关闭或锁定时复位。
    swept: bool,
    /// 工具栏上已经显示过「识别失败」：一次会话里只从识别中变成失败一次，不来回跳。
    recognition_failed: bool,
    /// 这一轮找参考图从什么时候开始：地图打开时，或锁定丢失时。锁定之后清空。
    search_since: Option<Instant>,
    /// 种类选择器用的每种类点数，连同它是为哪些输入算的；这些都不变时不再重算。
    kind_counts: Option<KindCounts>,
    /// 读过图例事件行而 OCR 什么都没读出来（没有中文 OCR 语言包）。
    ocr_unavailable: bool,
    /// 本进程是否以管理员令牌运行。
    elevated: bool,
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

/// 版本说明：程序与 core 的版本（本构建），以及数据包的布局版本与清单里带着的版本号。
///
/// 清单里没有独立于布局版本的数据包版本号，所以「数据包是否为当前程序配套」只能由
/// 布局版本是否等于 [`PACK_VERSION`] 判断；清单的生成时间一并列出，便于认出是哪个包。
fn version_line(manifest: &Manifest) -> String {
    format!(
        "程序 {}（core {}）· 数据包布局 {}（清单 {}，生成于 {}，{}）",
        env!("CARGO_PKG_VERSION"),
        arcradar_core::VERSION,
        PACK_VERSION,
        manifest.version,
        manifest.generated,
        if manifest.version == PACK_VERSION { "与本程序配套" } else { "与本程序不配套" }
    )
}

/// 诊断报告里的 `version` 对象：与 [`version_line`] 同一份事实。
fn version_json(manifest: &Manifest) -> serde_json::Value {
    serde_json::json!({
        "app": env!("CARGO_PKG_VERSION"),
        "core": arcradar_core::VERSION,
        "pack": {
            "layout": PACK_VERSION,
            "manifest": manifest.version,
            "generated": manifest.generated,
            "matches": manifest.version == PACK_VERSION,
        },
    })
}

/// 信息窗口的事件行：按地图列出排期里进行中或即将开始的事件，带倒计时。
/// 「按排期」是标题的事——排期列表是轮换，不是这一局自己的事件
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
        let mut shell = Shell::create("ArcRadar", &hotkeys)?;
        let failed = shell.failed_hotkeys();
        if !failed.is_empty() {
            let p = format!("热键注册失败：{}", failed.join("、"));
            warn!("{p}");
            shell.notify(&p);
            problems.push(p);
        }

        // 在任何东西读屏幕之前给出风险说明。
        //
        // 老配置里的 `pure_data: true` 记录着用户当初明确选了不截屏，而这个版本没有不截屏的
        // 运行方式：它按「说明还没看过」处理，不受 `--no-first-run` 影响 —— 否则那个键被
        // 忽略的那一刻，程序就会在用户没有重新确认的情况下开始截屏。
        let legacy_no_capture = std::fs::read_to_string(&config_path)
            .ok()
            .is_some_and(|text| needs_reconfirm(&text));
        if legacy_no_capture {
            info!("配置里记录着此前选择了不截屏：重新给出一次风险说明");
        }
        if legacy_no_capture || (!config.first_run_done && !opts.no_first_run) {
            match shell.show_first_run() {
                Ok(()) => {
                    // 保存后的文件不再带 `pure_data`，下次启动就不会再问。
                    config.first_run_done = true;
                    if let Err(e) = config.save(&config_path) {
                        warn!("配置保存失败：{e}");
                    }
                }
                Err(e) if legacy_no_capture => {
                    return Err(format!("风险说明无法显示，程序不会开始截屏：{e}"));
                }
                Err(e) => warn!("首次说明无法显示：{e}"),
            }
        }

        let (capture, overlay, toolbar, more) = open_capture(&output, opts.force_gdi, &mut shell)?;
        problems.extend(more);
        let preset = config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
        // 上次手动调整的种类开关随配置保留，跨地图与重启都在。
        let session_kinds = SessionKinds::from_switches(config.session_kinds.clone());

        let state = load_state(&local);
        let mut hud_reminders = ReminderTracker::default();
        hud_reminders.restore(&state.reminded_events);
        let guidance = guidance::Watch::new(state.guidance_shown);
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
            activity_win: None,
            activity_layout: None,
            menu: render::MenuState::default(),
            hud_reminders,
            dropdown_layout: None,
            last_union_rect: None,
            prev_lbutton_down: false,
            prev_esc_down: false,
            manual_event_off: HashSet::new(),
            event_auto_master: true,
            auto_kinds: Vec::new(),
            auto_kinds_stamp: None,
            session_kinds,
            preset,
            capture,
            show_overlay: !opts.hide_overlay,
            show_toolbar: true,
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
            last_panels: None,
            opened_at: None,
            locked_key: None,
            relocking: false,
            guidance,
            state,
            idle_probe_at: None,
            idle_seen: Probe::Miss,
            swept: false,
            recognition_failed: false,
            search_since: None,
            kind_counts: None,
            ocr_unavailable: false,
            elevated: guidance::is_elevated(),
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
        self.refresh_schedule();
        let mut next_schedule = Instant::now() + SCHEDULE_PERIOD;
        let mut next_output_check = Instant::now() + OUTPUT_CHECK;
        let mut next_config = Instant::now() + CONFIG_POLL;
        let mut next_hdr = Instant::now();
        let mut next_status = Instant::now();
        let mut next_hud_tick = Instant::now();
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
            if now >= next_hud_tick {
                // 每秒 tick 一次：关注提醒检查（即使没开地图也照常弹系统通知）+ 开地图时刷新活动倒计时胶囊。
                next_hud_tick = now + Duration::from_secs(1);
                self.tick_reminders_and_countdown();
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
                for w in [self.overlay.as_ref(), self.toolbar.as_ref(), self.kind_list.as_ref(), self.activity_win.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if !w.is_offscreen() {
                        w.retop();
                    }
                }
            }

            // 每个循环节拍都做鼠标位置轮询（穿透态收不到 WM_MOUSEMOVE，必须主动 GetCursorPos）与外部点击/ESC 检测。
            self.tick_mouse_interaction();
            self.on_toolbar_input();

            let mut wait = if self.map_open {
                let (wait, took) = self.step_open(slow);
                slow = took > SLOW_FRAME;
                wait
            } else {
                self.step_idle()
            };
            if self.map_open && self.menu.category().is_some() {
                // 类型小下拉展开时保证 25ms 内能响应 400ms 移出收起（不依赖桌面帧变化）。
                wait = wait.min(25);
            }
            let hud_left = next_hud_tick.saturating_duration_since(Instant::now());
            let hud_wait_ms = hud_left.as_millis().max(1) as u32;
            wait = wait.min(hud_wait_ms);
            for ev in self.shell.pump(wait) {
                self.on_event(ev);
            }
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
            + if self.capture.has_frame() {
                IDLE_PERIOD
            } else {
                IDLE_NO_FRAME_PERIOD
            };
        let t0 = Instant::now();
        let seen = match self.idle_probe() {
            Ok(p) => {
                self.capture_failures = 0;
                self.capture_rebuilds = 0;
                p
            }
            Err(e) => {
                self.capture_failed(&e);
                Probe::Miss
            }
        };
        self.stats.idle.samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        // 长时间检测不到地图的引导只看空闲节拍：这是唯一一处「地图确实没打开」的证据。
        let dt = self.idle_probe_at.map(|t| now.saturating_duration_since(t)).unwrap_or(Duration::ZERO);
        self.idle_probe_at = Some(now);
        let facts = self.guidance_facts();
        if let Some(reasons) = self.guidance.observe(dt, seen, &facts) {
            self.show_guidance(&facts, &reasons);
        }
        if seen == Probe::Hit {
            info!("地图界面已打开");
            self.engine.gate_hit();
            self.map_open = true;
            self.opened_at = Some(now);
            self.force_read = true;
            self.next_frame = now;
            self.begin_search();
        }
        1
    }

    /// 引导判定所依据的事实，全部取自运行状态。
    fn guidance_facts(&self) -> Facts {
        Facts {
            // 桌面复制不可用、而本次运行并没有要求 `--force-gdi`：抓屏只剩 GDI 一条路，
            // 或者它正在反复取不到帧（`capture_failed` 在重建失败后把 `gdi_until` 置位）。
            capture_trouble: !self.force_gdi && (self.capture.dup.is_none() || self.gdi_until.is_some()),
            hdr: self.hdr == Some(true),
            elevated: self.elevated,
            ocr_unavailable: self.ocr_unavailable,
        }
    }

    /// 给出一次引导：写日志、弹气泡通知、打开说明窗口，并记住它已经给过。
    fn show_guidance(&mut self, facts: &Facts, reasons: &[guidance::Reason]) {
        let why: Vec<&str> = reasons.iter().map(|r| r.zh()).collect();
        warn!("长时间未检测到地图界面（{}），给出一次引导", why.join("、"));
        self.shell.notify(guidance::SUMMARY);
        self.shell.show_note(guidance::TITLE, &guidance::text(facts, reasons));
        self.state.guidance_shown = true;
        self.save_state();
    }

    /// 两段式空闲探测：先看图例标题带，只有标题成立时才看图标列。游戏运行时桌面每个
    /// 节拍都在变，所以常见情况只读一个 344x64 的矩形就结束。
    fn idle_probe(&mut self) -> Result<Probe, String> {
        let (w, h) = (self.output.width() as i32, self.output.height() as i32);
        let layouts = arcradar_core::engine::layouts(w, h);
        let (Some(title), Some(icon)) = (gate::title_union(&layouts), gate::icon_union(&layouts)) else {
            return Ok(Probe::Miss);
        };
        let title_r = to_desktop(&self.output, title);
        let icon_r = to_desktop(&self.output, icon);
        let capture = &mut self.capture;
        // 桌面上什么都没变：图例带还是上次节拍时的内容。这就是静止屏幕上的全部空闲开销。
        // 这条带自己的脏矩形没法用来细化判断——本机的桌面复制不报告任何脏矩形。
        //
        // 只从帧里拷出两条横带，而且两条都在取帧之前就指定好：桌面复制的纹理
        // 只在帧释放之前有效。
        if !capture.acquire_with(&[title_r, icon_r])? {
            // 桌面没有变化，所以那两条带还是上一次读到的内容：上一次的中间结论仍然成立。
            // `idle_seen` 从不存 `Hit`——门控的判定与以前一样，只认这一次读到的像素。
            return Ok(self.idle_seen);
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
            self.idle_seen = Probe::Miss;
            return Ok(Probe::Miss);
        };
        let px = capture.region_bgra(1, icon_r)?;
        bgr_from_bgra(px, icon.width(), icon.height(), &mut self.probe)?;
        let rows = gate::icon_rows(&self.probe, (icon.x0, icon.y0), &lay).map_err(|e| format!("gate: {e}"))?;
        if rows >= gate::ROWS_MIN {
            // 不把 `Hit` 留进 `idle_seen`：桌面没变化时沿用它会让已经关闭的地图被重新判成打开。
            self.idle_seen = Probe::Miss;
            return Ok(Probe::Hit);
        }
        // 标题带成立而图标行不够：屏幕上有类似图例的东西，布局却对不上。门控的结论不变
        // （仍然算没检测到地图），这个中间结论只给引导用。
        self.idle_seen = Probe::Partial;
        Ok(Probe::Partial)
    }

    /// 一步地图打开状态的处理。返回外壳可以休眠多久以及这一帧花了多久。
    fn step_open(&mut self, slow: bool) -> (u32, Duration) {
        let now = Instant::now();
        if now < self.next_frame {
            return ((self.next_frame - now).as_millis().max(1) as u32, Duration::ZERO);
        }
        let changed = match self.capture.acquire() {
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
        let static_desktop = self.engine.is_locked() && !self.capture.has_frame();
        if !static_desktop && (force || changed) {
            self.force_read = false;
            // 这一帧在引擎步骤期间被映射，并按截屏交付的原样交给引擎：引擎只转换它读取
            // 的那些矩形，而不是整个输出。先全部转换实测每帧要多花 2 ms。
            let t0 = Instant::now();
            let mono = self.mono();
            let stepped = self.capture.with_frame(|frame| {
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
            });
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
        let gap = if self.capture.dup.is_none() {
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
                self.begin_search();
            } else if note.starts_with("frame does not show") {
                info!("画面已不是当前锁定的图层，重新锁定");
                debug!("engine: {note}");
                self.relocking = true;
                self.begin_search();
            } else {
                debug!("engine: {note}");
                // 这一轮已经把所有参考图都试过一遍而无一匹配：再找下去只会等视图变化。
                if note.starts_with("no reference matched") {
                    self.swept = true;
                }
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
                self.end_search();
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
            // 引导说明里「缺少中文 OCR 语言包」那一条据此加注。
            self.ocr_unavailable = true;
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
            _ => {}
        }
        let _ = layer;
    }

    /// 当前引擎布局（地图开着但尚未锁定时引擎已有 layout；未开门时退到输出主候选布局）。
    fn ui_layout(&self) -> Layout {
        self.engine.layout().unwrap_or_else(|| {
            *arcradar_core::engine::layouts(self.output.width() as i32, self.output.height() as i32)
                .first()
                .unwrap_or(&Layout::new(arcradar_core::layout::Mode::Center, self.output.width() as i32, self.output.height() as i32))
        })
    }

    /// 当前图层中文名：取 `manifest.maps[map].layers[index].name`（蓝门 layer 1 = 地表、layer 0 = 地下）。
    fn layer_name_of(&self, map: &str, layer: u32) -> String {
        self.pack
            .manifest
            .maps
            .get(map)
            .and_then(|d| d.layers.iter().find(|l| l.index == layer))
            .map(|l| l.name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "当前图层".to_string())
    }

    fn map_zh_owned(&self, map: &str) -> String {
        self.pack.manifest.maps.get(map).map(|d| d.zh.clone()).unwrap_or_else(|| "离线地图".to_string())
    }

    fn current_schedule_now_ms(schedule: Option<&Schedule>) -> i64 {
        match schedule {
            Some(s) if s.reachable => s.server_time_ms + ((now() - s.fetched) * 1000.0) as i64,
            _ => (now() * 1000.0) as i64,
        }
    }

    fn schedule_and_now(&self) -> (Option<Arc<Schedule>>, i64) {
        match self.data.lock() {
            Ok(d) => {
                let ms = Self::current_schedule_now_ms(d.schedule.as_deref());
                (d.schedule.clone(), ms)
            }
            Err(_) => (None, (now() * 1000.0) as i64),
        }
    }

    /// 每秒一次：后台关注事件提前提醒（不开地图也照常弹系统通知）+ 开地图时刷新倒计时胶囊。
    pub fn tick_reminders_and_countdown(&mut self) {
        let (schedule, now_ms) = self.schedule_and_now();
        let pack = self.pack.clone();
        let map_zh = move |m: &str| pack.manifest.maps.get(m).map(|d| d.zh.clone()).unwrap_or_else(|| m.to_string());
        let notes = self.hud_reminders.due_reminders(
            schedule.as_deref(),
            now_ms,
            &self.config.event_hud.followed,
            self.config.event_hud.remind_minutes,
            &map_zh,
            event_hud::local_tz_offset_minutes(),
        );
        for note in notes {
            info!("{note}");
            self.shell.notify(&note);
        }
        let keys = self.hud_reminders.remembered_keys();
        if keys.len() != self.state.reminded_events.len() {
            self.state.reminded_events = keys;
            self.save_state();
        }
        if self.map_open {
            // 倒计时胶囊每秒刷新（Overlay 按 Scene 内容哈希决定是否重绘）。
            self.dirty = true;
            self.redraw_open_overlays();
        }
        self.sync_hud_menu();
    }

    /// 立即用当前引擎状态重画一次点位、主状态条/抽屉和下拉面板（用于热键、点击、悬停状态变化后即时响应，
    /// 不必等引擎下一帧）。
    fn redraw_open_overlays(&mut self) {
        if !self.map_open {
            return;
        }
        if let Some(out) = self.last_out.clone() {
            self.draw(&out);
        } else {
            self.draw_recognition();
        }
    }

    /// 用 `cursor`/`GetCursorPos` 每节拍判断悬停与点击外部、ESC 边沿，不依赖窗口先收到 `WM_MOUSEMOVE`
    ///（精简状态条是穿透窗口，根本收不到鼠标移动消息），也绝不拦截或修改按键本身。
    fn tick_mouse_interaction(&mut self) {
        let cursor_now = cursor();
        let ldown = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
        let lbutton_edge = ldown && !self.prev_lbutton_down;
        self.prev_lbutton_down = ldown;

        let esc_down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0;
        if !self.map_open {
            self.prev_lbutton_down = ldown;
            self.prev_esc_down = esc_down;
            return;
        }

        // ESC：只在类型小下拉展开时收起小下拉，不拦截按键——游戏照常收到 ESC（若游戏关地图，卡片随之隐藏）。
        if esc_down && !self.prev_esc_down && self.menu.category().is_some() {
            self.menu.close_dropdown();
            self.last_union_rect = None;
            self.dirty = true;
            self.redraw_open_overlays();
            self.prev_esc_down = esc_down;
            return;
        }
        self.prev_esc_down = esc_down;

        let (lx, ly) = cursor_now
            .map(|(x, y)| (x - self.output.rect.left, y - self.output.rect.top))
            .unwrap_or((-10_000, -10_000));
        // 只有悬停在四个「类型入口胶囊」上才触发类型小下拉；移到其它工具条按钮上不会弹出小下拉。
        let in_entry = self
            .toolbar_layout
            .as_ref()
            .filter(|_| self.menu.toolbar_visible)
            .and_then(|t| t.entry_at(lx, ly));

        // 合并区域：当前打开的类型入口胶囊 + 小下拉面板 + 二者之间的小缝隙桥接矩形（斜向移动不中断）。
        let mut in_union = false;
        let in_dd = self
            .dropdown_layout
            .as_ref()
            .is_some_and(|d| d.rect.contains_point(lx as f64, ly as f64));
        in_union |= in_dd;
        if let (Some(cat), Some(t)) = (self.menu.category(), self.toolbar_layout.as_ref()) {
            if let Some(er) = t.entry_rect(cat) {
                if er.contains_point(lx as f64, ly as f64) {
                    in_union = true;
                }
                if let Some(d) = &self.dropdown_layout {
                    let bridge = Rect::new(er.x0.min(d.rect.x0), er.y1, er.x1.max(d.rect.x0), d.rect.y0);
                    if !bridge.is_empty() && bridge.contains_point(lx as f64, ly as f64) {
                        in_union = true;
                    }
                }
            }
        }

        let outside_click = lbutton_edge && self.menu.category().is_some() && !in_union;
        let before = self.menu.category();
        let now_ms = self.mono() * 1000.0;
        self.menu.hover.tick(now_ms, in_entry, in_union, outside_click);
        if before != self.menu.category() {
            self.dirty = true;
            self.redraw_open_overlays();
        }
        self.last_union_rect = None;
        // 右下角活动卡片：光标移入卡片矩形立即 HTCLIENT 可点，移出立即 HTTRANSPARENT 穿透。
        self.sync_activity_hover();
    }

    /// 处理窄工具条、类型小下拉、右下角活动卡片三个窗口里的鼠标点击事件。
    fn on_toolbar_input(&mut self) {
        let bar_clicks: Vec<(i32, i32)> = self
            .toolbar
            .as_ref()
            .map(|b| {
                let (ox, oy) = (b.rect.left - self.output.rect.left, b.rect.top - self.output.rect.top);
                b.take_clicks().into_iter().map(|(x, y)| (x + ox, y + oy)).collect()
            })
            .unwrap_or_default();
        if self.map_open {
            for (x, y) in bar_clicks {
                if let Some(action) = self.toolbar_layout.as_ref().and_then(|l| l.hit(x, y)) {
                    self.on_toolbar_action(action);
                }
            }
        }

        let dd_clicks: Vec<(i32, i32)> = self
            .kind_list
            .as_ref()
            .map(|b| {
                let (ox, oy) = (b.rect.left - self.output.rect.left, b.rect.top - self.output.rect.top);
                b.take_clicks().into_iter().map(|(x, y)| (x + ox, y + oy)).collect()
            })
            .unwrap_or_default();
        if self.map_open {
            for (x, y) in dd_clicks {
                if let Some(hit) = self.dropdown_layout.as_ref().and_then(|l| l.hit(x, y)) {
                    self.on_dropdown_hit(hit);
                }
            }
        }

        let ac_clicks: Vec<(i32, i32)> = self
            .activity_win
            .as_ref()
            .map(|b| {
                let (ox, oy) = (b.rect.left - self.output.rect.left, b.rect.top - self.output.rect.top);
                b.take_clicks().into_iter().map(|(x, y)| (x + ox, y + oy)).collect()
            })
            .unwrap_or_default();
        if self.map_open {
            for (x, y) in ac_clicks {
                if let Some(hit) = self.activity_layout.as_ref().and_then(|l| l.hit(x, y)) {
                    self.on_dropdown_hit(hit);
                }
            }
        }
    }

    fn on_toolbar_action(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::Category(c) => {
                // 点击类型入口胶囊：只切换该类型小下拉，绝不动任何 `enabled` 开关。
                self.menu.hover.toggle(c);
                info!("类型入口：{} 小下拉{}", c.zh(), if self.menu.category() == Some(c) { "展开" } else { "收起" });
            }
            ToolbarAction::PresetDefault | ToolbarAction::SelectAll | ToolbarAction::SelectNone => {
                let cur_ui = self.ui_enabled();
                let ke = self.current_kind_events();
                apply_kind_action(action, &self.pack.kinds, ke.as_ref(), &cur_ui, &mut self.session_kinds, &mut self.config, &mut self.preset, &mut self.manual_event_off);
                self.remember_kinds();
                info!("工具栏：{}", match action {
                    ToolbarAction::PresetDefault => "恢复默认预设",
                    ToolbarAction::SelectAll => "全选",
                    ToolbarAction::SelectNone => "全关",
                    _ => unreachable!(),
                });
            }
            ToolbarAction::QuickKind(cat, sub) => {
                let cur_ui = self.ui_enabled();
                let ke = self.current_kind_events();
                apply_kind_action(action, &self.pack.kinds, ke.as_ref(), &cur_ui, &mut self.session_kinds, &mut self.config, &mut self.preset, &mut self.manual_event_off);
                self.remember_kinds();
                let after = self.config.kinds_with(&self.pack.kinds, self.session_kinds.switches()).0;
                if let Some(id) = self.pack.kinds.id_of(cat, sub) {
                    let zh = self.pack.kinds.get(id).map(|k| k.zh.as_str()).unwrap_or(sub);
                    let on = after.get(usize::from(id)).copied().unwrap_or(false);
                    info!("工具栏快捷：{} {}", zh, if on { "开" } else { "关" });
                }
            }
        }
        self.dirty = true;
        self.redraw_open_overlays();
    }

    fn on_dropdown_hit(&mut self, hit: render::DropdownHit) {
        match hit {
            render::DropdownHit::Kind(id) => self.toggle_kind(id),
            render::DropdownHit::AllOn | render::DropdownHit::AllOff => {
                let on = hit == render::DropdownHit::AllOn;
                self.switch_category(on);
            }
            render::DropdownHit::Follow(key) => self.toggle_event_follow(&key),
        }
        self.dirty = true;
        self.redraw_open_overlays();
    }

    /// 把展开的整个分类开或关（写入 `session_kinds` 并持久化到 `config.session_kinds`）。
    fn switch_category(&mut self, on: bool) {
        let Some(category) = self.menu.category() else { return };
        self.session_kinds.set_category(&self.pack.kinds, category.key(), on);
        // 若该分类里有活动专属 kind，玩家手动「全关」后同样尊重手动关闭（放进 `manual_event_off`）。
        let ke = self.current_kind_events();
        for (i, kind) in (0..self.pack.kinds.len()).filter_map(|i| self.pack.kinds.get(i as u16).map(|k| (i, k))) {
            if kind.category == category.key() {
                if !on {
                    self.manual_event_off.insert(i as u16);
                } else if ke.as_ref().is_some_and(|k| k[i].exclusive()) {
                    self.manual_event_off.remove(&(i as u16));
                }
            }
        }
        info!("子列表：{} 全部{}", category.zh(), if on { "开" } else { "关" });
        self.remember_kinds();
    }

    /// 切换单个 kind 开关（写 `session_kinds` 并持久化）。对活动专属种类同时同步 `manual_event_off`，
    /// 让自动叠加尊重玩家的显式关闭。
    fn toggle_kind(&mut self, id: u16) {
        // 用包含活动自动叠加后的「当前显示开关」判断玩家看到的状态：自动开着的雪堆点一下应当是关掉。
        let ui_on = self.ui_enabled().get(usize::from(id)).copied().unwrap_or(false);
        let kinds = &self.pack.kinds;
        let Some(kind) = kinds.get(id) else { return };
        let new_on = !ui_on;
        self.session_kinds.set_kind(kinds, id, new_on);
        let ke = self.current_kind_events();
        if ke.as_ref().is_some_and(|k| k[usize::from(id)].exclusive()) {
            if new_on {
                self.manual_event_off.remove(&id);
            } else {
                self.manual_event_off.insert(id);
            }
        }
        info!("子列表：{} {}", kind.zh, if new_on { "开" } else { "关" });
        self.remember_kinds();
    }

    /// 界面与地图共享的「当前实际开启」种类数组：
    /// `(配置 + 会话手动开关 ∪ 会话活动自动叠加专属种类) - 玩家手动关掉的专属种类`。
    /// 窄工具条按钮亮暗与地图实际绘制严格一致，点击切换时读的就是这个数组。
    fn ui_enabled(&mut self) -> Vec<bool> {
        let (mut enabled, _) = self.config.kinds_with(&self.pack.kinds, self.session_kinds.switches());
        let auto = self.current_auto_kinds();
        for (i, a) in auto.iter().enumerate() {
            if *a {
                if let Some(slot) = enabled.get_mut(i) {
                    *slot = true;
                }
            }
        }
        for &id in &self.manual_event_off {
            if let Some(slot) = enabled.get_mut(usize::from(id)) {
                *slot = false;
            }
        }
        enabled
    }

    pub fn toggle_event_follow(&mut self, canonical: &str) {
        let on = event_hud::toggle_followed(&mut self.config.event_hud.followed, canonical);
        self.save_config();
        self.sync_hud_menu();
        info!("关注事件 {}：{}", event_hud::event_label(canonical, ""), if on { "开" } else { "关" });
        if self.map_open {
            self.dirty = true;
            self.redraw_open_overlays();
        }
    }

    fn remember_kinds(&mut self) {
        self.config.remember_session_kinds(&self.session_kinds);
        self.save_config();
    }

    /// 把点位叠加开关、工具条显隐、右下角活动排期卡片显隐与关注列表同步给托盘菜单。
    pub fn sync_hud_menu(&self) {
        self.shell.set_hud_menu_state(HudMenuState {
            show_overlay: self.show_overlay,
            toolbar_visible: self.menu.toolbar_visible,
            activity_open: self.menu.activity_card_visible,
            followed: self.config.event_hud.followed.clone(),
        });
    }

    /// 计算当前会话活动自动叠加的种类表（带缓存，判据见 [`arcradar_core::markers::auto_event_kinds`]）。
    fn current_auto_kinds(&mut self) -> Vec<bool> {
        let Some(key) = self.engine.key() else { return vec![false; self.pack.kinds.len()] };
        let Some((map, layer)) = key_parts(key) else { return vec![false; self.pack.kinds.len()] };
        let stamp = (self.engine.key().map(str::to_string), layer, Vec::<u8>::new(), self.event_auto_master);
        // 用 active_bits 与排期服务器秒判断缓存是否失效。
        let (schedule, now_ms) = self.schedule_and_now();
        let active_bits: Vec<u8> = match self.seen_event.as_ref().filter(|s| s.map == map) {
            Some(s) => s.bits.clone(),
            None => schedule.as_ref().map(|s| s.active_bits(map, now_ms)).unwrap_or_default(),
        };
        let stamp = (stamp.0, layer, active_bits.clone(), self.event_auto_master);
        if self.auto_kinds_stamp.as_ref() != Some(&stamp) || self.auto_kinds.len() != self.pack.kinds.len() {
            let ke = self.kind_events_for(map, layer);
            let auto = arcradar_core::markers::auto_event_kinds(
                map,
                &self.pack.kinds,
                &ke,
                schedule.as_deref(),
                now_ms,
                &active_bits,
                self.event_auto_master,
                &self.manual_event_off,
            );
            self.auto_kinds = auto;
            self.auto_kinds_stamp = Some(stamp);
        }
        self.auto_kinds.clone()
    }

    fn kind_events_for(&self, map: &str, layer: u32) -> arcradar_core::markers::KindEvents {
        let set = match self.data.lock() {
            Ok(d) => d.markers.get(map).cloned(),
            Err(_) => None,
        };
        match set {
            Some(s) => arcradar_core::markers::kind_events(&s, &self.pack.kinds, layer),
            None => arcradar_core::markers::KindEvents::default(),
        }
    }

    fn current_kind_events(&self) -> Option<arcradar_core::markers::KindEvents> {
        let key = self.engine.key()?;
        let (map, layer) = key_parts(key)?;
        Some(self.kind_events_for(map, layer))
    }

    /// F8：显示/隐藏右下角原生图例下方的活动排期卡片（默认显示）。
    pub fn toggle_activity_card_window(&mut self) {
        let on = self.menu.toggle_activity_card();
        info!("右下角活动排期卡片 {}", if on { "显示" } else { "隐藏" });
        self.dirty = true;
        self.redraw_open_overlays();
        self.sync_hud_menu();
    }

    /// 把窄工具条、类型小下拉、右下角活动排期卡片分别画到三个窗口，并把全部可见矩形加进引擎自我遮挡掩膜 `self.own.filled`。
    fn draw_chrome(
        &mut self,
        lay: &Layout,
        map: &str,
        layer: u32,
        _layer_name: &str,
        enabled: &[bool],
        set: Option<&MarkerSet>,
        active_bits: &[u8],
        schedule: Option<&Schedule>,
        now_ms: i64,
        recognition: Option<render::Recognition>,
    ) {
        let legend_left = self.last_panels.and_then(|p| p.legend.map(|l| l.left));
        let right_limit = render::safe_right_limit(lay, legend_left);
        let map_zh = if map.is_empty() { "蓝门".to_string() } else { self.map_zh_owned(map) };
        let _ = enabled;

        let ui_enabled = self.ui_enabled();
        let shown = &ui_enabled;
        let category_open = self.menu.category();
        let built = render::toolbar(&render::ToolbarInput {
            lay,
            map_zh: &map_zh,
            recognition,
            kinds: &self.pack.kinds,
            enabled: shown,
            categories: render::category_counts(&self.pack.kinds, shown),
            preset: &self.preset,
            category_open,
            right_limit,
        });

        // 类型小下拉紧贴对应「类型入口胶囊」正下方。
        let dropdown = self.build_dropdown(lay, map, layer, shown, set, active_bits, &built);

        // 右下角活动排期卡片：只在地图打开、已识别锁定地图（引擎已锁定且已测得真实面板/图例几何）且 F8 开启时显示。
        let locked_map = !map.is_empty() && self.engine.key().is_some() && self.last_panels.is_some();
        let activity_card = if self.menu.activity_card_visible && locked_map {
            let seen: Option<(&str, &str, &[u8])> = self
                .seen_event
                .as_ref()
                .and_then(|s| if s.map == map { Some((s.map.as_str(), s.cn_name.as_str(), s.bits.as_slice())) } else { None });
            let data = event_hud::activity_card_data(Some(map), seen, schedule, now_ms, &self.config.event_hud.followed);
            let window = self.last_panels.map(|p| p.window).unwrap_or(lay.map_view());
            Some(render::activity_card(&render::ActivityCardInput {
                lay,
                map_zh: &map_zh,
                data: &data,
                legend: self.last_panels.and_then(|p| p.legend),
                window,
            }))
        } else {
            None
        };

        // 1. 顶部窄工具条窗口（F10 显隐；显示期间按钮区可点击，隐藏时整窗穿透移出屏幕）。
        if let Some(bar) = self.toolbar.as_mut() {
            if self.menu.toolbar_visible {
                bar.set_target_rect(self.output.rect.left, self.output.rect.top, built.rect);
                bar.set_click_through(false);
                bar.set_hot_rects(&built.hot_rects_local());
                bar.show();
                if let Err(e) = bar.render(&built.scene) {
                    warn!("工具栏绘制失败：{e}");
                }
                self.own.filled.push(built.rect);
            } else {
                bar.set_click_through(true);
                bar.hide();
            }
        }
        self.toolbar_layout = self.menu.toolbar_visible.then_some(built);

        // 2. 类型小下拉窗口（悬停展开）。
        match dropdown {
            Some(d) => {
                if self.kind_list.is_none() {
                    match Overlay::create_toolbar(self.capture.device(), self.output.rect, d.rect) {
                        Ok(w) => self.kind_list = Some(w),
                        Err(e) => {
                            warn!("类型小下拉窗口创建失败：{e}");
                            self.menu.hover.close();
                            return;
                        }
                    }
                }
                if let Some(w) = self.kind_list.as_mut() {
                    w.set_target_rect(self.output.rect.left, self.output.rect.top, d.rect);
                    w.set_click_through(false);
                    w.set_hot_rects(&d.hot_rects_local());
                    w.show();
                    if let Err(e) = w.render(&d.scene) {
                        warn!("类型小下拉绘制失败：{e}");
                    }
                    w.retop();
                    self.own.filled.push(d.rect);
                }
                self.dropdown_layout = Some(d);
            }
            None => {
                if let Some(w) = self.kind_list.as_mut() {
                    w.set_click_through(true);
                    w.hide();
                }
                self.dropdown_layout = None;
            }
        }

        // 3. 右下角活动排期卡片窗口：鼠标在卡片矩形内时 HTCLIENT 可点，移出立即 HTTRANSPARENT 穿透。
        match activity_card {
            Some(ac) => {
                if self.activity_win.is_none() {
                    match Overlay::create_toolbar(self.capture.device(), self.output.rect, ac.rect) {
                        Ok(w) => self.activity_win = Some(w),
                        Err(e) => {
                            warn!("右下角活动卡片窗口创建失败：{e}");
                            self.menu.activity_card_visible = false;
                            return;
                        }
                    }
                }
                if let Some(w) = self.activity_win.as_mut() {
                    w.set_target_rect(self.output.rect.left, self.output.rect.top, ac.rect);
                    w.set_hot_rects(&ac.hot_rects_local());
                    w.show();
                    if let Err(e) = w.render(&ac.scene) {
                        warn!("活动排期卡片绘制失败：{e}");
                    }
                    w.retop();
                    self.own.filled.push(ac.rect);
                    self.activity_layout = Some(ac);
                    self.sync_activity_hover();
                }
            }
            None => {
                if let Some(w) = self.activity_win.as_mut() {
                    w.set_click_through(true);
                    w.hide();
                }
                self.activity_layout = None;
            }
        }
        self.last_union_rect = None;
        self.sync_hud_menu();
    }

    /// 右下角活动卡片悬停同步：光标在卡片矩形内 → 非穿透 `HTCLIENT` 接收点击；
    /// 移出卡片矩形（或卡片未显示）→ 立即恢复 `HTTRANSPARENT` 穿透，不影响地图拖拽。
    fn sync_activity_hover(&mut self) {
        let in_ac = match (self.activity_layout.as_ref(), cursor()) {
            (Some(ac), Some((cx, cy))) => {
                let lx = cx - self.output.rect.left;
                let ly = cy - self.output.rect.top;
                ac.rect.contains_point(lx as f64, ly as f64)
            }
            _ => false,
        };
        if let Some(w) = self.activity_win.as_mut() {
            if let Some(ac) = self.activity_layout.as_ref() {
                w.set_hot_rects(&ac.hot_rects_local());
            }
            w.set_pass_through(!in_ac);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_dropdown(
        &self,
        lay: &Layout,
        map: &str,
        layer: u32,
        enabled: &[bool],
        set: Option<&MarkerSet>,
        active_bits: &[u8],
        bar: &render::Toolbar,
    ) -> Option<render::Dropdown> {
        let cat = self.menu.category()?;
        let entry_rect = bar.entry_rect(cat);
        let (anchor_y1, list_left) = entry_rect
            .map(|r| (r.y1, r.x0))
            .unwrap_or((bar.bar_rect.y1, bar.bar_rect.x0));
        let right_limit = render::safe_right_limit(lay, self.last_panels.and_then(|p| p.legend.map(|l| l.left)));
        let bottom_limit = render::activity_card_bottom_limit(lay).min(lay.y(630.0).round() as i32);
        let owned_counts;
        let owned_ke;
        let (counts, ke_ref) = match &self.kind_counts {
            Some(c) if c.map == map && c.layer == layer && c.bits == active_bits => (Some(c.counts.as_slice()), Some(&c.events)),
            _ => {
                if let Some(s) = set {
                    owned_counts = render::kind_row_counts(s, &self.pack.kinds, layer, active_bits);
                    owned_ke = arcradar_core::markers::kind_events(s, &self.pack.kinds, layer);
                    (Some(owned_counts.as_slice()), Some(&owned_ke))
                } else {
                    (None, None)
                }
            }
        };
        Some(render::kind_list(&render::KindListInput {
            lay,
            category: cat,
            kinds: &self.pack.kinds,
            enabled,
            counts,
            events: ke_ref,
            left_x: list_left,
            anchor_y1,
            right_limit,
            bottom_limit,
        }))
    }

    fn draw_toolbar(&mut self, lay: &Layout, enabled: &[bool], recognition: Option<render::Recognition>) {
        let key = self.engine.key().unwrap_or_default().to_string();
        let (map, layer) = key_parts(&key).map(|(m, l)| (m.to_string(), l)).unwrap_or_default();
        let layer_name = self.layer_name_of(&map, layer);
        let (schedule, now_ms) = self.schedule_and_now();
        let (set, active_bits) = match self.data.lock() {
            Ok(d) => {
                let s = d.markers.get(&map).cloned();
                let bits: Vec<u8> = match self.seen_event.as_ref().filter(|s| s.map == map) {
                    Some(se) => se.bits.clone(),
                    None => schedule.as_ref().map(|sc| sc.active_bits(&map, now_ms)).unwrap_or_default(),
                };
                (s, bits)
            }
            Err(_) => (None, Vec::new()),
        };
        self.draw_chrome(lay, &map, layer, &layer_name, enabled, set.as_deref(), &active_bits, schedule.as_deref(), now_ms, recognition);
    }

    /// 投影点位并绘制场景（F9 只关点位层；主状态条只要地图开着就显示）。
    fn draw(&mut self, out: &Frame) {
        self.last_draw = Instant::now();
        self.last_panels = out.panels;
        let lay = self.ui_layout();
        // 更新每类点数缓存（子列表展开时使用）。
        let key = self.engine.key().unwrap_or_default().to_string();
        let (map, layer) = key_parts(&key).map(|(m, l)| (m.to_string(), l)).unwrap_or_default();
        let (set, schedule) = match self.data.lock() {
            Ok(d) => (d.markers.get(&map).cloned(), d.schedule.clone()),
            Err(_) => (None, None),
        };
        let now_ms = Self::current_schedule_now_ms(schedule.as_deref());
        let seen_cn: Option<String> = self.seen_event.as_ref().filter(|s| s.map == map).map(|s| s.cn_name.clone());
        let active_bits: Vec<u8> = match self.seen_event.as_ref().filter(|s| s.map == map) {
            Some(s) => s.bits.clone(),
            None => schedule.as_ref().map(|s| s.active_bits(&map, now_ms)).unwrap_or_default(),
        };
        let unknown: Vec<String> = schedule.as_ref().map(|s| s.unknown_names(&map, now_ms)).unwrap_or_default();
        if unknown != self.logged_unknown_names {
            if !unknown.is_empty() {
                info!("{map}：事件 {} 在离线点位数据里没有对应，只显示常驻点位", unknown.join("、"));
            }
            self.logged_unknown_names = unknown;
        }

        if set.is_some() && self.kind_list_category_cached_needs(map.as_str(), layer, &active_bits, set.as_deref()) {
            self.kind_counts = set.as_deref().map(|s| KindCounts {
                map: map.clone(),
                layer,
                bits: active_bits.clone(),
                counts: render::kind_row_counts(s, &self.pack.kinds, layer, &active_bits),
                events: arcradar_core::markers::kind_events(s, &self.pack.kinds, layer),
            });
        }

        self.own = SelfCapture::default();
        if self.show_overlay {
            if let (Some(transform), Some(geo), Some(panels)) = (self.engine.transform(), self.engine.geo(), out.panels) {
                let mouse = self.last_mouse.and_then(|(x, y)| {
                    let (mx, my) = (x - self.output.rect.left, y - self.output.rect.top);
                    (mx >= 0 && my >= 0 && mx < self.output.width() as i32 && my < self.output.height() as i32)
                        .then_some((mx as f32, my as f32))
                });
                let (enabled, explicit) = self.config.kinds_with(&self.pack.kinds, self.session_kinds.switches());
                // 把会话级 `manual_event_off` 里玩家显式关掉的专属种类也写进 `explicit`（只在本帧内存），确保不显示。
                let mut explicit_eff = explicit.clone();
                for &id in &self.manual_event_off {
                    if let Some(slot) = explicit_eff.get_mut(usize::from(id)) {
                        *slot = true;
                    }
                }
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
                    explicit: &explicit_eff,
                    active_bits: &active_bits,
                    config: &self.config,
                    show_markers: true,
                    mouse: if self.menu.category().is_some() { None } else { mouse },
                };
                let result = render::build_with_options(
                    &input,
                    self.current_kind_events().as_ref(),
                    schedule.as_deref(),
                    now_ms,
                    self.event_auto_master,
                    &self.manual_event_off,
                );
                if result.unknown_bits != self.logged_unknown {
                    if !result.unknown_bits.is_empty() {
                        info!("{map}：点位事件条件里有事件表不认识的位 {:?}，相关点位照常显示", result.unknown_bits);
                    }
                    self.logged_unknown = result.unknown_bits;
                }
                if result.dropped > 0 && result.dropped != self.logged_dropped {
                    info!("{map}：点位超过上限 {}，按优先级从低到高丢弃了 {} 格", self.config.max_markers, result.dropped);
                }
                self.logged_dropped = result.dropped;
                let map_zh = self.map_zh_owned(&map);
                self.last_mode = Some(render::mode_tag_named(&map_zh, &map, seen_cn.as_deref(), schedule.as_deref(), now_ms));
                if let Some(o) = self.overlay.as_mut() {
                    o.show();
                    if let Err(e) = o.render(&result.scene) {
                        warn!("叠加层绘制失败：{e}");
                    }
                    self.own = o.last_scene_rects();
                }
                let enabled_ui = self.ui_enabled();
                let layer_name = self.layer_name_of(&map, layer);
                self.draw_chrome(&lay, &map, layer, &layer_name, &enabled_ui, set.as_deref(), &active_bits, schedule.as_deref(), now_ms, None);
                return;
            }
        } else if let Some(o) = self.overlay.as_mut() {
            if !o.is_offscreen() || o.presents > 0 {
                let _ = o.render(&Scene::default());
            }
            o.hide();
        }
        // 尚未锁定变换（识别中）或跟踪丢失：画顶部窄工具条与识别状态，不画点位。
        let enabled = self.ui_enabled();
        self.draw_toolbar(&lay, &enabled, Some(render::recognition(self.search_since.map(|t| t.elapsed()).unwrap_or(Duration::ZERO), self.swept)));
    }

    fn kind_list_category_cached_needs(&self, map: &str, layer: u32, bits: &[u8], set: Option<&MarkerSet>) -> bool {
        if self.menu.category().is_none() {
            return false;
        }
        let _ = set;
        !self.kind_counts.as_ref().is_some_and(|c| c.map == map && c.layer == layer && c.bits == bits)
    }

    fn begin_search(&mut self) {
        self.search_since = Some(Instant::now());
        self.swept = false;
        self.recognition_failed = false;
    }

    fn end_search(&mut self) {
        self.search_since = None;
        self.swept = false;
        self.recognition_failed = false;
    }

    fn draw_recognition(&mut self) {
        let lay = self.ui_layout();
        let elapsed = self.search_since.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
        let state = render::recognition(elapsed, self.swept);
        if state == render::Recognition::Failed && !self.recognition_failed {
            self.recognition_failed = true;
            warn!("识别失败：已找 {elapsed:.1?} 仍无可用参考图");
        }
        if let Some(o) = self.overlay.as_mut() {
            let _ = o.render(&Scene::default());
            o.hide();
        }
        self.own.filled.clear();
        self.own.sprites.clear();
        let enabled = self.ui_enabled();
        let key = self.engine.key().unwrap_or_default().to_string();
        let (map, layer) = key_parts(&key).map(|(m, l)| (m.to_string(), l)).unwrap_or_default();
        let layer_name = self.layer_name_of(&map, layer);
        let (schedule, now_ms) = self.schedule_and_now();
        self.draw_chrome(&lay, &map, layer, &layer_name, &enabled, None, &[], schedule.as_deref(), now_ms, Some(state));
    }

    /// 地图关闭或退出时：隐藏所有卡片与点位叠加层、清空 `own` 自我遮挡掩膜并恢复鼠标穿透。
    fn hide_overlays(&mut self) {
        if let Some(o) = self.overlay.as_mut() {
            o.hide();
        }
        if let Some(t) = self.toolbar.as_mut() {
            t.set_click_through(true);
            t.hide();
        }
        if let Some(t) = self.kind_list.as_mut() {
            t.set_click_through(true);
            t.hide();
        }
        if let Some(t) = self.activity_win.as_mut() {
            t.set_click_through(true);
            t.hide();
        }
        self.own = SelfCapture::default();
        self.toolbar_layout = None;
        self.dropdown_layout = None;
        self.activity_layout = None;
        self.last_union_rect = None;
        self.menu = render::MenuState::default();
        self.show_toolbar = true;
        self.sync_hud_menu();
    }

    fn map_closed(&mut self) {
        info!("地图界面已关闭");
        self.map_closed_quietly();
    }

    fn map_closed_quietly(&mut self) {
        self.map_open = false;
        self.opened_at = None;
        self.locked_key = None;
        self.relocking = false;
        self.end_search();
        self.own = SelfCapture::default();
        self.last_out = None;
        self.last_panels = None;
        self.force_read = true;
        self.hide_overlays();
        self.logged_unknown.clear();
        self.logged_unknown_names.clear();
        self.logged_dropped = 0;
        self.last_mode = None;
        self.seen_event = None;
        self.manual_event_off.clear();
        self.auto_kinds_stamp = None;
        self.save_last_key();
    }

    /// 记住打开的是哪张参考图，这样下次运行时在后台加载它。
    fn save_last_key(&mut self) {
        self.state.last_key = self.engine.key().map(str::to_string);
        self.save_state();
    }

    fn save_state(&self) {
        save_state(&self.local_dir, &self.state);
    }

    fn capture_failed(&mut self, e: &str) {
        self.capture_failures += 1;
        if self.capture_failures == 1 || self.capture_failures % 50 == 0 {
            warn!("抓屏失败（连续 {} 次）：{e}", self.capture_failures);
        }
        if self.capture_failures < 3 || self.capture.dup.is_none() {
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
            self.capture.dup = None;
            self.capture_rebuilds = 0;
            self.gdi_until = Some(Instant::now() + Duration::from_secs(GDI_RETRY_S));
            return;
        }
        self.capture.recover();
    }

    /// 桌面复制因反复失败被停用：冷却时间过去后再试一次。由运行循环每秒调用一次。
    fn retry_capture(&mut self) {
        if self.force_gdi || self.capture.dup.is_some() {
            return;
        }
        let Some(until) = self.gdi_until else { return };
        if Instant::now() < until {
            return;
        }
        self.gdi_until = None;
        if self.capture.recover() {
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
        if old.kinds != self.config.kinds || old.presets != self.config.presets {
            changed.push("种类与预设");
            self.preset = self.config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
        }
        if old.session_kinds != self.config.session_kinds {
            self.session_kinds = SessionKinds::from_switches(self.config.session_kinds.clone());
            changed.push("手动种类开关");
        }
        if old.cell != self.config.cell || old.max_markers != self.config.max_markers {
            changed.push("抽稀与上限");
        }
        if old.icon_scale != self.config.icon_scale || old.badge_alpha != self.config.badge_alpha {
            changed.push("图标大小与不透明度");
        }
        if old.event_hud != self.config.event_hud {
            changed.push("关注提醒设置");
            self.sync_hud_menu();
        }
        if changed.is_empty() {
            self.sync_hud_menu();
            return;
        }
        info!("配置已重新读取：{}", changed.join("、"));
        self.dirty = true;
        self.check_output();
        self.update_status();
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
        self.reopen_capture();
    }

    /// 为当前输出重新打开截屏和两个叠加层窗口。
    fn reopen_capture(&mut self) {
        match open_capture(&self.output, self.force_gdi, &mut self.shell) {
            Ok((c, overlay, toolbar, problems)) => {
                self.overlay = overlay;
                self.toolbar = toolbar;
                self.toolbar_layout = None;
                self.kind_list = None;
                self.activity_win = None;
                self.activity_layout = None;
                self.dropdown_layout = None;
                self.capture = c;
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
        let mut text = if let Some(key) = self.engine.key() {
            let name = key_parts(key)
                .and_then(|(map, layer)| {
                    let def = self.pack.manifest.maps.get(map)?;
                    let layer = def.layers.iter().find(|l| l.index == layer)?;
                    Some(format!("{} · {}", def.zh, layer.name))
                })
                .unwrap_or_else(|| key.to_string());
            format!("ArcRadar · {name}")
        } else if self.map_open {
            // 与工具栏上的状态是同一个判定：识别失败之后托盘也如实说失败，而不是继续说「正在识别」。
            let elapsed = self.search_since.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
            format!("ArcRadar · {}", render::recognition(elapsed, self.swept).zh())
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
        let tint = if problems > 0 || schedule_state.is_some_and(|s| s == Source::Unavailable) {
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
            ShellEvent::Hotkey(HotkeyAction::ToggleEventHud) | ShellEvent::Command(Command::ToggleActivityCard) => {
                self.toggle_activity_card_window();
            }
            ShellEvent::Command(Command::ToggleFollowedEvent(idx)) => {
                if let Some((canon, _)) = FOLLOW_CATALOG.get(idx) {
                    self.toggle_event_follow(canon);
                }
            }
            ShellEvent::Hotkey(HotkeyAction::ToggleOverlay) | ShellEvent::Command(Command::ToggleOverlay) => {
                self.show_overlay = !self.show_overlay;
                info!("点位叠加层 {}", if self.show_overlay { "显示" } else { "隐藏" });
                self.dirty = true;
                self.redraw_open_overlays();
            }
            ShellEvent::Hotkey(HotkeyAction::TogglePanel) | ShellEvent::Command(Command::TogglePanel) => {
                let visible = self.menu.toggle_toolbar();
                self.show_toolbar = visible;
                info!("顶部工具栏：{}", if visible { "显示" } else { "隐藏（鼠标完全穿透）" });
                self.last_union_rect = None;
                self.dirty = true;
                self.redraw_open_overlays();
                self.sync_hud_menu();
            }
            ShellEvent::Hotkey(HotkeyAction::CyclePreset) => {
                self.event_auto_master = true;
                self.manual_event_off.clear();
                let name = self.config.cycle_preset();
                self.preset = self.config.current_preset().unwrap_or_else(|| render::PRESET_CUSTOM.to_string());
                self.session_kinds.clear();
                self.remember_kinds();
                info!("预设 {name}");
                self.shell.notify(&format!("预设：{name}"));
                self.dirty = true;
                self.redraw_open_overlays();
            }
            ShellEvent::Command(Command::ShowInfo) => {
                let text = self.info_text();
                self.shell.show_info("ArcRadar", &text);
            }
            ShellEvent::Command(Command::ShowGuidance) => {
                let facts = self.guidance_facts();
                let reasons = self.guidance.reasons(&facts);
                self.shell.show_note(guidance::TITLE, &guidance::text(&facts, &reasons));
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
            ShellEvent::Command(Command::Quit) => {
                self.quitting.store(true, Ordering::Relaxed);
                self.shell.quit();
            }
        }
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save(&self.config_path) {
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
            format!("{}（有手动改动）", self.preset)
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
            "\n点位叠加：{}    顶部工具栏：{}    右下角活动排期卡片：{}\n",
            if self.show_overlay { "开" } else { "关" },
            if self.menu.toolbar_visible { "显示" } else { "隐藏" },
            if self.menu.activity_card_visible { "显示" } else { "隐藏" }
        ));
        s.push_str(&format!(
            "图标大小：{}    徽标不透明度：{}\n",
            render::scale_text(self.config.icon_scale),
            render::percent(self.config.badge_alpha)
        ));
        s.push_str(&format!(
            "热键：点位 {}，工具栏 {}，活动排期卡片 {}，预设 {}\n",
            self.config.hotkeys.toggle_overlay,
            self.config.hotkeys.toggle_panel,
            self.config.hotkeys.toggle_event_hud,
            self.config.hotkeys.cycle_preset
        ));
        s.push_str(&format!(
            "活动提醒：提前 {} 分钟 · 关注 {} 项（右下角活动卡片点行关注）\n",
            self.config.event_hud.remind_minutes,
            self.config.event_hud.followed.len()
        ));
        s.push_str(&format!("配置：{}\n", self.config_path.display()));
        s.push_str(&format!("数据：{}\n", self.data_dir.display()));
        s.push_str(&format!("版本：{}\n", version_line(&self.pack.manifest)));
        s.push_str("游戏须以无边框或窗口化全屏运行。\n\n");
        s.push_str("点位数据：随数据包分发的离线点位。\n");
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
        let _ = self.capture.snapshot_bgr(&mut self.frame);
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
            "capture": self.capture.dup.as_ref().map_or("gdi", |d| d.path.label()),
            "hdr": crate::capture::output_hdr(self.output.rect).map(|h| serde_json::json!({
                "hdr": h.hdr, "color_space": h.color_space, "max_luminance_nits": h.max_luminance,
            })),
        });
        // 引导判定看到的东西：安静了多久、屏幕上有多久是「像图例却对不上」、凭什么给过引导。
        let facts = self.guidance_facts();
        let guidance = serde_json::json!({
            "shown": self.guidance.shown(),
            "map_seen": self.guidance.map_seen(),
            "quiet_s": self.guidance.quiet().as_secs_f64(),
            "legend_like_s": self.guidance.partial().as_secs_f64(),
            "elevated": facts.elevated,
            "ocr_unavailable": facts.ocr_unavailable,
            "reasons": self.guidance.reasons(&facts).iter().map(|r| r.zh()).collect::<Vec<_>>(),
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
            "version": version_json(&self.pack.manifest),
            "output": {
                "device": self.output.device_name,
                "rect": [self.output.rect.left, self.output.rect.top, self.output.rect.right, self.output.rect.bottom],
                "width": w, "height": h,
                "rotation": self.output.rotation,
                "monitor": self.monitor,
            },
            "capture": self.capture.label(),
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
            "guidance": guidance,
            "data": data,
            "paths": {
                "config": self.config_path,
                "data": self.data_dir,
                "local": self.local_dir,
            },
            "attribution": "离线点位",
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
        let delivered = match self.capture.dup_counters() {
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
            self.capture.label()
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
    let set = load_cn_markers(&pack, map)?;
    let config = Config::default();
    let enabled = config.enabled_kinds(&pack.kinds);
    let explicit = config.explicit_kinds(&pack.kinds);
    let mut unknown = Vec::new();
    let rows = arcradar_core::markers::select(&set, &pack.kinds, layer, &enabled, &explicit, &[], &mut unknown).rows;
    let mut screen = Vec::new();
    arcradar_core::markers::project(&set, &geo, &m.transform, &rows, &mut screen);
    let window = out.panels.map(|p| p.window).unwrap_or(lay_bounds(w, h));
    let inside = screen
        .iter()
        .filter(|(x, y)| window.contains_point(*x as f64, *y as f64))
        .count();
    println!(
        "  点位：离线 {} 条，选中 {}，落在地图可见范围内 {}",
        set.rows.len(),
        rows.len(),
        inside
    );
    if !unknown.is_empty() {
        println!("  事件表不认识的位：{unknown:?}");
    }
    if let Some(path) = dump {
        let mut canvas = frame.clone();
        let kinds: &KindTable = &pack.kinds;
        let in_legend_or_task = |x: f64, y: f64| -> bool {
            if let Some(p) = &out.panels {
                if let Some(l) = &p.legend {
                    if x >= l.left as f64 && x <= (l.left + 240) as f64 && y >= l.top as f64 && y <= l.bottom as f64 {
                        return true;
                    }
                }
                if let Some(t) = &p.task {
                    if x >= t.x0 as f64 && x <= t.x1 as f64 && y >= t.y0 as f64 && y <= t.y1 as f64 {
                        return true;
                    }
                }
            }
            false
        };
        let mut drawn = 0usize;
        for (i, (x, y)) in rows.iter().zip(&screen) {
            let (xf, yf) = (*x as f64, *y as f64);
            if !window.contains_point(xf, yf) || in_legend_or_task(xf, yf) {
                continue;
            }
            drawn += 1;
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
        println!("  dump 按有效窗口与掩码过滤后实际绘制点数：{drawn}");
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

    const MANIFEST: &str = r#"{
      "version": 1,
      "generated": "2026-12-11T08:00:00Z",
      "attribution": "地图几何取自公开瓦片；点位数据为离线点位",
      "maps": {},
      "files": [],
      "seams": {}
    }"#;

    #[test]
    fn the_version_line_names_the_app_the_core_and_the_pack() {
        let manifest: Manifest = serde_json::from_str(MANIFEST).expect("manifest");
        let line = version_line(&manifest);
        assert!(line.contains(env!("CARGO_PKG_VERSION")), "{line}");
        assert!(line.contains(arcradar_core::VERSION), "{line}");
        assert!(line.contains(&format!("数据包布局 {PACK_VERSION}")), "{line}");
        assert!(line.contains("清单 1"), "{line}");
        assert!(line.contains("2026-12-11T08:00:00Z"), "{line}");
        assert!(line.contains("与本程序配套"), "{line}");
        // 清单的布局版本与本构建不一致时，报告说不配套。
        let mut other = manifest.clone();
        other.version = PACK_VERSION + 1;
        let line = version_line(&other);
        assert!(line.contains("与本程序不配套"), "{line}");
        assert!(line.contains(&format!("清单 {}", PACK_VERSION + 1)), "{line}");
    }

    #[test]
    fn the_report_version_object_serialises_with_the_version_fields() {
        let manifest: Manifest = serde_json::from_str(MANIFEST).expect("manifest");
        let text = serde_json::to_string(&version_json(&manifest)).expect("json");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse");
        assert_eq!(value["app"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["core"], arcradar_core::VERSION);
        assert_eq!(value["pack"]["layout"], PACK_VERSION);
        assert_eq!(value["pack"]["manifest"], 1);
        assert_eq!(value["pack"]["generated"], "2026-12-11T08:00:00Z");
        assert_eq!(value["pack"]["matches"], true);
    }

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
    fn kind_actions_default_all_none_and_five_quick_kinds_persist_correctly() {
        let kinds = KindTable::builtin();
        let mut cfg = Config::default();
        let mut session = SessionKinds::default();
        let mut preset = "默认".to_string();
        let mut manual_off = HashSet::new();
        let ui0 = cfg.kinds_with(&kinds, session.switches()).0;
        assert_eq!(ui0.iter().filter(|v| **v).count(), 14);
        assert!(!ui0[usize::from(kinds.id_of("locations", "extraction").unwrap())]);
        assert!(!ui0[usize::from(kinds.id_of("locations", "hatch").unwrap())]);

        // 全选：所有范围内 kind 全为 true，并落盘到 config.session_kinds。
        assert!(apply_kind_action(ToolbarAction::SelectAll, &kinds, None, &ui0, &mut session, &mut cfg, &mut preset, &mut manual_off));
        let (all_on, _) = cfg.kinds_with(&kinds, session.switches());
        assert!(render::all_kinds_selected(&all_on, &kinds));
        assert!(!cfg.session_kinds.is_empty(), "全选结果持久化到 config.session_kinds");
        // 序列化 round-trip 验证落盘 JSON 恢复后仍全开。
        let back: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        let back_session = SessionKinds::from_switches(back.session_kinds.clone());
        assert_eq!(back.kinds_with(&kinds, back_session.switches()).0, all_on);

        // 全关：所有范围内 kind 全为 false。
        let (all_on_ui, _) = cfg.kinds_with(&kinds, session.switches());
        assert!(apply_kind_action(ToolbarAction::SelectNone, &kinds, None, &all_on_ui, &mut session, &mut cfg, &mut preset, &mut manual_off));
        let (all_off, _) = cfg.kinds_with(&kinds, session.switches());
        assert!(render::all_kinds_unselected(&all_off, &kinds));
        assert!(all_off.iter().all(|v| !*v));

        // 默认：恢复 default_on 的 14 个种类（含不包含 extraction/hatch），并清掉 session 覆盖。
        assert!(apply_kind_action(ToolbarAction::PresetDefault, &kinds, None, &all_off, &mut session, &mut cfg, &mut preset, &mut manual_off));
        let (def_after, _) = cfg.kinds_with(&kinds, session.switches());
        assert_eq!(def_after, kinds.defaults());
        assert_eq!(def_after.iter().filter(|v| **v).count(), 14);
        assert!(!def_after[usize::from(kinds.id_of("locations", "extraction").unwrap())]);
        assert!(!def_after[usize::from(kinds.id_of("locations", "hatch").unwrap())]);

        // 5 个快捷按钮各自只翻转对应的那一个 kind，其它所有 kind 保持不变。
        for (cat, sub, _) in render::QUICK_KINDS {
            let before = cfg.kinds_with(&kinds, session.switches()).0;
            let target = usize::from(kinds.id_of(cat, sub).unwrap());
            assert!(apply_kind_action(ToolbarAction::QuickKind(cat, sub), &kinds, None, &before, &mut session, &mut cfg, &mut preset, &mut manual_off));
            let after = cfg.kinds_with(&kinds, session.switches()).0;
            assert_eq!(after[target], !before[target], "快捷按钮 {sub} 翻转目标 kind");
            for i in 0..kinds.len() {
                if i != target {
                    assert_eq!(after[i], before[i], "快捷按钮 {sub} 不得连带修改其它种类 {i}");
                }
            }
            // 再点一次切回原状。
            apply_kind_action(ToolbarAction::QuickKind(cat, sub), &kinds, None, &after, &mut session, &mut cfg, &mut preset, &mut manual_off);
            assert_eq!(cfg.kinds_with(&kinds, session.switches()).0, before);
        }

        // 类型入口动作绝不改 kinds / session / config。
        let before_cfg = cfg.clone();
        assert!(!apply_kind_action(ToolbarAction::Category(render::Category::Containers), &kinds, None, &ui0, &mut session, &mut cfg, &mut preset, &mut manual_off));
        assert_eq!(cfg.kinds, before_cfg.kinds);
        assert_eq!(cfg.session_kinds, before_cfg.session_kinds);
    }

    #[test]
    fn bottom_right_card_with_self_capture_mask_keeps_gate_legend_and_lock_identical() {
        let Some(shots_dir) = std::env::var_os("ARCRADAR_SCREENSHOTS_DIR").filter(|s| !s.is_empty()) else {
            return; // 未提供截图目录的环境（CI 最小环境）不强求真实截图
        };
        let Some(data_dir) = std::env::var_os("ARCRADAR_DATA_DIR").filter(|s| !s.is_empty()) else {
            return;
        };
        let img_path = Path::new(&shots_dir).join("raid_blue-gate_L1_plain_01.png");
        if !img_path.is_file() {
            return;
        }
        let (pack, _) = arcradar_core::data::Pack::open(Path::new(&data_dir)).expect("Pack::open");
        let pack = std::sync::Arc::new(pack);
        let bytes = std::fs::read(&img_path).unwrap();
        let orig = opencv::imgcodecs::imdecode(&opencv::core::Vector::<u8>::from_slice(&bytes), opencv::imgcodecs::IMREAD_COLOR).unwrap();

        let mut eng_plain = Engine::new(pack.clone());
        let mut base_frame = orig.clone();
        let mut out_plain = arcradar_core::engine::Frame::default();
        let mut plain_capture = SelfCapture::default();
        for i in 0..30 {
            out_plain = eng_plain.step(&orig, i as f64 * 0.25, &SelfCapture::default()).unwrap();
            if eng_plain.is_locked() {
                if i == 0 {
                    base_frame = orig.clone();
                }
                plain_capture.filled = vec![render::toolbar_rect(&eng_plain.layout().unwrap())];
                break;
            }
        }
        assert!(eng_plain.is_locked(), "baseline engine must lock blue-gate");
        let lay = eng_plain.layout().unwrap();
        let panels = out_plain.panels.unwrap_or_else(|| arcradar_core::panels::Panels { legend: None, task: None, window: lay.map_view() });
        let win = panels.window;
        // 先用引擎原生门控与面板测量验证：把右下角卡片内容画进真实截图副本（模拟已画在屏幕上的卡片），
        // 门控 `gate::ui_present` 与图例行数 `icon_runs` 完全不受影响（卡片在它们下方且横向错开图标列）。
        assert!(arcradar_core::gate::ui_present(&orig, (0, 0), &lay).unwrap(), "gate open on clean frame");
        let runs_clean = arcradar_core::panels::icon_runs(&orig, (0, 0), &lay, orig.rows()).unwrap();

        // 构造卡片矩形（与 app 真实卡片几何相同）。
        let now_ms = 1_800_000_000_000i64;
        let data = crate::event_hud::activity_card_data(Some("blue-gate"), None, None, now_ms, &[]);
        let card_rect = render::activity_card_rect(&lay, panels.legend, win, (data.live.len().min(2), data.upcoming.len().min(2)), data.offline);
        assert!(card_rect.intersect(&lay.rect(arcradar_core::gate::TITLE_RECT)).is_empty(), "card must not touch gate title rect");
        for r in arcradar_core::panels::keepout(&lay) {
            assert!(card_rect.intersect(&r).is_empty(), "card {card_rect:?} must not intersect keepout {r:?}");
        }
        if let Some(leg) = panels.legend {
            let lm = leg.mask(&win, arcradar_core::layout::ref_px(arcradar_core::panels::LEGEND_PAD_Y, lay.scale));
            assert!(card_rect.intersect(&lm).is_empty(), "card {card_rect:?} must not intersect legend mask {lm:?}");
        }

        // 把卡片像素涂到 frame 上（模拟卡片显示在桌面截图里，包含亮文字与深底）。
        let mut painted = orig.clone();
        {
            let roi_rect = opencv::core::Rect::new(card_rect.x0, card_rect.y0, card_rect.width(), card_rect.height());
            let mut roi = opencv::core::Mat::roi_mut(&mut painted, roi_rect).unwrap();
            roi.set_to(&opencv::core::Scalar::new(30.0, 22.0, 16.0, 0.0), &opencv::core::no_array()).unwrap();
        }
        for y in (card_rect.y0 + 18..card_rect.y1 - 18).step_by(24) {
            for x in (card_rect.x0 + 20..card_rect.x1 - 90).step_by(4) {
                let mut p = opencv::core::Mat::roi_mut(&mut painted, opencv::core::Rect::new(x, y, 2, 8)).unwrap();
                let _ = p.set_to(&opencv::core::Scalar::new(235.0, 235.0, 235.0, 0.0), &opencv::core::no_array());
            }
        }
        let runs_painted = arcradar_core::panels::icon_runs(&painted, (0, 0), &lay, orig.rows()).unwrap();
        assert_eq!(arcradar_core::panels::regular_rows(&runs_clean, lay.scale), arcradar_core::panels::regular_rows(&runs_painted, lay.scale), "画卡片后门控图标行计数完全一致");
        assert!(arcradar_core::gate::ui_present(&painted, (0, 0), &lay).unwrap(), "画卡片后地图门控仍成立");

        // 两个独立引擎实例跑同一模拟屏幕：一个卡片未画，一个画卡片但把卡片矩形放进 `SelfCapture.filled`（与 app 每帧传入一致）。
        let mut e_a = Engine::new(pack.clone());
        let mut e_b = Engine::new(pack.clone());
        let mut cap_a = SelfCapture::default();
        let mut cap_b = SelfCapture { filled: vec![card_rect], sprites: Vec::new() };
        cap_a.filled.push(render::toolbar_rect(&lay));
        cap_b.filled.push(render::toolbar_rect(&lay));
        let mut last_a = arcradar_core::engine::Frame::default();
        let mut last_b = arcradar_core::engine::Frame::default();
        for i in 0..25 {
            last_a = e_a.step(&orig, 100.0 + i as f64 * 0.25, &cap_a).unwrap();
            last_b = e_b.step(&painted, 100.0 + i as f64 * 0.25, &cap_b).unwrap();
        }
        assert_eq!(e_a.key(), e_b.key(), "画卡片并加入 self.filled 后引擎锁定参考图 key 完全一致");
        assert_eq!(e_a.is_locked(), e_b.is_locked());
        assert_eq!(last_a.open, last_b.open);
        let la = e_a.transform().unwrap();
        let lb = e_b.transform().unwrap();
        assert!((la.scale - lb.scale).abs() < 1e-6 && (la.tx - lb.tx).abs() < 1e-4 && (la.ty - lb.ty).abs() < 1e-4, "自掩膜后变换完全一致: {la:?} vs {lb:?}");
        let pa = last_a.panels.unwrap();
        let pb = last_b.panels.unwrap();
        assert_eq!(pa.legend.map(|l| (l.top, l.bottom, l.left, l.rows)), pb.legend.map(|l| (l.top, l.bottom, l.left, l.rows)), "图例测量结果完全一致（活动行/active_bits 来源不受影响）");
        let _ = (plain_capture, &mut base_frame);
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
