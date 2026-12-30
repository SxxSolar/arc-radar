//! 常驻「本局事件与排期」悬浮窗：布局、文案、提醒判定与显隐/锁定状态机。
//!
//! 本模块不创建窗口、不碰 Win32 消息循环，全部输入由调用方（`app`）以参数给出，
//! 方便在无显示器的测试里直接断言。真实窗口由 `Overlay`（`Layer::EventHud`）绘制本模块算出的
//! [`Scene`]，不透明度经 `SetLayeredWindowAttributes(LWA_ALPHA)` 作用于整窗。

use std::collections::{HashSet, VecDeque};

use arcradar_core::data::MAPS;
use arcradar_core::events::{self, Event, Schedule, Source};

use crate::overlay::{Panel, Scene, Stroke, Text};

/// 悬浮窗外框宽度（像素）：足以完整放下「★ 绝境女王」与右侧 `0:48:33` 倒计时而不截断。
pub const HUD_WIDTH: i32 = 392;
/// 紧凑布局上限：进行中最多 5 条、当前地图即将开始最多 2 条、全图下一场最多 2 条。
pub const MAX_ACTIVE: usize = 5;
pub const MAX_UPCOMING: usize = 2;
pub const MAX_ROTATION: usize = 2;
/// 未进图时「按排期」轮换最多显示的即将开始条数。
pub const MAX_IDLE_UPCOMING: usize = 5;

/// 提醒去重集合的容量上限（进程内 FIFO 淘汰）。
const REMINDER_MEMORY: usize = 256;

/// 托盘「关注事件」子菜单列出的可开关事件：`(规范名 Event.name, 事件显示名)`。
///
/// 与 `events` 模块里的离线名表一一对应（24 个事件），存在配置里的键永远是规范名。
/// 「绝境女王」与「收割者」在 `cn_event` 后共享规范名 `"Harvester"`（共用位 2），
/// 所以关注目录里「绝境女王」使用独立存储 key `"Harvester@绝境女王"` 与普通收割者区分，
/// 杜绝菜单勾一个却同时勾上另一个、或互相误触发提醒。
pub const HARVESTER_HELL_KEY: &str = "Harvester@绝境女王";

pub const FOLLOW_CATALOG: [(&str, &str); 24] = [
    ("Lush Blooms", "收获季节"),
    ("Secured Grounds", "安保协议"),
    ("Electromagnetic Storm", "电磁风暴"),
    ("Data Retrieval", "数据猎取"),
    ("MetalDetector", "信号追踪"),
    ("ARCPatrol", "全域戒备"),
    ("Harvester", "收割者"),
    ("Matriarch", "“族母”"),
    ("SpearmintHell", "绝境族母"),
    ("Close Scrutiny", "严密排查"),
    ("Husk Graveyard", "机械坟场"),
    ("Night Raid", "夜间奇袭"),
    ("Beachcombing", "海滩拾荒点"),
    ("Bird City", "鸟城"),
    ("Cold Snap", "寒潮"),
    ("Landing ProbesFinalFight", "深度探测"),
    ("FightDoubleQueen", "绝境双王"),
    ("Prospecting Probes", "四处窥探的探测器"),
    ("Uncovered Caches", "暴露的奇袭者箱"),
    ("ARCLure", "诱导行动"),
    (HARVESTER_HELL_KEY, "绝境女王"),
    ("Locked Gate", "上锁的大门"),
    ("Launch Tower Loot", "发射塔上的战利品"),
    ("ConfusionTest", "干扰试验"),
];

/// 关注目录 key 或规范名 → 菜单/星标标签；查不到官方译名时退回目录标签或原名。
pub fn event_label(key_or_name: &str, fallback_cn: &str) -> String {
    if let Some((_, cn)) = FOLLOW_CATALOG.iter().find(|(key, _)| *key == key_or_name) {
        return (*cn).to_string();
    }
    if let Some(cn) = events::cn_display_name(key_or_name) {
        return cn.to_string();
    }
    let trimmed = fallback_cn.trim();
    if trimmed.is_empty() { key_or_name.to_string() } else { trimmed.to_string() }
}

/// 一个排期 `Event` 唯一对应的关注 key（与菜单勾选、`HudRow` 点击切换、提醒匹配共用同一口径）：
/// 普通事件用规范名 `e.name`；共享 `"Harvester"` 位表的「绝境女王」用 `HARVESTER_HELL_KEY`。
pub fn event_follow_key(e: &Event) -> &str {
    if !e.manual && e.name == "Harvester" && e.cn_name.trim() == "绝境女王" {
        HARVESTER_HELL_KEY
    } else {
        e.name.as_str()
    }
}

/// `followed` 列表是否关注了该场次事件。
pub fn is_event_followed(followed: &[String], e: &Event) -> bool {
    let k = event_follow_key(e);
    followed.iter().any(|f| f == k)
}

/// 悬浮窗显隐与锁定状态机（纯逻辑）。
/// 默认显示、默认锁定（锁定 = 点击穿透，即使窗口显示也不接收鼠标）。
/// 显隐只保存在内存中（不写入 `config.json`），因此升级后每次启动都默认开启，按 F8 或托盘菜单可关闭。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HudState {
    pub visible: bool,
    pub unlocked: bool,
}

impl Default for HudState {
    fn default() -> Self {
        Self { visible: true, unlocked: false }
    }
}

impl HudState {
    pub fn toggle_visible(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    pub fn toggle_unlock(&mut self) -> bool {
        self.unlocked = !self.unlocked;
        self.unlocked
    }

    /// 是否对鼠标点击穿透：只有解锁态才不穿透。
    pub fn click_through(&self) -> bool {
        !self.unlocked
    }

    /// 当前是否应该接收悬浮窗鼠标输入（显示且解锁）。
    pub fn accepts_input(&self) -> bool {
        self.visible && self.unlocked
    }
}

/// 一行事件在悬浮窗里的展示与点击信息。
#[derive(Clone, Debug, PartialEq)]
pub struct HudRow {
    /// 事件规范名（用于切换关注与查 `followed`）；空串表示该行不可点选关注。
    pub canonical: String,
    /// 左侧显示文案（事件显示名，轮换行带地图前缀）。
    pub label: String,
    /// 右侧文案（倒计时或「本局」「手工指定」）。
    pub right: String,
    /// 是否已关注（显示 `★` 前缀）。
    pub followed: bool,
    /// 行背景矩形（窗口相对坐标），用于点击命中。
    pub rect: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct HudLayout {
    pub width: i32,
    pub height: i32,
    pub rows: Vec<HudRow>,
    pub scene: Scene,
}

impl HudLayout {
    /// 窗口坐标 `(x, y)` 命中的事件规范名；点在背景或非事件区域返回 `None`。
    pub fn hit_row(&self, x: i32, y: i32) -> Option<&str> {
        let (fx, fy) = (x as f32, y as f32);
        self.rows
            .iter()
            .filter(|r| !r.canonical.is_empty())
            .find(|r| {
                fx >= r.rect[0] && fx < r.rect[2] && fy >= r.rect[1] && fy < r.rect[3]
            })
            .map(|r| r.canonical.as_str())
    }
}

/// 剩余毫秒 → 倒计时字符串：不足一小时为 `mm:ss`，跨小时为 `hh:mm:ss`，向上取整。
/// 任何非正毫秒（含 `i64::MIN` 边界）都安全返回 `"00:00"`，不会溢出。
pub fn format_countdown(ms: i64) -> String {
    let s = if ms <= 0 {
        0
    } else {
        ms.saturating_add(999) / 1000
    };
    if s >= 3600 {
        format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// `HH:MM`（本地时区，仅在展示开始时刻使用，不用于倒计时差值）。
/// 纯日历换算保证可单测；`tz_offset_minutes` 为本地相对 UTC 的分钟偏移。
pub fn format_hhmm_at(ms: i64, tz_offset_minutes: i64) -> String {
    let clamped = ms.clamp(0, 253_402_300_799_999);
    let local_secs = (clamped / 1000).saturating_add(tz_offset_minutes.saturating_mul(60));
    let day_secs = local_secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day_secs / 3600, (day_secs % 3600) / 60)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinSystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(lpSystemTime: *mut WinSystemTime);
    fn GetSystemTime(lpSystemTime: *mut WinSystemTime);
}

/// Howard Hinnant 的 civil-from-days 逆变换：`(y, m, d)` → 自 1970-01-01 的天数。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_ms(st: WinSystemTime) -> i64 {
    (days_from_civil(st.year as i64, st.month as i64, st.day as i64) * 86_400
        + st.hour as i64 * 3600
        + st.minute as i64 * 60
        + st.second as i64)
        * 1000
        + st.milliseconds as i64
}

/// 当前系统本地时区相对 UTC 的分钟偏移（只读系统时区，不访问任何外部进程）。
pub fn local_tz_offset_minutes() -> i64 {
    unsafe {
        let mut local = WinSystemTime::default();
        let mut utc = WinSystemTime::default();
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
        (civil_ms(local) - civil_ms(utc)) / 60_000
    }
}

/// 决定悬浮窗桌面坐标 `(x, y)`。
///
/// `pos` 持久化了坐标时，必须至少有一块显示器工作区能看到窗口标题条附近的一片区域，
/// 否则（例如拔掉了副屏）退回 `default_pos`。返回坐标保证落在某块工作区内可拖动。
pub fn resolve_position(
    pos: Option<[i32; 2]>,
    width: i32,
    height: i32,
    work_areas: &[(i32, i32, i32, i32)],
    default_pos: (i32, i32),
) -> (i32, i32) {
    let Some([x, y]) = pos else {
        return default_pos;
    };
    if work_areas.iter().any(|wa| {
        // 至少露出 80x28 的标题/拖动区域，确保用户解锁后一定能抓到它。
        let gx0 = x.max(wa.0);
        let gy0 = y.max(wa.1);
        let gx1 = (x + width).min(wa.2);
        let gy1 = (y + height).min(wa.3);
        gx1 - gx0 >= 80.min(width) && gy1 - gy0 >= 28.min(height)
    }) {
        return (x, y);
    }
    // 不在任何显示器内时退回默认位置；默认位置也做个兜底夹紧。
    let fallback = work_areas.first().copied();
    match fallback {
        Some((l, t, r, b)) => (
            default_pos.0.clamp(l, (r - width).max(l)),
            default_pos.1.clamp(t, (b - height).max(t)),
        ),
        None => (x, y),
    }
}

/// 估算文字像素宽度：CJK 等宽全角字约 `size` 像素，ASCII 半角字约 `0.58 * size` 像素。
fn est_width(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|c| if c.is_ascii() { size * 0.58 } else { size })
        .sum()
}

/// 按像素预算截断标签文字（仅左侧标签使用，右侧倒计时绝不截断）。
fn fit_px(text: &str, size: f32, max_px: f32) -> String {
    if est_width(text, size) <= max_px {
        return text.to_string();
    }
    let budget = (max_px - size).max(0.0);
    let mut out = String::new();
    let mut used = 0.0;
    for c in text.chars() {
        let w = if c.is_ascii() { size * 0.58 } else { size };
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// 默认悬浮窗桌面左上角坐标 `(x, y)`（纯函数，单位均为桌面像素）。
///
/// - 有原生图例位置时：放在原生图例左侧 16px（`x = legend.left - hud_w - 16`），顶部与图例对齐；
///   宽度 392 时既不遮挡原生图例文字，也不超出屏幕右边缘。
/// - 没有原生图例（未进图/未识别）时：放在地图窗口右侧图例预留带（340px）左侧，顶部略靠下。
/// - 纵向夹在屏幕顶部 `+8` 与底部安全线（`screen.bottom - 100` 或地图底边，取较小者）之内。
pub fn default_hud_pos(
    screen: (i32, i32, i32, i32),
    map_window: Option<(i32, i32, i32, i32)>,
    legend: Option<(i32, i32, i32, i32)>,
    hud_w: i32,
    hud_h: i32,
) -> (i32, i32) {
    let min_x = screen.0 + 8;
    let max_x = (screen.2 - hud_w - 8).max(min_x);
    let (raw_x, raw_y) = match legend {
        Some((l_left, l_top, _, _)) => (l_left - hud_w - 16, l_top),
        None => {
            let anchor_right = map_window.map(|w| w.2 - 340).unwrap_or(screen.2 - 24);
            let y0 = map_window.map(|w| w.1 + 80).unwrap_or(screen.1 + 96);
            (anchor_right - hud_w, y0)
        }
    };
    let map_bottom_safe = map_window.map(|w| w.3 - 8).unwrap_or(i32::MAX);
    let safe_bottom = (screen.3 - 100).min(map_bottom_safe).max(screen.1 + 8 + hud_h);
    let max_y = (safe_bottom - hud_h).max(screen.1 + 8);
    (raw_x.clamp(min_x, max_x), raw_y.clamp(screen.1 + 8, max_y))
}

/// 根据当前已识别地图选择主标题：未进图或未识别（`None` 或空串）时固定为「事件排期」，
/// 不依赖本局 OCR 图例或上一张地图的残留名称。
pub fn title_for_map(map: Option<&str>, map_zh: &dyn Fn(&str) -> String) -> String {
    match map.filter(|m| !m.is_empty()) {
        Some(m) => map_zh(m),
        None => "事件排期".to_string(),
    }
}

/// 计算悬浮窗目标桌面坐标：已保存的用户拖动位置在任意地图开关状态下优先（只要仍落在某块
/// 工作区可见范围内），未拖动时按地图内/桌面默认位置一次算好并夹紧到工作区内。
pub fn hud_position(
    saved: Option<[i32; 2]>,
    map_window_open: bool,
    screen: (i32, i32, i32, i32),
    map_window: Option<(i32, i32, i32, i32)>,
    legend: Option<(i32, i32, i32, i32)>,
    work_areas: &[(i32, i32, i32, i32)],
    hud_w: i32,
    hud_h: i32,
) -> (i32, i32) {
    let (mw, lg) = if map_window_open { (map_window, legend) } else { (None, None) };
    let default = default_hud_pos(screen, mw, lg, hud_w, hud_h);
    resolve_position(saved, hud_w, hud_h, work_areas, default)
}

/// 构建悬浮窗场景的输入。所有数据都是借用，纯函数输出 [`HudLayout`]。
pub struct HudInput<'a> {
    /// 已识别的当前地图 id（`None` 表示未进图或未识别地图）。
    pub map: Option<&'a str>,
    /// 本局 OCR 图例识别结果 `(map, cn_name, bits)`；只有地图匹配（或未进图）时优先显示。
    pub seen_event: Option<(&'a str, &'a str, &'a [u8])>,
    pub schedule: Option<&'a Schedule>,
    pub now_ms: i64,
    pub followed: &'a [String],
    pub unlocked: bool,
    /// 悬浮窗自己所在位置（窗口左上角场景坐标 = `(0, 0)`，因此 `scene` 内坐标从 0 起）。
    pub map_zh: &'a dyn Fn(&str) -> String,
}

const COLOR_BG: [u8; 3] = [22, 26, 34];
const COLOR_CARD: [u8; 3] = [34, 40, 52];
const COLOR_BORDER: [u8; 3] = [88, 102, 128];
const COLOR_TEXT: [u8; 3] = [240, 244, 250];
const COLOR_DIM: [u8; 3] = [158, 170, 190];
const COLOR_ACCENT: [u8; 3] = [246, 198, 92];
const COLOR_GREEN: [u8; 3] = [116, 222, 158];
const COLOR_WARN: [u8; 3] = [245, 140, 96];

/// 非手工事件行右侧倒计时或状态文案。
fn right_text(e: &Event, now_ms: i64, live: bool) -> String {
    if e.manual {
        "手工指定".to_string()
    } else if live {
        format_countdown(e.end_ms.saturating_sub(now_ms))
    } else {
        format_countdown(e.start_ms.saturating_sub(now_ms))
    }
}

fn event_display_name(e: &Event) -> String {
    if e.manual {
        // 手工事件没有排期接口 cn_name（可能是英文名），优先查官方中文译名。
        let label = event_label(&e.name, "");
        if label == e.name && !e.cn_name.is_empty() { e.cn_name.clone() } else { label }
    } else {
        // 非手工排期事件优先用回包自带的中文显示名：绝境女王与收割者共用 `name="Harvester"`，
        // 若查 cn_display_name 会把绝境女王误显示成收割者。
        let cn = e.cn_name.trim();
        if !cn.is_empty() && cn != e.name && cn.chars().any(|c| !c.is_ascii()) {
            cn.to_string()
        } else if let Some(official) = events::cn_display_name(&e.name) {
            official.to_string()
        } else if !cn.is_empty() {
            cn.to_string()
        } else {
            e.name.clone()
        }
    }
}

/// 计算悬浮窗布局与 Direct2D 场景（局部坐标，原点即窗口左上角）。
pub fn build_layout(input: &HudInput<'_>) -> HudLayout {
    let mut texts: Vec<Text> = Vec::new();
    let mut panels: Vec<Panel> = Vec::new();
    let mut strokes: Vec<Stroke> = Vec::new();
    let mut rows: Vec<HudRow> = Vec::new();

    let mut y = 12.0f32;
    // 标题行：当前地图中文名，未进图显示「事件排期」。
    let title = title_for_map(input.map, input.map_zh);
    let sched_state = input.schedule.map(|s| s.state());
    let status = match (&input.schedule, sched_state) {
        (None, _) | (_, Some(Source::Unavailable)) => "排期不可用",
        (_, Some(Source::Voting)) => "排期投票中",
        _ => "按排期",
    };
    let seen_for_map: Option<(&str, &[u8])> = match (input.seen_event, input.map) {
        (Some((smap, cn, bits)), Some(m)) if smap == m => Some((cn, bits)),
        _ => None,
    };
    let status_label = if matches!(sched_state, Some(Source::Schedule)) && seen_for_map.is_some() {
        "本局图例"
    } else {
        status
    };

    texts.push(Text {
        x: 14.0,
        y,
        size: 17.0,
        color: COLOR_TEXT,
        bold: true,
        text: fit_px(&title, 17.0, 230.0),
    });
    let status_color = if status == "排期不可用" {
        COLOR_WARN
    } else if status_label == "本局图例" {
        COLOR_GREEN
    } else {
        COLOR_ACCENT
    };
    let status_w = est_width(status_label, 12.5);
    texts.push(Text {
        x: HUD_WIDTH as f32 - 16.0 - status_w,
        y: y + 3.0,
        size: 12.5,
        color: status_color,
        bold: true,
        text: status_label.to_string(),
    });
    y += 31.0;

    panels.push(Panel {
        x0: 14.0,
        y0: y,
        x1: (HUD_WIDTH - 14) as f32,
        y1: y + 1.0,
        radius: 0.5,
        color: COLOR_BORDER,
        alpha: 0.7,
    });
    y += 8.0;

    let unavailable = matches!((&input.schedule, sched_state), (None, _) | (_, Some(Source::Unavailable)));
    if unavailable {
        panels.push(Panel {
            x0: 12.0,
            y0: y,
            x1: (HUD_WIDTH - 12) as f32,
            y1: y + 38.0,
            radius: 6.0,
            color: COLOR_CARD,
            alpha: 0.95,
        });
        texts.push(Text {
            x: 22.0,
            y: y + 10.0,
            size: 14.0,
            color: COLOR_WARN,
            bold: false,
            text: "排期不可用，稍后自动重试".to_string(),
        });
        y += 48.0;
    } else if let Some(s) = input.schedule {
        let followed = |canon: &str| input.followed.iter().any(|f| f == canon);
        enum Item {
            Section(&'static str, [u8; 3]),
            Note(String, [u8; 3]),
            Row { canon: String, label: String, right: String, star: bool, highlight: bool },
        }
        let mut items: Vec<Item> = Vec::new();

        if let Some((cn, bits)) = seen_for_map {
            items.push(Item::Section("进行中 · 本局图例", COLOR_GREEN));
            let active = s.active(input.map.unwrap_or(""), input.now_ms);
            let table = input.map.map(events::event_bits).unwrap_or(&[]);
            let mut added = 0usize;
            for &bit in bits {
                if added >= MAX_ACTIVE {
                    break;
                }
                let Some((canon, _)) = table.iter().find(|(_, b)| *b == bit) else { continue };
                // 只展示有官方中文译名的事件（其余位不猜译名）。
                let label = event_label(canon, "");
                if label == *canon {
                    continue;
                }
                let right = active
                    .iter()
                    .find(|e| &e.name == canon)
                    .map(|e| right_text(e, input.now_ms, true))
                    .unwrap_or_else(|| "本局进行中".to_string());
                let star = followed(canon);
                items.push(Item::Row { canon: (*canon).to_string(), label, right, star, highlight: true });
                added += 1;
            }
            if added == 0 && !cn.is_empty() {
                items.push(Item::Note(format!("本局：{cn}"), COLOR_GREEN));
            }
        } else if let Some(map) = input.map {
            let active = s.active(map, input.now_ms);
            items.push(Item::Section("进行中", COLOR_ACCENT));
            if active.is_empty() {
                items.push(Item::Note("当前地图暂无进行中事件".to_string(), COLOR_DIM));
            } else {
                for e in active.iter().take(MAX_ACTIVE) {
                    items.push(Item::Row {
                        canon: event_follow_key(e).to_string(),
                        label: event_display_name(e),
                        right: right_text(e, input.now_ms, true),
                        star: is_event_followed(input.followed, e),
                        highlight: false,
                    });
                }
            }
        }

        if let Some(map) = input.map {
            let upcoming = s.upcoming(map, input.now_ms);
            items.push(Item::Section("即将开始", COLOR_ACCENT));
            if upcoming.is_empty() {
                items.push(Item::Note("暂无即将开始事件".to_string(), COLOR_DIM));
            } else {
                for e in upcoming.iter().take(MAX_UPCOMING) {
                    items.push(Item::Row {
                        canon: event_follow_key(e).to_string(),
                        label: event_display_name(e),
                        right: right_text(e, input.now_ms, false),
                        star: is_event_followed(input.followed, e),
                        highlight: false,
                    });
                }
            }

            // 全图轮换中尚未列过的下一场（不同地图同名同刻合并，过滤已列出的场次）。
            let mut all_up: Vec<Event> = Vec::new();
            for m in MAPS {
                for e in s.upcoming(m, input.now_ms) {
                    if e.manual || e.start_ms < 0 {
                        continue;
                    }
                    if !all_up.iter().any(|x| x.map == e.map && x.start_ms == e.start_ms) {
                        all_up.push(e.clone());
                    }
                }
            }
            all_up.sort_by_key(|e| e.start_ms);
            items.push(Item::Section("下一场轮换", COLOR_DIM));
            let mut shown = 0usize;
            let listed: Vec<(String, i64)> = s
                .active(map, input.now_ms)
                .iter()
                .take(MAX_ACTIVE)
                .map(|e| (e.map.clone(), e.start_ms))
                .chain(s.upcoming(map, input.now_ms).iter().take(MAX_UPCOMING).map(|e| (e.map.clone(), e.start_ms)))
                .collect();
            for e in all_up {
                if shown >= MAX_ROTATION {
                    break;
                }
                if listed.iter().any(|(m, st)| *m == e.map && *st == e.start_ms) {
                    continue;
                }
                items.push(Item::Row {
                    canon: e.name.clone(),
                    label: format!("{} · {}", (input.map_zh)(&e.map), event_display_name(&e)),
                    right: format_countdown(e.start_ms.saturating_sub(input.now_ms)),
                    star: followed(&e.name),
                    highlight: false,
                });
                shown += 1;
            }
            if shown == 0 {
                items.push(Item::Note("暂无其它排期场次".to_string(), COLOR_DIM));
            }
        } else {
            // 未进图 / 未识别地图：退回排期轮换（标明「按排期」），列全图即将开始的场次。
            items.push(Item::Section("即将开始（按排期）", COLOR_ACCENT));
            let mut all_up: Vec<Event> = Vec::new();
            for m in MAPS {
                for e in s.upcoming(m, input.now_ms) {
                    if e.manual || e.start_ms < 0 {
                        continue;
                    }
                    if !all_up.iter().any(|x: &Event| x.map == e.map && x.start_ms == e.start_ms) {
                        all_up.push(e.clone());
                    }
                }
            }
            all_up.sort_by_key(|e| e.start_ms);
            if all_up.is_empty() {
                let note = if sched_state == Some(Source::Voting) { "事件投票中，稍后轮换" } else { "暂无即将开始的场次" };
                items.push(Item::Note(note.to_string(), COLOR_DIM));
            } else {
                for e in all_up.iter().take(MAX_IDLE_UPCOMING) {
                    items.push(Item::Row {
                        canon: event_follow_key(e).to_string(),
                        label: format!("{} · {}", (input.map_zh)(&e.map), event_display_name(e)),
                        right: format_countdown(e.start_ms.saturating_sub(input.now_ms)),
                        star: is_event_followed(input.followed, e),
                        highlight: false,
                    });
                }
            }
        }

        for item in items {
            match item {
                Item::Section(title, color) => {
                    texts.push(Text {
                        x: 14.0,
                        y,
                        size: 12.5,
                        color,
                        bold: true,
                        text: title.to_string(),
                    });
                    y += 23.0;
                }
                Item::Note(text, color) => {
                    texts.push(Text {
                        x: 18.0,
                        y: y + 2.0,
                        size: 12.5,
                        color,
                        bold: false,
                        text: fit_px(&text, 12.5, HUD_WIDTH as f32 - 40.0),
                    });
                    y += 28.0;
                }
                Item::Row { canon, label, right, star, highlight } => {
                    let row_top = y;
                    panels.push(Panel {
                        x0: 10.0,
                        y0: row_top,
                        x1: (HUD_WIDTH - 10) as f32,
                        y1: row_top + 26.0,
                        radius: 5.0,
                        color: if star || highlight { COLOR_CARD } else { COLOR_BG },
                        alpha: if star || highlight { 0.95 } else { 0.55 },
                    });
                    if star {
                        strokes.push(Stroke {
                            x0: 10.5,
                            y0: row_top + 0.5,
                            x1: (HUD_WIDTH - 10) as f32 - 0.5,
                            y1: row_top + 25.5,
                            radius: 5.0,
                            color: COLOR_ACCENT,
                            alpha: 0.45,
                            width: 1.0,
                        });
                    }
                    let manual_row = right == "手工指定";
                    let (lc, rc) = if manual_row {
                        (COLOR_DIM, COLOR_DIM)
                    } else if highlight {
                        (COLOR_GREEN, COLOR_GREEN)
                    } else {
                        (COLOR_TEXT, COLOR_TEXT)
                    };
                    // 右侧倒计时/状态文案始终完整右对齐绘制，绝不截断；左侧标签只在快碰到
                    // 右列时按剩余像素截断。
                    let right_px = est_width(&right, 12.5).max(40.0);
                    let right_x = HUD_WIDTH as f32 - 18.0 - right_px;
                    let full_label = format!("{}{}", if star { "★ " } else { "" }, label);
                    let label_budget = (right_x - 16.0 - 12.0).max(40.0);
                    let display_label = fit_px(&full_label, 13.0, label_budget);
                    texts.push(Text {
                        x: 16.0,
                        y: row_top + 4.0,
                        size: 13.0,
                        color: lc,
                        bold: star || highlight,
                        text: display_label,
                    });
                    texts.push(Text {
                        x: right_x,
                        y: row_top + 4.5,
                        size: 12.5,
                        color: rc,
                        bold: false,
                        text: right.clone(),
                    });
                    rows.push(HudRow {
                        canonical: canon,
                        label,
                        right,
                        followed: star,
                        rect: [10.0, row_top, (HUD_WIDTH - 10) as f32, row_top + 26.0],
                    });
                    y += 28.0;
                }
            }
        }
    }

    let footer_y = y + 4.0;
    let (footer_main, footer_sub) = if input.unlocked {
        ("拖动移动位置 · 点击事件行关注", "F7 恢复锁定")
    } else {
        ("F7 解锁拖动 · F8 隐藏", "托盘「关注事件」可开启提前提醒")
    };
    texts.push(Text {
        x: 14.0,
        y: footer_y,
        size: 12.0,
        color: if input.unlocked { COLOR_ACCENT } else { COLOR_TEXT },
        bold: false,
        text: footer_main.to_string(),
    });
    texts.push(Text {
        x: 14.0,
        y: footer_y + 16.0,
        size: 11.0,
        color: COLOR_DIM,
        bold: false,
        text: footer_sub.to_string(),
    });
    let height = (footer_y + 36.0).ceil() as i32;

    // 背景外框最后插入到 panels 首位（先画底、再画卡片）。
    panels.insert(
        0,
        Panel {
            x0: 0.0,
            y0: 0.0,
            x1: HUD_WIDTH as f32,
            y1: height as f32,
            radius: 10.0,
            color: COLOR_BG,
            alpha: 0.94,
        },
    );
    strokes.insert(
        0,
        Stroke {
            x0: 0.5,
            y0: 0.5,
            x1: HUD_WIDTH as f32 - 0.5,
            y1: height as f32 - 0.5,
            radius: 10.0,
            color: if input.unlocked { COLOR_ACCENT } else { COLOR_BORDER },
            alpha: 0.85,
            width: 1.0,
        },
    );

    HudLayout {
        width: HUD_WIDTH,
        height,
        rows,
        scene: Scene {
            panels,
            strokes,
            sprites: Vec::new(),
            texts,
            over_panels: Vec::new(),
            over_texts: Vec::new(),
        },
    }
}


/// 切换 `followed` 中某个规范名的关注状态，返回切换后是否关注。
pub fn toggle_followed(followed: &mut Vec<String>, canonical: &str) -> bool {
    if let Some(idx) = followed.iter().position(|n| n == canonical) {
        followed.remove(idx);
        false
    } else {
        followed.push(canonical.to_string());
        true
    }
}

/// 已提醒场次去重器：进程内按 `(map, name, start_ms)` 记录，FIFO 保留最近 256 个场次。
#[derive(Default, Debug)]
pub struct ReminderTracker {
    seen: HashSet<(String, String, i64)>,
    order: VecDeque<(String, String, i64)>,
}

impl ReminderTracker {
    /// 恢复历史已提醒场次键（来自 `state.json`），避免程序重启后对同一未开场场次重复提醒。
    pub fn restore(&mut self, keys: &[(String, String, i64)]) {
        for key in keys.iter().rev().take(REMINDER_MEMORY).rev() {
            if self.seen.insert(key.clone()) {
                self.order.push_back(key.clone());
            }
        }
    }

    /// 当前已记录的所有场次键（按最近插入顺序），供 `State` 持久化。
    pub fn remembered_keys(&self) -> Vec<(String, String, i64)> {
        self.order.iter().cloned().collect()
    }

    /// 检查即将开始的排期里是否有已关注事件进入提醒窗口 `(0, remind_ms]`。
    /// 返回需要弹出的通知正文列表（每条只产生一次）。断网/不可用/手工事件一律跳过。
    pub fn due_reminders(
        &mut self,
        schedule: Option<&Schedule>,
        now_ms: i64,
        followed: &[String],
        remind_minutes: u32,
        map_zh: &dyn Fn(&str) -> String,
        tz_offset_minutes: i64,
    ) -> Vec<String> {
        let Some(s) = schedule else { return Vec::new() };
        if s.state() == Source::Unavailable || followed.is_empty() {
            return Vec::new();
        }
        let remind_minutes = remind_minutes.clamp(1, 30) as i64;
        let remind_ms = remind_minutes * 60_000;
        let mut out = Vec::new();
        for e in s.ongoing.iter().chain(s.upcoming.iter()) {
            if e.manual || e.start_ms == i64::MIN || e.start_ms == i64::MAX {
                continue;
            }
            if e.map.is_empty() || !is_event_followed(followed, e) {
                continue;
            }
            let rem = e.start_ms.saturating_sub(now_ms);
            if rem <= 0 || rem > remind_ms {
                continue;
            }
            let key = (e.map.clone(), event_follow_key(e).to_string(), e.start_ms);
            if !self.seen.insert(key.clone()) {
                continue;
            }
            self.order.push_back(key);
            while self.order.len() > REMINDER_MEMORY {
                if let Some(old) = self.order.pop_front() {
                    self.seen.remove(&old);
                }
            }
            let label = event_display_name(e);
            let hhmm = format_hhmm_at(e.start_ms, tz_offset_minutes);
            out.push(format!(
                "关注事件提醒：{} · {} {} 开始",
                label,
                map_zh(&e.map),
                hhmm
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcradar_core::events::Source;

    fn ev(map: &str, name: &str, cn: &str, start_ms: i64, end_ms: i64, manual: bool) -> Event {
        Event {
            map: map.to_string(),
            name: name.to_string(),
            cn_name: cn.to_string(),
            start_ms,
            end_ms,
            manual,
        }
    }

    fn map_zh(id: &str) -> String {
        match id {
            "dam" => "大坝战场".into(),
            "spaceport" => "太空港".into(),
            _ => id.to_string(),
        }
    }

    #[test]
    fn countdown_formats_mm_ss_hh_mm_ss_and_boundaries() {
        assert_eq!(format_countdown(0), "00:00");
        assert_eq!(format_countdown(-500), "00:00");
        assert_eq!(format_countdown(1), "00:01");
        assert_eq!(format_countdown(59_000), "00:59");
        assert_eq!(format_countdown(59_001), "01:00");
        assert_eq!(format_countdown(65_000), "01:05");
        assert_eq!(format_countdown(3_599_000), "59:59");
        assert_eq!(format_countdown(3_600_000), "01:00:00");
        assert_eq!(format_countdown(3_723_000), "01:02:03");
        assert_eq!(format_countdown(i64::MAX), "2562047788015:12:55");
        assert_eq!(format_countdown(i64::MIN), "00:00");
    }

    #[test]
    fn hhmm_format_is_stable() {
        // 1970-01-01 08:00:00 CST (UTC+8)
        assert_eq!(format_hhmm_at(0, 480), "08:00");
        assert_eq!(format_hhmm_at(3_600_000, 0), "01:00");
        assert_eq!(format_hhmm_at(i64::MAX, 0), "23:59");
        assert_eq!(format_hhmm_at(i64::MIN, -480), "16:00");
        assert!((local_tz_offset_minutes() % 15) == 0);
    }

    #[test]
    fn reminder_window_triggers_once_per_occurrence() {
        let start = 1_800_000_000_000i64;
        let now = start - 6 * 60_000;
        let followed = vec!["Lush Blooms".to_string()];
        let mut s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![],
            upcoming: vec![ev("dam", "Lush Blooms", "收获季节", start, start + 3_600_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        let mut tracker = ReminderTracker::default();

        // 距开始 6 分钟 > 默认 5 分钟：不提醒。
        assert!(tracker.due_reminders(Some(&s), now, &followed, 5, &map_zh, 480).is_empty());
        // 恰好 5 分钟：提醒一次；重复 tick 不重复弹。
        let t5 = start - 5 * 60_000;
        let notes = tracker.due_reminders(Some(&s), t5, &followed, 5, &map_zh, 480);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("收获季节"), "{notes:?}");
        assert!(notes[0].contains("大坝战场"), "{notes:?}");
        assert!(notes[0].contains("关注事件提醒"), "{notes:?}");
        assert!(notes[0].contains("开始"), "{notes:?}");
        assert!(tracker.due_reminders(Some(&s), t5 + 10_000, &followed, 5, &map_zh, 480).is_empty());
        assert!(tracker.due_reminders(Some(&s), t5 + 200_000, &followed, 5, &map_zh, 480).is_empty());

        // 开始时间已过：不触发（即便换一个新 tracker）。
        let mut fresh = ReminderTracker::default();
        assert!(fresh.due_reminders(Some(&s), start, &followed, 5, &map_zh, 480).is_empty());
        assert!(fresh.due_reminders(Some(&s), start + 60_000, &followed, 5, &map_zh, 480).is_empty());

        // 不同 start_ms 的新场次可再次触发；未关注的事件不触发。
        s.upcoming.push(ev("dam", "Harvester", "收割者", start + 3_600_000, start + 7_200_000, false));
        let next_start = start + 24 * 3600 * 1000;
        s.upcoming.push(ev("dam", "Lush Blooms", "收获季节", next_start, next_start + 3_600_000, false));
        let next_notes = fresh.due_reminders(Some(&s), next_start - 60_000, &followed, 5, &map_zh, 480);
        assert_eq!(next_notes.len(), 1, "只有关注的下一场触发: {next_notes:?}");
    }

    #[test]
    fn restore_persists_reminder_memory_across_restart() {
        let start = 1_800_000_000_000i64;
        let now = start - 3 * 60_000;
        let followed = vec!["Lush Blooms".to_string()];
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![],
            upcoming: vec![ev("dam", "Lush Blooms", "收获季节", start, start + 3_600_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        let mut a = ReminderTracker::default();
        assert_eq!(a.due_reminders(Some(&s), now, &followed, 5, &map_zh, 480).len(), 1);
        let saved = a.remembered_keys();
        let mut b = ReminderTracker::default();
        b.restore(&saved);
        assert!(b.due_reminders(Some(&s), now + 10_000, &followed, 5, &map_zh, 480).is_empty(), "重启后同一场次不重复弹");
    }

    #[test]
    fn manual_and_extreme_timestamps_never_overflow_or_remind() {
        let now = 1_800_000_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![ev("", "Lush Blooms", "Lush Blooms", i64::MIN, i64::MAX, true)],
            upcoming: vec![
                ev("dam", "Harvester", "收割者", i64::MIN, i64::MAX, false),
                ev("dam", "Harvester", "收割者", i64::MAX, i64::MAX, false),
            ],
            fetched: 0.0,
            reachable: true,
        };
        let followed = vec!["Lush Blooms".to_string(), "Harvester".to_string()];
        let mut tracker = ReminderTracker::default();
        for tick in [i64::MIN, -1, 0, now, i64::MAX] {
            assert!(tracker.due_reminders(Some(&s), tick, &followed, 30, &map_zh, 480).is_empty());
        }

        // 界面构建遇到 manual（i64::MIN/MAX）与极端时间戳也不 panic、不出现负号倒计时。
        let map = Some("dam");
        let layout = build_layout(&HudInput {
            map,
            seen_event: None,
            schedule: Some(&s),
            now_ms: i64::MAX - 100,
            followed: &followed,
            unlocked: false,
            map_zh: &map_zh,
        });
        for row in &layout.rows {
            assert!(!row.right.starts_with('-'), "{}", row.right);
            assert!(!row.right.contains("手工指定") || row.right == "手工指定");
        }
    }

    #[test]
    fn unavailable_schedule_shows_explicit_text_and_skips_reminders() {
        let s = Schedule::unavailable(0.0);
        assert_eq!(s.state(), Source::Unavailable);
        let layout = build_layout(&HudInput {
            map: None,
            seen_event: None,
            schedule: Some(&s),
            now_ms: 1000,
            followed: &["Lush Blooms".into()],
            unlocked: false,
            map_zh: &map_zh,
        });
        let all_text: Vec<&str> = layout.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(all_text.contains(&"排期不可用"), "{all_text:?}");
        assert!(all_text.iter().any(|t| t.contains("排期不可用")), "{all_text:?}");
        assert!(!layout.scene.texts.iter().any(|t| t.text.contains("QQ") || t.text.contains("来源")));
        let mut tracker = ReminderTracker::default();
        assert!(tracker.due_reminders(Some(&s), 0, &["Lush Blooms".into()], 5, &map_zh, 480).is_empty());
        assert!(tracker.due_reminders(None, 0, &["Lush Blooms".into()], 5, &map_zh, 480).is_empty());
    }

    #[test]
    fn seen_event_bits_take_priority_with_chinese_names() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![ev("dam", "Night Raid", "夜间奇袭", now - 60_000, now + 600_000, false)],
            upcoming: vec![ev("dam", "Lush Blooms", "收获季节", now + 600_000, now + 1_800_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        let bits = [2u8, 6u8]; // dam: 2 = Harvester, 6 = Lush Blooms
        let layout = build_layout(&HudInput {
            map: Some("dam"),
            seen_event: Some(("dam", "收获季节", &bits)),
            schedule: Some(&s),
            now_ms: now,
            followed: &["Harvester".into()],
            unlocked: true,
            map_zh: &map_zh,
        });
        let titles: Vec<&str> = layout.scene.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(titles.contains(&"大坝战场"), "{titles:?}");
        assert!(titles.contains(&"本局图例"), "{titles:?}");
        assert!(layout.rows.iter().any(|r| r.canonical == "Harvester" && r.followed));
        assert!(layout.rows.iter().any(|r| r.canonical == "Lush Blooms"));
        assert!(layout.rows.iter().all(|r| r.canonical != "Night Raid"), "OCR 优先于排期: {:?}", layout.rows);

        // 地图不匹配时退回排期 active。
        let other_map = build_layout(&HudInput {
            map: Some("spaceport"),
            seen_event: Some(("dam", "收获季节", &bits)),
            schedule: Some(&s),
            now_ms: now,
            followed: &[],
            unlocked: false,
            map_zh: &map_zh,
        });
        assert!(!other_map.scene.texts.iter().any(|t| t.text == "本局图例"));
    }

    #[test]
    fn footer_hints_fit_without_ellipsis_in_locked_and_unlocked_states() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![ev("dam", "Harvester", "收割者", now - 60_000, now + 600_000, false)],
            upcoming: vec![ev("dam", "Night Raid", "夜间奇袭", now + 600_000, now + 1_800_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        let max_px = HUD_WIDTH as f32 - 28.0;
        for unlocked in [false, true] {
            let layout = build_layout(&HudInput {
                map: Some("dam"),
                seen_event: None,
                schedule: Some(&s),
                now_ms: now,
                followed: &[],
                unlocked,
                map_zh: &map_zh,
            });
            for text in &layout.scene.texts {
                assert!(!text.text.contains('…') && !text.text.contains("..."), "文本不得含省略号: {:?}", text.text);
            }
            let footer: Vec<&Text> = layout.scene.texts.iter().filter(|t| t.y >= layout.height as f32 - 40.0).collect();
            assert_eq!(footer.len(), 2, "底部应有两行短句: {footer:?}");
            assert!(footer.iter().any(|t| t.text.contains("F7")), "底部提示必须包含 F7: {footer:?}");
            for t in &footer {
                assert!(t.x + est_width(&t.text, t.size) < HUD_WIDTH as f32 - 14.0, "底部行超宽: {:?}", t.text);
                assert!(est_width(&t.text, t.size) < max_px);
            }
            if !unlocked {
                assert_eq!(footer[0].text, "F7 解锁拖动 · F8 隐藏");
            }
        }
    }

    #[test]
    fn hud_state_visibility_and_click_through_transitions() {
        let mut st = HudState::default();
        assert!(st.visible, "默认开启显示悬浮窗");
        assert!(!st.unlocked);
        assert!(st.click_through(), "默认锁定态必须点击穿透");
        assert!(!st.accepts_input());

        assert!(!st.toggle_visible());
        assert!(!st.visible);
        assert!(!st.accepts_input());

        assert!(st.toggle_visible());
        assert!(st.visible);
        assert!(st.click_through(), "显示但未解锁仍点击穿透");
        assert!(!st.accepts_input());

        assert!(st.toggle_unlock());
        assert!(st.unlocked);
        assert!(!st.click_through(), "解锁态接收鼠标");
        assert!(st.accepts_input());

        assert!(!st.toggle_unlock());
        assert!(st.click_through(), "再次锁定恢复点击穿透");
        assert!(!st.accepts_input());
    }

    #[test]
    fn default_hud_pos_avoids_legend_and_stays_above_bottom_bar() {
        for (sw, sh, legend_left, legend_top) in [(1920, 1080, 1500, 222), (3440, 1440, 2440, 237)] {
            let hud_w = HUD_WIDTH;
            let hud_h = 420;
            let legend = (legend_left, legend_top, legend_left + 230, legend_top + 620);
            let pos = default_hud_pos((0, 0, sw, sh), Some((44, 112, legend_left + 380, sh - 112)), Some(legend), hud_w, hud_h);
            let rect = (pos.0, pos.1, pos.0 + hud_w, pos.1 + hud_h);
            // 不相交原生图例（面板右边缘在图例左边缘左侧 16px）。
            assert!(rect.2 <= legend_left, "{sw}x{sh}: {rect:?} overlaps legend {legend:?}");
            assert!(pos.0 >= 0 && pos.1 >= 0);
            assert!(rect.3 <= sh - 100, "{sw}x{sh}: {rect:?} crosses bottom safe line");
            // 不超出屏幕底边。
            assert!(rect.3 <= sh, "{rect:?} exceeds screen height {sh}");
        }
        // 没有图例信息时的兜底也落在屏幕内且不压底部操作栏。
        let pos = default_hud_pos((0, 0, 1920, 1080), None, None, HUD_WIDTH, 420);
        assert!(pos.0 >= 0 && pos.0 + HUD_WIDTH <= 1920);
        assert!(pos.1 + 420 <= 1080 - 100);
    }

    #[test]
    fn unidentified_map_title_is_schedule_and_default_pos_stays_in_work_area() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![ev("dam", "Harvester", "收割者", now - 60_000, now + 600_000, false)],
            upcoming: vec![ev("blue-gate", "Lush Blooms", "收获季节", now + 600_000, now + 1_800_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        // 即使残留了上一张地图的本局 OCR（seen_event 属于 dam），只要 map 为 None，
        // 标题与副标状态都必须是「事件排期」与排期状态，不得残留「大坝战场」或「本局图例」。
        for seen in [None, Some(("dam", "收获季节", &[2u8, 6u8][..]))] {
            for map in [None, Some("")] {
                let layout = build_layout(&HudInput {
                    map,
                    seen_event: seen,
                    schedule: Some(&s),
                    now_ms: now,
                    followed: &[],
                    unlocked: false,
                    map_zh: &map_zh,
                });
                let texts: Vec<&str> = layout.scene.texts.iter().map(|t| t.text.as_str()).collect();
                assert_eq!(texts.first().copied(), Some("事件排期"), "{texts:?}");
                assert!(!texts.contains(&"大坝战场"), "{texts:?}");
                assert!(texts.contains(&"按排期"), "{texts:?}");
                assert!(!texts.contains(&"本局图例"), "{texts:?}");
            }
        }
        assert_eq!(title_for_map(None, &map_zh), "事件排期");
        assert_eq!(title_for_map(Some("dam"), &map_zh), map_zh("dam"));

        let hud_h = 480;
        for (sw, sh) in [(1920, 1080), (3440, 1440)] {
            let wa = (0, 0, sw, sh);
            for work_areas in [vec![wa], vec![(0, 0, 800, 600), wa]] {
                let pos = hud_position(None, false, wa, None, None, &work_areas, HUD_WIDTH, hud_h);
                let (l, t, r, b) = wa;
                assert!(pos.0 >= l && pos.1 >= t, "{sw}x{sh}: {pos:?} outside {wa:?}");
                assert!(pos.0 + HUD_WIDTH <= r && pos.1 + hud_h <= b, "{sw}x{sh}: {pos:?} exceeds {wa:?}");
                assert!(pos.1 + hud_h <= sh - 100, "{sw}x{sh}: {pos:?} below safe bottom");
            }
            // 用户拖过的位置在开图、关图、重锁（map_window_open=true 但 legend 暂缺）下都不变。
            let custom = [sw - 900, sh - 700];
            for open in [false, true] {
                let legend = (sw - 420, 200, sw - 180, 800);
                let got = hud_position(Some(custom), open, (0, 0, sw, sh), Some((44, 100, sw - 200, sh - 100)), Some(legend), &[wa], HUD_WIDTH, hud_h);
                assert_eq!(got, (custom[0], custom[1]), "custom pos moved when map_window_open={open}");
            }
        }
    }

    #[test]
    fn countdown_column_is_never_ellipsized_and_labels_fit() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![
                ev("blue-gate", "Harvester", "绝境女王", now - 60_000, now + 2_913_000, false),
                ev("blue-gate", "VeryLongEnglishEventNameForTest", "这是一个名字特别特别长的事件名称用来测试边界保护", now - 60_000, now + 48_000, false),
            ],
            upcoming: vec![ev("blue-gate", "Harvester", "绝境女王", now + 2_913_000, now + 5_000_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        for followed in [Vec::new(), vec![HARVESTER_HELL_KEY.to_string()]] {
            let layout = build_layout(&HudInput {
                map: Some("blue-gate"),
                seen_event: None,
                schedule: Some(&s),
                now_ms: now,
                followed: &followed,
                unlocked: false,
                map_zh: &map_zh,
            });
            for row in &layout.rows {
                assert!(!row.right.contains('…'), "倒计时绝不能被省略号截断: {row:?}");
            }
            assert!(layout.rows.iter().any(|r| r.right == "48:33"), "倒计时按 mm:ss 完整显示: {:?}", layout.rows.iter().map(|r| &r.right).collect::<Vec<_>>());
            // 每条左标签文本不越过右列文本起点。
            for text in &layout.scene.texts {
                if text.y > 80.0 && text.size == 13.0 {
                    assert!(text.x + est_width(&text.text, text.size) <= HUD_WIDTH as f32 - 40.0);
                }
            }
        }
    }

    #[test]
    fn position_resolution_falls_back_when_off_screen() {
        let work = [(0, 0, 1920, 1040)];
        // 未设置过坐标：用默认右上角。
        assert_eq!(resolve_position(None, 336, 400, &work, (1560, 72)), (1560, 72));
        // 正常持久化坐标保持。
        assert_eq!(resolve_position(Some([300, 120]), 336, 400, &work, (1560, 72)), (300, 120));
        // 副屏坐标在当前单屏工作区外：回退默认。
        assert_eq!(resolve_position(Some([-4000, 100]), 336, 400, &work, (1560, 72)), (1560, 72));
        assert_eq!(resolve_position(Some([5000, 100]), 336, 400, &work, (1560, 72)), (1560, 72));
        // 双屏时副屏坐标合法。
        let dual = [(0, 0, 1920, 1040), (-1920, 0, 0, 1080)];
        assert_eq!(resolve_position(Some([-1500, 200]), 336, 400, &dual, (1560, 72)), (-1500, 200));
    }

    #[test]
    fn hit_test_matches_rows_and_ignores_background() {
        let now = 1_000_000i64;
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![ev("dam", "Harvester", "收割者", now - 60_000, now + 600_000, false)],
            upcoming: vec![ev("dam", "Lush Blooms", "收获季节", now + 600_000, now + 1_800_000, false)],
            fetched: 0.0,
            reachable: true,
        };
        let layout = build_layout(&HudInput {
            map: Some("dam"),
            seen_event: None,
            schedule: Some(&s),
            now_ms: now,
            followed: &[],
            unlocked: true,
            map_zh: &map_zh,
        });
        let first = &layout.rows[0];
        let cx = ((first.rect[0] + first.rect[2]) / 2.0) as i32;
        let cy = ((first.rect[1] + first.rect[3]) / 2.0) as i32;
        assert_eq!(layout.hit_row(cx, cy), Some("Harvester"));
        assert_eq!(layout.hit_row(2, 2), None);
        assert!(followed_toggle_roundtrip());
    }

    fn followed_toggle_roundtrip() -> bool {
        let mut v = vec!["Harvester".to_string()];
        if toggle_followed(&mut v, "Lush Blooms") != true || v.len() != 2 {
            return false;
        }
        if toggle_followed(&mut v, "Harvester") != false || v != vec!["Lush Blooms".to_string()] {
            return false;
        }
        true
    }

    #[test]
    fn follow_catalog_canonical_names_resolve_to_their_labels() {
        for (key, cn) in FOLLOW_CATALOG {
            assert_eq!(event_label(key, ""), cn);
            assert_eq!(toggle_followed_key_label(key), cn);
        }
        assert_eq!(event_label("UnknownEvent", "未知事件"), "未知事件");
        // 绝境女王与收割者的存储 key 不同，互不串勾。
        assert_eq!(toggle_followed_key_label("Harvester"), "收割者");
        assert_eq!(toggle_followed_key_label(HARVESTER_HELL_KEY), "绝境女王");
    }

    fn toggle_followed_key_label(key: &str) -> String {
        let mut v = Vec::new();
        assert!(toggle_followed(&mut v, key));
        assert_eq!(v, vec![key.to_string()]);
        event_label(key, "")
    }

    /// 目录中每个目录项对应的排期样本事件（构造的 `Event` 走 `event_follow_key` 必须恰好映射回该项的 key）。
    fn sample_event_for_catalog_key(key: &str, cn: &str, start_ms: i64) -> Event {
        let canonical_name = if key == HARVESTER_HELL_KEY { "Harvester" } else { key };
        ev("dam", canonical_name, cn, start_ms, start_ms + 3_600_000, false)
    }

    #[test]
    fn harvester_hell_uses_schedule_cn_name_and_distinct_follow_key() {
        let now = 1_000_000i64;
        let hell = ev("blue-gate", "Harvester", "绝境女王", now - 60_000, now + 600_000, false);
        let regular = ev("blue-gate", "Harvester", "收割者", now - 60_000, now + 900_000, false);
        let s = Schedule {
            server_time_ms: now,
            vote_counting: false,
            ongoing: vec![hell.clone(), regular.clone()],
            upcoming: vec![
                ev("blue-gate", "Harvester", "绝境女王", now + 2 * 60_000, now + 62 * 60_000, false),
                ev("blue-gate", "Harvester", "收割者", now + 3 * 60_000, now + 63 * 60_000, false),
            ],
            fetched: 0.0,
            reachable: true,
        };
        // ① 非手工 Event { name: "Harvester", cn_name: "绝境女王" } 显示「绝境女王」，不被 CN_NAMES 覆盖成「收割者」。
        let layout = build_layout(&HudInput {
            map: Some("blue-gate"),
            seen_event: None,
            schedule: Some(&s),
            now_ms: now,
            followed: &[],
            unlocked: true,
            map_zh: &map_zh,
        });
        let labels: Vec<&str> = layout.rows.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.contains(&"绝境女王"), "{labels:?}");
        assert!(labels.contains(&"收割者"), "{labels:?}");
        assert!(!layout.scene.texts.iter().any(|t| t.text.contains("绝境女王") && t.text.contains("收割者")));

        // 点击命中「绝境女王」那一行返回的也是它的独立关注 key（星标互不串）。
        let hell_row = layout.rows.iter().find(|r| r.label == "绝境女王").unwrap();
        let cx = ((hell_row.rect[0] + hell_row.rect[2]) / 2.0) as i32;
        let cy = ((hell_row.rect[1] + hell_row.rect[3]) / 2.0) as i32;
        assert_eq!(layout.hit_row(cx, cy), Some(HARVESTER_HELL_KEY));

        // ② 只关注绝境女王：只触发 cn_name == "绝境女王" 的提醒，不触发普通收割者。
        let only_hell = vec![HARVESTER_HELL_KEY.to_string()];
        let mut t1 = ReminderTracker::default();
        let notes1 = t1.due_reminders(Some(&s), now, &only_hell, 5, &map_zh, 480);
        assert_eq!(notes1.len(), 1, "{notes1:?}");
        assert!(notes1[0].contains("绝境女王"), "{notes1:?}");
        assert!(!notes1[0].contains("收割者 ·"), "{notes1:?}");

        // 只关注普通收割者：只触发非绝境女王的收割者提醒，不触发绝境女王。
        let only_harv = vec!["Harvester".to_string()];
        let mut t2 = ReminderTracker::default();
        let notes2 = t2.due_reminders(Some(&s), now, &only_harv, 5, &map_zh, 480);
        assert_eq!(notes2.len(), 1, "{notes2:?}");
        assert!(notes2[0].contains("收割者"), "{notes2:?}");
        assert!(!notes2[0].contains("绝境女王"), "{notes2:?}");

        // 两个都勾时才同时提醒两个；并且两个菜单项的勾选互不干扰。
        let mut both = Vec::new();
        toggle_followed(&mut both, HARVESTER_HELL_KEY);
        assert_eq!(both, vec![HARVESTER_HELL_KEY.to_string()], "勾绝境女王不应把收割者 key 也写进 followed");
        toggle_followed(&mut both, "Harvester");
        let mut t3 = ReminderTracker::default();
        assert_eq!(t3.due_reminders(Some(&s), now, &both, 5, &map_zh, 480).len(), 2);
        toggle_followed(&mut both, HARVESTER_HELL_KEY);
        assert_eq!(both, vec!["Harvester".to_string()], "取消绝境女王后普通收割者保持勾选");
    }

    #[test]
    fn every_follow_catalog_item_maps_bijectively_and_never_cross_triggers() {
        let now = 1_000_000i64;
        let mut keys = std::collections::HashSet::new();
        for (key, cn) in FOLLOW_CATALOG {
            assert!(keys.insert(key), "FOLLOW_CATALOG 存在重复存储 key: {key}");
        }
        for (key, cn) in FOLLOW_CATALOG {
            let target_start = now + 2 * 60_000;
            let target = sample_event_for_catalog_key(key, cn, target_start);
            assert_eq!(event_follow_key(&target), key, "目录项 {cn} ({key}) 的映射不双射");
            assert_eq!(event_display_name(&target), cn);

            // 构造包含目标场次 + 其它所有目录项场次 + 同名不同 cn_name 干扰项的排期。
            let mut upcoming = vec![target.clone()];
            for (other_key, other_cn) in FOLLOW_CATALOG {
                if other_key != key {
                    upcoming.push(sample_event_for_catalog_key(other_key, other_cn, target_start + 60_000));
                }
            }
            // 额外加「另一种」绝境女王/收割者干扰项（专门抓共享 name="Harvester" 时的串台；同类重复场次本就该一起提醒）。
            if key != HARVESTER_HELL_KEY {
                upcoming.push(ev("dam", "Harvester", "绝境女王", target_start + 30_000, target_start + 3_600_000, false));
            }
            if key != "Harvester" {
                upcoming.push(ev("dam", "Harvester", "收割者", target_start + 40_000, target_start + 3_600_000, false));
            }

            // 排期其余项的时间都在提醒窗口内（5 分钟）：
            let s = Schedule {
                server_time_ms: now,
                vote_counting: false,
                ongoing: vec![],
                upcoming,
                fetched: 0.0,
                reachable: true,
            };
            let followed = vec![key.to_string()];
            let mut tracker = ReminderTracker::default();
            let notes = tracker.due_reminders(Some(&s), now, &followed, 5, &map_zh, 480);
            assert_eq!(notes.len(), 1, "只勾「{cn}」时应恰好只提醒它自己，实际: {notes:?}");
            assert!(notes[0].contains(cn), "提醒正文应含「{cn}」: {notes:?}");
            if key != HARVESTER_HELL_KEY {
                assert!(!notes[0].contains("绝境女王"), "勾「{cn}」不应触发绝境女王: {notes:?}");
            }

            // 星标一致性：把 followed 传进 layout 时只有对应行带星。
            let mut only_target = vec![target.clone()];
            for (other_key, other_cn) in FOLLOW_CATALOG {
                if other_key != key {
                    only_target.push(sample_event_for_catalog_key(other_key, other_cn, target_start + 60_000));
                }
            }
            let s2 = Schedule { upcoming: only_target, ..s.clone() };
            let layout = build_layout(&HudInput {
                map: None,
                seen_event: None,
                schedule: Some(&s2),
                now_ms: now,
                followed: &followed,
                unlocked: false,
                map_zh: &map_zh,
            });
            // 未开地图时最多显示 MAX_IDLE_UPCOMING(5) 行，验证显示出的行里只有目标行带星（或若目标不在前 5 行则 starred 为 0，再直接断言 is_event_followed）。
            for row in &layout.rows {
                assert_eq!(row.followed, row.canonical == key, "行 {} ({}) 星标串了", row.label, row.canonical);
            }
            assert!(is_event_followed(&followed, &target));
            for (other_key, other_cn) in FOLLOW_CATALOG {
                if other_key != key {
                    assert!(!is_event_followed(&followed, &sample_event_for_catalog_key(other_key, other_cn, target_start)));
                }
            }
        }
    }

    #[test]
    fn voting_state_label_does_not_crash() {
        let mut s = Schedule {
            server_time_ms: 0,
            vote_counting: true,
            ongoing: vec![],
            upcoming: vec![],
            fetched: 0.0,
            reachable: true,
        };
        assert_eq!(s.state(), Source::Voting);
        let layout = build_layout(&HudInput {
            map: Some("dam"),
            seen_event: None,
            schedule: Some(&s),
            now_ms: 0,
            followed: &[],
            unlocked: false,
            map_zh: &map_zh,
        });
        assert!(layout.scene.texts.iter().any(|t| t.text == "排期投票中"));
        assert!(s.upcoming.is_empty());
    }
}
